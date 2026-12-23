//! The live window model: every switchable window and its recency, kept current by the
//! events of `observe`. Main thread only.

use crate::ax;
use crate::mru::{self, Mru, Rank};
use crate::observe::{AppObserver, Event};
use crate::server;
use crate::windows::{self, App, Window};
use std::collections::{HashMap, HashSet};

struct AppState {
    app: App,
    /// `None` until the app answers Accessibility; retried when it activates.
    observer: Option<AppObserver>,
}

#[derive(Default)]
pub struct Model {
    apps: HashMap<i32, AppState>,
    wins: HashMap<u32, Window>,
    mru: Mru,
}

impl Model {
    /// Reads every app's windows once, ordered front to back as the window server has them.
    pub fn load() -> Model {
        let apps = windows::regular_apps();
        let (wins, cg) = windows::all_windows(&apps);
        let mut m = Model {
            mru: Mru::from_order(cg.iter().map(|w| w.wid)),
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
        let alive = server::existing_ids();
        let gone: Vec<u32> = self
            .wins
            .keys()
            .filter(|w| !alive.contains(w))
            .copied()
            .collect();
        for wid in gone {
            self.forget(wid);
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

    /// App names by pid, for rows whose window has no title.
    pub fn app_names(&self) -> HashMap<i32, String> {
        self.apps
            .iter()
            .map(|(&pid, a)| (pid, a.app.name.clone()))
            .collect()
    }

    /// Marks a window as just focused (by Flit, before the app's own event arrives).
    pub fn touch(&mut self, wid: u32) {
        if self.wins.contains_key(&wid) {
            self.mru.touch(wid);
        }
    }

    pub fn apply(&mut self, e: Event) {
        match e {
            Event::Launched(app) => {
                let pid = app.pid;
                self.track(app);
                self.add_windows_of(pid);
            }
            Event::Terminated(pid) => {
                self.apps.remove(&pid);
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
                if self.apps.get(&pid).is_some_and(|a| a.observer.is_none()) {
                    self.add_windows_of(pid);
                }
                self.focus_changed(pid);
            }
            Event::Hidden(pid, hidden) => {
                if let Some(a) = self.apps.get_mut(&pid) {
                    a.app.hidden = hidden;
                }
            }
            Event::SpaceChanged => {
                if let Some(pid) = frontmost_pid() {
                    self.focus_changed(pid);
                }
            }
            Event::WindowCreated(pid, el) => {
                if let Some(w) = windows::read_window(pid, el) {
                    self.insert(w);
                }
            }
            Event::WindowGone(wid) => self.forget(wid),
            Event::FocusChanged(pid) => self.focus_changed(pid),
            Event::TitleChanged(wid, el) => {
                if let Some(w) = self.wins.get_mut(&wid) {
                    w.title = ax::attr_string(&el, "AXTitle").unwrap_or_default();
                }
            }
            Event::Minimized(wid, minimized) => {
                if let Some(w) = self.wins.get_mut(&wid) {
                    w.minimized = minimized;
                }
            }
        }
    }

    fn track(&mut self, app: App) {
        let pid = app.pid;
        self.apps.insert(
            pid,
            AppState {
                app,
                observer: AppObserver::new(pid),
            },
        );
    }

    /// Re-reads one app's windows (all Spaces) and starts observing it if not yet.
    fn add_windows_of(&mut self, pid: i32) {
        let Some(state) = self.apps.get_mut(&pid) else {
            return;
        };
        if state.observer.is_none() {
            state.observer = AppObserver::new(pid);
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
        if let Some(obs) = self.apps.get(&w.pid).and_then(|a| a.observer.as_ref())
            && !self.wins.contains_key(&w.wid)
        {
            obs.watch(w.wid, &w.el);
        }
        self.mru.add(w.wid);
        self.wins.insert(w.wid, w);
    }

    fn forget(&mut self, wid: u32) {
        self.wins.remove(&wid);
        self.mru.remove(wid);
    }

    /// The focused window of app `pid` becomes the most recent one.
    fn focus_changed(&mut self, pid: i32) {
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
        self.mru.touch(wid);
    }
}

fn frontmost_pid() -> Option<i32> {
    objc2_app_kit::NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .map(|a| a.processIdentifier())
}
