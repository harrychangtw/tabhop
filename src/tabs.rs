//! A browser window's tabs, read through Accessibility. Firefox-family browsers (Zen) show
//! each tab as an `AXRadioButton` inside an `AXTabGroup`; pressing one selects that tab.
//! Gecko builds that tree only while a client has set `AXEnhancedUserInterface` on the app,
//! as VoiceOver does, and only for tabs on screen (not a hidden sidebar).

use crate::ax;
use crate::ffi::{Cf, array_items, bool_of, cfarray, cfstr, string_of};
use crate::zen::{Session, State};
use objc2_app_kit::NSRunningApplication;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How deep under the window the walk looks for tab groups.
const MAX_DEPTH: usize = 12;

/// The attribute that makes Gecko build its accessibility tree.
const ENHANCED_UI: &str = "AXEnhancedUserInterface";

/// Longest to wait for the tree after switching it on.
pub const BUILD_WAIT: Duration = Duration::from_millis(500);

/// Pause between tries while the tree is being built.
const RETRY_PAUSE: Duration = Duration::from_millis(5);

/// An app whose tree Tabhop switched on.
struct Held {
    pid: i32,
    /// `FullTree`s holding it.
    count: usize,
    /// Nodes under the window first read, from before the tree was switched on.
    before: usize,
}

/// Apps whose tree Tabhop switched on. Shared, so two holders of one app never clear it
/// under each other, and `release` can clear it on exit. AX calls on these apps are made
/// under the lock, each bounded by `ax::TIMEOUT_S`.
static HELD: Mutex<Vec<Held>> = Mutex::new(Vec::new());

/// An app's full accessibility tree, kept on for as long as this lives. Left as it was if
/// the app (or another client) already had it on: leaving it on slows window animations.
pub struct FullTree {
    pid: i32,
    app: Cf,
    /// Holds a count in `HELD`, with the walk's node count from before it was switched on.
    before: Option<usize>,
    /// This call switched it on, so the browser may still be building the tree.
    fresh: bool,
}

impl FullTree {
    /// Switches the tree on, unless it is on already. `before` walks the window and counts
    /// its nodes; it is called only just before switching on, as the baseline that shows
    /// when the tree has been built.
    pub fn on(pid: i32, before: impl FnOnce() -> usize) -> FullTree {
        let app = ax::app_element(pid);
        let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = held.iter_mut().find(|h| h.pid == pid) {
            h.count += 1;
            return FullTree {
                pid,
                app,
                before: Some(h.before),
                fresh: false,
            };
        }
        // Only a clear "off" is switched on: a failed read may hide another client's setting.
        let fresh = enhanced_ui(&app) == Some(false);
        let mut base = None;
        if fresh {
            let n = before();
            // Gecko returns an error here yet applies the value.
            ax::set_bool(&app, ENHANCED_UI, true);
            held.push(Held {
                pid,
                count: 1,
                before: n,
            });
            base = Some(n);
        }
        FullTree {
            pid,
            app,
            before: base,
            fresh,
        }
    }

    /// Whether this switched the tree on.
    pub fn switched_on(&self) -> bool {
        self.fresh
    }

    /// The baseline node count if Tabhop switched the tree on, here or in another holder, so
    /// the browser may still be building it; `None` if it was on already.
    pub fn building_from(&self) -> Option<usize> {
        self.before
    }
}

impl Drop for FullTree {
    fn drop(&mut self) {
        if self.before.is_none() {
            return;
        }
        let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
        let Some(i) = held.iter().position(|h| h.pid == self.pid) else {
            return;
        };
        held[i].count -= 1;
        if held[i].count == 0 {
            held.remove(i);
            // Under the lock, so a new holder never sees the tree on just before this
            // switches it off.
            switch_off(&self.app);
        }
    }
}

/// Longest `release` waits for a holder that is mid-call.
const RELEASE_WAIT: Duration = Duration::from_secs(2);

/// Switches off every tree Tabhop switched on. For exits that skip destructors: Quit,
/// SIGINT, SIGTERM and a revoked grant (where macOS may refuse the call). Gives up after
/// `RELEASE_WAIT` if a holder is stuck on a hung app, so the exit is never held up long.
pub fn release() {
    let start = Instant::now();
    let mut held = loop {
        match HELD.try_lock() {
            Ok(h) => break h,
            Err(std::sync::TryLockError::Poisoned(e)) => break e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) if start.elapsed() < RELEASE_WAIT => {
                std::thread::sleep(RETRY_PAUSE)
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                eprintln!("tabhop: an app's accessibility tree may be left on");
                return;
            }
        }
    };
    for h in held.drain(..) {
        switch_off(&ax::app_element(h.pid));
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
    eprintln!("tabhop: could not switch the app's accessibility tree back off");
}

/// The app's `AXEnhancedUserInterface`, `None` if it could not be read.
fn enhanced_ui(app: &Cf) -> Option<bool> {
    ax::attr(app, ENHANCED_UI).and_then(|v| bool_of(v.0))
}

/// Whether the app is a Zen browser, the one browser whose tabs Tabhop reads.
pub fn is_zen(pid: i32) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|a| a.bundleIdentifier())
        .is_some_and(|id| id.to_string().starts_with("app.zen-browser."))
}

/// A read of a window's tabs.
pub struct Read<N> {
    pub found: Found<N>,
    /// Walks made, the one before the tree was switched on included when there was one.
    pub walks: usize,
    /// The tree was built when the last walk ran, so no tabs means none are shown (Zen's
    /// compact mode hides the sidebar, and with it every tab).
    pub built: bool,
}

/// Switches `pid`'s tree on and reads the tabs under its window `win`. The tree stays on
/// while the returned `FullTree` lives, so the tabs can still be pressed.
pub fn open(pid: i32, win: &Cf) -> (FullTree, Read<Cf>) {
    let walk = |from: Option<&Cf>| find_tabs(from.unwrap_or(win).clone());
    let tree = FullTree::on(pid, || walk(None).visited);
    let read = match tree.building_from() {
        Some(before) => {
            let mut read = settle(walk, before, BUILD_WAIT, RETRY_PAUSE, STEADY);
            // `settle` counts the walk before; a shared tree had none here.
            read.walks -= usize::from(!tree.switched_on());
            read
        }
        None => {
            // On already, so built: one walk is the answer.
            let found = walk(None);
            let built = !found.tabs.is_empty() || found.groups > 0;
            Read {
                found,
                walks: 1,
                built,
            }
        }
    };
    (tree, read)
}

/// How long a tree without tabs must keep its node count before it counts as built: Gecko
/// builds it in steps, and may pause between them.
const STEADY: Duration = Duration::from_millis(50);

/// Walks a tree that may still be building until it is built, or `wait` has passed.
/// `before` is the node count from before it was switched on. Tabs count once two walks in
/// a row find as many, as a partly built tree may show only some; a walk finding none after
/// one that found some is ignored. With no tabs, or a partial tab group, the tree is built once it is larger than
/// `before` and its node count holds for `steady`.
fn settle<N>(
    mut walk: impl FnMut(Option<&N>) -> Found<N>,
    before: usize,
    wait: Duration,
    pause: Duration,
    steady: Duration,
) -> Read<N> {
    let start = Instant::now();
    let mut walks = 1;
    let mut tabs: Option<Found<N>> = None;
    let mut same_since: Option<(usize, Instant)> = None;
    // A walk that found tabs is checked once from its tab group down, the only part that can
    // still change, and without a pause: the walk before took longer than one. If that check
    // disagrees (the group may be stale, or not hold every tab), later walks start from the
    // window again, with a pause.
    let mut check_group = true;
    loop {
        let group = tabs
            .as_ref()
            .filter(|_| check_group)
            .and_then(|t| t.group.as_ref());
        let from_group = group.is_some();
        let found = walk(group);
        walks += 1;
        if from_group {
            check_group = false;
        }
        let out_of_time = start.elapsed() + pause >= wait;
        if !found.tabs.is_empty() && !found.partial {
            let agrees = tabs.as_ref().map(|t| t.tabs.len()) == Some(found.tabs.len());
            if agrees || out_of_time {
                return Read {
                    found,
                    walks,
                    built: true,
                };
            }
            tabs = Some(found);
        } else if tabs.is_none() {
            let held = match same_since {
                Some((n, since)) if n == found.visited => since.elapsed() >= steady,
                _ => {
                    same_since = (found.visited > before).then(|| (found.visited, Instant::now()));
                    false
                }
            };
            if held || out_of_time {
                return Read {
                    found,
                    walks,
                    built: held,
                };
            }
        }
        if out_of_time {
            // Here only after a walk with no tabs that followed one with some.
            if let Some(found) = tabs {
                return Read {
                    found,
                    walks,
                    built: true,
                };
            }
        }
        let group_next = check_group && tabs.as_ref().is_some_and(|t| t.group.is_some());
        if !group_next {
            std::thread::sleep(pause);
        }
    }
}

/// The tree the walk needs: a node's role and its children. Lets the walk be tested.
pub trait Node: Sized {
    fn role(&self) -> Option<String>;
    fn children(&self) -> Vec<Self>;
    /// Both at once, which for AX is one round trip instead of two.
    fn role_and_children(&self) -> (Option<String>, Vec<Self>) {
        (self.role(), self.children())
    }
    /// The DOM id Gecko gives the node.
    fn id(&self) -> Option<String>;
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

    fn id(&self) -> Option<String> {
        ax::attr_string(self, "AXDOMIdentifier")
    }

    fn role_and_children(&self) -> (Option<String>, Vec<Cf>) {
        static NAMES: OnceLock<Cf> = OnceLock::new();
        let names = NAMES.get_or_init(|| cfarray(&[&cfstr("AXRole"), &cfstr("AXChildren")]));
        let Some(values) = ax::attrs(self, names) else {
            return (None, Vec::new());
        };
        let values = array_items(values.0);
        let role = values.first().and_then(|&v| string_of(v));
        let children = values
            .get(1)
            .map(|&v| array_items(v).into_iter().map(Cf::retain).collect())
            .unwrap_or_default();
        (role, children)
    }
}

/// The DOM id of Zen's essentials, the pinned icons above every workspace.
const ESSENTIALS: &str = "zen-essentials";

/// A tab a walk found.
#[derive(Clone, Debug, PartialEq)]
pub struct Item<N> {
    pub node: N,
    /// One of Zen's essentials.
    pub essential: bool,
}

/// What a walk found and what it cost.
pub struct Found<N> {
    /// Tabs in tree order, which is the order the browser shows them in.
    pub tabs: Vec<Item<N>>,
    /// Nodes whose role was read.
    pub visited: usize,
    /// Tab groups seen.
    pub groups: usize,
    /// The outermost tab group holding every tab found, where a walk to check this one can
    /// start. `None` when no group, or more than one, holds them.
    pub group: Option<N>,
    /// The essentials are all a tab group has: Zen always has more beside them, so the tree
    /// is still being built.
    pub partial: bool,
}

/// Finds the tabs under `root`: every `AXRadioButton` inside an `AXTabGroup`, depth first
/// down to `MAX_DEPTH`. Zen nests them in groups (essentials, then the workspace's tabs).
/// Never descends into web content (`AXWebArea`), the costly part of a browser's tree, or
/// into a tab. Only the groups right under a tab group have their id read, to know the
/// essentials.
pub fn find_tabs<N: Node>(root: N) -> Found<N> {
    let mut found = Found {
        tabs: Vec::new(),
        visited: 0,
        groups: 0,
        group: None,
        partial: false,
    };
    walk(root, 0, Place::default(), &mut found);
    found
}

fn is_tab(node: &impl Node) -> bool {
    node.role().as_deref() == Some("AXRadioButton")
}

/// Where in the tree a node is.
#[derive(Clone, Copy, Default)]
struct Place {
    /// Under a tab group.
    in_group: bool,
    /// A tab group's direct child.
    top: bool,
    /// Under Zen's essentials.
    essential: bool,
}

fn walk<N: Node>(node: N, depth: usize, at: Place, found: &mut Found<N>) {
    found.visited += 1;
    let (role, children) = if depth < MAX_DEPTH {
        node.role_and_children()
    } else {
        (node.role(), Vec::new())
    };
    let is_group = role.as_deref() == Some("AXTabGroup");
    let essential = match role.as_deref() {
        Some("AXWebArea") => return,
        Some("AXRadioButton") if at.in_group => {
            found.tabs.push(Item {
                node,
                essential: at.essential,
            });
            return;
        }
        Some("AXGroup") if at.top => node.id().as_deref() == Some(ESSENTIALS),
        _ => at.essential,
    };
    found.groups += usize::from(is_group);
    let below = Place {
        in_group: at.in_group || is_group,
        top: is_group,
        essential,
    };
    let before = found.tabs.len();
    let alone = is_group && children.len() == 1;
    if essential && !at.essential && children.first().is_some_and(is_tab) {
        // The essentials are tabs side by side: one look tells, where a walk would ask the
        // browser about each, and most are not open.
        found.visited += 1;
        let tabs = children.into_iter().map(|node| Item { node, essential });
        found.tabs.extend(tabs);
        return;
    }
    for child in children {
        walk(child, depth + 1, below, found);
    }
    // Every tab is inside some outermost group, so one that adds tabs holds them all only
    // if none were found before it; a later one adding more splits them.
    found.partial |=
        alone && found.tabs.len() > before && found.tabs[before..].iter().all(|t| t.essential);
    if is_group && !at.in_group && found.tabs.len() > before {
        found.group = (before == 0).then_some(node);
    }
}

/// The tab at 1-based position `n`, as `tabhop tabs` numbers them.
pub fn nth<N>(tabs: Vec<N>, n: usize) -> Option<N> {
    tabs.into_iter().nth(n.checked_sub(1)?)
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
    /// Zen's id for the tab (`zenSyncId` in its session file), empty if unknown.
    pub id: String,
    pub title: String,
    pub shown: bool,
    /// One of Zen's essentials.
    pub essential: bool,
}

impl Tab {
    /// Reads a tab found under one of `pid`'s windows, in one round trip.
    fn read(pid: i32, item: Item<Cf>) -> Tab {
        static NAMES: OnceLock<Cf> = OnceLock::new();
        let names = NAMES.get_or_init(|| {
            let names = ["AXDOMIdentifier", "AXTitle", "AXValue", "AXSelected"].map(cfstr);
            cfarray(&names.each_ref())
        });
        let values = ax::attrs(&item.node, names);
        let values = values.as_ref().map_or(Vec::new(), |v| array_items(v.0));
        let text = |i: usize| values.get(i).and_then(|&v| string_of(v));
        let on = |i: usize| values.get(i).is_some_and(|&v| bool_of(v) == Some(true));
        Tab {
            pid,
            id: text(0).unwrap_or_default(),
            title: text(1).unwrap_or_default(),
            shown: on(2) || on(3),
            essential: item.essential,
            el: item.node,
        }
    }
}

/// The tabs to list of those `found` under one of `pid`'s windows: like Zen's own Ctrl+Tab
/// panel, last used first, and essentials and other pinned tabs only while they are open.
pub fn list(pid: i32, found: Vec<Item<Cf>>, session: Option<&Session>) -> Vec<Tab> {
    let tabs = found.into_iter().map(|item| {
        let tab = Tab::read(pid, item);
        let state = session.map(|s| s.state(&tab.id)).unwrap_or_default();
        (tab, state)
    });
    pick(tabs, |t| (t.shown, t.essential))
}

/// Leaves out the essentials and pinned tabs that are not open and puts the rest in order of
/// last use. `is` says whether a tab is shown and whether it is an essential. The shown tab
/// always stays and comes first, then any the session file does not have yet (just opened),
/// in the browser's order.
fn pick<T>(tabs: impl Iterator<Item = (T, State)>, is: impl Fn(&T) -> (bool, bool)) -> Vec<T> {
    let mut out: Vec<(T, f64)> = tabs
        .filter_map(|(tab, state)| {
            let (shown, essential) = is(&tab);
            let open = shown || state.loaded || !(essential || state.pinned);
            let used = if shown {
                f64::INFINITY
            } else {
                state.used.unwrap_or(f64::MAX)
            };
            open.then_some((tab, used))
        })
        .collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1));
    out.into_iter().map(|(tab, _)| tab).collect()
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

/// How deep under a tab to look for its close button.
const CLOSE_DEPTH: usize = 3;

/// The close button under a tab: Gecko gives it the class `tab-close-button`.
fn close_button(node: &Cf, depth: usize) -> Option<Cf> {
    for child in node.children() {
        let classes = ax::attr(&child, "AXDOMClassList")
            .map(|arr| {
                array_items(arr.0)
                    .into_iter()
                    .filter_map(string_of)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if classes.iter().any(|c| c == "tab-close-button") {
            return Some(child);
        }
        if depth > 1
            && let Some(found) = close_button(&child, depth - 1)
        {
            return Some(found);
        }
    }
    None
}

/// Closes a tab by pressing its close button. False if it has none or the press failed.
pub fn close(tab: &Cf) -> bool {
    close_button(tab, CLOSE_DEPTH)
        .is_some_and(|b| ax::perform(&b, "AXPress") == crate::ffi::kAXErrorSuccess)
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
        /// A role, or `role#id`.
        fn role(&self) -> Option<String> {
            READS.with(|r| r.set(r.get() + 1));
            Some(self.0.split('#').next().unwrap_or("").into())
        }
        fn children(&self) -> Vec<T> {
            self.1.clone()
        }
        fn id(&self) -> Option<String> {
            self.0.split_once('#').map(|(_, id)| id.into())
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
        let names: Vec<&str> = found.tabs.iter().map(|t| t.node.1[0].0).collect();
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

    fn units(n: usize) -> Vec<Item<()>> {
        let unit = Item {
            node: (),
            essential: false,
        };
        vec![unit; n]
    }

    /// A walk that returns each `(tabs, nodes)` in turn, then the last one again.
    fn walks(results: Vec<(usize, usize)>) -> impl FnMut(Option<&()>) -> Found<()> {
        let mut i = 0;
        move |_| {
            let (tabs, visited) = results[i.min(results.len() - 1)];
            i += 1;
            Found {
                tabs: units(tabs),
                visited,
                groups: usize::from(tabs > 0),
                group: (tabs > 0).then_some(()),
                partial: false,
            }
        }
    }

    fn summary(r: Read<()>) -> (usize, usize, bool) {
        (r.found.tabs.len(), r.walks, r.built)
    }

    const WAIT: Duration = Duration::from_secs(5);

    /// `settle` with no pause and no steady time, so walks are counted exactly.
    fn settle_now(
        walk: impl FnMut(Option<&()>) -> Found<()>,
        before: usize,
        wait: Duration,
    ) -> Read<()> {
        settle(walk, before, wait, Duration::ZERO, Duration::ZERO)
    }

    #[test]
    fn settle_checks_tabs_with_one_more_walk() {
        let r = settle_now(walks(vec![(9, 93)]), 6, WAIT);
        // The walk before, the one that found tabs, and the check.
        assert_eq!(summary(r), (9, 3, true));
    }

    #[test]
    fn settle_uses_the_second_walk_when_counts_differ() {
        // The group's check finds 9, then a walk from the window agrees.
        let r = settle_now(walks(vec![(4, 60), (9, 93)]), 6, WAIT);
        assert_eq!(summary(r), (9, 4, true));
    }

    #[test]
    fn settle_waits_for_the_tree_to_be_built() {
        let r = settle_now(walks(vec![(0, 6), (0, 6), (0, 50), (9, 93)]), 6, WAIT);
        assert_eq!(summary(r), (9, 6, true));
    }

    #[test]
    fn settle_calls_a_stable_tree_without_tabs_built() {
        // Compact mode: the tree grows from 6 to 44 nodes and holds there, with no tabs.
        let r = settle_now(walks(vec![(0, 6), (0, 44)]), 6, WAIT);
        assert_eq!(summary(r), (0, 4, true));
    }

    #[test]
    fn settle_gives_up_on_a_tree_never_built() {
        let pause = Duration::from_millis(2);
        let r = settle(
            walks(vec![(0, 6)]),
            6,
            Duration::from_millis(20),
            pause,
            Duration::ZERO,
        );
        let (tabs, walks, built) = summary(r);
        assert_eq!((tabs, built), (0, false));
        assert!((2..=12).contains(&walks), "{walks} walks");
    }

    #[test]
    fn settle_walks_once_with_no_wait() {
        let r = settle_now(walks(vec![(0, 6), (3, 40)]), 6, Duration::ZERO);
        assert_eq!(summary(r), (0, 2, false));
    }

    #[test]
    fn settle_ignores_a_walk_with_no_tabs_after_one_with_some() {
        let r = settle_now(walks(vec![(5, 80), (0, 40), (5, 80)]), 6, WAIT);
        assert_eq!(summary(r), (5, 4, true));
    }

    #[test]
    fn settle_keeps_the_last_tabs_when_time_runs_out() {
        let flip = vec![(4, 60), (9, 93), (4, 60), (0, 40)];
        let wait = Duration::from_millis(15);
        let r = settle(
            walks(flip),
            6,
            wait,
            Duration::from_millis(1),
            Duration::ZERO,
        );
        let (tabs, _, built) = summary(r);
        assert!(built);
        assert!(tabs == 4 || tabs == 9, "{tabs} tabs");
    }

    #[test]
    fn settle_waits_for_a_tree_without_tabs_to_hold_steady() {
        let start = Instant::now();
        let steady = Duration::from_millis(20);
        let r = settle(
            walks(vec![(0, 6), (0, 44)]),
            6,
            WAIT,
            Duration::from_millis(1),
            steady,
        );
        assert_eq!((r.found.tabs.len(), r.built), (0, true));
        assert!(start.elapsed() >= steady);
    }

    #[test]
    fn settle_does_not_take_a_pause_in_the_build_for_compact_mode() {
        // The chrome is built and holds at 44 nodes for less than `steady`, then the sidebar.
        let mut seq = vec![(0, 6)];
        seq.extend(std::iter::repeat_n((0, 44), 5));
        seq.push((9, 93));
        let steady = Duration::from_millis(50);
        let r = settle(walks(seq), 6, WAIT, Duration::from_millis(1), steady);
        assert_eq!((r.found.tabs.len(), r.built), (9, true));
    }

    #[test]
    fn marks_the_tabs_of_the_essentials_group_only() {
        let tree = T(
            "AXTabGroup",
            vec![
                T("AXGroup#zen-essentials", vec![tab("e1"), tab("e2")]),
                T(
                    "AXGroup#zen-tabs-wrapper",
                    vec![tab("1"), T("AXGroup#zen-essentials", vec![tab("2")])],
                ),
            ],
        );
        let found = find_tabs(tree);
        let names: Vec<&str> = found.tabs.iter().map(|t| t.node.1[0].0).collect();
        assert_eq!(names, ["e1", "e2", "1", "2"]);
        // A group named so deeper down is not Zen's essentials.
        let essential: Vec<bool> = found.tabs.iter().map(|t| t.essential).collect();
        assert_eq!(essential, [true, true, false, false]);
    }

    /// A tab: its name, whether it is shown, whether it is an essential.
    type Named = (&'static str, bool, bool);

    fn state(loaded: bool, pinned: bool, used: Option<f64>) -> State {
        State {
            loaded,
            pinned,
            used,
        }
    }

    fn picked(tabs: Vec<(Named, State)>) -> Vec<&'static str> {
        let picked = pick(tabs.into_iter(), |t| (t.1, t.2));
        picked.into_iter().map(|t| t.0).collect()
    }

    #[test]
    fn settle_waits_for_more_than_the_essentials() {
        let essentials = T("AXGroup#zen-essentials", vec![tab("e1"), tab("e2")]);
        let half = T("AXTabGroup", vec![essentials.clone()]);
        let rest = T("AXGroup#zen-tabs-wrapper", vec![tab("1")]);
        let whole = T("AXTabGroup", vec![essentials.clone(), rest]);
        let empty = T(
            "AXTabGroup",
            vec![essentials, T("AXGroup#zen-tabs-wrapper", vec![])],
        );
        assert!(find_tabs(half.clone()).partial);
        assert!(!find_tabs(whole.clone()).partial && !find_tabs(empty).partial);
        let mut left = 3;
        let walk = |_: Option<&T>| {
            left -= 1;
            find_tabs(if left > 0 {
                half.clone()
            } else {
                whole.clone()
            })
        };
        let r = settle(walk, 1, WAIT, Duration::ZERO, WAIT);
        assert_eq!((r.found.tabs.len(), r.built), (3, true));
    }

    #[test]
    fn essentials_cost_one_look_however_many() {
        let essentials = (0..9).map(|_| tab("e")).collect();
        let tree = T(
            "AXTabGroup",
            vec![T("AXGroup#zen-essentials", essentials), tab("1")],
        );
        READS.with(|r| r.set(0));
        let found = find_tabs(tree);
        // The tab group, the essentials, the first of them, and the other tab.
        assert_eq!((found.tabs.len(), READS.with(Cell::get)), (10, 4));
        // Nested deeper, they are still found.
        let nested = T("AXGroup", vec![tab("e1"), tab("e2")]);
        let tree = T(
            "AXTabGroup",
            vec![T("AXGroup#zen-essentials", vec![nested])],
        );
        let found = find_tabs(tree);
        assert!(found.tabs.len() == 2 && found.tabs.iter().all(|t| t.essential));
    }

    #[test]
    fn essentials_and_pinned_tabs_are_listed_only_while_open() {
        let tabs = vec![
            (("essential", false, true), state(true, true, Some(3.0))),
            // Used since, then unloaded: last use alone would list it.
            (("unloaded", false, true), state(false, true, Some(5.0))),
            (("not in the file", false, true), State::default()),
            (("regular", true, false), state(true, false, Some(4.0))),
            (("pin", false, false), state(true, true, Some(2.0))),
            (
                ("unloaded pin", false, false),
                state(false, true, Some(6.0)),
            ),
            // Not pinned, so it is only in the sidebar because it is open.
            (("restored", false, false), state(false, false, Some(1.0))),
        ];
        assert_eq!(picked(tabs), ["regular", "essential", "pin", "restored"]);
        // The shown tab is open, whatever the file says.
        let tabs = vec![(("shown", true, true), state(false, true, None))];
        assert_eq!(picked(tabs), ["shown"]);
    }

    #[test]
    fn tabs_are_in_order_of_last_use() {
        let tabs = vec![
            (("old", false, false), state(true, false, Some(1.0))),
            (("just opened", false, false), State::default()),
            (("recent", false, false), state(true, false, Some(9.0))),
            // The file is some seconds behind.
            (("shown", true, false), state(true, false, Some(5.0))),
        ];
        assert_eq!(picked(tabs), ["shown", "just opened", "recent", "old"]);
    }

    #[test]
    fn tabs_keep_the_browsers_order_without_a_session_file() {
        let tabs = ["a", "b", "c"].map(|t| ((t, false, false), State::default()));
        assert_eq!(picked(tabs.into()), ["a", "b", "c"]);
    }

    #[test]
    fn settle_checks_from_the_tab_group_found() {
        let mut from = Vec::new();
        let walk = |g: Option<&()>| {
            from.push(g.is_some());
            Found {
                tabs: units(3),
                visited: 50,
                groups: 1,
                group: Some(()),
                partial: false,
            }
        };
        let r = settle(walk, 6, WAIT, Duration::from_secs(1), Duration::ZERO);
        assert_eq!(r.found.tabs.len(), 3);
        assert_eq!(from, [false, true]);
    }

    #[test]
    fn settle_checks_from_the_window_after_the_group_disagrees() {
        let mut from = Vec::new();
        let walk = |g: Option<&()>| {
            from.push(g.is_some());
            // The group's check finds nothing, as from a stale or empty group.
            let tabs = if g.is_some() { 0 } else { 9 };
            Found {
                tabs: units(tabs),
                visited: 50,
                groups: 1,
                group: Some(()),
                partial: false,
            }
        };
        let r = settle(walk, 6, WAIT, Duration::from_millis(1), Duration::ZERO);
        assert_eq!(r.found.tabs.len(), 9);
        assert_eq!(from, [false, true, false]);
    }

    #[test]
    fn keeps_the_tab_group_holding_the_tabs() {
        // An empty group first, and one nested inside the group with the tabs.
        let tree = T(
            "AXWindow",
            vec![
                T("AXTabGroup", vec![]),
                T(
                    "AXTabGroup#outer",
                    vec![tab("a"), T("AXTabGroup", vec![tab("b")])],
                ),
            ],
        );
        let found = find_tabs(tree);
        assert_eq!((found.groups, found.tabs.len()), (3, 2));
        let group = found.group.expect("a group");
        assert_eq!(group.0, "AXTabGroup#outer");
        // Walked from the group, it finds the same tabs.
        assert_eq!(find_tabs(group).tabs.len(), 2);
    }

    #[test]
    fn has_no_tab_group_to_walk_from_when_tabs_are_split() {
        let tree = T(
            "AXWindow",
            vec![
                T("AXTabGroup", vec![tab("a")]),
                T("AXTabGroup", vec![tab("b")]),
            ],
        );
        let found = find_tabs(tree);
        assert_eq!(found.tabs.len(), 2);
        assert!(found.group.is_none());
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
