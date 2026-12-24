//! Most-recent-first window order. Pure: no macOS calls, so it is unit tested.

/// Window ids, most recently focused first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mru {
    order: Vec<u32>,
}

/// What the display order needs to know about one window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rank {
    pub wid: u32,
    /// Minimised, or its app is hidden: listed after every visible window.
    pub tucked_away: bool,
}

impl Mru {
    /// An order seeded from front-to-back window-server order; duplicates are dropped.
    pub fn from_order(ids: impl IntoIterator<Item = u32>) -> Mru {
        let mut mru = Mru::default();
        for wid in ids {
            mru.add(wid);
        }
        mru
    }

    /// Marks `wid` as the window just focused.
    pub fn touch(&mut self, wid: u32) {
        self.remove(wid);
        self.order.insert(0, wid);
    }

    /// Adds a window that has not been focused yet, after every known one.
    pub fn add(&mut self, wid: u32) {
        if !self.order.contains(&wid) {
            self.order.push(wid);
        }
    }

    pub fn remove(&mut self, wid: u32) {
        self.order.retain(|&w| w != wid);
    }

    /// Keeps only the windows for which `keep` holds.
    pub fn retain(&mut self, keep: impl FnMut(&u32) -> bool) {
        self.order.retain(keep);
    }

    #[cfg(test)]
    pub fn ids(&self) -> &[u32] {
        &self.order
    }

    /// The window focused last.
    pub fn front(&self) -> Option<u32> {
        self.order.first().copied()
    }
}

/// The order the switcher lists windows in: most recent first, with minimised and
/// hidden-app windows after the rest, each group keeping its recency order. Ids in `ranks`
/// that the order has never seen go last.
pub fn display_order(mru: &Mru, ranks: &[Rank]) -> Vec<u32> {
    let pos = |wid: u32| {
        mru.order
            .iter()
            .position(|&w| w == wid)
            .unwrap_or(usize::MAX)
    };
    let mut sorted: Vec<Rank> = ranks.to_vec();
    sorted.sort_by_key(|r| (r.tucked_away, pos(r.wid)));
    sorted.into_iter().map(|r| r.wid).collect()
}

/// The row first selected when the switcher opens: the previous window going forward,
/// the last row going back.
pub fn first_selection(len: usize, back: bool) -> usize {
    match (len, back) {
        (0, _) => 0,
        (_, true) => len - 1,
        (1, false) => 0,
        (_, false) => 1,
    }
}

/// The items of app `pid` only, in the order given.
pub fn of_app<T>(mut items: Vec<T>, pid: i32, pid_of: impl Fn(&T) -> i32) -> Vec<T> {
    items.retain(|i| pid_of(i) == pid);
    items
}

/// Moves a selection by `delta` rows, wrapping at either end.
pub fn step(sel: usize, delta: i32, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    (sel as i64 + delta as i64).rem_euclid(len as i64) as usize
}

/// Moves a selection one row of a `cols`-wide grid up (`delta` < 0) or down. Past the
/// last full column it lands on the last item; past the top or bottom row it stays. With
/// one column it steps and wraps like `step`.
pub fn step_row(sel: usize, delta: i32, cols: usize, len: usize) -> usize {
    if cols <= 1 {
        return step(sel, delta, len);
    }
    if len == 0 {
        return 0;
    }
    if delta < 0 {
        return sel.checked_sub(cols).unwrap_or(sel);
    }
    match sel + cols {
        t if t < len => t,
        _ if sel / cols < (len - 1) / cols => len - 1,
        _ => sel,
    }
}

/// Whether no row of a `cols`-wide grid of `len` items is below the selection's.
pub fn on_last_row(sel: usize, cols: usize, len: usize) -> bool {
    let cols = cols.max(1);
    len == 0 || sel / cols >= (len - 1) / cols
}

/// The first row shown when only `cap` of `len` rows fit: the previous start, moved as
/// little as needed to keep the selection in view.
pub fn first_visible(sel: usize, len: usize, cap: usize, prev: usize) -> usize {
    if cap == 0 || len <= cap {
        return 0;
    }
    let start = if sel < prev {
        sel
    } else if sel >= prev + cap {
        sel + 1 - cap
    } else {
        prev
    };
    start.min(len - cap)
}

/// `first_visible` for a grid `cols` wide, scrolling a whole row at a time, so the rows on
/// screen are the rows `step_row` counts. With one column it is `first_visible`.
pub fn first_visible_in_rows(
    sel: usize,
    len: usize,
    cap: usize,
    prev: usize,
    cols: usize,
) -> usize {
    let cols = cols.max(1);
    let rows = len.div_ceil(cols);
    first_visible(sel / cols, rows, cap / cols, prev / cols) * cols
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(wid: u32) -> Rank {
        Rank {
            wid,
            tucked_away: false,
        }
    }

    fn tucked(wid: u32) -> Rank {
        Rank {
            wid,
            tucked_away: true,
        }
    }

    #[test]
    fn touch_moves_a_window_to_the_front() {
        let mut m = Mru::from_order([1, 2, 3]);
        m.touch(3);
        assert_eq!(m.ids(), &[3, 1, 2]);
        m.touch(3);
        assert_eq!(m.ids(), &[3, 1, 2]);
        m.touch(9);
        assert_eq!(m.ids(), &[9, 3, 1, 2]);
    }

    #[test]
    fn seeding_drops_duplicates_and_keeps_order() {
        assert_eq!(Mru::from_order([4, 2, 4, 1]).ids(), &[4, 2, 1]);
    }

    #[test]
    fn add_appends_once_and_remove_forgets() {
        let mut m = Mru::from_order([1]);
        m.add(2);
        m.add(1);
        assert_eq!(m.ids(), &[1, 2]);
        m.remove(1);
        m.remove(7);
        assert_eq!(m.ids(), &[2]);
        assert_eq!(m.front(), Some(2));
        m.retain(|_| false);
        assert_eq!(m.front(), None);
    }

    #[test]
    fn tucked_away_windows_go_last_in_recency_order() {
        let m = Mru::from_order([1, 2, 3, 4, 5]);
        let ranks = [tucked(1), r(2), tucked(3), r(4), r(5)];
        assert_eq!(display_order(&m, &ranks), vec![2, 4, 5, 1, 3]);
    }

    #[test]
    fn unknown_windows_go_after_known_ones() {
        let m = Mru::from_order([2]);
        assert_eq!(display_order(&m, &[r(8), r(2), tucked(9)]), vec![2, 8, 9]);
        assert!(display_order(&m, &[]).is_empty());
    }

    #[test]
    fn first_selection_picks_the_previous_window() {
        assert_eq!(first_selection(0, false), 0);
        assert_eq!(first_selection(0, true), 0);
        assert_eq!(first_selection(1, false), 0);
        assert_eq!(first_selection(1, true), 0);
        assert_eq!(first_selection(5, false), 1);
        assert_eq!(first_selection(5, true), 4);
    }

    #[test]
    fn of_app_keeps_one_apps_windows_in_order() {
        // (window, app), most recent first.
        let all = vec![(5, 1), (3, 2), (9, 1), (4, 3), (1, 1)];
        let of = |pid| of_app(all.clone(), pid, |w| w.1);
        assert_eq!(of(1), vec![(5, 1), (9, 1), (1, 1)]);
        assert_eq!(of(3), vec![(4, 3)]);
        assert!(of(7).is_empty());
    }

    #[test]
    fn step_wraps_both_ways() {
        assert_eq!(step(0, -1, 3), 2);
        assert_eq!(step(2, 1, 3), 0);
        assert_eq!(step(1, 7, 3), 2);
        assert_eq!(step(0, -4, 3), 2);
        assert_eq!(step(5, 1, 0), 0);
    }

    #[test]
    fn rows_scroll_whole_rows() {
        // 20 windows, 6 wide, 3 rows on screen: first stays a multiple of 6.
        assert_eq!(first_visible_in_rows(17, 20, 18, 0, 6), 0);
        assert_eq!(first_visible_in_rows(18, 20, 18, 0, 6), 6);
        assert_eq!(first_visible_in_rows(19, 20, 18, 6, 6), 6);
        assert_eq!(first_visible_in_rows(5, 20, 18, 6, 6), 0);
        assert_eq!(first_visible_in_rows(14, 20, 18, 6, 6), 6);
        // From the bottom-left of that view, Down reaches the last, partial row.
        assert_eq!(step_row(14, 1, 6, 20), 19);
        assert_eq!(first_visible_in_rows(19, 20, 18, 6, 6), 6);
        // Fits on screen: never scrolls.
        assert_eq!(first_visible_in_rows(10, 11, 18, 0, 6), 0);
        // One column is the list.
        for (sel, prev) in [(4, 0), (9, 1), (0, 6), (8, 9)] {
            assert_eq!(
                first_visible_in_rows(sel, 10, 4, prev, 1),
                first_visible(sel, 10, 4, prev)
            );
        }
    }

    #[test]
    fn first_visible_scrolls_only_as_needed() {
        assert_eq!(first_visible(3, 5, 10, 0), 0);
        assert_eq!(first_visible(3, 5, 0, 2), 0);
        assert_eq!(first_visible(2, 10, 4, 0), 0);
        assert_eq!(first_visible(4, 10, 4, 0), 1);
        assert_eq!(first_visible(9, 10, 4, 1), 6);
        assert_eq!(first_visible(0, 10, 4, 6), 0);
        assert_eq!(first_visible(7, 10, 4, 6), 6);
        assert_eq!(first_visible(8, 10, 4, 9), 6);
    }

    #[test]
    fn step_row_moves_by_a_row_in_a_grid() {
        // 11 items, 6 columns: rows 0..6 and 6..11.
        assert_eq!(step_row(2, 1, 6, 11), 8);
        assert_eq!(step_row(8, -1, 6, 11), 2);
        assert_eq!(step_row(5, 1, 6, 11), 10);
        assert_eq!(step_row(3, -1, 6, 11), 3);
        assert_eq!(step_row(8, 1, 6, 11), 8);
        assert_eq!(step_row(0, 1, 6, 0), 0);
    }

    #[test]
    fn last_row_is_the_one_with_none_below() {
        // 11 in rows of 6: 6 and 5.
        assert!(!on_last_row(0, 6, 11) && !on_last_row(5, 6, 11));
        assert!(on_last_row(6, 6, 11) && on_last_row(10, 6, 11));
        assert!(on_last_row(0, 6, 3) && on_last_row(5, 6, 6));
        // A list, and nothing at all.
        assert!(!on_last_row(1, 1, 3) && on_last_row(2, 1, 3));
        assert!(on_last_row(0, 1, 0) && on_last_row(0, 0, 1));
    }

    #[test]
    fn step_row_in_a_list_wraps() {
        assert_eq!(step_row(0, -1, 1, 3), 2);
        assert_eq!(step_row(2, 1, 1, 3), 0);
    }
}
