//! The live window model: every switchable window and its recency, kept current by the
//! events of `observe`. Main thread only.

use crate::ax;
use crate::ffi::Cf;
use crate::mru::{self, Mru, Rank};
use crate::observe::{AppObserver, Event};
use crate::server;
use crate::windows::{self, App, Window};
use std::collections::{HashMap, HashSet};

/// At most this many windows wait to be read again; sheets and popovers fill it fastest.
const MAX_UNREADY: usize = 32;

struct AppState {
    app: App,
    /// `None` until the app answers Accessibility; retried after launch and whenever it
    /// activates (cheap: no window read unless the observer then starts).
    observer: Option<AppObserver>,
    /// Whether its windows were read since launch.
    read: bool,
}

#[derive(Default)]
pub struct Model {
    apps: HashMap<i32, AppState>,
    /// The app in front, as last announced: asking macOS at the press would delay it.
    front: Option<i32>,
    wins: HashMap<u32, Window>,
    /// Windows whose title, minimising and closing are observed.
    watched: HashSet<u32>,
    /// Windows whose title changed since it was last read; read when the switcher opens.
    stale_titles: HashSet<u32>,
    /// Windows announced before they were ready to read; tried again when the switcher
    /// opens.
    unready: Vec<(i32, Cf)>,
    mru: Mru,
}

impl Model {
    /// Reads every app's windows once, ordered front to back as the window server has them.
    pub fn load() -> Model {
        let apps = windows::regular_apps();
        let (wins, cg) = windows::all_windows(&apps);
        let mut m = Model {
            mru: Mru::from_order(cg.iter().map(|w| w.wid)),
            front: frontmost_pid(),
            ..Model::default()
        };
        for app in apps {
            m.track(app);
        }
        for w in wins {
            m.insert(w);
        }
        let known: HashSet<u32> = m.wins.keys().copied().collect();
        m.mru.retain(|w| known.contains(w));
        m
    }

    /// The windows to list, in switcher order. Drops any whose close went unnoticed.
    pub fn switch_list(&mut self) -> Vec<Window> {
        // No list at all is a window-server hiccup, not every window closing at once.
        let alive = server::existing_ids().unwrap_or_default();
        let gone: Vec<u32> = if alive.is_empty() {
            Vec::new()
        } else {
            self.wins
                .keys()
                .filter(|w| !alive.contains(w))
                .copied()
                .collect()
        };
        for wid in gone {
            self.forget(wid);
        }
        // A window still unreadable now is a sheet or panel, not one to list: drop it.
        for (pid, el) in std::mem::take(&mut self.unready) {
            if self.apps.contains_key(&pid)
                && let Some(w) = windows::read_window(pid, el)
                && !self.wins.contains_key(&w.wid)
            {
                self.insert(w);
            }
        }
        for wid in std::mem::take(&mut self.stale_titles) {
            if let Some(w) = self.wins.get_mut(&wid) {
                w.title = ax::attr_string(&w.el, "AXTitle").unwrap_or_default();
            }
        }
        let ranks: Vec<Rank> = self
            .wins
            .values()
            .map(|w| Rank {
                wid: w.wid,
                tucked_away: w.minimized || self.apps.get(&w.pid).is_some_and(|a| a.app.hidden),
            })
            .collect();
        mru::display_order(&self.mru, &ranks)
            .into_iter()
            .filter_map(|wid| self.wins.get(&wid).cloned())
            .collect()
    }

    /// The windows of the app in front, in switcher order; none if Tabhop does not list it.
    pub fn front_app_list(&mut self) -> Vec<Window> {
        let Some(front) = self.front else {
            return Vec::new();
        };
        mru::of_app(self.switch_list(), front, |w| w.pid)
    }

    /// The app in front and the window focused last: a change means the user went elsewhere.
    pub fn front(&self) -> (Option<i32>, Option<u32>) {
        (self.front, self.mru.front())
    }

    /// Whether app `pid` is a Zen browser.
    pub fn is_zen(&self, pid: i32) -> bool {
        self.apps.get(&pid).is_some_and(|a| a.app.zen)
    }

    /// App names by pid, for rows whose window has no title.
    pub fn app_names(&self) -> HashMap<i32, String> {
        self.apps
            .iter()
            .map(|(&pid, a)| (pid, a.app.name.clone()))
            .collect()
    }

    /// Marks a window as just focused (by Tabhop, before the app's own event arrives).
    pub fn touch(&mut self, wid: u32) {
        if let Some(w) = self.wins.get(&wid) {
            self.front = Some(w.pid);
            self.mru.touch(wid);
        }
    }

    /// Tries again to observe an app that was not ready for Accessibility, and reads its
    /// windows if it is still unobserved or just became observed: without an observer
    /// nothing else would notice them. Runs after launch and on activation only.
    pub fn retry(&mut self, pid: i32) {
        let Some(state) = self.apps.get(&pid) else {
            return;
        };
        if state.observer.is_some() {
            return;
        }
        let read = state.read;
        // An app that never accepts an observer is read once, not on every activation:
        // a read can block for the sweep's whole budget.
        if self.observe(pid) || !read {
            self.read_windows_of(pid);
        }
    }

    pub fn apply(&mut self, e: Event) {
        match e {
            Event::Launched(app) => {
                let pid = app.pid;
                if self.track(app) {
                    self.read_windows_of(pid);
                }
            }
            Event::Terminated(pid) => {
                self.apps.remove(&pid);
                self.unready.retain(|(p, _)| *p != pid);
                let gone: Vec<u32> = self
                    .wins
                    .values()
                    .filter(|w| w.pid == pid)
                    .map(|w| w.wid)
                    .collect();
                for wid in gone {
                    self.forget(wid);
                }
            }
            Event::Activated(pid) => {
                self.front = Some(pid);
                self.app_seen(pid);
                self.focus_changed(pid);
            }
            Event::Hidden(pid, hidden) => {
                if let Some(a) = self.apps.get_mut(&pid) {
                    a.app.hidden = hidden;
                }
            }
            Event::SpaceChanged => {
                if let Some(pid) = frontmost_pid() {
                    self.front = Some(pid);
                    self.focus_changed(pid);
                }
            }
            Event::WindowCreated(pid, el) => match windows::read_window(pid, el.clone()) {
                Some(w) => self.insert(w),
                None if self.unready.len() < MAX_UNREADY => self.unready.push((pid, el)),
                None => {}
            },
            Event::WindowGone(wid) => self.forget(wid),
            // Background apps change their focused window too (a closed dialog); only the
            // frontmost app's focus is the user's.
            Event::FocusChanged(pid) => {
                if frontmost_pid() == Some(pid) {
                    self.focus_changed(pid);
                }
            }
            Event::TitleChanged(wid) => {
                if self.wins.contains_key(&wid) {
                    self.stale_titles.insert(wid);
                }
            }
            Event::Minimized(wid, minimized) => {
                if let Some(w) = self.wins.get_mut(&wid) {
                    w.minimized = minimized;
                }
            }
        }
    }

    /// What an activation of `pid` tells the model besides focus: an app that turned into a
    /// regular one after launch is tracked, and a known one gets its observer retried.
    pub fn app_seen(&mut self, pid: i32) {
        if !self.apps.contains_key(&pid) {
            if let Some(app) = windows::app_by_pid(pid)
                && self.track(app)
            {
                self.read_windows_of(pid);
            }
        } else {
            self.retry(pid);
        }
    }

    /// Starts tracking an app; false if it already was (a launch seen during `load`).
    fn track(&mut self, app: App) -> bool {
        let pid = app.pid;
        if self.apps.contains_key(&pid) {
            return false;
        }
        self.apps.insert(
            pid,
            AppState {
                app,
                observer: None,
                read: false,
            },
        );
        self.observe(pid);
        true
    }

    /// Starts observing app `pid` if not yet, and watches its windows already known.
    /// True if the observer started just now.
    fn observe(&mut self, pid: i32) -> bool {
        let Some(state) = self.apps.get_mut(&pid) else {
            return false;
        };
        if state.observer.is_some() {
            return false;
        }
        state.observer = AppObserver::new(pid);
        if state.observer.is_none() {
            return false;
        }
        let known: Vec<u32> = self
            .wins
            .values()
            .filter(|w| w.pid == pid)
            .map(|w| w.wid)
            .collect();
        for wid in known {
            self.watch(wid);
        }
        true
    }

    /// Observes one window's title, minimising and closing, if its app is observed.
    fn watch(&mut self, wid: u32) {
        let Some(w) = self.wins.get(&wid) else { return };
        if self.watched.contains(&wid) {
            return;
        }
        if let Some(obs) = self.apps.get(&w.pid).and_then(|a| a.observer.as_ref())
            && obs.watch(wid, &w.el)
        {
            self.watched.insert(wid);
        }
    }

    /// Reads one app's windows on every Space.
    fn read_windows_of(&mut self, pid: i32) {
        if let Some(a) = self.apps.get_mut(&pid) {
            a.read = true;
        }
        let elsewhere: HashSet<u32> = server::cg_windows()
            .into_iter()
            .filter(|w| w.pid == pid && !w.onscreen && !server::spaces_of(w.wid).is_empty())
            .map(|w| w.wid)
            .collect();
        for w in windows::app_windows(pid, &elsewhere) {
            self.insert(w);
        }
    }

    fn insert(&mut self, w: Window) {
        let wid = w.wid;
        self.mru.add(wid);
        self.wins.insert(wid, w);
        self.watch(wid);
    }

    fn forget(&mut self, wid: u32) {
        self.wins.remove(&wid);
        self.watched.remove(&wid);
        self.stale_titles.remove(&wid);
        self.mru.remove(wid);
    }

    /// The focused window of app `pid` becomes the most recent one. Apps Tabhop does not
    /// list (menu-bar utilities) are ignored.
    fn focus_changed(&mut self, pid: i32) {
        if !self.apps.contains_key(&pid) {
            return;
        }
        let Some(el) = ax::focused_window(pid) else {
            return;
        };
        let Some(wid) = ax::window_id(&el) else {
            return;
        };
        if !self.wins.contains_key(&wid) {
            match windows::read_window(pid, el) {
                Some(w) => self.insert(w),
                None => return,
            }
        }
        // A watch that failed while the window was being built gets another try.
        self.watch(wid);
        self.mru.touch(wid);
    }
}

fn frontmost_pid() -> Option<i32> {
    objc2_app_kit::NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .map(|a| a.processIdentifier())
}
