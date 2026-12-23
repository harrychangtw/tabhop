//! The wait around an instant Space switch: which window to bring forward once a swipe lands,
//! and which focus events are macOS settling on the new Space rather than the user's choice.
//! Pure, so the timing rules are unit-tested; the switcher feeds it events and acts on them.

use std::time::{Duration, Instant};

/// How long after the chosen window is focused an activation of another app is taken as the
/// Dock activating the new Space's front app, and undone.
pub const SETTLE: Duration = Duration::from_millis(300);

/// Swipes that do not land, in a row, before the switcher stops swiping for the session.
pub const MAX_MISSES: u32 = 3;

/// What the switcher does with a focus event (an activation, a focused-window change or a
/// Space change, with the app it names).
#[derive(Debug, PartialEq, Eq)]
pub enum Filter<W> {
    /// The user's own: the model records it.
    Apply,
    /// macOS settling: the model ignores it.
    Ignore,
    /// macOS took focus from the chosen window: ignore it and bring this one forward again.
    Refocus(W),
}

struct Pending<W> {
    win: W,
    pid: i32,
    /// Where the swipe in flight is heading.
    space: i64,
    /// Names the swipe, so a timeout for an earlier one is ignored.
    id: u64,
}

struct Settle<W> {
    win: W,
    pid: i32,
    until: Instant,
}

/// The swipe in flight, if any, and the settling after it.
pub struct Landing<W> {
    pending: Option<Pending<W>>,
    settle: Option<Settle<W>>,
    misses: u32,
    next_id: u64,
}

impl<W: Clone> Default for Landing<W> {
    fn default() -> Self {
        Landing {
            pending: None,
            settle: None,
            misses: 0,
            next_id: 0,
        }
    }
}

impl<W: Clone> Landing<W> {
    /// Whether the next switch may swipe: none in flight, and swipes have been landing.
    pub fn can_swipe(&self) -> bool {
        self.pending.is_none() && self.misses < MAX_MISSES
    }

    /// Whether a swipe is in flight.
    pub fn in_flight(&self) -> bool {
        self.pending.is_some()
    }

    /// The Space the swipe in flight is heading for.
    pub fn target(&self) -> Option<i64> {
        self.pending.as_ref().map(|p| p.space)
    }

    /// Records a swipe just posted for `win` (of app `pid`) to `space`. Returns its id, for
    /// `timed_out`.
    pub fn started(&mut self, win: W, pid: i32, space: i64) -> u64 {
        self.next_id += 1;
        self.settle = None;
        self.pending = Some(Pending {
            win,
            pid,
            space,
            id: self.next_id,
        });
        self.next_id
    }

    /// A window chosen while a swipe is in flight replaces the one waiting for it.
    pub fn replace(&mut self, win: W, pid: i32) {
        if let Some(p) = self.pending.as_mut() {
            p.win = win;
            p.pid = pid;
        }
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
        self.finish(now)
    }

    fn finish(&mut self, now: Instant) -> Option<W> {
        let p = self.pending.take()?;
        self.settle = Some(Settle {
            win: p.win.clone(),
            pid: p.pid,
            until: now + SETTLE,
        });
        Some(p.win)
    }

    /// Sorts a focus event naming app `pid` (`None` if unknown) arriving at `now`. Only an
    /// `activation` (an app or Space change) is undone; another app's focused-window change
    /// is ignored while settling.
    pub fn filter(&mut self, pid: Option<i32>, activation: bool, now: Instant) -> Filter<W> {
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
        if pid == Some(s.pid) {
            return Filter::Apply;
        }
        if !activation {
            return Filter::Ignore;
        }
        // Undo once: a second activation in the same settle is the user's.
        let s = self.settle.take().expect("checked above");
        Filter::Refocus(s.win)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn lands_then_ignores_the_docks_activation_once() {
        let t = Instant::now();
        let mut l = Landing::default();
        assert!(l.can_swipe());
        l.started(7u32, 70, 2);
        assert!(!l.can_swipe());
        assert_eq!(l.target(), Some(2));
        assert_eq!(
            l.filter(Some(99), true, t),
            Filter::Ignore,
            "while in flight"
        );
        assert_eq!(l.landed(t), Some(7));
        assert!(l.can_swipe());
        assert_eq!(
            l.filter(Some(70), true, t + MS),
            Filter::Apply,
            "the chosen app"
        );
        assert_eq!(l.filter(Some(99), true, t + 10 * MS), Filter::Refocus(7));
        assert_eq!(
            l.filter(Some(99), true, t + 20 * MS),
            Filter::Apply,
            "only once"
        );
    }

    #[test]
    fn other_apps_focus_changes_are_ignored_without_refocus() {
        let t = Instant::now();
        let mut l = Landing::default();
        l.started(7u32, 70, 2);
        l.landed(t);
        assert_eq!(l.filter(Some(99), false, t + MS), Filter::Ignore);
        assert_eq!(l.filter(Some(70), false, t + MS), Filter::Apply);
        assert_eq!(l.filter(Some(99), true, t + MS), Filter::Refocus(7));
    }

    #[test]
    fn settle_ends_after_its_window() {
        let t = Instant::now();
        let mut l = Landing::default();
        l.started(7u32, 70, 2);
        l.landed(t);
        assert_eq!(l.filter(Some(99), true, t + SETTLE), Filter::Apply);
        assert_eq!(
            l.filter(Some(99), true, t + MS),
            Filter::Apply,
            "settle cleared"
        );
        assert_eq!(l.filter(None, true, t), Filter::Apply);
    }

    #[test]
    fn unknown_app_during_settle_refocuses() {
        let t = Instant::now();
        let mut l = Landing::default();
        l.started(7u32, 70, 2);
        l.landed(t);
        assert_eq!(l.filter(None, true, t + MS), Filter::Refocus(7));
    }

    #[test]
    fn replace_swaps_the_waiting_window() {
        let t = Instant::now();
        let mut l = Landing::default();
        l.started(7u32, 70, 2);
        l.replace(8, 80);
        assert_eq!(l.target(), Some(2), "still heading where the swipe goes");
        assert_eq!(l.landed(t), Some(8));
        assert_eq!(l.filter(Some(80), true, t + MS), Filter::Apply);
        assert_eq!(l.filter(Some(70), true, t + MS), Filter::Refocus(8));
        // Replacing with nothing in flight does nothing.
        l.replace(9, 90);
        assert!(!l.in_flight());
    }

    #[test]
    fn stale_timeout_is_ignored() {
        let t = Instant::now();
        let mut l = Landing::default();
        let first = l.started(7u32, 70, 2);
        l.landed(t);
        let second = l.started(8, 80, 1);
        assert_ne!(first, second);
        assert_eq!(l.timed_out(first, false, t), None);
        assert!(l.in_flight());
        assert_eq!(l.timed_out(second, true, t), Some(8));
        assert_eq!(l.timed_out(second, true, t), None, "already finished");
    }

    #[test]
    fn swipes_stop_after_misses_in_a_row_only() {
        let t = Instant::now();
        let mut l = Landing::default();
        for _ in 0..MAX_MISSES - 1 {
            let id = l.started(1u32, 10, 2);
            assert_eq!(l.timed_out(id, false, t), Some(1));
        }
        assert!(l.can_swipe());
        // A landing resets the count.
        l.started(1, 10, 2);
        l.landed(t);
        for _ in 0..MAX_MISSES - 1 {
            let id = l.started(1, 10, 2);
            l.timed_out(id, false, t);
        }
        assert!(l.can_swipe());
        // A timeout whose Space is current anyway counts as landed.
        let id = l.started(1, 10, 2);
        l.timed_out(id, true, t);
        for _ in 0..MAX_MISSES {
            let id = l.started(1, 10, 2);
            l.timed_out(id, false, t);
        }
        assert!(!l.can_swipe());
    }
}
