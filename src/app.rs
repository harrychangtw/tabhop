//! The running switcher: a menu-bar app that owns the window model, the panel and the tap,
//! all driven from the main thread.

use crate::ax;
use crate::keys::Command;
use crate::landing::Landing;
use crate::model::Model;
use crate::mru;
use crate::observe::{self, Event, Workspace};
use crate::panel::{self, Panel};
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
    NSApplication, NSApplicationActivationPolicy, NSImage, NSMenu, NSMenuItem, NSStatusBar,
    NSStatusItem, NSVariableStatusItemLength,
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
    /// The instant Space switch in flight.
    landing: Landing<Window>,
    /// Thumbnails on open with this capture call; `None` without Screen Recording.
    thumbs: Option<Backend>,
    /// Stops this opening's captures when it closes.
    capturing: Option<thumbs::Cancel>,
    trace: Option<Trace>,
    _workspace: Workspace,
}

/// Longest wait, per Space swiped, for a swipe to land before the window is brought forward
/// anyway; the Dock lands one Space in 22 to 67 ms.
const SWIPE_TIMEOUT: Duration = Duration::from_millis(150);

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
    /// One record per opening, for `flit bench`.
    opens: Vec<OpenTimes>,
}

/// When one opening's panel and thumbnails were ready, in ms after the press.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OpenTimes {
    /// Panel drawn, not counting the hold before it shows (as 001 measured).
    pub ready: Option<f64>,
    /// Panel on screen, the hold included.
    pub shown: Option<f64>,
    /// Last thumbnail handed to its tile.
    pub arrived: Option<f64>,
    pub images: usize,
    /// Largest memory footprint seen while it was open.
    pub footprint_mb: f64,
}

impl OpenTimes {
    /// When the last thumbnail could first be seen: on arrival, or with the panel if it
    /// came before the panel showed. `None` unless both happened.
    pub fn last_visible(&self) -> Option<f64> {
        Some(self.shown?.max(self.arrived?))
    }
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

/// Gap between bench openings, and how long each stays open.
const BENCH_EVERY: Duration = Duration::from_millis(800);
const BENCH_OPEN: Duration = Duration::from_millis(500);

/// Opens the panel `n` times, invisibly and without the keyboard tap, as Cmd+Tab held for
/// half a second would, then prints the median and worst times and exits. Thumbnails are
/// on when Screen Recording is granted, as when running.
pub fn bench(n: usize) {
    let mtm = MainThreadMarker::new().expect("Flit must start on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    start(mtm, true);
    STATE.with_borrow_mut(|s| {
        if let Some(st) = s.as_mut() {
            st.panel.set_invisible();
        }
    });
    for i in 0..n {
        let at = BENCH_EVERY * (i as u32 + 1);
        after(at, || handle(Command::Open { back: false }, Instant::now()));
        after(at + BENCH_OPEN, || handle(Command::Cancel, Instant::now()));
    }
    after(BENCH_EVERY * (n as u32 + 2), || {
        STATE.with_borrow(|s| {
            if let Some(tr) = s.as_ref().and_then(|st| st.trace.as_ref()) {
                println!("{}", bench_summary(&tr.opens));
            }
        });
        std::process::exit(0);
    });
    app.run();
}

/// One line: openings, panel-ready and last-thumbnail median and worst, peak footprint.
pub fn bench_summary(opens: &[OpenTimes]) -> String {
    let col =
        |f: fn(&OpenTimes) -> Option<f64>| -> Vec<f64> { opens.iter().filter_map(f).collect() };
    let (ready, seen) = (col(|o| o.ready), col(OpenTimes::last_visible));
    let (rm, rw) = thumbs::median_max(&ready);
    let (sm, sw) = thumbs::median_max(&seen);
    let images: usize = opens.iter().map(|o| o.images).sum();
    let peak = opens.iter().map(|o| o.footprint_mb).fold(0.0, f64::max);
    format!(
        "bench opens={} shown={} ready_median_ms={rm:.2} ready_worst_ms={rw:.2} with_thumbs={} last_thumb_visible_median_ms={sm:.2} last_thumb_visible_worst_ms={sw:.2} images={images} peak_footprint_mb={peak:.1}",
        opens.len(),
        ready.len(),
        seen.len(),
    )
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
        start(mtm, std::env::var_os("FLIT_TRACE").is_some());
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

fn start(mtm: MainThreadMarker, trace: bool) {
    let workspace = observe::start(on_event);
    let mut model = Model::load();
    // Checked once: macOS applies a new Screen Recording grant at the next launch. Never
    // asks for it; without it the panel is the plain list.
    let thumbs = thumbs::granted().then(Backend::pick).flatten();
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
        landing: Landing::default(),
        thumbs,
        capturing: None,
        trace: trace.then(|| Trace {
            started: Instant::now(),
            pressed: None,
            listed_ms: 0.0,
            shown: None,
            thumbs_left: 0,
            thumb_first: None,
            thumb_last: None,
            thumb_images: 0,
            opens: Vec::new(),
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
        st.on_focus_event(e);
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
            Command::Row(d) => {
                st.sel = mru::step_row(st.sel, d, st.panel.columns(), st.items.len());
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
        self.panel.fit(self.items.len());
        self.open = true;
        self.generation += 1;
        // Checked again at each opening (it never asks): a grant taken back while Flit runs
        // must stop the captures, which could otherwise bring up a system prompt.
        let backend = self.thumbs.filter(|_| thumbs::granted());
        if let Some(tr) = self.trace.as_mut() {
            tr.pressed = Some(at);
            tr.listed_ms = ms(t.elapsed());
            tr.shown = None;
            tr.thumbs_left = if backend.is_some() {
                self.items.len()
            } else {
                0
            };
            tr.thumb_first = None;
            tr.thumb_last = None;
            tr.thumb_images = 0;
            tr.opens.push(OpenTimes::default());
        }
        let g = self.generation;
        if let Some(backend) = backend {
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
        if let Some(tr) = self.trace.as_mut()
            && let Some(p) = tr.pressed
        {
            let drawn = ms(t.elapsed());
            let waited = ms(t.duration_since(p)) - ms(SHOW_DELAY);
            if let Some(o) = tr.opens.last_mut() {
                o.ready = Some(waited + drawn);
                o.shown = Some(ms(p.elapsed()));
                o.footprint_mb = o.footprint_mb.max(footprint_mb());
            }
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
    /// `WORKERS` at a time: one at a time takes two to three times as long, all at once
    /// holds every full-size image at once.
    fn capture(&mut self, backend: Backend, g: u64) {
        let wids = self.items.iter().map(|w| w.wid).collect();
        let scale = MainThreadMarker::new()
            .and_then(panel::screen_under_mouse)
            .map_or(2.0, |s| s.backingScaleFactor());
        let on_shot = move |shot| DispatchQueue::main().exec_async(move || on_thumb(g, shot));
        self.capturing = Some(thumbs::start(backend, wids, scale, on_shot));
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
            let footprint = footprint_mb();
            if let Some(o) = tr.opens.last_mut() {
                o.arrived = Some(ms(last.duration_since(p)));
                o.images = tr.thumb_images;
                o.footprint_mb = o.footprint_mb.max(footprint);
            }
            eprintln!(
                "thumbs t={:.3} rows={} images={} first_arrived_ms={:.2} last_arrived_ms={:.2} panel_shown_yet={} footprint_mb={footprint:.1}",
                tr.started.elapsed().as_secs_f64(),
                self.items.len(),
                tr.thumb_images,
                ms(first.duration_since(p)),
                ms(last.duration_since(p)),
                tr.shown.is_some() as u8,
            );
        }
    }

    fn commit(&mut self) {
        // A window just minimised with M stays minimised.
        if let Some(w) = self.items.get(self.sel).cloned()
            && !self.minimized_now.contains(&w.wid)
        {
            self.model.touch(w.wid);
            self.switch_to(w);
        }
        self.close();
    }

    /// Brings `w`, the user's new choice, forward. A window on another Space is reached by a
    /// swipe and brought forward when it lands; one chosen while a swipe is in flight waits
    /// for that swipe.
    fn switch_to(&mut self, w: Window) {
        if self.landing.in_flight() {
            self.landing.replace(w);
            return;
        }
        let swipe = self
            .landing
            .can_swipe(Instant::now())
            .then(|| windows::swipe_to_space(&w));
        let Some(path) = swipe.flatten() else {
            self.focus_now(&w);
            return;
        };
        let steps = path.len().saturating_sub(1).max(1) as u32;
        let id = self.landing.started(w, path);
        after(SWIPE_TIMEOUT * steps, move || {
            STATE.with_borrow_mut(|s| {
                if let Some(st) = s.as_mut() {
                    st.swipe_timed_out(id);
                }
            })
        });
    }

    /// Brings forward the window a landed swipe was for, and keeps it first in the list. A
    /// window that replaced it on yet another Space gets its own swipe.
    fn landed(&mut self, w: Window) {
        self.model.touch(w.wid);
        if windows::space_of(&w).is_none_or(server::is_current) {
            self.focus_now(&w);
        } else {
            self.switch_to(w);
        }
    }

    /// A swipe that did not land in time: its window is brought forward the normal way,
    /// never by another swipe from a Space the Dock may still be leaving.
    fn swipe_timed_out(&mut self, id: u64) {
        let landed = self.landing.target().is_some_and(server::is_current);
        if let Some(w) = self.landing.timed_out(id, landed, Instant::now()) {
            if !landed {
                eprintln!("flit: a Space swipe did not land in time");
            }
            self.model.touch(w.wid);
            self.focus_now(&w);
        }
    }

    /// Brings `w` forward the normal way. If that slides to another Space, swipes wait for
    /// the slide to end.
    fn focus_now(&mut self, w: &Window) {
        if windows::space_of(w).is_some_and(|sp| !server::is_current(sp)) {
            self.landing.slid(Instant::now());
        }
        windows::focus(w);
    }

    /// Hands an event to the model. While a swipe is in flight, focus changes are the Dock
    /// switching Space, not the user: the model only learns of new apps from them.
    fn on_focus_event(&mut self, e: Event) {
        if !self.landing.in_flight() {
            return self.model.apply(e);
        }
        match e {
            Event::Activated(pid) => self.model.app_seen(pid),
            Event::FocusChanged(_) => {}
            Event::SpaceChanged => {
                if self.landing.target().is_some_and(server::is_current) {
                    if let Some(w) = self.landing.landed() {
                        self.landed(w);
                    }
                } else if !self.landing.path().iter().any(|&sp| server::is_current(sp)) {
                    // Off the swipe's way: the user went elsewhere.
                    self.landing.cancel(Instant::now());
                    self.model.apply(e);
                }
            }
            e => self.model.apply(e),
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn last_visible_waits_for_the_panel() {
        let early = OpenTimes {
            shown: Some(105.0),
            arrived: Some(60.0),
            ..OpenTimes::default()
        };
        assert_eq!(early.last_visible(), Some(105.0));
        let late = OpenTimes {
            shown: Some(105.0),
            arrived: Some(130.0),
            ..OpenTimes::default()
        };
        assert_eq!(late.last_visible(), Some(130.0));
        let never_shown = OpenTimes {
            arrived: Some(60.0),
            ..OpenTimes::default()
        };
        assert_eq!(never_shown.last_visible(), None);
    }

    #[test]
    fn summary_counts_and_medians() {
        let o = |r: f64, s: f64, a: Option<f64>, f: f64| OpenTimes {
            ready: Some(r),
            shown: Some(s),
            arrived: a,
            images: a.map_or(0, |_| 5),
            footprint_mb: f,
        };
        let line = bench_summary(&[
            o(4.0, 104.0, Some(80.0), 20.0),
            o(6.0, 106.0, Some(120.0), 25.0),
            o(9.0, 109.0, None, 0.0),
            OpenTimes::default(),
        ]);
        assert!(line.contains("opens=4 shown=3 "), "{line}");
        assert!(
            line.contains("ready_median_ms=6.00 ready_worst_ms=9.00"),
            "{line}"
        );
        assert!(line.contains("with_thumbs=2 "), "{line}");
        assert!(
            line.contains("last_thumb_visible_median_ms=112.00"),
            "{line}"
        );
        assert!(
            line.contains("last_thumb_visible_worst_ms=120.00"),
            "{line}"
        );
        assert!(line.contains("images=10 peak_footprint_mb=25.0"), "{line}");
    }
}
