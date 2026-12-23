//! A browser window's tabs, read through Accessibility. Firefox-family browsers (Zen) show
//! each tab as an `AXRadioButton` inside an `AXTabGroup`; pressing one selects that tab.
//! Gecko builds that tree only while a client has set `AXEnhancedUserInterface` on the app,
//! as VoiceOver does, and only for tabs on screen (not a hidden sidebar).

use crate::ax;
use crate::ffi::{Cf, array_items, bool_of};
use objc2_app_kit::NSRunningApplication;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How deep under the window the walk looks for tab groups.
const MAX_DEPTH: usize = 12;

/// The attribute that makes Gecko build its accessibility tree.
const ENHANCED_UI: &str = "AXEnhancedUserInterface";

/// Longest to wait for the tree after switching it on.
pub const BUILD_WAIT: Duration = Duration::from_millis(500);

/// Pause between tries while the tree is being built.
const RETRY_PAUSE: Duration = Duration::from_millis(5);

/// Apps whose tree Flit switched on, with how many `FullTree`s hold each. Shared, so two
/// holders of one app never clear it under each other, and `release` can clear it on exit.
static HELD: Mutex<Vec<(i32, usize)>> = Mutex::new(Vec::new());

/// An app's full accessibility tree, kept on for as long as this lives. Left as it was if
/// the app (or another client) already had it on: leaving it on slows window animations.
pub struct FullTree {
    pid: i32,
    app: Cf,
    /// Holds a count in `HELD`.
    held: bool,
    /// This call switched it on, so the browser may still be building the tree.
    fresh: bool,
}

impl FullTree {
    pub fn on(pid: i32) -> FullTree {
        let app = ax::app_element(pid);
        let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = held.iter_mut().find(|(p, _)| *p == pid) {
            entry.1 += 1;
            return FullTree {
                pid,
                app,
                held: true,
                fresh: false,
            };
        }
        // Only a clear "off" is switched on: a failed read may hide another client's setting.
        let fresh = enhanced_ui(&app) == Some(false);
        if fresh {
            // Gecko returns an error here yet applies the value.
            ax::set_bool(&app, ENHANCED_UI, true);
            held.push((pid, 1));
        }
        FullTree {
            pid,
            app,
            held: fresh,
            fresh,
        }
    }

    /// Whether this switched the tree on, so the browser may still be building it.
    pub fn switched_on(&self) -> bool {
        self.fresh
    }
}

impl Drop for FullTree {
    fn drop(&mut self) {
        if !self.held {
            return;
        }
        let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        let Some(i) = held.iter().position(|(p, _)| *p == self.pid) else {
            return;
        };
        held[i].1 -= 1;
        if held[i].1 == 0 {
            held.remove(i);
            switch_off(&self.app);
        }
    }
}

/// Switches off every tree Flit switched on. For exits that skip destructors: Quit,
/// SIGINT, SIGTERM and a revoked grant (where macOS may refuse the call).
pub fn release() {
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    for (pid, _) in held.drain(..) {
        switch_off(&ax::app_element(pid));
    }
}

/// Times `switch_off` tries before giving up.
const CLEAR_TRIES: usize = 3;

/// Clears the attribute, checking by reading it back: the setter's result says nothing.
fn switch_off(app: &Cf) {
    for _ in 0..CLEAR_TRIES {
        ax::set_bool(app, ENHANCED_UI, false);
        if enhanced_ui(app) == Some(false) {
            return;
        }
    }
    eprintln!("flit: could not switch the app's accessibility tree back off");
}

/// The app's `AXEnhancedUserInterface`, `None` if it could not be read.
fn enhanced_ui(app: &Cf) -> Option<bool> {
    ax::attr(app, ENHANCED_UI).and_then(|v| bool_of(v.0))
}

/// Whether the app is a Zen browser, the one browser whose tabs Flit reads.
pub fn is_zen(pid: i32) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|a| a.bundleIdentifier())
        .is_some_and(|id| id.to_string().starts_with("app.zen-browser."))
}

/// A read of a window's tabs.
pub struct Read<N> {
    pub found: Found<N>,
    /// Walks made, the first one before the tree was switched on included.
    pub walks: usize,
    /// The tree was built when the last walk ran, so no tabs means none are shown (Zen's
    /// compact mode hides the sidebar, and with it every tab).
    pub built: bool,
}

/// Switches `pid`'s tree on and reads the tabs under its window `win`. The tree stays on
/// while the returned `FullTree` lives, so the tabs can still be pressed.
pub fn open(pid: i32, win: &Cf) -> (FullTree, Read<Cf>) {
    let walk = || find_tabs(win.clone());
    let before = walk();
    let tree = FullTree::on(pid);
    let read = if tree.switched_on() {
        settle(walk, before.visited, BUILD_WAIT, RETRY_PAUSE)
    } else {
        // Already on: the walk before was a full one.
        let built = !before.tabs.is_empty() || before.groups > 0;
        Read {
            found: before,
            walks: 1,
            built,
        }
    };
    (tree, read)
}

/// Walks a tree just switched on until it is built, or `wait` has passed. `before` is the
/// node count from before it was switched on. Built means tabs found, or a larger tree seen
/// twice in a row with the same count. Tabs found are checked by one more walk, whose
/// result is used if its count differs: the first may have been of a partly built tree.
fn settle<N>(
    mut walk: impl FnMut() -> Found<N>,
    before: usize,
    wait: Duration,
    pause: Duration,
) -> Read<N> {
    let start = Instant::now();
    let mut walks = 1;
    let mut last = None;
    loop {
        let found = walk();
        walks += 1;
        if !found.tabs.is_empty() {
            let again = walk();
            walks += 1;
            let found = if again.tabs.len() != found.tabs.len() {
                again
            } else {
                found
            };
            return Read {
                found,
                walks,
                built: true,
            };
        }
        let built = found.visited > before && last == Some(found.visited);
        if built || start.elapsed() + pause > wait {
            return Read {
                found,
                walks,
                built,
            };
        }
        last = Some(found.visited);
        std::thread::sleep(pause);
    }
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
    /// Tab groups seen.
    pub groups: usize,
}

/// Finds the tabs under `root`: every `AXRadioButton` inside an `AXTabGroup`, depth first
/// down to `MAX_DEPTH`. Zen nests them in groups (pinned, then the rest). Never descends
/// into web content (`AXWebArea`), the costly part of a browser's tree, or into a tab.
pub fn find_tabs<N: Node>(root: N) -> Found<N> {
    let mut found = Found {
        tabs: Vec::new(),
        visited: 0,
        groups: 0,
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
        Some("AXTabGroup") => {
            found.groups += 1;
            true
        }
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

/// One tab, as the switcher lists it.
pub struct Tab {
    /// The browser's pid, for the icon.
    pub pid: i32,
    pub el: Cf,
    pub title: String,
    pub shown: bool,
}

/// The tabs found under one of `pid`'s windows, with their titles.
pub fn list(pid: i32, found: Vec<Cf>) -> Vec<Tab> {
    found
        .into_iter()
        .map(|el| Tab {
            pid,
            title: title(&el),
            shown: selected(&el),
            el,
        })
        .collect()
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

    /// A walk that returns each `(tabs, nodes)` in turn, then the last one again.
    fn walks(results: Vec<(usize, usize)>) -> impl FnMut() -> Found<()> {
        let mut i = 0;
        move || {
            let (tabs, visited) = results[i.min(results.len() - 1)];
            i += 1;
            Found {
                tabs: vec![(); tabs],
                visited,
                groups: usize::from(tabs > 0),
            }
        }
    }

    fn summary(r: Read<()>) -> (usize, usize, bool) {
        (r.found.tabs.len(), r.walks, r.built)
    }

    const WAIT: Duration = Duration::from_secs(5);

    #[test]
    fn settle_checks_tabs_with_one_more_walk() {
        let r = settle(walks(vec![(9, 93)]), 6, WAIT, Duration::ZERO);
        // The walk before, the one that found tabs, and the check.
        assert_eq!(summary(r), (9, 3, true));
    }

    #[test]
    fn settle_uses_the_second_walk_when_counts_differ() {
        let r = settle(walks(vec![(4, 60), (9, 93)]), 6, WAIT, Duration::ZERO);
        assert_eq!(summary(r), (9, 3, true));
    }

    #[test]
    fn settle_waits_for_the_tree_to_be_built() {
        let r = settle(
            walks(vec![(0, 6), (0, 6), (0, 50), (9, 93)]),
            6,
            WAIT,
            Duration::ZERO,
        );
        assert_eq!(summary(r), (9, 6, true));
    }

    #[test]
    fn settle_calls_a_stable_tree_without_tabs_built() {
        // Compact mode: the tree grows from 6 to 44 nodes and holds there, with no tabs.
        let r = settle(walks(vec![(0, 6), (0, 44)]), 6, WAIT, Duration::ZERO);
        assert_eq!(summary(r), (0, 4, true));
    }

    #[test]
    fn settle_gives_up_on_a_tree_never_built() {
        let pause = Duration::from_millis(2);
        let r = settle(walks(vec![(0, 6)]), 6, Duration::from_millis(20), pause);
        let (tabs, walks, built) = summary(r);
        assert_eq!((tabs, built), (0, false));
        assert!((2..=12).contains(&walks), "{walks} walks");
    }

    #[test]
    fn settle_walks_once_with_no_wait() {
        let r = settle(
            walks(vec![(0, 6), (3, 40)]),
            6,
            Duration::ZERO,
            Duration::ZERO,
        );
        assert_eq!(summary(r), (0, 2, false));
    }

    #[test]
    fn walk_counts_tab_groups() {
        let tree = T(
            "AXWindow",
            vec![T("AXTabGroup", vec![]), T("AXTabGroup", vec![tab("a")])],
        );
        let found = find_tabs(tree);
        assert_eq!((found.groups, found.tabs.len()), (2, 1));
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
