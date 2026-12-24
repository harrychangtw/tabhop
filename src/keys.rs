//! The Cmd+Tab and Cmd+backtick state machine: which key events to swallow and what each one asks the
//! switcher to do. Pure: no macOS calls, so it is unit tested.

pub const KEY_TAB: u16 = 48;
pub const KEY_RETURN: u16 = 36;
pub const KEY_ESC: u16 = 53;
pub const KEY_LEFT: u16 = 123;
pub const KEY_RIGHT: u16 = 124;
/// The backtick key, above Tab on a US layout.
pub const KEY_GRAVE: u16 = 50;
pub const KEY_DOWN: u16 = 125;
pub const KEY_UP: u16 = 126;
pub const KEY_M: u16 = 46;
pub const KEY_Q: u16 = 12;
pub const KEY_W: u16 = 13;
/// Movement under the right hand: I up, J left, K down, L right.
pub const KEY_I: u16 = 34;
pub const KEY_J: u16 = 38;
pub const KEY_K: u16 = 40;
pub const KEY_L: u16 = 37;
pub const KEY_CMD_RIGHT: u16 = 54;
/// 3, 4 and 5: with Cmd+Shift, macOS's screenshot keys.
pub const KEY_SCREENSHOT: [u16; 3] = [20, 21, 23];
pub const KEY_CMD_LEFT: u16 = 55;

/// A keyboard event as the tap sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Down {
        key: u16,
        cmd: bool,
        shift: bool,
        /// Whether Ctrl or Option is held.
        other: bool,
        /// An autorepeat of a key already held down.
        repeat: bool,
    },
    Up {
        key: u16,
    },
    /// A modifier changed; `cmd` is whether Command is held now, `key` the modifier's
    /// key code (0 when unknown).
    Flags {
        cmd: bool,
        key: u16,
    },
}

/// What the switcher should do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Open {
        back: bool,
        /// With backtick: only the front app's windows, or Zen's tabs.
        same_app: bool,
    },
    Move(i32),
    /// Backtick, opened with Cmd+Tab: into the selected Zen window's tabs, or back out of them.
    Tabs,
    /// Left arrow: back to the window list, or the previous item.
    Back,
    /// Up or down a row: in a grid of tiles a whole row, in a list one item.
    Row(i32),
    /// Down a row, or from the last one into the selected Zen window's tabs.
    /// Holding the key (`repeat`) only moves.
    DownOrTabs {
        repeat: bool,
    },
    Commit,
    Cancel,
    /// Minimise the selected window; the panel stays open.
    Minimize,
    /// Quit the selected window's app; the panel stays open.
    Quit,
    /// Close the selected window, or the selected tab in a tab list; the panel stays open.
    Close,
}

/// The tap's verdict on one event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub swallow: bool,
    pub command: Option<Command>,
}

const PASS: Verdict = Verdict {
    swallow: false,
    command: None,
};

#[derive(Debug, Default)]
pub struct Switch {
    open: bool,
    /// Opened with backtick, which then moves on as Tab does.
    same_app: bool,
    /// Keys whose key-down was swallowed and whose key-up must be too.
    held: Vec<u16>,
}

impl Switch {
    #[cfg(test)]
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The opening turned out to have nothing in it: closes, so that the next keys work as if
    /// it had not been, Cmd still down. Its own key stays swallowed until it comes up.
    pub fn nothing_there(&mut self) {
        self.open = false;
    }

    pub fn feed(&mut self, input: Input) -> Verdict {
        match input {
            Input::Down {
                key,
                cmd,
                shift,
                other,
                repeat,
            } => {
                if self.open && !cmd {
                    // Cmd went up unseen (the tap was off, or secure input): close, and let
                    // the typing through.
                    self.open = false;
                    self.held.retain(|&k| k != key);
                    return Verdict {
                        swallow: false,
                        command: Some(Command::Cancel),
                    };
                }
                if self.open && shift && KEY_SCREENSHOT.contains(&key) {
                    // Cmd+Shift+3, 4 or 5 reach macOS, so the panel can be photographed.
                    return PASS;
                }
                let advances = match key {
                    KEY_TAB => true,
                    KEY_GRAVE if self.open => self.same_app,
                    // Held down over nothing to switch to, it does not try again.
                    KEY_GRAVE => !other && !(repeat && self.held.contains(&key)),
                    _ => false,
                };
                let command = if advances && cmd {
                    Some(if self.open {
                        Command::Move(if shift { -1 } else { 1 })
                    } else {
                        self.open = true;
                        self.same_app = key == KEY_GRAVE;
                        Command::Open {
                            back: shift,
                            same_app: self.same_app,
                        }
                    })
                } else if self.open {
                    match key {
                        KEY_ESC => {
                            self.open = false;
                            Some(Command::Cancel)
                        }
                        KEY_RETURN => {
                            self.open = false;
                            Some(Command::Commit)
                        }
                        KEY_UP | KEY_I => Some(Command::Row(-1)),
                        KEY_DOWN => Some(Command::Row(1)),
                        KEY_K => Some(Command::DownOrTabs { repeat }),
                        KEY_LEFT | KEY_J => Some(Command::Back),
                        KEY_RIGHT | KEY_L => Some(Command::Move(1)),
                        // Holding it toggles once, never back and forth.
                        KEY_GRAVE if !repeat => Some(Command::Tabs),
                        // Holding M, Q or W acts once, never on the next row too.
                        KEY_M if !repeat => Some(Command::Minimize),
                        KEY_Q if !repeat => Some(Command::Quit),
                        KEY_W if !repeat => Some(Command::Close),
                        // Any other key is swallowed so no Cmd shortcut reaches an app
                        // behind the panel.
                        _ => None,
                    }
                } else if repeat && self.held.contains(&key) {
                    // Still down after the switcher closed: not typing for the app.
                    None
                } else {
                    self.held.retain(|&k| k != key);
                    return PASS;
                };
                // A repeat of a key pressed before the switcher opened keeps its key-up.
                if !repeat && !self.held.contains(&key) {
                    self.held.push(key);
                }
                Verdict {
                    swallow: true,
                    command,
                }
            }
            Input::Up { key } => {
                let was_held = self.held.contains(&key);
                self.held.retain(|&k| k != key);
                Verdict {
                    swallow: was_held,
                    command: None,
                }
            }
            Input::Flags { cmd, key } => {
                if !self.open {
                    PASS
                } else if !cmd {
                    self.open = false;
                    Verdict {
                        swallow: false,
                        command: Some(Command::Commit),
                    }
                } else if key == KEY_CMD_LEFT || key == KEY_CMD_RIGHT {
                    // Cmd pressed while it should already be down: its release was missed.
                    self.open = false;
                    Verdict {
                        swallow: false,
                        command: Some(Command::Cancel),
                    }
                } else {
                    PASS
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn down(key: u16, cmd: bool, shift: bool) -> Input {
        Input::Down {
            key,
            cmd,
            shift,
            other: false,
            repeat: false,
        }
    }

    fn flags(cmd: bool) -> Input {
        Input::Flags { cmd, key: 0 }
    }

    fn again(key: u16) -> Input {
        Input::Down {
            key,
            cmd: true,
            shift: false,
            other: false,
            repeat: true,
        }
    }

    fn eat(command: Option<Command>) -> Verdict {
        Verdict {
            swallow: true,
            command,
        }
    }

    #[test]
    fn cmd_tab_opens_moves_and_release_commits() {
        let mut s = Switch::default();
        assert_eq!(
            s.feed(down(KEY_TAB, true, false)),
            eat(Some(Command::Open {
                back: false,
                same_app: false
            }))
        );
        assert!(s.is_open());
        assert_eq!(s.feed(Input::Up { key: KEY_TAB }), eat(None));
        assert_eq!(
            s.feed(down(KEY_TAB, true, false)),
            eat(Some(Command::Move(1)))
        );
        assert_eq!(
            s.feed(down(KEY_TAB, true, true)),
            eat(Some(Command::Move(-1)))
        );
        assert_eq!(
            s.feed(flags(false)),
            Verdict {
                swallow: false,
                command: Some(Command::Commit)
            }
        );
        assert!(!s.is_open());
        assert_eq!(s.feed(Input::Up { key: KEY_TAB }), eat(None));
        assert_eq!(s.feed(Input::Up { key: KEY_TAB }), PASS);
    }

    #[test]
    fn cmd_shift_tab_opens_backwards() {
        let mut s = Switch::default();
        assert_eq!(
            s.feed(down(KEY_TAB, true, true)),
            eat(Some(Command::Open {
                back: true,
                same_app: false
            }))
        );
    }

    #[test]
    fn ijkl_move_like_the_arrows() {
        let mut s = Switch::default();
        assert_eq!(s.feed(down(KEY_K, true, false)), PASS);
        s.feed(down(KEY_TAB, true, false));
        for (key, command) in [
            (KEY_I, Command::Row(-1)),
            (KEY_J, Command::Back),
            (KEY_L, Command::Move(1)),
            (KEY_K, Command::DownOrTabs { repeat: false }),
        ] {
            assert_eq!(s.feed(down(key, true, false)), eat(Some(command)));
        }
        assert_eq!(
            s.feed(again(KEY_K)),
            eat(Some(Command::DownOrTabs { repeat: true }))
        );
        assert_eq!(s.feed(again(KEY_L)), eat(Some(Command::Move(1))));
    }

    #[test]
    fn arrows_move_and_return_commits() {
        let mut s = Switch::default();
        s.feed(down(KEY_TAB, true, false));
        assert_eq!(
            s.feed(down(KEY_LEFT, true, false)),
            eat(Some(Command::Back))
        );
        assert_eq!(
            s.feed(down(KEY_UP, true, false)),
            eat(Some(Command::Row(-1)))
        );
        assert_eq!(
            s.feed(down(KEY_RIGHT, true, false)),
            eat(Some(Command::Move(1)))
        );
        assert_eq!(
            s.feed(down(KEY_GRAVE, true, false)),
            eat(Some(Command::Tabs))
        );
        assert_eq!(s.feed(again(KEY_GRAVE)), eat(None));
        assert_eq!(
            s.feed(down(KEY_DOWN, true, false)),
            eat(Some(Command::Row(1)))
        );
        assert_eq!(
            s.feed(down(KEY_RETURN, true, false)),
            eat(Some(Command::Commit))
        );
        assert!(!s.is_open());
        assert_eq!(s.feed(Input::Up { key: KEY_RETURN }), eat(None));
    }

    #[test]
    fn esc_cancels_and_cmd_release_after_it_does_nothing() {
        let mut s = Switch::default();
        s.feed(down(KEY_TAB, true, false));
        assert_eq!(
            s.feed(down(KEY_ESC, true, false)),
            eat(Some(Command::Cancel))
        );
        assert_eq!(s.feed(flags(false)), PASS);
        assert_eq!(s.feed(Input::Up { key: KEY_ESC }), eat(None));
    }

    #[test]
    fn other_keys_are_swallowed_only_while_open() {
        let mut s = Switch::default();
        const KEY_E: u16 = 14;
        assert_eq!(s.feed(down(KEY_E, true, false)), PASS);
        assert_eq!(s.feed(Input::Up { key: KEY_E }), PASS);
        assert_eq!(s.feed(down(KEY_ESC, false, false)), PASS);
        s.feed(down(KEY_TAB, true, false));
        assert_eq!(s.feed(down(KEY_E, true, false)), eat(None));
        assert_eq!(s.feed(Input::Up { key: KEY_E }), eat(None));
    }

    #[test]
    fn m_q_and_w_act_on_the_selection_only_while_open() {
        let mut s = Switch::default();
        assert_eq!(s.feed(down(KEY_Q, true, false)), PASS);
        assert_eq!(s.feed(down(KEY_M, true, false)), PASS);
        assert_eq!(s.feed(down(KEY_W, true, false)), PASS);
        s.feed(down(KEY_TAB, true, false));
        assert_eq!(
            s.feed(down(KEY_M, true, false)),
            eat(Some(Command::Minimize))
        );
        assert_eq!(s.feed(down(KEY_W, true, false)), eat(Some(Command::Close)));
        assert_eq!(s.feed(again(KEY_W)), eat(None));
        assert_eq!(s.feed(down(KEY_Q, true, false)), eat(Some(Command::Quit)));
        assert!(s.is_open());
        assert_eq!(s.feed(Input::Up { key: KEY_Q }), eat(None));
    }

    #[test]
    fn plain_tab_and_modifier_changes_pass_through() {
        let mut s = Switch::default();
        assert_eq!(s.feed(down(KEY_TAB, false, false)), PASS);
        assert_eq!(s.feed(down(KEY_TAB, false, true)), PASS);
        assert_eq!(s.feed(flags(true)), PASS);
        assert_eq!(s.feed(flags(false)), PASS);
        s.feed(down(KEY_TAB, true, false));
        assert_eq!(s.feed(flags(true)), PASS);
        assert!(s.is_open());
    }

    #[test]
    fn autorepeat_tab_keeps_moving() {
        let mut s = Switch::default();
        s.feed(down(KEY_TAB, true, false));
        for _ in 0..3 {
            assert_eq!(s.feed(again(KEY_TAB)), eat(Some(Command::Move(1))));
        }
        assert_eq!(s.feed(Input::Up { key: KEY_TAB }), eat(None));
        assert_eq!(s.feed(Input::Up { key: KEY_TAB }), PASS);
    }

    #[test]
    fn holding_m_or_q_acts_once() {
        let mut s = Switch::default();
        s.feed(down(KEY_TAB, true, false));
        assert_eq!(s.feed(down(KEY_Q, true, false)), eat(Some(Command::Quit)));
        assert_eq!(s.feed(again(KEY_Q)), eat(None));
        assert_eq!(s.feed(again(KEY_Q)), eat(None));
        assert_eq!(
            s.feed(down(KEY_M, true, false)),
            eat(Some(Command::Minimize))
        );
        assert_eq!(s.feed(again(KEY_M)), eat(None));
    }

    #[test]
    fn a_key_down_without_cmd_closes_a_stuck_switcher() {
        let mut s = Switch::default();
        s.feed(down(KEY_TAB, true, false));
        const KEY_A: u16 = 0;
        assert_eq!(
            s.feed(down(KEY_A, false, false)),
            Verdict {
                swallow: false,
                command: Some(Command::Cancel)
            }
        );
        assert!(!s.is_open());
        assert_eq!(s.feed(Input::Up { key: KEY_A }), PASS);
        assert_eq!(s.feed(down(KEY_A, false, false)), PASS);
    }

    #[test]
    fn screenshot_keys_pass_while_open() {
        let mut s = Switch::default();
        s.feed(down(KEY_TAB, true, false));
        for key in KEY_SCREENSHOT {
            assert_eq!(s.feed(down(key, true, true)), PASS);
            assert_eq!(s.feed(Input::Up { key }), PASS);
        }
        assert!(s.is_open());
        // Without Shift, 3 is swallowed like any other key.
        assert_eq!(s.feed(down(20, true, false)), eat(None));
    }

    #[test]
    fn a_key_held_before_opening_keeps_its_key_up() {
        let mut s = Switch::default();
        assert_eq!(s.feed(down(KEY_RIGHT, true, false)), PASS);
        s.feed(down(KEY_TAB, true, false));
        assert_eq!(s.feed(again(KEY_RIGHT)), eat(Some(Command::Move(1))));
        assert_eq!(s.feed(Input::Up { key: KEY_RIGHT }), PASS);
    }

    #[test]
    fn a_passed_key_down_clears_a_stale_hold() {
        let mut s = Switch::default();
        s.feed(down(KEY_TAB, true, false));
        s.feed(flags(false));
        // Tab's key-up was lost; the next plain Tab must come up normally.
        assert_eq!(s.feed(down(KEY_TAB, false, false)), PASS);
        assert_eq!(s.feed(Input::Up { key: KEY_TAB }), PASS);
    }

    #[test]
    fn pressing_cmd_again_while_open_cancels() {
        let mut s = Switch::default();
        s.feed(down(KEY_TAB, true, false));
        const KEY_SHIFT: u16 = 56;
        assert_eq!(
            s.feed(Input::Flags {
                cmd: true,
                key: KEY_SHIFT
            }),
            PASS
        );
        assert!(s.is_open());
        assert_eq!(
            s.feed(Input::Flags {
                cmd: true,
                key: KEY_CMD_LEFT
            }),
            Verdict {
                swallow: false,
                command: Some(Command::Cancel)
            }
        );
        assert!(!s.is_open());
    }

    fn release() -> Verdict {
        Verdict {
            swallow: false,
            command: Some(Command::Commit),
        }
    }

    fn open_same_app(back: bool) -> Verdict {
        eat(Some(Command::Open {
            back,
            same_app: true,
        }))
    }

    #[test]
    fn cmd_backtick_opens_moves_and_release_commits() {
        let mut s = Switch::default();
        assert_eq!(s.feed(down(KEY_GRAVE, true, false)), open_same_app(false));
        assert_eq!(s.feed(Input::Up { key: KEY_GRAVE }), eat(None));
        for key in [KEY_GRAVE, KEY_TAB] {
            assert_eq!(s.feed(down(key, true, false)), eat(Some(Command::Move(1))));
            assert_eq!(s.feed(again(key)), eat(Some(Command::Move(1))));
            assert_eq!(s.feed(down(key, true, true)), eat(Some(Command::Move(-1))));
            assert_eq!(s.feed(Input::Up { key }), eat(None));
        }
        assert_eq!(s.feed(down(KEY_W, true, false)), eat(Some(Command::Close)));
        assert_eq!(s.feed(flags(false)), release());
        assert!(!s.is_open());
    }

    #[test]
    fn a_quick_backtick_tap_leaks_nothing() {
        let mut s = Switch::default();
        assert_eq!(s.feed(down(KEY_GRAVE, true, false)), open_same_app(false));
        assert_eq!(s.feed(flags(false)), release());
        // Cmd went up first: the key still down must not type backticks into the app.
        let held = Input::Down {
            key: KEY_GRAVE,
            cmd: false,
            shift: false,
            other: false,
            repeat: true,
        };
        assert_eq!(s.feed(held), eat(None));
        assert_eq!(s.feed(Input::Up { key: KEY_GRAVE }), eat(None));
        assert_eq!(s.feed(down(KEY_GRAVE, false, false)), PASS);
        assert_eq!(s.feed(Input::Up { key: KEY_GRAVE }), PASS);
    }

    #[test]
    fn cmd_shift_backtick_opens_backwards() {
        let mut s = Switch::default();
        assert_eq!(s.feed(down(KEY_GRAVE, true, true)), open_same_app(true));
    }

    #[test]
    fn backtick_goes_by_how_this_opening_began() {
        let mut s = Switch::default();
        s.feed(down(KEY_GRAVE, true, false));
        s.feed(flags(false));
        s.feed(down(KEY_TAB, true, false));
        assert_eq!(
            s.feed(down(KEY_GRAVE, true, false)),
            eat(Some(Command::Tabs))
        );
        assert_eq!(
            s.feed(down(KEY_GRAVE, true, true)),
            eat(Some(Command::Tabs))
        );
        s.feed(down(KEY_ESC, true, false));
        assert_eq!(s.feed(down(KEY_GRAVE, true, false)), open_same_app(false));
        assert_eq!(
            s.feed(down(KEY_GRAVE, true, false)),
            eat(Some(Command::Move(1)))
        );
    }

    #[test]
    fn backtick_with_ctrl_or_option_or_without_cmd_passes() {
        let mut s = Switch::default();
        let with_other = Input::Down {
            key: KEY_GRAVE,
            cmd: true,
            shift: false,
            other: true,
            repeat: false,
        };
        assert_eq!(s.feed(with_other), PASS);
        assert_eq!(s.feed(Input::Up { key: KEY_GRAVE }), PASS);
        assert_eq!(s.feed(down(KEY_GRAVE, false, false)), PASS);
        assert_eq!(s.feed(down(KEY_GRAVE, false, true)), PASS);
        assert!(!s.is_open());
        // Once open, nothing reaches the app.
        s.feed(down(KEY_GRAVE, true, false));
        assert_eq!(s.feed(with_other), eat(Some(Command::Move(1))));
    }

    #[test]
    fn an_empty_opening_gives_the_keys_back() {
        let mut s = Switch::default();
        s.feed(down(KEY_GRAVE, true, false));
        s.nothing_there();
        assert_eq!(s.feed(again(KEY_GRAVE)), eat(None));
        assert_eq!(s.feed(Input::Up { key: KEY_GRAVE }), eat(None));
        // Cmd is still down.
        assert_eq!(s.feed(down(KEY_W, true, false)), PASS);
        assert_eq!(s.feed(Input::Up { key: KEY_W }), PASS);
        assert_eq!(
            s.feed(down(KEY_TAB, true, false)),
            eat(Some(Command::Open {
                back: false,
                same_app: false
            }))
        );
        s.nothing_there();
        assert_eq!(s.feed(flags(false)), PASS);
    }
}
