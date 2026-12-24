//! The running switcher: a menu-bar app that owns the window model, the panel and the tap,
//! all driven from the main thread.

use crate::ax;
use crate::direct::Direct;
use crate::ffi::Cf;
use crate::images;
use crate::keys::Command;
use crate::landing::Landing;
use crate::menu::Menu;
use crate::model::Model;
use crate::mru;
use crate::observe::{self, Event, Workspace};
use crate::panel::{self, Panel, TabRow, ThumbKey};
use crate::server;
use crate::tabs::{self, FullTree, Tab};
use crate::tap;
use crate::thumbs::{self, Backend, Shot};
use crate::windows::{self, Window};
use crate::zen::{self, Session};
use block2::RcBlock;
use dispatch2::{
    _dispatch_source_type_signal, _dispatch_source_type_timer, DispatchObject, DispatchQueue,
    DispatchQueueGlobalPriority, DispatchRetained, DispatchSource, DispatchTime,
    GlobalQueueIdentifier,
};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSApplicationWillTerminateNotification, NSImage,
};
use objc2_core_graphics::CGImage;
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSObjectProtocol,
    NSOperationQueue, NSSize, NSString,
};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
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
    /// The selected window's tabs, listed in place of the windows.
    tabs: Option<TabView>,
    /// The tab read in flight: its number and when its key was pressed.
    reading: Option<(u64, Instant)>,
    /// Set while a tab list that opens in place of the windows is being read.
    direct: Option<Direct>,
    /// What was in front when it opened, as `Model::front` gives it.
    direct_from: (Option<i32>, Option<u32>),
    /// Counts tab reads, so a late result for a dropped one is ignored.
    reads: u64,
    /// A line under the window list, such as why a window's tabs cannot be shown.
    note: Option<&'static str>,
    /// The instant Space switch in flight.
    landing: Landing<Window>,
    /// Thumbnails on open with this capture call; `None` without Screen Recording.
    thumbs: Option<Backend>,
    /// Stops this opening's captures when it closes.
    capturing: Option<thumbs::Cancel>,
    trace: Option<Trace>,
    _workspace: Workspace,
}

/// A Zen window's tabs, with the tree kept on so they can be pressed.
struct TabView {
    /// The read it came from, so its favicons find it.
    read: u64,
    /// When its key was pressed.
    pressed: Instant,
    win: Window,
    /// Opened in place of the windows, not from them.
    direct: bool,
    tabs: Vec<TabRow>,
    sel: usize,
    /// The selection was moved. Until then the shown tab is left as it is.
    moved: bool,
    tree: FullTree,
    /// Stops the reading of images for it once it closes.
    loading: thumbs::Cancel,
}

/// What a tab read on the worker thread hands back.
struct TabRead {
    tree: FullTree,
    tabs: Vec<Tab>,
    built: bool,
    walks: usize,
    took: Duration,
    /// Stops the images that follow it.
    loading: thumbs::Cancel,
}

/// Longest wait, from the press, for a tab list that opens in place of the windows. After it
/// the windows are listed, or the switch of a quick tap is dropped.
const DIRECT_WAIT: Duration = tabs::BUILD_WAIT.saturating_mul(2);
const UNREAD_NOTE: &str = "Zen’s tabs could not be read";
/// Longest wait, per Space swiped, for a swipe to land before the window is brought forward
/// anyway; the Dock was measured to land one Space in 22 to 67 ms.
const SWIPE_TIMEOUT: Duration = Duration::from_millis(150);

/// Latency trace, printed to stderr when `TABHOP_TRACE` is set.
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
    /// One record per opening, for `tabhop bench`.
    opens: Vec<OpenTimes>,
}

/// When one opening's panel and thumbnails were ready, in ms after the press.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OpenTimes {
    /// Panel drawn, not counting the hold before it shows.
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
    static SIGNALS: RefCell<Vec<DispatchRetained<DispatchSource>>> =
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
    let mtm = MainThreadMarker::new().expect("Tabhop must start on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let _menu = Menu::new(mtm);
    if !ax::trusted() {
        ax::prompt_for_trust();
    }
    watch_trust();
    release_tabs_on_exit();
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
    let mtm = MainThreadMarker::new().expect("Tabhop must start on the main thread");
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
        after_exactly(at, || {
            handle(
                Command::Open {
                    back: false,
                    same_app: false,
                },
                Instant::now(),
            )
        });
        after_exactly(at + BENCH_OPEN, || handle(Command::Cancel, Instant::now()));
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

/// Runs `f` on the main thread after `delay`, once, on time to well under a millisecond.
/// `after` may be a tenth of the delay late, so that macOS can group wake-ups.
fn after_exactly(delay: Duration, f: impl FnOnce() + Send + 'static) {
    /// `DISPATCH_TIMER_STRICT`.
    const STRICT: usize = 1;
    let timer = unsafe {
        DispatchSource::new(
            &raw const _dispatch_source_type_timer as *mut _,
            0,
            STRICT,
            Some(DispatchQueue::main()),
        )
    };
    // The handler keeps the timer alive until it has run.
    let once = Cell::new(Some((timer.clone(), f)));
    let block = RcBlock::new(move || {
        if let Some((timer, f)) = once.take() {
            timer.cancel();
            f();
        }
    });
    unsafe { timer.set_event_handler_with_block(RcBlock::as_ptr(&block)) };
    let when = DispatchTime::try_from(delay).unwrap_or(DispatchTime::NOW);
    timer.set_timer(when, u64::MAX, 0);
    timer.activate();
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
            // system switcher takes over cleanly; Tabhop starts again when relaunched.
            eprintln!("tabhop: permission revoked, quitting");
            // macOS may refuse this without the grant; it is tried anyway.
            tabs::release();
            std::process::exit(0);
        }
        return;
    }
    // Set again now: before the grant applied this may have failed.
    ax::set_global_timeout();
    if STATE.with_borrow(|s| s.is_none()) {
        start(mtm, std::env::var_os("TABHOP_TRACE").is_some());
    }
    if !tap::running() && !tap::start(on_command) {
        eprintln!("tabhop: macOS refused the keyboard tap; retrying when the grant changes");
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

/// Switches off any browser tree Tabhop switched on when it quits from the menu, or on
/// SIGINT or SIGTERM: those exits skip destructors.
fn release_tabs_on_exit() {
    let block = RcBlock::new(|_: NonNull<NSNotification>| tabs::release());
    let token = unsafe {
        NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
            Some(NSApplicationWillTerminateNotification),
            None,
            Some(&NSOperationQueue::mainQueue()),
            &block,
        )
    };
    KEEP.with_borrow_mut(|k| k.push(token));
    // Off the main thread, so a busy main thread cannot delay it.
    let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
        DispatchQueueGlobalPriority::High,
    ));
    for sig in [crate::ffi::SIGINT, crate::ffi::SIGTERM] {
        // A dispatch source sees the signal only once its default action is off.
        unsafe { crate::ffi::signal(sig, crate::ffi::SIG_IGN) };
        let source = unsafe {
            DispatchSource::new(
                &raw const _dispatch_source_type_signal as *mut _,
                sig as usize,
                0,
                Some(&queue),
            )
        };
        source.set_event_handler_f(on_signal);
        source.activate();
        SIGNALS.with_borrow_mut(|k| k.push(source));
    }
}

extern "C" fn on_signal(_: *mut c_void) {
    tabs::release();
    std::process::exit(0);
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
        tabs: None,
        reading: None,
        direct: None,
        direct_from: (None, None),
        reads: 0,
        note: None,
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
        if st.direct.as_mut().is_some_and(|d| d.take(c)) {
            return;
        }
        match c {
            Command::Open { back, same_app } => st.open(back, same_app, at),
            Command::Move(d) => st.step(d),
            Command::Row(d) => st.step_row(d),
            Command::DownOrTabs { repeat } => st.down_or_tabs(repeat, at),
            Command::Tabs => st.toggle_tabs(at),
            Command::Back => st.back(),
            Command::Commit => st.commit(),
            Command::Cancel => st.close(),
            // M and Q act on windows only, never on Zen from its tab list; W closes a tab there.
            Command::Minimize if st.tabs.is_none() => st.minimize(),
            Command::Quit if st.tabs.is_none() => st.quit(),
            Command::Minimize | Command::Quit => {}
            Command::Close if st.tabs.is_some() => st.close_tab(),
            Command::Close => st.close_window(),
        }
    });
}

impl State {
    /// Opens on every window, or with `same_app` on the front app's; for Zen that is the
    /// tab list of its front window. When the front app has nothing to switch to, it closes
    /// again at once.
    fn open(&mut self, back: bool, same_app: bool, at: Instant) {
        if self.open {
            // The last one was still waiting for its tabs.
            self.close();
        }
        let t = Instant::now();
        self.items = if same_app {
            self.model.front_app_list()
        } else {
            self.model.switch_list()
        };
        let zen = same_app
            && self
                .items
                .first()
                .is_some_and(|w| !w.minimized && self.model.is_zen(w.pid));
        if same_app && !zen && self.items.len() < 2 {
            self.items.clear();
            tap::nothing_there(at);
            return;
        }
        self.names = self.model.app_names();
        self.sel = if zen {
            0
        } else {
            mru::first_selection(self.items.len(), back)
        };
        self.panel.fit(self.items.len());
        self.open = true;
        self.generation += 1;
        // Checked again at each opening (it never asks): a grant taken back while Tabhop runs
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
        if zen {
            self.direct = Some(Direct::new(back));
            self.direct_from = self.model.front();
            self.toggle_tabs(at);
            after(DIRECT_WAIT, move || {
                on_main(move |st| st.direct_overdue(g, at))
            });
        }
        if let Some(backend) = backend {
            self.capture(backend, g);
        }
        after_exactly(SHOW_DELAY, move || {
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
        if let Some(d) = self.direct.as_mut() {
            d.due = true;
            return;
        }
        let t = Instant::now();
        self.draw();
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
                self.tabs
                    .as_ref()
                    .map_or(self.items.len(), |v| v.tabs.len()),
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
        let scale = screen_scale();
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
            self.panel
                .set_thumb(ThumbKey::Window(shot.wid), ns_image(img));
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

    /// Shows the panel with what it lists now: a window's tabs, or the windows.
    fn draw(&mut self) {
        match &self.tabs {
            Some(v) => self.panel.show(&v.tabs, &self.names, v.sel, None),
            None => self
                .panel
                .show(&self.items, &self.names, self.sel, self.note),
        }
    }

    /// Moves the selection by `d` items.
    fn step(&mut self, d: i32) {
        self.select(|sel, _, len| mru::step(sel, d, len));
    }

    /// Moves the selection by `d` rows of the grid, or items of a list.
    fn step_row(&mut self, d: i32) {
        self.select(|sel, cols, len| mru::step_row(sel, d, cols, len));
    }

    /// Selects the tab or window that `to` gives for the selection, the columns shown and
    /// the number of items.
    fn select(&mut self, to: impl Fn(usize, usize, usize) -> usize) {
        let cols = self.panel.columns();
        if let Some(v) = self.tabs.as_mut() {
            v.sel = to(v.sel, cols, v.tabs.len());
            v.moved = true;
            self.panel.select(&v.tabs, &self.names, v.sel);
            return;
        }
        let sel = to(self.sel, cols, self.items.len());
        if sel == self.sel {
            return;
        }
        // A read for the window left behind no longer applies.
        self.reading = None;
        self.sel = sel;
        if self.note.take().is_some() && self.panel.visible {
            self.draw();
        } else {
            self.panel.select(&self.items, &self.names, self.sel);
        }
    }

    /// K: down a row, or from the last row of the windows into a Zen window's tabs.
    /// Held down (`repeat`) it stops there, and leaves a read it started alone.
    fn down_or_tabs(&mut self, repeat: bool, at: Instant) {
        let last = mru::on_last_row(self.sel, self.panel.columns(), self.items.len());
        if self.tabs.is_none() && last && self.selected_zen().is_some() {
            if !repeat {
                self.toggle_tabs(at);
            }
        } else {
            self.step_row(1);
        }
    }

    /// The selected window, if it is Zen's and was not just minimised with M.
    fn selected_zen(&self) -> Option<&Window> {
        self.items
            .get(self.sel)
            .filter(|w| !self.minimized_now.contains(&w.wid) && self.model.is_zen(w.pid))
    }

    /// Backtick: reads a Zen window's tabs off the main thread, or goes back from a tab list
    /// to the windows. Does nothing on any other window, or on one just minimised with M.
    fn toggle_tabs(&mut self, at: Instant) {
        if self.tabs.is_some() {
            self.back();
            return;
        }
        if self.reading.is_some() {
            return;
        }
        let Some(w) = self.selected_zen().cloned() else {
            return;
        };
        self.reads += 1;
        let n = self.reads;
        self.reading = Some((n, at));
        let scale = screen_scale();
        let tiles = self.panel.tiles();
        let spawned = off_main(move || {
            let t = Instant::now();
            // Beside the tree, not after it: which tabs to list depends on both, and each
            // takes about as long.
            let session = std::thread::Builder::new().spawn(zen::session);
            let (tree, read) = tabs::open(w.pid, &w.el);
            let session = match session {
                Ok(thread) => thread.join().ok().flatten(),
                Err(_) => zen::session(),
            };
            let tabs = tabs::list(w.pid, read.found.tabs, session.as_deref());
            let ids: Vec<String> = tabs.iter().map(|t| t.id.clone()).collect();
            let loading = thumbs::Cancel::default();
            let out = TabRead {
                tabs,
                built: read.built,
                walks: read.walks,
                took: t.elapsed(),
                tree,
                loading: loading.clone(),
            };
            on_main(move |st| st.tabs_read(n, w, out));
            // Titles first; decoding favicons and page images after.
            load_images(n, &ids, session.as_deref(), scale, tiles, &loading);
            // Reading the session file takes megabytes that would stay with this process.
            drop(session);
            unsafe { crate::ffi::malloc_zone_pressure_relief(std::ptr::null_mut(), 0) };
        });
        if !spawned {
            self.reading = None;
            if let Some(d) = self.direct.take() {
                self.windows_instead(d, Some(UNREAD_NOTE), at);
            }
        }
    }

    /// Shows the tabs read for window `w`, or says why there are none.
    fn tabs_read(&mut self, n: u64, w: Window, out: TabRead) {
        let Some((_, pressed)) = self.reading.filter(|&(r, _)| r == n && self.open) else {
            out.loading.cancel();
            off_main(move || drop(out));
            return;
        };
        self.reading = None;
        let t = Instant::now();
        let rows = out.tabs.len();
        let direct = self.direct.take();
        let shown: Vec<bool> = out.tabs.iter().map(|t| t.shown).collect();
        if direct.is_some() {
            // Early rows move in the columns the list will have.
            self.panel.fit(rows);
        }
        let cols = self.panel.columns();
        let picked = direct.as_ref().and_then(|d| d.tab(&shown, cols));
        if let Some(d) = direct.clone().filter(|_| picked.is_none()) {
            let unread = out.tabs.is_empty() && !out.built;
            out.loading.cancel();
            off_main(move || drop(out));
            self.windows_instead(d, unread.then_some(UNREAD_NOTE), pressed);
            return;
        }
        if out.tabs.is_empty() {
            off_main(move || drop(out.tree));
            if out.built {
                // Compact mode: Zen hides its sidebar, and with it every tab. Nothing to show.
                return;
            }
            self.note = Some(UNREAD_NOTE);
        } else {
            self.note = None;
            self.tabs = Some(TabView {
                read: n,
                pressed,
                direct: direct.is_some(),
                sel: picked.unwrap_or_else(|| shown.iter().position(|&s| s).unwrap_or(0)),
                moved: picked.is_some(),
                tabs: out
                    .tabs
                    .into_iter()
                    .enumerate()
                    .map(|(i, tab)| TabRow {
                        tab,
                        wid: w.wid,
                        key: ThumbKey::Tab(n, i),
                        icon: None,
                        bare: false,
                    })
                    .collect(),
                win: w,
                tree: out.tree,
                loading: out.loading,
            });
        }
        match direct {
            Some(d) => self.resume(d),
            None => self.draw(),
        }
        if let Some(tr) = &self.trace {
            eprintln!(
                "tabs t={:.3} rows={rows} built={} walks={} read_ms={:.2} drawn_ms={:.2} drawn_after_press_ms={:.2}",
                tr.started.elapsed().as_secs_f64(),
                out.built,
                out.walks,
                ms(out.took),
                ms(t.elapsed()),
                ms(pressed.elapsed()),
            );
        }
    }

    /// Lists Zen's windows after all, when its front window has no other tab to list. With
    /// one window there is nothing to switch to, and nothing shows.
    fn windows_instead(&mut self, d: Direct, note: Option<&'static str>, at: Instant) {
        if self.items.len() < 2 {
            self.close();
            tap::nothing_there(at);
            return;
        }
        self.panel.fit(self.items.len());
        self.sel = d.window(self.items.len(), self.panel.columns());
        self.note = note;
        self.resume(d);
    }

    /// Gives up on a tab list that is still being read `DIRECT_WAIT` after the press.
    fn direct_overdue(&mut self, g: u64, at: Instant) {
        if g != self.generation {
            return;
        }
        let Some(d) = self.direct.take() else { return };
        self.reading = None;
        if d.commit {
            self.close();
        } else {
            self.windows_instead(d, Some(UNREAD_NOTE), at);
        }
    }

    /// Does what came due while the list was read: the switch, or showing the panel. The
    /// switch is dropped if the user went to another window or typed meanwhile: it would
    /// take them from what they are doing.
    fn resume(&mut self, d: Direct) {
        if d.commit {
            if self.model.front() == self.direct_from && !tap::typed() {
                self.commit();
            } else {
                self.close();
            }
        } else if d.due {
            self.show(self.generation);
        }
    }

    /// Puts the favicons read for tab read `n` on its rows, if its list is still open.
    /// `icons` has one per tab listed, and whether an image of its page follows.
    fn tab_icons(&mut self, n: u64, icons: Vec<(Option<Cf>, bool)>) {
        let Some(v) = self.tabs.as_mut().filter(|v| v.read == n) else {
            return;
        };
        let count = |f: fn(&(Option<Cf>, bool)) -> bool| icons.iter().filter(|i| f(i)).count();
        let (found, images) = (count(|i| i.0.is_some()), count(|i| i.1));
        for row in &mut v.tabs {
            // By its place in the read: W may have closed a tab since.
            if let ThumbKey::Tab(_, i) = row.key
                && let Some((icon, image)) = icons.get(i)
            {
                row.icon = icon.as_ref().map(ns_image);
                row.bare = !image;
            }
        }
        self.panel.refresh(&v.tabs, &self.names, v.sel);
        if let Some(tr) = &self.trace {
            eprintln!(
                "favicons t={:.3} found={found} images={images} of={}",
                tr.started.elapsed().as_secs_f64(),
                icons.len(),
            );
        }
    }

    /// Puts the image of a page on the tab at `i` of tab read `n`, if its list is still
    /// open; a tab whose image could not be read shows its icon instead.
    fn tab_thumb(&mut self, n: u64, i: usize, image: Option<Cf>, last: bool) {
        let Some(v) = self.tabs.as_mut().filter(|v| v.read == n) else {
            return;
        };
        let key = ThumbKey::Tab(n, i);
        match &image {
            Some(img) => self.panel.set_thumb(key, ns_image(img)),
            None => {
                for row in v.tabs.iter_mut().filter(|r| r.key == key) {
                    row.bare = true;
                }
                self.panel.refresh(&v.tabs, &self.names, v.sel);
            }
        }
        if last && let Some(tr) = &self.trace {
            eprintln!(
                "tab_images t={:.3} after_press_ms={:.2} footprint_mb={:.1}",
                tr.started.elapsed().as_secs_f64(),
                ms(v.pressed.elapsed()),
                footprint_mb()
            );
        }
    }

    /// Left arrow: back from a tab list to the windows; moves back otherwise, as in a tab
    /// list opened directly with no other window to go back to.
    fn back(&mut self) {
        let leaves = |v: &TabView| !v.direct || self.items.len() > 1;
        if self.tabs.as_ref().is_some_and(leaves) {
            self.leave_tabs();
        } else {
            self.step(-1);
        }
    }

    fn leave_tabs(&mut self) {
        let Some(v) = self.tabs.take() else { return };
        self.panel.clear_tab_thumbs();
        if self.panel.visible {
            self.draw();
        } else {
            self.panel.fit(self.items.len());
        }
        discard(v);
    }

    fn commit(&mut self) {
        if let Some(v) = self.tabs.take() {
            self.model.touch(v.win.wid);
            self.switch_to(v.win.clone());
            self.close();
            show_tab(v);
            return;
        }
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
                eprintln!("tabhop: a Space swipe did not land in time");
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

    /// Minimises the selected window and moves its row to the end, as minimised windows
    /// come last; the selection stays in place, on the next window.
    fn minimize(&mut self) {
        // A read in flight is for a window that is no longer there to drill into.
        self.reading = None;
        let Some(w) = self.items.get_mut(self.sel) else {
            return;
        };
        if w.minimized || !windows::minimize(w) {
            return;
        }
        w.minimized = true;
        self.minimized_now.insert(w.wid);
        self.model.apply(Event::Minimized(w.wid, true));
        let row = self.items.remove(self.sel);
        self.items.push(row);
        if self.panel.visible {
            self.draw();
        }
    }

    /// Asks the selected window's app to quit and drops its rows. An app that refuses
    /// (unsaved work) keeps its windows; they show again next time.
    fn quit(&mut self) {
        self.reading = None;
        let Some(pid) = self.items.get(self.sel).map(|w| w.pid) else {
            return;
        };
        windows::quit_app(pid);
        self.items.retain(|w| w.pid != pid);
        self.after_rows_dropped();
    }

    /// Closes the selected window and drops its row. A window that asks to save first stays
    /// open; it shows again next time.
    fn close_window(&mut self) {
        self.reading = None;
        let Some(w) = self.items.get(self.sel) else {
            return;
        };
        if !windows::close(w) {
            return;
        }
        self.items.remove(self.sel);
        self.after_rows_dropped();
    }

    /// Hides the panel once nothing is left in it, or keeps the selection in range and
    /// draws the rows left.
    fn after_rows_dropped(&mut self) {
        if self.items.is_empty() {
            // Nothing left to show. The switcher stays open until Cmd is released, as the
            // tap sees it, so both sides close together.
            self.panel.hide();
            return;
        }
        self.sel = self.sel.min(self.items.len() - 1);
        if self.panel.visible {
            self.draw();
        }
    }

    /// Closes the selected tab of a tab list and drops its row. A tab Zen would not close
    /// keeps its row, and so does an essential, which is never closed from here. The last tab closed goes back to the windows.
    fn close_tab(&mut self) {
        let Some(v) = self.tabs.as_mut() else {
            return;
        };
        let t = Instant::now();
        if !v
            .tabs
            .get(v.sel)
            .is_some_and(|row| !row.tab.essential && tabs::close(&row.tab.el))
        {
            return;
        }
        v.tabs.remove(v.sel);
        if let Some(tr) = &self.trace {
            eprintln!(
                "close_tab t={:.3} ms={:.2} left={}",
                tr.started.elapsed().as_secs_f64(),
                ms(t.elapsed()),
                v.tabs.len()
            );
        }
        if v.tabs.is_empty() {
            self.leave_tabs();
            return;
        }
        v.sel = v.sel.min(v.tabs.len() - 1);
        v.moved = true;
        if self.panel.visible {
            self.draw();
        }
    }

    fn close(&mut self) {
        self.open = false;
        self.reading = None;
        self.direct = None;
        self.note = None;
        self.minimized_now.clear();
        if let Some(c) = self.capturing.take() {
            c.cancel();
        }
        self.panel.hide();
        self.panel.clear_thumbs();
        self.items.clear();
        if let Some(v) = self.tabs.take() {
            discard(v);
        }
    }
}

/// Shows the chosen tab off the main thread (the browser may take a moment to report it
/// shown) and switches the tree off; its window is brought forward as any other is. A list
/// whose selection never moved leaves the shown tab as it is.
fn show_tab(v: TabView) {
    v.loading.cancel();
    let tab = v
        .tabs
        .get(v.sel)
        .filter(|_| v.moved)
        .map(|row| row.tab.el.clone());
    let tree = v.tree;
    off_main(move || {
        if let Some(tab) = tab {
            tabs::press(&tab);
        }
        drop(tree);
    });
}

/// Runs `f` with the switcher's state on the main thread, later.
fn on_main(f: impl FnOnce(&mut State) + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        STATE.with_borrow_mut(|s| {
            if let Some(st) = s.as_mut() {
                f(st);
            }
        })
    });
}

/// A decoded image for AppKit, at its size in pixels.
fn ns_image(image: &Cf) -> Retained<NSImage> {
    let cg: &CGImage = unsafe { &*(image.0 as *const CGImage) };
    NSImage::initWithCGImage_size(NSImage::alloc(), cg, NSSize::new(0.0, 0.0))
}

/// Pixels per point on the screen under the mouse.
fn screen_scale() -> f64 {
    MainThreadMarker::new()
        .and_then(panel::screen_under_mouse)
        .map_or(2.0, |s| s.backingScaleFactor())
}

/// Decodes the favicons of the tabs `ids` of tab read `n`, then, with `tiles`, the images of
/// their pages, and hands them to the panel: all favicons at once, each page image as it is
/// ready. For a worker thread; stops once `loading` is cancelled.
fn load_images(
    n: u64,
    ids: &[String],
    session: Option<&Session>,
    scale: f64,
    tiles: bool,
    loading: &thumbs::Cancel,
) {
    let mut pages = Vec::new();
    let mut icons = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        if loading.cancelled() {
            return;
        }
        let bytes = session.and_then(|s| s.icon(id));
        let icon = bytes.and_then(|b| images::icon(&b, panel::LARGEST_ICON * scale));
        let page = session.filter(|_| tiles).and_then(|s| s.thumb(id));
        icons.push((icon, page.is_some()));
        pages.extend(page.map(|path| (i, path)));
    }
    on_main(move |st| st.tab_icons(n, icons));
    let room = (panel::THUMB.0 * scale, panel::THUMB.1 * scale);
    let last = pages.len().saturating_sub(1);
    for (k, (i, path)) in pages.into_iter().enumerate() {
        if loading.cancelled() {
            return;
        }
        let image = images::png(&path, room);
        on_main(move |st| st.tab_thumb(n, i, image, k == last));
    }
}

/// Runs `f` on a new thread: tab reads, presses, and switching a tree off, each of which
/// can wait on the browser.
fn off_main(f: impl FnOnce() + Send + 'static) -> bool {
    std::thread::Builder::new()
        .name("tabhop-tabs".into())
        .spawn(f)
        .is_ok()
}

/// Drops a tab list, switching its tree off off the main thread: that waits on the browser.
fn discard(v: TabView) {
    v.loading.cancel();
    let tree = v.tree;
    off_main(move || drop(tree));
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
