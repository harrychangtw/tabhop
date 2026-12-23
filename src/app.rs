//! The running switcher: a menu-bar app that owns the window model, the panel and the tap,
//! all driven from the main thread.

use crate::ax;
use crate::keys::Command;
use crate::landing::{Chosen, Filter, Focus, Landing};
use crate::model::{self, Model};
use crate::mru;
use crate::observe::{self, Event, Workspace};
use crate::panel::Panel;
use crate::server;
use crate::tap;
use crate::windows::{self, Window};
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchTime};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{MainThreadMarker, sel};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSImage, NSMenu, NSMenuItem, NSStatusBar,
    NSStatusItem, NSVariableStatusItemLength,
};
use objc2_foundation::{
    NSDistributedNotificationCenter, NSNotification, NSObjectProtocol, NSOperationQueue, NSString,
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
    /// The instant Space switch in flight, and the settling after it.
    landing: Landing<Window>,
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
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    static KEEP: RefCell<Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>> =
        const { RefCell::new(Vec::new()) };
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
    let mut panel = Panel::new(mtm);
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
        trace: std::env::var_os("FLIT_TRACE").map(|_| Trace {
            started: Instant::now(),
            pressed: None,
            listed_ms: 0.0,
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
        }
        let g = self.generation;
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
        if let Some(tr) = &self.trace
            && let Some(p) = tr.pressed
        {
            let drawn = ms(t.elapsed());
            let waited = ms(t.duration_since(p)) - ms(SHOW_DELAY);
            eprintln!(
                "trace t={:.3} rows={} listed_ms={:.2} drawn_ms={:.2} ready_ms={:.2} shown_after_press_ms={:.2}",
                tr.started.elapsed().as_secs_f64(),
                self.items.len(),
                tr.listed_ms,
                drawn,
                waited + drawn,
                ms(p.elapsed()),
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
            self.landing.replace(chosen(&w));
            return;
        }
        self.landing.clear_settle();
        let swipe = self
            .landing
            .can_swipe(Instant::now())
            .then(|| windows::swipe_to_space(&w));
        let Some(path) = swipe.flatten() else {
            windows::focus(&w);
            return;
        };
        let steps = path.len().saturating_sub(1).max(1) as u32;
        let id = self.landing.started(chosen(&w), path);
        after(SWIPE_TIMEOUT * steps, move || {
            STATE.with_borrow_mut(|s| {
                if let Some(st) = s.as_mut() {
                    st.swipe_timed_out(id);
                }
            })
        });
    }

    /// Brings forward the window a landed swipe was for, keeping the settle that guards it.
    /// A window that replaced it on yet another Space gets its own swipe.
    fn landed(&mut self, w: Window) {
        self.model.touch(w.wid);
        if windows::space_of(&w).is_none_or(server::is_current) {
            windows::focus(&w);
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
            windows::focus(&w);
        }
    }

    /// Hands an event to the model, except focus changes that are macOS settling on the
    /// Space a swipe landed on: those are ignored, or undone if they took focus away.
    fn on_focus_event(&mut self, e: Event) {
        let now = Instant::now();
        let (pid, activation) = match &e {
            Event::Activated(pid) => (Some(*pid), true),
            Event::FocusChanged(pid) => (Some(*pid), false),
            Event::SpaceChanged if self.landing.in_flight() => {
                if self.landing.target().is_some_and(server::is_current) {
                    // The model's frontmost app is the Dock's pick, not the user's.
                    if let Some(w) = self.landing.landed(now) {
                        self.landed(w);
                    }
                } else if !self.landing.path().iter().any(|&sp| server::is_current(sp)) {
                    // Off the swipe's way: the user went elsewhere.
                    self.landing.cancel();
                    self.model.apply(e);
                }
                return;
            }
            // A late or repeated notice of the Space just landed on: the front app it
            // names may be the Dock's pick.
            Event::SpaceChanged if self.landing.settled_on().is_some_and(server::is_current) => {
                (model::frontmost_pid(), true)
            }
            Event::SpaceChanged => {
                // The user moved, so nothing of the last choice is undone.
                self.landing.clear_settle();
                return self.model.apply(e);
            }
            _ => return self.model.apply(e),
        };
        let wid = self
            .landing
            .settled_on()
            .and(pid)
            .and_then(ax::focused_window)
            .and_then(|el| ax::window_id(&el))
            .filter(|&w| self.model.knows(w));
        let f = Focus {
            pid,
            wid,
            activation,
        };
        match self.landing.filter(f, now) {
            Filter::Apply => self.model.apply(e),
            filtered => {
                if let Some(pid) = pid.filter(|_| activation) {
                    self.model.app_seen(pid);
                }
                if let Filter::Refocus(w) = filtered {
                    windows::focus(&w);
                    self.model.touch(w.wid);
                }
            }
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
        self.panel.hide();
        self.items.clear();
    }
}

/// The landing's record of a chosen window.
fn chosen(w: &Window) -> Chosen<Window> {
    Chosen {
        win: w.clone(),
        pid: w.pid,
        wid: w.wid,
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
