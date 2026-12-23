//! A browser window's tabs, read through Accessibility. Firefox-family browsers (Zen) show
//! each tab as an `AXRadioButton` inside an `AXTabGroup`; pressing one selects that tab.
//! Gecko builds that tree only while a client has set `AXEnhancedUserInterface` on the app,
//! as VoiceOver does, and only for tabs on screen (not a hidden sidebar).

use crate::ax;
use crate::ffi::{Cf, array_items, bool_of};
use std::time::{Duration, Instant};

/// How deep under the window the walk looks for tab groups.
const MAX_DEPTH: usize = 12;

/// The attribute that makes Gecko build its accessibility tree.
const ENHANCED_UI: &str = "AXEnhancedUserInterface";

/// Longest to wait for the tree after switching it on.
pub const BUILD_WAIT: Duration = Duration::from_millis(500);

/// Pause between tries while the tree is being built.
const RETRY_PAUSE: Duration = Duration::from_millis(5);

/// An app's full accessibility tree, switched on for as long as this lives. Left as it was
/// if the app (or another client) already had it on: leaving it on slows window animations.
pub struct FullTree {
    app: Cf,
    switched_on: bool,
}

impl FullTree {
    pub fn on(pid: i32) -> FullTree {
        let app = ax::app_element(pid);
        // Only a clear "off" is switched on: a failed read may hide another client's setting.
        let switched_on = enhanced_ui(&app) == Some(false);
        if switched_on {
            // Gecko returns an error here yet applies the value.
            ax::set_bool(&app, ENHANCED_UI, true);
        }
        FullTree { app, switched_on }
    }

    /// Whether this switched the tree on, so the browser may still be building it.
    pub fn switched_on(&self) -> bool {
        self.switched_on
    }
}

impl Drop for FullTree {
    fn drop(&mut self) {
        if !self.switched_on {
            return;
        }
        // The setter's result says nothing (see `on`), so read the value back.
        for _ in 0..CLEAR_TRIES {
            ax::set_bool(&self.app, ENHANCED_UI, false);
            if enhanced_ui(&self.app) == Some(false) {
                return;
            }
        }
        eprintln!("flit: could not switch the app's accessibility tree back off");
    }
}

/// Times `FullTree` tries to switch the tree back off.
const CLEAR_TRIES: usize = 3;

/// The app's `AXEnhancedUserInterface`, `None` if it could not be read.
fn enhanced_ui(app: &Cf) -> Option<bool> {
    ax::attr(app, ENHANCED_UI).and_then(|v| bool_of(v.0))
}

/// Reads the tabs under `win`, trying again until some are found or `wait` has passed.
/// Returns the last walk and the number of walks.
pub fn read(win: &Cf, wait: Duration) -> (Found<Cf>, usize) {
    retry(|| find_tabs(win.clone()), wait, RETRY_PAUSE)
}

fn retry<N>(
    mut walk: impl FnMut() -> Found<N>,
    wait: Duration,
    pause: Duration,
) -> (Found<N>, usize) {
    let start = Instant::now();
    let mut tries = 1;
    let mut found = walk();
    while found.tabs.is_empty() && start.elapsed() + pause <= wait {
        std::thread::sleep(pause);
        tries += 1;
        found = walk();
    }
    (found, tries)
}

/// The tree the walk needs: a node's role and its children. Lets the walk be tested.
pub trait Node: Sized {
    fn role(&self) -> Option<String>;
    fn children(&self) -> Vec<Self>;
}

impl Node for Cf {
    fn role(&self) -> Option<String> {
        ax::attr_string(self, "AXRole")
    }

    fn children(&self) -> Vec<Cf> {
        ax::attr(self, "AXChildren")
            .map(|arr| array_items(arr.0).into_iter().map(Cf::retain).collect())
            .unwrap_or_default()
    }
}

/// What a walk found and what it cost.
pub struct Found<N> {
    /// Tabs in tree order, which is the order the browser shows them in.
    pub tabs: Vec<N>,
    /// Nodes whose role was read.
    pub visited: usize,
}

/// Finds the tabs under `root`: every `AXRadioButton` inside an `AXTabGroup`, depth first
/// down to `MAX_DEPTH`. Zen nests them in groups (pinned, then the rest). Never descends
/// into web content (`AXWebArea`), the costly part of a browser's tree, or into a tab.
pub fn find_tabs<N: Node>(root: N) -> Found<N> {
    let mut found = Found {
        tabs: Vec::new(),
        visited: 0,
    };
    walk(root, 0, false, &mut found);
    found
}

fn walk<N: Node>(node: N, depth: usize, in_group: bool, found: &mut Found<N>) {
    found.visited += 1;
    let role = node.role();
    let in_group = match role.as_deref() {
        Some("AXWebArea") => return,
        Some("AXRadioButton") if in_group => {
            found.tabs.push(node);
            return;
        }
        Some("AXTabGroup") => true,
        _ => in_group,
    };
    if depth < MAX_DEPTH {
        for child in node.children() {
            walk(child, depth + 1, in_group, found);
        }
    }
}

/// The tab at 1-based position `n`, as `flit tabs` numbers them.
pub fn nth<N>(tabs: Vec<N>, n: usize) -> Option<N> {
    tabs.into_iter().nth(n.checked_sub(1)?)
}

/// A tab's title.
pub fn title(tab: &Cf) -> String {
    ax::attr_string(tab, "AXTitle").unwrap_or_default()
}

/// Whether a tab is the one shown.
pub fn selected(tab: &Cf) -> bool {
    ax::attr_bool(tab, "AXValue") || ax::attr_bool(tab, "AXSelected")
}

/// Longest to wait for a pressed tab to report itself shown.
const SHOW_WAIT: Duration = Duration::from_millis(300);

/// Shows a tab and waits until the browser reports it shown: Gecko carries out a press
/// later, so the tree must stay on until then. False if it refused or never showed it.
pub fn press(tab: &Cf) -> bool {
    if ax::perform(tab, "AXPress") != crate::ffi::kAXErrorSuccess {
        return false;
    }
    let start = Instant::now();
    while !selected(tab) {
        if start.elapsed() >= SHOW_WAIT {
            return false;
        }
        std::thread::sleep(RETRY_PAUSE);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local!(static READS: Cell<usize> = const { Cell::new(0) });

    #[derive(Clone, Debug, PartialEq)]
    struct T(&'static str, Vec<T>);

    fn tab(n: &'static str) -> T {
        T("AXRadioButton", vec![leaf(n)])
    }

    impl Node for T {
        fn role(&self) -> Option<String> {
            READS.with(|r| r.set(r.get() + 1));
            Some(self.0.into())
        }
        fn children(&self) -> Vec<T> {
            self.1.clone()
        }
    }

    fn leaf(role: &'static str) -> T {
        T(role, vec![])
    }

    #[test]
    fn finds_nested_tabs_in_tree_order() {
        let tree = T(
            "AXWindow",
            vec![T(
                "AXTabGroup",
                vec![
                    T("AXGroup", vec![T("AXGroup", vec![tab("1"), tab("2")])]),
                    leaf("AXButton"),
                    T("AXGroup", vec![tab("3")]),
                ],
            )],
        );
        let found = find_tabs(tree);
        let names: Vec<&str> = found.tabs.iter().map(|t| t.1[0].0).collect();
        assert_eq!(names, ["1", "2", "3"]);
    }

    #[test]
    fn skips_web_content_and_radio_buttons_outside_tab_groups() {
        let tree = T(
            "AXWindow",
            vec![
                T(
                    "AXWebArea",
                    vec![T("AXTabGroup", vec![leaf("AXRadioButton")])],
                ),
                leaf("AXRadioButton"),
            ],
        );
        assert!(find_tabs(tree).tabs.is_empty());
    }

    #[test]
    fn counts_every_role_read() {
        READS.with(|r| r.set(0));
        let tree = T(
            "AXWindow",
            vec![T("AXTabGroup", vec![tab("a"), tab("b")]), leaf("AXButton")],
        );
        let found = find_tabs(tree);
        // The window, the group, two tabs (not their text) and the button.
        assert_eq!(found.visited, 5);
        assert_eq!(READS.with(Cell::get), 5);
    }

    #[test]
    fn stops_at_max_depth() {
        // The tab ends up exactly at MAX_DEPTH.
        let mut tree = T("AXTabGroup", vec![leaf("AXRadioButton")]);
        for _ in 1..MAX_DEPTH {
            tree = T("AXGroup", vec![tree]);
        }
        assert_eq!(find_tabs(tree.clone()).tabs.len(), 1);
        assert!(find_tabs(T("AXGroup", vec![tree])).tabs.is_empty());
    }

    fn walks(results: Vec<usize>) -> impl FnMut() -> Found<()> {
        let mut results = results.into_iter();
        move || Found {
            tabs: vec![(); results.next().unwrap_or(0)],
            visited: 1,
        }
    }

    #[test]
    fn retry_stops_at_the_first_walk_with_tabs() {
        let wait = Duration::from_secs(5);
        let (found, tries) = retry(walks(vec![0, 0, 3, 4]), wait, Duration::ZERO);
        assert_eq!((found.tabs.len(), tries), (3, 3));
    }

    #[test]
    fn retry_walks_once_with_no_wait() {
        let (found, tries) = retry(walks(vec![0, 2]), Duration::ZERO, Duration::from_millis(1));
        assert_eq!((found.tabs.len(), tries), (0, 1));
    }

    #[test]
    fn retry_gives_up_after_wait() {
        let pause = Duration::from_millis(2);
        let (found, tries) = retry(walks(vec![]), Duration::from_millis(20), pause);
        assert!(found.tabs.is_empty());
        assert!((2..=11).contains(&tries), "{tries} tries");
    }

    #[test]
    fn nth_is_one_based() {
        let tabs = vec!["a", "b", "c"];
        assert_eq!(nth(tabs.clone(), 1), Some("a"));
        assert_eq!(nth(tabs.clone(), 3), Some("c"));
        assert_eq!(nth(tabs.clone(), 0), None);
        assert_eq!(nth(tabs, 4), None);
    }
}
