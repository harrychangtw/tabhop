//! The wait around an instant Space switch: which window to bring forward once a swipe lands,
//! and which focus events are macOS settling on the new Space rather than the user's choice.
//! Pure, so the timing rules are unit-tested; the switcher feeds it events and acts on them.

use std::time::{Duration, Instant};

/// How long after the chosen window is focused a focus change elsewhere is taken as the Dock
/// activating the new Space's front window, and undone.
pub const SETTLE: Duration = Duration::from_millis(300);

/// Swipes that do not land, in a row, before the switcher stops swiping for `COOL_DOWN`.
pub const MAX_MISSES: u32 = 3;

/// How long swipes stay off after `MAX_MISSES`, so a passing cause (a Dock restart, Mission
/// Control open) does not turn them off for good.
pub const COOL_DOWN: Duration = Duration::from_secs(60);

/// What the switcher does with a focus event.
#[derive(Debug, PartialEq, Eq)]
pub enum Filter<W> {
    /// The user's own: the model records it.
    Apply,
    /// macOS settling: the model ignores it.
    Ignore,
    /// macOS took focus from the chosen window: ignore it and bring this one forward again.
    Refocus(W),
}

/// A focus event as the filter sees it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Focus {
    /// The app it names, if known.
    pub pid: Option<i32>,
    /// That app's focused window now, if it is one the switcher already listed: a window
    /// opened since, or a panel, is never undone.
    pub wid: Option<u32>,
    /// An app activation, rather than a focused-window change inside an app.
    pub activation: bool,
}

/// The window the user chose.
#[derive(Clone)]
pub struct Chosen<W> {
    pub win: W,
    pub pid: i32,
    pub wid: u32,
}

struct Pending<W> {
    chosen: Chosen<W>,
    /// The Spaces the swipe passes, its target last.
    path: Vec<i64>,
    /// Names the swipe, so a timeout for an earlier one is ignored.
    id: u64,
}

struct Settle<W> {
    chosen: Chosen<W>,
    /// The Space the swipe landed on.
    space: i64,
    until: Instant,
}

/// The swipe in flight, if any, and the settling after it.
pub struct Landing<W> {
    pending: Option<Pending<W>>,
    settle: Option<Settle<W>>,
    misses: u32,
    off_until: Option<Instant>,
    next_id: u64,
}

impl<W: Clone> Default for Landing<W> {
    fn default() -> Self {
        Landing {
            pending: None,
            settle: None,
            misses: 0,
            off_until: None,
            next_id: 0,
        }
    }
}

impl<W: Clone> Landing<W> {
    /// Whether a switch at `now` may swipe: none in flight, and not cooling down.
    pub fn can_swipe(&self, now: Instant) -> bool {
        self.pending.is_none() && self.off_until.is_none_or(|t| now >= t)
    }

    /// Whether a swipe is in flight.
    pub fn in_flight(&self) -> bool {
        self.pending.is_some()
    }

    /// The Space the last swipe landed on, while its settle runs.
    pub fn settled_on(&self) -> Option<i64> {
        self.settle.as_ref().map(|s| s.space)
    }

    /// The Space the swipe in flight is heading for.
    pub fn target(&self) -> Option<i64> {
        self.pending.as_ref().and_then(|p| p.path.last().copied())
    }

    /// The Spaces the swipe in flight passes, its target last; empty with none in flight.
    pub fn path(&self) -> &[i64] {
        self.pending.as_ref().map_or(&[], |p| &p.path)
    }

    /// Records a swipe just posted for `chosen` along `path` (from `swipe::to_space`).
    /// Returns its id, for `timed_out`.
    pub fn started(&mut self, chosen: Chosen<W>, path: Vec<i64>) -> u64 {
        self.next_id += 1;
        self.settle = None;
        self.pending = Some(Pending {
            chosen,
            path,
            id: self.next_id,
        });
        self.next_id
    }

    /// Drops the swipe in flight without bringing anything forward: the user went elsewhere.
    pub fn cancel(&mut self) {
        self.pending = None;
    }

    /// A window chosen while a swipe is in flight replaces the one waiting for it.
    pub fn replace(&mut self, chosen: Chosen<W>) {
        if let Some(p) = self.pending.as_mut() {
            p.chosen = chosen;
        }
    }

    /// Ends the settle: the user made a new choice, so nothing of the last one is undone.
    pub fn clear_settle(&mut self) {
        self.settle = None;
    }

    /// The swipe landed: the window to bring forward now.
    pub fn landed(&mut self, now: Instant) -> Option<W> {
        self.misses = 0;
        self.finish(now)
    }

    /// The wait for swipe `id` ran out; `landed` says whether its Space is current anyway.
    /// The window to bring forward, or `None` if `id` is not the swipe in flight.
    pub fn timed_out(&mut self, id: u64, landed: bool, now: Instant) -> Option<W> {
        if self.pending.as_ref()?.id != id {
            return None;
        }
        self.misses = if landed { 0 } else { self.misses + 1 };
        if self.misses >= MAX_MISSES {
            self.misses = 0;
            self.off_until = Some(now + COOL_DOWN);
        }
        self.finish(now)
    }

    fn finish(&mut self, now: Instant) -> Option<W> {
        let p = self.pending.take()?;
        let win = p.chosen.win.clone();
        self.settle = Some(Settle {
            chosen: p.chosen,
            space: *p.path.last()?,
            until: now + SETTLE,
        });
        Some(win)
    }

    /// Sorts focus event `f` arriving at `now`. While settling, focus moving to another window
    /// of the chosen app, or an activation of another app, is undone once; another app's
    /// focused-window change is only ignored.
    pub fn filter(&mut self, f: Focus, now: Instant) -> Filter<W> {
        if self.pending.is_some() {
            return Filter::Ignore;
        }
        let Some(s) = &self.settle else {
            return Filter::Apply;
        };
        if now >= s.until {
            self.settle = None;
            return Filter::Apply;
        }
        let same_app = f.pid == Some(s.chosen.pid);
        if same_app && f.wid.is_none_or(|w| w == s.chosen.wid) {
            return Filter::Apply;
        }
        if !same_app && !f.activation {
            return Filter::Ignore;
        }
        // Undo once: a second change in the same settle is the user's.
        let s = self.settle.take().expect("checked above");
        Filter::Refocus(s.chosen.win)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    /// Window `n` of app `n * 10`.
    fn win(n: u32) -> Chosen<u32> {
        Chosen {
            win: n,
            pid: n as i32 * 10,
            wid: n,
        }
    }

    fn act(pid: i32, wid: u32) -> Focus {
        Focus {
            pid: Some(pid),
            wid: Some(wid),
            activation: true,
        }
    }

    #[test]
    fn lands_then_undoes_the_docks_activation_once() {
        let t = Instant::now();
        let mut l = Landing::default();
        assert!(l.can_swipe(t));
        l.started(win(7), vec![9, 2]);
        assert!(!l.can_swipe(t));
        assert_eq!(l.target(), Some(2));
        assert_eq!(l.path(), &[9, 2]);
        assert_eq!(l.filter(act(99, 1), t), Filter::Ignore, "while in flight");
        assert_eq!(l.landed(t), Some(7));
        assert_eq!(l.settled_on(), Some(2));
        assert!(l.path().is_empty());
        assert!(l.can_swipe(t));
        assert_eq!(
            l.filter(act(70, 7), t + MS),
            Filter::Apply,
            "the chosen window"
        );
        assert_eq!(l.filter(act(99, 1), t + 10 * MS), Filter::Refocus(7));
        assert_eq!(
            l.filter(act(99, 1), t + 20 * MS),
            Filter::Apply,
            "only once"
        );
    }

    #[test]
    fn another_window_of_the_chosen_app_is_undone() {
        let t = Instant::now();
        let mut l = Landing::default();
        l.started(win(7), vec![9, 2]);
        l.landed(t);
        let other = Focus {
            activation: false,
            ..act(70, 6)
        };
        assert_eq!(l.filter(other, t + MS), Filter::Refocus(7));
        // An unknown focused window of the chosen app is taken as the chosen one.
        l.started(win(7), vec![9, 2]);
        l.landed(t);
        let unknown = Focus {
            wid: None,
            ..act(70, 0)
        };
        assert_eq!(l.filter(unknown, t + MS), Filter::Apply);
    }

    #[test]
    fn other_apps_focus_changes_are_ignored_without_refocus() {
        let t = Instant::now();
        let mut l = Landing::default();
        l.started(win(7), vec![9, 2]);
        l.landed(t);
        let inside = Focus {
            activation: false,
            ..act(99, 1)
        };
        assert_eq!(l.filter(inside, t + MS), Filter::Ignore);
        assert_eq!(l.filter(act(99, 1), t + MS), Filter::Refocus(7));
    }

    #[test]
    fn settle_ends_after_its_window_or_a_new_choice() {
        let t = Instant::now();
        let mut l = Landing::default();
        l.started(win(7), vec![9, 2]);
        l.landed(t);
        assert_eq!(l.filter(act(99, 1), t + SETTLE), Filter::Apply);
        assert_eq!(
            l.filter(act(99, 1), t + MS),
            Filter::Apply,
            "settle cleared"
        );
        l.started(win(7), vec![9, 2]);
        l.landed(t);
        l.clear_settle();
        assert_eq!(l.filter(act(99, 1), t + MS), Filter::Apply);
        assert_eq!(l.filter(Focus::default(), t), Filter::Apply);
    }

    #[test]
    fn unknown_app_activation_during_settle_refocuses() {
        let t = Instant::now();
        let mut l = Landing::default();
        l.started(win(7), vec![9, 2]);
        l.landed(t);
        let unknown = Focus {
            activation: true,
            ..Focus::default()
        };
        assert_eq!(l.filter(unknown, t + MS), Filter::Refocus(7));
    }

    #[test]
    fn replace_swaps_the_waiting_window() {
        let t = Instant::now();
        let mut l = Landing::default();
        l.started(win(7), vec![9, 2]);
        l.replace(win(8));
        assert_eq!(l.target(), Some(2), "still heading where the swipe goes");
        assert_eq!(l.landed(t), Some(8));
        assert_eq!(l.filter(act(80, 8), t + MS), Filter::Apply);
        assert_eq!(l.filter(act(70, 7), t + MS), Filter::Refocus(8));
        // Replacing with nothing in flight does nothing.
        l.replace(win(9));
        assert!(!l.in_flight());
    }

    #[test]
    fn cancel_drops_the_swipe_without_a_settle() {
        let t = Instant::now();
        let mut l = Landing::default();
        let id = l.started(win(7), vec![9, 2]);
        l.cancel();
        assert!(!l.in_flight());
        assert_eq!(l.settled_on(), None);
        assert_eq!(l.timed_out(id, false, t), None);
        assert!(l.can_swipe(t));
    }

    #[test]
    fn stale_timeout_is_ignored() {
        let t = Instant::now();
        let mut l = Landing::default();
        let first = l.started(win(7), vec![9, 2]);
        l.landed(t);
        let second = l.started(win(8), vec![9, 1]);
        assert_ne!(first, second);
        assert_eq!(l.timed_out(first, false, t), None);
        assert!(l.in_flight());
        assert_eq!(l.timed_out(second, true, t), Some(8));
        assert_eq!(l.timed_out(second, true, t), None, "already finished");
    }

    #[test]
    fn misses_in_a_row_pause_swipes_for_the_cool_down() {
        let t = Instant::now();
        let mut l = Landing::default();
        let miss = |l: &mut Landing<u32>| {
            let id = l.started(win(1), vec![9, 2]);
            assert_eq!(l.timed_out(id, false, t), Some(1));
        };
        for _ in 0..MAX_MISSES - 1 {
            miss(&mut l);
        }
        assert!(l.can_swipe(t));
        // A landing resets the count.
        l.started(win(1), vec![9, 2]);
        l.landed(t);
        for _ in 0..MAX_MISSES - 1 {
            miss(&mut l);
        }
        // A timeout whose Space is current anyway counts as landed.
        let id = l.started(win(1), vec![9, 2]);
        l.timed_out(id, true, t);
        for _ in 0..MAX_MISSES - 1 {
            miss(&mut l);
        }
        assert!(l.can_swipe(t));
        miss(&mut l);
        assert!(!l.can_swipe(t));
        assert!(!l.can_swipe(t + COOL_DOWN - MS));
        assert!(l.can_swipe(t + COOL_DOWN));
    }
}
