//! Backtick on Zen opens straight into its tab list, which takes a moment to read. This
//! keeps what is pressed until then. Pure: no macOS calls, so it is unit tested.

use crate::keys::Command;
use crate::mru;

/// A tab list that opens in place of the windows and is still being read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Direct {
    /// Opened with Shift: starts from the last item.
    back: bool,
    /// Items moved since.
    steps: i32,
    /// Cmd was released: go to the selection once it is known, without drawing.
    pub commit: bool,
    /// The hold is over: draw as soon as there is a list.
    pub due: bool,
}

impl Direct {
    pub fn new(back: bool) -> Direct {
        Direct {
            back,
            ..Direct::default()
        }
    }

    /// Takes a command that came before the list; false for one that ends the wait.
    /// Rows, W, M and Q have nothing to act on yet and are dropped.
    pub fn take(&mut self, c: Command) -> bool {
        match c {
            Command::Open { .. } | Command::Cancel => return false,
            Command::Move(d) => self.steps += d,
            Command::Back => self.steps -= 1,
            Command::Commit => self.commit = true,
            _ => {}
        }
        true
    }

    /// The tab selected, given which are on show: the last used of the others, or the last
    /// tab going back, and then as moved. `None` if there is no other tab.
    pub fn tab(&self, shown: &[bool]) -> Option<usize> {
        let other = shown.iter().position(|s| !s)?;
        let first = if self.back { shown.len() - 1 } else { other };
        Some(mru::step(first, self.steps, shown.len()))
    }

    /// The window selected, of `len`, when windows are listed after all.
    pub fn window(&self, len: usize) -> usize {
        mru::step(mru::first_selection(len, self.back), self.steps, len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(back: bool, commands: &[Command]) -> Direct {
        let mut d = Direct::new(back);
        for &c in commands {
            assert!(d.take(c), "{c:?}");
        }
        d
    }

    #[test]
    fn starts_on_the_previous_tab_or_the_last() {
        assert_eq!(after(false, &[]).tab(&[true, false, false]), Some(1));
        assert_eq!(after(true, &[]).tab(&[true, false, false]), Some(2));
        // Two on show side by side, or none known to be.
        assert_eq!(after(false, &[]).tab(&[true, true, false]), Some(2));
        assert_eq!(after(false, &[]).tab(&[false, false]), Some(0));
    }

    #[test]
    fn no_other_tab_is_no_selection() {
        assert_eq!(after(false, &[]).tab(&[]), None);
        assert_eq!(after(false, &[Command::Move(1)]).tab(&[true]), None);
    }

    #[test]
    fn early_moves_count() {
        let d = after(false, &[Command::Move(1), Command::Move(1)]);
        assert_eq!(d.tab(&[true, false, false]), Some(0));
        assert_eq!(d.window(4), 3);
        let d = after(false, &[Command::Move(1), Command::Back, Command::Move(-1)]);
        assert_eq!(d.tab(&[true, false, false]), Some(0));
        assert_eq!(d.window(4), 0);
    }

    #[test]
    fn windows_start_as_the_switcher_does() {
        assert_eq!(after(false, &[]).window(3), 1);
        assert_eq!(after(true, &[]).window(3), 2);
        assert_eq!(after(false, &[]).window(0), 0);
    }

    #[test]
    fn release_waits_and_esc_ends_it() {
        assert!(after(false, &[Command::Commit]).commit);
        let mut d = after(false, &[Command::Row(1), Command::Close, Command::Quit]);
        assert_eq!(d, Direct::new(false));
        assert!(!d.take(Command::Cancel));
        assert!(!d.take(Command::Open {
            back: false,
            same_app: true
        }));
    }
}
