//! The running switcher: a menu-bar app that owns the window model, the panel and the tap,
//! all driven from the main thread.

use crate::ax;
use crate::keys::Command;
use crate::model::Model;
use crate::mru;
use crate::observe::{self, Event, Workspace};
use crate::panel::Panel;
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
use std::collections::HashMap;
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
    /// Counts openings, so a late Show for an earlier one is ignored.
    generation: u64,
    trace: Option<Trace>,
    _workspace: Workspace,
}

/// Latency trace, printed to stderr when `FLIT_TRACE` is set.
#[derive(Default)]
struct Trace {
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
    if ax::trusted() {
        start(mtm);
    } else {
        ax::prompt_for_trust();
        wait_for_trust();
    }
    app.run();
}

/// Starts once Accessibility is granted. macOS posts a distributed notification when the
/// Accessibility list changes; the new state takes a moment to apply, so check shortly after.
fn wait_for_trust() {
    let center = NSDistributedNotificationCenter::defaultCenter();
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        let when = DispatchTime::try_from(Duration::from_millis(300)).unwrap_or(DispatchTime::NOW);
        let _ = DispatchQueue::main().after(when, move || {
            let started = STATE.with_borrow(|s| s.is_some());
            if let Some(mtm) = MainThreadMarker::new()
                && !started
                && ax::trusted()
            {
                start(mtm);
            }
        });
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
    let state = State {
        model: Model::load(),
        panel: Panel::new(mtm),
        items: Vec::new(),
        names: HashMap::new(),
        sel: 0,
        open: false,
        generation: 0,
        trace: std::env::var_os("FLIT_TRACE").map(|_| Trace::default()),
        _workspace: workspace,
    };
    STATE.with_borrow_mut(|s| *s = Some(state));
    if !tap::start(on_command) {
        eprintln!("flit: macOS refused the keyboard tap");
    }
}

fn on_event(e: Event) {
    STATE.with_borrow_mut(|s| {
        let Some(st) = s.as_mut() else { return };
        if let Event::Terminated(pid) = e {
            st.panel.forget_app(pid);
        }
        st.model.apply(e);
    });
}

/// Called on the tap thread; hands the command to the main thread.
fn on_command(c: Command, at: Instant) {
    DispatchQueue::main().exec_async(move || handle(c, at));
}

fn handle(c: Command, at: Instant) {
    STATE.with_borrow_mut(|s| {
        let Some(st) = s.as_mut() else { return };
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
        let when = DispatchTime::try_from(SHOW_DELAY).unwrap_or(DispatchTime::NOW);
        let _ = DispatchQueue::main().after(when, move || {
            STATE.with_borrow_mut(|s| {
                if let Some(st) = s.as_mut() {
                    st.show(g);
                }
            })
        });
    }

    fn show(&mut self, g: u64) {
        if !self.open || g != self.generation || self.panel.visible {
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
                "trace rows={} listed_ms={:.2} drawn_ms={:.2} ready_ms={:.2} shown_after_press_ms={:.2}",
                self.items.len(),
                tr.listed_ms,
                drawn,
                waited + drawn,
                ms(p.elapsed()),
            );
        }
    }

    fn commit(&mut self) {
        if let Some(w) = self.items.get(self.sel) {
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
            self.close();
            return;
        }
        self.sel = self.sel.min(self.items.len() - 1);
        if self.panel.visible {
            self.panel.show(&self.items, &self.names, self.sel);
        }
    }

    fn close(&mut self) {
        self.open = false;
        self.panel.hide();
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
