//! The wait around an instant Space switch: which window to bring forward once a swipe lands,
//! and when the switcher may swipe. Pure, so the timing rules are unit-tested; the switcher
//! feeds it events and acts on what it returns.

use std::time::{Duration, Instant};

/// Swipes that do not land, in a row, before the switcher stops swiping for `COOL_DOWN`.
pub const MAX_MISSES: u32 = 3;

/// How long swipes stay off after `MAX_MISSES`, so a passing cause (a Dock restart, Mission
/// Control open) does not turn them off for good.
pub const COOL_DOWN: Duration = Duration::from_secs(60);

/// How long after a miss no swipe starts: the normal focus that follows slides for about
/// 390 ms, and a swipe planned meanwhile would start from a stale Space.
pub const SLIDE: Duration = Duration::from_millis(500);

struct Pending<W> {
    win: W,
    /// The Spaces the swipe passes, its target last.
    path: Vec<i64>,
    /// Names the swipe, so a timeout for an earlier one is ignored.
    id: u64,
}

/// The swipe in flight, if any, and whether swipes have been landing.
pub struct Landing<W> {
    pending: Option<Pending<W>>,
    misses: u32,
    quiet_until: Option<Instant>,
    next_id: u64,
}

impl<W> Default for Landing<W> {
    fn default() -> Self {
        Landing {
            pending: None,
            misses: 0,
            quiet_until: None,
            next_id: 0,
        }
    }
}

impl<W> Landing<W> {
    /// Whether a switch at `now` may swipe: none in flight, and not paused after a miss.
    pub fn can_swipe(&self, now: Instant) -> bool {
        self.pending.is_none() && self.quiet_until.is_none_or(|t| now >= t)
    }

    /// Whether a swipe is in flight. Focus events meanwhile are the Dock's, not the user's.
    pub fn in_flight(&self) -> bool {
        self.pending.is_some()
    }

    /// The Space the swipe in flight is heading for.
    pub fn target(&self) -> Option<i64> {
        self.pending.as_ref().and_then(|p| p.path.last().copied())
    }

    /// The Spaces the swipe in flight passes, its target last; empty with none in flight.
    pub fn path(&self) -> &[i64] {
        self.pending.as_ref().map_or(&[], |p| &p.path)
    }

    /// Records a swipe just posted for `win` along `path` (from `swipe::to_space`). Returns
    /// its id, for `timed_out`.
    pub fn started(&mut self, win: W, path: Vec<i64>) -> u64 {
        self.next_id += 1;
        self.pending = Some(Pending {
            win,
            path,
            id: self.next_id,
        });
        self.next_id
    }

    /// A window chosen while a swipe is in flight replaces the one waiting for it.
    pub fn replace(&mut self, win: W) {
        if let Some(p) = self.pending.as_mut() {
            p.win = win;
        }
    }

    /// Drops the swipe in flight without bringing anything forward: the user went elsewhere.
    pub fn cancel(&mut self) {
        self.pending = None;
    }

    /// The swipe landed: the window to bring forward now.
    pub fn landed(&mut self) -> Option<W> {
        self.misses = 0;
        self.pending.take().map(|p| p.win)
    }

    /// The wait for swipe `id` ran out at `now`; `landed` says whether its Space is current
    /// anyway. The window to bring forward, or `None` if `id` is not the swipe in flight.
    pub fn timed_out(&mut self, id: u64, landed: bool, now: Instant) -> Option<W> {
        if self.pending.as_ref()?.id != id {
            return None;
        }
        if landed {
            self.misses = 0;
        } else {
            self.misses += 1;
            let pause = if self.misses >= MAX_MISSES {
                self.misses = 0;
                COOL_DOWN
            } else {
                SLIDE
            };
            self.quiet_until = Some(now + pause);
        }
        self.pending.take().map(|p| p.win)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn a_swipe_lands_its_window() {
        let t = Instant::now();
        let mut l = Landing::default();
        assert!(l.can_swipe(t));
        l.started(7u32, vec![9, 2]);
        assert!(l.in_flight());
        assert!(!l.can_swipe(t));
        assert_eq!(l.target(), Some(2));
        assert_eq!(l.path(), &[9, 2]);
        assert_eq!(l.landed(), Some(7));
        assert!(!l.in_flight());
        assert!(l.path().is_empty());
        assert_eq!(l.target(), None);
        assert!(l.can_swipe(t));
        assert_eq!(l.landed(), None, "nothing left");
    }

    #[test]
    fn replace_swaps_the_waiting_window() {
        let mut l = Landing::default();
        l.started(7u32, vec![9, 2]);
        l.replace(8);
        assert_eq!(l.target(), Some(2), "still heading where the swipe goes");
        assert_eq!(l.landed(), Some(8));
        // Replacing with nothing in flight does nothing.
        l.replace(9);
        assert!(!l.in_flight());
    }

    #[test]
    fn cancel_drops_the_swipe() {
        let t = Instant::now();
        let mut l = Landing::default();
        let id = l.started(7u32, vec![9, 2]);
        l.cancel();
        assert!(!l.in_flight());
        assert_eq!(l.timed_out(id, false, t), None);
        assert!(l.can_swipe(t), "a cancel is not a miss");
    }

    #[test]
    fn stale_timeout_is_ignored() {
        let t = Instant::now();
        let mut l = Landing::default();
        let first = l.started(7u32, vec![9, 2]);
        l.landed();
        let second = l.started(8, vec![2, 9]);
        assert_ne!(first, second);
        assert_eq!(l.timed_out(first, false, t), None);
        assert!(l.in_flight());
        assert_eq!(l.timed_out(second, true, t), Some(8));
        assert_eq!(l.timed_out(second, true, t), None, "already finished");
        assert!(l.can_swipe(t), "landed anyway: no pause");
    }

    #[test]
    fn a_miss_pauses_swipes_while_the_normal_slide_runs() {
        let t = Instant::now();
        let mut l = Landing::default();
        let id = l.started(7u32, vec![9, 2]);
        assert_eq!(l.timed_out(id, false, t), Some(7));
        assert!(!l.can_swipe(t + SLIDE - MS));
        assert!(l.can_swipe(t + SLIDE));
    }

    #[test]
    fn misses_in_a_row_pause_swipes_for_the_cool_down() {
        let t = Instant::now();
        let mut l = Landing::default();
        let miss = |l: &mut Landing<u32>| {
            let id = l.started(1, vec![9, 2]);
            assert_eq!(l.timed_out(id, false, t), Some(1));
        };
        for _ in 0..MAX_MISSES - 1 {
            miss(&mut l);
        }
        assert!(l.can_swipe(t + SLIDE));
        // A landing resets the count.
        l.started(1, vec![9, 2]);
        l.landed();
        for _ in 0..MAX_MISSES - 1 {
            miss(&mut l);
        }
        // A timeout whose Space is current anyway counts as landed.
        let id = l.started(1, vec![9, 2]);
        l.timed_out(id, true, t);
        for _ in 0..MAX_MISSES - 1 {
            miss(&mut l);
        }
        assert!(l.can_swipe(t + SLIDE));
        miss(&mut l);
        assert!(!l.can_swipe(t + SLIDE));
        assert!(!l.can_swipe(t + COOL_DOWN - MS));
        assert!(l.can_swipe(t + COOL_DOWN));
    }
}
