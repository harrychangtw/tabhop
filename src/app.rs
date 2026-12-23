//! The running switcher: a menu-bar app that owns the window model, the panel and the tap,
//! all driven from the main thread.

use crate::ax;
use crate::keys::Command;
use crate::model::Model;
use crate::mru;
use crate::observe::{self, Event, Workspace};
use crate::panel::Panel;
use crate::server;
use crate::tap;
use crate::thumbs::{self, Backend, Shot};
use crate::windows::{self, Window};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, MainThreadMarker, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSImage, NSMenu, NSMenuItem, NSScreen,
    NSStatusBar, NSStatusItem, NSVariableStatusItemLength,
};
use objc2_core_graphics::CGImage;
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotification, NSObjectProtocol, NSOperationQueue, NSSize,
    NSString,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

/// How long Cmd+Tab must be held before the panel shows, so a quick tap switches to the
/// previous window without a flash.
const SHOW_DELAY: Duration = Duration::from_millis(100);

struct State {
    model: Model,
    panel: Panel,
    items: Vec<Window>,
    names: HashMap<i32, String>,
    sel: usize,
    open: bool,
    /// Windows minimised with M during this opening.
    minimized_now: HashSet<u32>,
    /// Counts openings, so a late Show for an earlier one is ignored.
    generation: u64,
    /// Thumbnails on open, with this capture call (`FLIT_THUMBS`, 010 spike).
    thumbs: Option<Backend>,
    /// Stops this opening's captures when it closes.
    capturing: Option<thumbs::Cancel>,
    trace: Option<Trace>,
    _workspace: Workspace,
}

/// Latency trace, printed to stderr when `FLIT_TRACE` is set.
struct Trace {
    started: Instant,
    pressed: Option<Instant>,
    listed_ms: f64,
    shown: Option<Instant>,
    /// Thumbnails of this opening still to come, and when the first and last arrived.
    thumbs_left: usize,
    thumb_first: Option<Instant>,
    thumb_last: Option<Instant>,
    thumb_images: usize,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static KEEP: RefCell<Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>> =
        const { RefCell::new(Vec::new()) };
}

/// This process's memory footprint, as Activity Monitor's Memory column shows it.
fn footprint_mb() -> f64 {
    crate::ffi::phys_footprint().unwrap_or(0) as f64 / (1024.0 * 1024.0)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1e3
}

/// Runs the switcher until Quit.
pub fn run() {
    let mtm = MainThreadMarker::new().expect("Flit must start on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let _status = status_item(mtm);
    if !ax::trusted() {
        ax::prompt_for_trust();
    }
    watch_trust();
    ensure_started();
    app.run();
}

/// Runs `f` on the main thread after `delay`, once.
fn after(delay: Duration, f: impl FnOnce() + Send + 'static) {
    let when = DispatchTime::try_from(delay).unwrap_or(DispatchTime::NOW);
    let _ = DispatchQueue::main().after(when, f);
}

/// Starts the model and the tap once the grant is there; retries whichever is missing.
fn ensure_started() {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if !ax::trusted() {
        if STATE.with_borrow(|s| s.is_some()) {
            // The grant was taken back. Quitting removes the tap with the process, so the
            // system switcher takes over cleanly; Flit starts again when relaunched.
            eprintln!("flit: permission revoked, quitting");
            std::process::exit(0);
        }
        return;
    }
    // Set again now: before the grant applied this may have failed.
    ax::set_global_timeout();
    if STATE.with_borrow(|s| s.is_none()) {
        start(mtm);
    }
    if !tap::running() && !tap::start(on_command) {
        eprintln!("flit: macOS refused the keyboard tap; retrying when the grant changes");
    }
}

/// macOS posts a distributed notification when the permission list changes; the new state
/// takes a moment to apply, so check shortly after.
fn watch_trust() {
    let center = NSDistributedNotificationCenter::defaultCenter();
    // A new grant takes a moment to apply, so check a few times; each check is idempotent.
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        for ms in [300, 1000, 3000, 10_000, 30_000] {
            after(Duration::from_millis(ms), ensure_started);
        }
    });
    let token = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(&NSString::from_str("com.apple.accessibility.api")),
            None,
            Some(&NSOperationQueue::mainQueue()),
            &block,
        )
    };
    KEEP.with_borrow_mut(|k| k.push(token));
}

fn start(mtm: MainThreadMarker) {
    let workspace = observe::start(on_event);
    let mut model = Model::load();
    let thumbs = std::env::var("FLIT_THUMBS")
        .ok()
        .and_then(|b| Backend::parse(&b))
        .filter(|b| b.available() && thumbs::granted());
    let mut panel = Panel::new(mtm, thumbs.is_some());
    panel.warm(&model.switch_list(), &model.app_names());
    let state = State {
        model,
        panel,
        items: Vec::new(),
        names: HashMap::new(),
        sel: 0,
        open: false,
        minimized_now: HashSet::new(),
        generation: 0,
        thumbs,
        capturing: None,
        trace: std::env::var_os("FLIT_TRACE").map(|_| Trace {
            started: Instant::now(),
            pressed: None,
            listed_ms: 0.0,
            shown: None,
            thumbs_left: 0,
            thumb_first: None,
            thumb_last: None,
            thumb_images: 0,
        }),
        _workspace: workspace,
    };
    STATE.with_borrow_mut(|s| *s = Some(state));
}

/// How long after a launch an app's windows are read again, if it was not ready then.
const LAUNCH_RETRY: Duration = Duration::from_secs(2);

fn on_event(e: Event) {
    STATE.with_borrow_mut(|s| {
        let Some(st) = s.as_mut() else { return };
        let t = Instant::now();
        let name = e.name();
        match &e {
            Event::Terminated(pid) => st.panel.forget_app(*pid),
            Event::Launched(app) => {
                let pid = app.pid;
                after(LAUNCH_RETRY, move || {
                    STATE.with_borrow_mut(|s| {
                        if let Some(st) = s.as_mut() {
                            st.model.retry(pid);
                        }
                    })
                });
            }
            _ => {}
        }
        st.model.apply(e);
        if let Some(tr) = &st.trace {
            eprintln!(
                "event t={:.3} {name} handled_ms={:.3}",
                tr.started.elapsed().as_secs_f64(),
                ms(t.elapsed())
            );
        }
    });
}

fn on_thumb(g: u64, shot: Shot) {
    STATE.with_borrow_mut(|s| {
        if let Some(st) = s.as_mut() {
            st.thumb(g, shot);
        }
    });
}

/// Called on the tap thread; hands the command to the main thread.
fn on_command(c: Command, at: Instant) {
    DispatchQueue::main().exec_async(move || handle(c, at));
}

fn handle(c: Command, at: Instant) {
    STATE.with_borrow_mut(|s| {
        let Some(st) = s.as_mut() else { return };
        if let Some(tr) = &st.trace {
            eprintln!(
                "command t={:.3} {c:?} queued_ms={:.3}",
                tr.started.elapsed().as_secs_f64(),
                ms(at.elapsed())
            );
        }
        match c {
            Command::Open { back } => st.open(back, at),
            Command::Move(d) => {
                st.sel = mru::step(st.sel, d, st.items.len());
                st.panel.select(&st.items, &st.names, st.sel);
            }
            Command::Commit => st.commit(),
            Command::Cancel => st.close(),
            Command::Minimize => st.minimize(),
            Command::Quit => st.quit(),
        }
    });
}

impl State {
    fn open(&mut self, back: bool, at: Instant) {
        let t = Instant::now();
        self.items = self.model.switch_list();
        self.names = self.model.app_names();
        self.sel = mru::first_selection(self.items.len(), back);
        self.open = true;
        self.generation += 1;
        if let Some(tr) = self.trace.as_mut() {
            tr.pressed = Some(at);
            tr.listed_ms = ms(t.elapsed());
            tr.shown = None;
            tr.thumbs_left = if self.thumbs.is_some() {
                self.items.len()
            } else {
                0
            };
            tr.thumb_first = None;
            tr.thumb_last = None;
            tr.thumb_images = 0;
        }
        let g = self.generation;
        if let Some(backend) = self.thumbs {
            self.capture(backend, g);
        }
        after(SHOW_DELAY, move || {
            STATE.with_borrow_mut(|s| {
                if let Some(st) = s.as_mut() {
                    st.show(g);
                }
            })
        });
    }

    fn show(&mut self, g: u64) {
        if !self.open || g != self.generation || self.items.is_empty() {
            return;
        }
        let t = Instant::now();
        self.panel.show(&self.items, &self.names, self.sel);
        if let Some(tr) = self.trace.as_mut() {
            tr.shown = Some(Instant::now());
        }
        if let Some(tr) = &self.trace
            && let Some(p) = tr.pressed
        {
            let drawn = ms(t.elapsed());
            let waited = ms(t.duration_since(p)) - ms(SHOW_DELAY);
            eprintln!(
                "trace t={:.3} rows={} listed_ms={:.2} drawn_ms={:.2} ready_ms={:.2} shown_after_press_ms={:.2} footprint_mb={:.1}",
                tr.started.elapsed().as_secs_f64(),
                self.items.len(),
                tr.listed_ms,
                drawn,
                waited + drawn,
                ms(p.elapsed()),
                footprint_mb(),
            );
        }
    }

    /// Starts capturing every listed window, from the moment of the press, so the hold
    /// before the panel shows covers part of it. Each image lands in its row on arrival.
    /// All at once: with scaling, in series takes two to three times as long.
    fn capture(&mut self, backend: Backend, g: u64) {
        let size: HashMap<u32, (f64, f64)> = server::cg_windows()
            .into_iter()
            .map(|w| (w.wid, (w.w, w.h)))
            .collect();
        let targets = self
            .items
            .iter()
            .map(|w| {
                let (sw, sh) = size.get(&w.wid).copied().unwrap_or((0.0, 0.0));
                thumbs::Target {
                    wid: w.wid,
                    w: sw,
                    h: sh,
                }
            })
            .collect();
        let scale = MainThreadMarker::new()
            .and_then(NSScreen::mainScreen)
            .map_or(2.0, |s| s.backingScaleFactor());
        self.capturing = Some(thumbs::start(backend, targets, scale, true, move |shot| {
            DispatchQueue::main().exec_async(move || on_thumb(g, shot));
        }));
    }

    /// Puts one arrived thumbnail in its row; traces the opening once all have come.
    fn thumb(&mut self, g: u64, shot: Shot) {
        if !self.open || g != self.generation {
            return;
        }
        let now = Instant::now();
        let got = shot.image.is_some();
        if let Some(img) = &shot.image {
            let cg: &CGImage = unsafe { &*(img.0 as *const CGImage) };
            let image = NSImage::initWithCGImage_size(NSImage::alloc(), cg, NSSize::new(0.0, 0.0));
            self.panel.set_thumb(shot.wid, image);
        }
        let Some(tr) = self.trace.as_mut() else {
            return;
        };
        tr.thumb_first.get_or_insert(now);
        tr.thumb_last = Some(now);
        tr.thumb_images += got as usize;
        tr.thumbs_left = tr.thumbs_left.saturating_sub(1);
        if tr.thumbs_left > 0 {
            return;
        }
        if let (Some(p), Some(first), Some(last)) = (tr.pressed, tr.thumb_first, tr.thumb_last) {
            // A thumbnail that came before the panel showed is drawn with it.
            let seen = tr.shown.map_or(last, |s| s.max(last));
            eprintln!(
                "thumbs t={:.3} rows={} images={} first_arrived_ms={:.2} last_arrived_ms={:.2} last_visible_after_press_ms={:.2} shown={} footprint_mb={:.1}",
                tr.started.elapsed().as_secs_f64(),
                self.items.len(),
                tr.thumb_images,
                ms(first.duration_since(p)),
                ms(last.duration_since(p)),
                ms(seen.duration_since(p)),
                tr.shown.is_some() as u8,
                footprint_mb(),
            );
        }
    }

    fn commit(&mut self) {
        // A window just minimised with M stays minimised.
        if let Some(w) = self.items.get(self.sel)
            && !self.minimized_now.contains(&w.wid)
        {
            windows::focus(w);
            self.model.touch(w.wid);
        }
        self.close();
    }

    /// Minimises the selected window and keeps its row, so the selection does not jump.
    fn minimize(&mut self) {
        let Some(w) = self.items.get_mut(self.sel) else {
            return;
        };
        if !w.minimized && windows::minimize(w) {
            w.minimized = true;
            self.minimized_now.insert(w.wid);
            self.model.apply(Event::Minimized(w.wid, true));
        }
    }

    /// Asks the selected window's app to quit and drops its rows. An app that refuses
    /// (unsaved work) keeps its windows; they show again next time.
    fn quit(&mut self) {
        let Some(pid) = self.items.get(self.sel).map(|w| w.pid) else {
            return;
        };
        windows::quit_app(pid);
        self.items.retain(|w| w.pid != pid);
        if self.items.is_empty() {
            // Nothing left to show. The switcher stays open until Cmd is released, as the
            // tap sees it, so both sides close together.
            self.panel.hide();
            return;
        }
        self.sel = self.sel.min(self.items.len() - 1);
        if self.panel.visible {
            self.panel.show(&self.items, &self.names, self.sel);
        }
    }

    fn close(&mut self) {
        self.open = false;
        self.minimized_now.clear();
        if let Some(c) = self.capturing.take() {
            c.cancel();
        }
        self.panel.hide();
        self.panel.clear_thumbs();
        self.items.clear();
    }
}

fn status_item(mtm: MainThreadMarker) -> Retained<NSStatusItem> {
    let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
    if let Some(button) = item.button(mtm) {
        match NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str("rectangle.stack"),
            Some(&NSString::from_str("Flit")),
        ) {
            Some(img) => button.setImage(Some(&img)),
            None => button.setTitle(&NSString::from_str("Flit")),
        }
    }
    let menu = NSMenu::new(mtm);
    let quit = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str("Quit Flit"),
            Some(sel!(terminate:)),
            &NSString::from_str("q"),
        )
    };
    menu.addItem(&quit);
    item.setMenu(Some(&menu));
    item
}
