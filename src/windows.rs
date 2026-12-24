//! Finding windows (Accessibility for titles and state, the window server for ids and
//! Spaces) and bringing one forward. No Screen Recording: titles come from AX only.

use crate::ax;
use crate::ffi::Cf;
use crate::server::{self, CgWindow};
use crate::swipe;
use objc2_app_kit::{
    NSApplicationActivationOptions, NSApplicationActivationPolicy, NSRunningApplication,
    NSWorkspace,
};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// Longest the remote-token sweep may spend on one app.
const SWEEP_BUDGET: Duration = Duration::from_millis(400);

/// An app that shows in the Dock.
#[derive(Clone, Debug)]
pub struct App {
    pub pid: i32,
    pub name: String,
    pub hidden: bool,
    /// A Zen browser, the one browser whose tabs Tabhop reads.
    pub zen: bool,
}

/// One switchable window.
#[derive(Clone)]
pub struct Window {
    pub wid: u32,
    pub pid: i32,
    pub title: String,
    pub minimized: bool,
    pub fullscreen: bool,
    pub el: Cf,
}

impl App {
    fn of(app: &NSRunningApplication) -> App {
        App {
            pid: app.processIdentifier(),
            name: app
                .localizedName()
                .map(|n| n.to_string())
                .unwrap_or_default(),
            hidden: app.isHidden(),
            zen: app
                .bundleIdentifier()
                .is_some_and(|id| id.to_string().starts_with("app.zen-browser.")),
        }
    }
}

/// Whether a running app is one Tabhop lists windows of.
pub fn is_listed(app: &NSRunningApplication) -> bool {
    app.activationPolicy() == NSApplicationActivationPolicy::Regular
        && app.processIdentifier() != std::process::id() as i32
}

/// The app behind `app`, if Tabhop lists its windows.
pub fn listed_app(app: &NSRunningApplication) -> Option<App> {
    is_listed(app).then(|| App::of(app))
}

/// The app with this pid, if Tabhop lists its windows.
pub fn app_by_pid(pid: i32) -> Option<App> {
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
    listed_app(&app)
}

/// Every regular app but Tabhop itself. Main thread.
pub fn regular_apps() -> Vec<App> {
    NSWorkspace::sharedWorkspace()
        .runningApplications()
        .iter()
        .filter_map(|a| listed_app(&a))
        .collect()
}

/// The window behind an AX element, if it is an ordinary window.
pub fn read_window(pid: i32, el: Cf) -> Option<Window> {
    if !ax::is_standard(&el) {
        return None;
    }
    Some(Window {
        wid: ax::window_id(&el)?,
        pid,
        title: ax::attr_string(&el, "AXTitle").unwrap_or_default(),
        minimized: ax::attr_bool(&el, "AXMinimized"),
        fullscreen: ax::attr_bool(&el, "AXFullScreen"),
        el,
    })
}

/// The windows of one app on every Space. `elsewhere` are ids the window server places on
/// some Space: those `AXWindows` misses are looked up by remote token.
pub fn app_windows(pid: i32, elsewhere: &HashSet<u32>) -> Vec<Window> {
    let app = ax::app_element(pid);
    let mut found: HashMap<u32, Cf> = HashMap::new();
    for el in ax::windows(&app) {
        if let Some(wid) = ax::window_id(&el) {
            found.insert(wid, el);
        }
    }
    let mut missing: HashSet<u32> = elsewhere
        .iter()
        .copied()
        .filter(|w| !found.contains_key(w))
        .collect();
    if !missing.is_empty() {
        found.extend(ax::token_sweep(pid, &mut missing, SWEEP_BUDGET));
    }
    found
        .into_values()
        .filter_map(|el| read_window(pid, el))
        .collect()
}

/// Every switchable window of `apps`, with the window-server list it was matched against.
/// Apps are read in parallel so one slow app does not hold up the rest.
pub fn all_windows(apps: &[App]) -> (Vec<Window>, Vec<CgWindow>) {
    let cg = server::cg_windows();
    let pids: HashSet<i32> = apps.iter().map(|a| a.pid).collect();
    let mut elsewhere: HashMap<i32, HashSet<u32>> = HashMap::new();
    for w in cg.iter().filter(|w| pids.contains(&w.pid) && !w.onscreen) {
        if !server::spaces_of(w.wid).is_empty() {
            elsewhere.entry(w.pid).or_default().insert(w.wid);
        }
    }
    let empty = HashSet::new();
    let wins = std::thread::scope(|s| {
        let handles: Vec<_> = apps
            .iter()
            .map(|a| {
                let ids = elsewhere.get(&a.pid).unwrap_or(&empty);
                s.spawn(move || app_windows(a.pid, ids))
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap_or_default())
            .collect()
    });
    (wins, cg)
}

/// The one Space a window is on, if it is on exactly one.
pub fn space_of(w: &Window) -> Option<i64> {
    match server::spaces_of(w.wid)[..] {
        [space] => Some(space),
        _ => None,
    }
}

/// Starts an instant switch to the Space of `w`, if that is another Space: the Spaces the
/// swipe passes, the current one first and `w`'s last. Call `focus` once that is current,
/// so the window server does not start its own slide while the Dock is still switching.
pub fn swipe_to_space(w: &Window) -> Option<Vec<i64>> {
    swipe::to_space(space_of(w)?)
}

/// Brings a window forward, switching Space, unhiding its app or restoring it as needed.
pub fn focus(w: &Window) {
    let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(w.pid) else {
        return;
    };
    if app.isHidden() {
        app.unhide();
    }
    if w.minimized {
        ax::set_bool(&w.el, "AXMinimized", false);
    }
    if !server::bring_forward(w.pid, w.wid) {
        #[allow(deprecated)]
        app.activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps);
    }
    ax::set_bool(&w.el, "AXMain", true);
    ax::perform(&w.el, "AXRaise");
}

/// Minimises a window. False if the app refused.
pub fn minimize(w: &Window) -> bool {
    ax::set_bool(&w.el, "AXMinimized", true) == crate::ffi::kAXErrorSuccess
}

/// Presses a window's close button, as Cmd+W would; the app may still ask to save first.
/// False if the window has no close button or the press failed.
pub fn close(w: &Window) -> bool {
    ax::attr(&w.el, "AXCloseButton")
        .is_some_and(|b| ax::perform(&b, "AXPress") == crate::ffi::kAXErrorSuccess)
}

/// Asks an app to quit, as Cmd+Q would; it may still ask to save first.
pub fn quit_app(pid: i32) {
    if let Some(app) = NSRunningApplication::runningApplicationWithProcessIdentifier(pid) {
        app.terminate();
    }
}
