//! Tabhop: a light Cmd+Tab window switcher for macOS.

mod app;
mod ax;
mod direct;
mod ffi;
mod images;
mod keys;
mod landing;
mod menu;
mod model;
mod mozlz4;
mod mru;
mod observe;
mod panel;
mod server;
mod swipe;
mod tabs;
mod tap;
mod thumbs;
mod windows;
mod zen;

use std::collections::{HashMap, HashSet};

const USAGE: &str = "usage: tabhop [list [--titles] | focus WID [--plain] | space-jump N | tabs WID [--titles] | tab WID N | bench [N] | dummies N]";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    ax::set_global_timeout();
    if args.is_empty() {
        app::run();
        return;
    }
    if !ax::trusted() {
        eprintln!("tabhop: Accessibility is not granted");
        ax::prompt_for_trust();
        std::process::exit(2);
    }
    match args.as_slice() {
        ["list"] => list(false),
        ["list", "--titles"] => list(true),
        ["focus", wid] => focus(wid.parse().unwrap_or(0), true),
        ["focus", wid, "--plain"] => focus(wid.parse().unwrap_or(0), false),
        ["space-jump", n] => space_jump(n.parse().unwrap_or(0)),
        ["tabs", wid] => list_tabs(wid.parse().unwrap_or(0), false),
        ["tabs", wid, "--titles"] => list_tabs(wid.parse().unwrap_or(0), true),
        ["tab", wid, n] => switch_tab(wid.parse().unwrap_or(0), n.parse().unwrap_or(0)),
        ["bench"] => app::bench(10),
        ["bench", n] => app::bench(n.parse().unwrap_or(10)),
        ["dummies", n] => dummies(n.parse().unwrap_or(0)),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(64);
        }
    }
}

/// Prints every window on every Space. Titles show as their length unless `titles`.
fn list(titles: bool) {
    let t = std::time::Instant::now();
    let apps = windows::regular_apps();
    let (wins, _) = windows::all_windows(&apps);
    let took = t.elapsed();
    let names: HashMap<i32, &str> = apps.iter().map(|a| (a.pid, a.name.as_str())).collect();
    let spaces = server::spaces();
    for w in &wins {
        let sp: Vec<String> = server::spaces_of(w.wid)
            .iter()
            .map(|id| match spaces.get(id) {
                Some(s) => format!("{}{}", s.number, if s.current { "*" } else { "" }),
                None => "?".into(),
            })
            .collect();
        let title = if titles {
            printable(&w.title)
        } else {
            format!("<{} chars>", w.title.chars().count())
        };
        println!(
            "{:>7} {:>6} space={:<4} {}{}{} | {}",
            w.wid,
            w.pid,
            if sp.is_empty() {
                "-".into()
            } else {
                sp.join(",")
            },
            if w.minimized { "[min] " } else { "" },
            if w.fullscreen { "[full] " } else { "" },
            names.get(&w.pid).unwrap_or(&"?"),
            title
        );
    }
    println!(
        "{} windows in {:.1} ms",
        wins.len(),
        took.as_secs_f64() * 1e3
    );
}

/// Brings window `wid` forward, wherever it is, and times the Space change if there is one.
/// `instant` swipes to its Space first; without it macOS slides there.
fn focus(wid: u32, instant: bool) {
    let apps = windows::regular_apps();
    let (wins, _) = windows::all_windows(&apps);
    match wins.iter().find(|w| w.wid == wid) {
        Some(w) => {
            // As the switcher does: swipe, wait for the Space, then bring the window forward.
            let mut swiped = false;
            let took = time_space_change(windows::space_of(w), || {
                swiped = instant && windows::swipe_to_space(w).is_some();
                if !swiped {
                    windows::focus(w);
                }
            });
            if swiped {
                windows::focus(w);
            }
            println!("focused {wid}; {}", space_change(took));
        }
        None => {
            eprintln!("tabhop: no window {wid}");
            std::process::exit(1);
        }
    }
}

/// Moves to Space `n` (numbered as `list` shows) by swipes and times it.
fn space_jump(n: usize) {
    let Some(sp) = server::spaces().into_values().find(|s| s.number == n) else {
        eprintln!("tabhop: no Space {n}");
        std::process::exit(1);
    };
    let mut posted = false;
    let took = time_space_change(Some(sp.id), || posted = swipe::to_space(sp.id).is_some());
    if !posted {
        eprintln!("tabhop: no swipe posted (Space {n} is current, or more than one display)");
        std::process::exit(1);
    }
    println!("space-jump {n}; {}", space_change(took));
}

/// Longest wait for the Space change notification.
const SPACE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Runs `f`, then the run loop until macOS posts that the active Space changed with `target`
/// current, or `SPACE_TIMEOUT` passes. The time from the start of `f` to that notification;
/// `None` without waiting if `target` is unknown or already current.
fn time_space_change(target: Option<i64>, f: impl FnOnce()) -> Option<std::time::Duration> {
    use objc2_app_kit::{
        NSApplication, NSEventMask, NSWorkspace, NSWorkspaceActiveSpaceDidChangeNotification,
    };
    use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSNotification, NSOperationQueue};
    use std::cell::Cell;
    use std::rc::Rc;
    let Some(target) = target.filter(|&t| !server::is_current(t)) else {
        f();
        return None;
    };
    let seen: Rc<Cell<Option<std::time::Instant>>> = Rc::default();
    let s = seen.clone();
    let block = block2::RcBlock::new(move |_: std::ptr::NonNull<NSNotification>| {
        if s.get().is_none() && server::is_current(target) {
            s.set(Some(std::time::Instant::now()));
        }
    });
    // Workspace notifications arrive as window-server events, so they need an NSApplication
    // whose events are pumped.
    let mtm = objc2::MainThreadMarker::new().expect("main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.finishLaunching();
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    let token = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceActiveSpaceDidChangeNotification),
            None,
            Some(&NSOperationQueue::mainQueue()),
            &block,
        )
    };
    let t = std::time::Instant::now();
    f();
    while seen.get().is_none() && t.elapsed() < SPACE_TIMEOUT {
        let until = NSDate::dateWithTimeIntervalSinceNow(0.05);
        let ev = unsafe {
            app.nextEventMatchingMask_untilDate_inMode_dequeue(
                NSEventMask::Any,
                Some(&until),
                NSDefaultRunLoopMode,
                true,
            )
        };
        if let Some(ev) = ev {
            app.sendEvent(&ev);
        }
    }
    unsafe { center.removeObserver((*token).as_ref()) };
    seen.get().map(|at| at - t)
}

fn space_change(took: Option<std::time::Duration>) -> String {
    match took {
        Some(d) => format!("space changed after {:.1} ms", d.as_secs_f64() * 1e3),
        None => format!(
            "no space change seen (within {} s)",
            SPACE_TIMEOUT.as_secs()
        ),
    }
}

/// Opens `n` plain windows behind every other window and waits until killed, so `bench` can
/// list a known number of windows without opening apps. A separate, regular process:
/// Tabhop never lists its own windows.
fn dummies(n: usize) {
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSWindow,
        NSWindowStyleMask,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
    let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Resizable;
    let keep: Vec<_> = (0..n)
        .map(|i| {
            let at = NSPoint::new(80.0 + 24.0 * i as f64, 80.0 + 24.0 * i as f64);
            let w = unsafe {
                NSWindow::initWithContentRect_styleMask_backing_defer(
                    mtm.alloc(),
                    NSRect::new(at, NSSize::new(1000.0, 640.0)),
                    style,
                    NSBackingStoreType::Buffered,
                    false,
                )
            };
            unsafe { w.setReleasedWhenClosed(false) };
            w.setTitle(&NSString::from_str(&format!("Tabhop bench {}", i + 1)));
            w.orderBack(None);
            w
        })
        .collect();
    app.run();
    drop(keep);
}

/// Prints the tabs of browser window `wid` and how long reading them took. Titles show as
/// their length unless `titles`.
fn list_tabs(wid: u32, titles: bool) {
    let w = window_or_exit(wid);
    let t = std::time::Instant::now();
    let (tree, read) = tabs::open(w.pid, &w.el);
    let walked = t.elapsed();
    let session = zen::session();
    let parsed = t.elapsed();
    let found = read.found;
    let all = found.tabs.len();
    let listed = tabs::list(w.pid, found.tabs, session.as_deref());
    for (i, tab) in listed.iter().enumerate() {
        println!(
            "{:>3} {}{}{}",
            i + 1,
            if tab.shown { "* " } else { "  " },
            if titles {
                printable(&tab.title)
            } else {
                format!("<{} chars>", tab.title.chars().count())
            },
            if tab.essential { " [essential]" } else { "" }
        );
    }
    println!(
        "{} of {all} tabs in {:.1} ms ({} nodes, {} {}; session file {:.1} ms; with titles {:.1} ms)",
        listed.len(),
        walked.as_secs_f64() * 1e3,
        found.visited,
        read.walks,
        if tree.switched_on() {
            "walks, the first before switching the tree on"
        } else {
            "walks, tree already on"
        },
        (parsed - walked).as_secs_f64() * 1e3,
        t.elapsed().as_secs_f64() * 1e3
    );
    if let Some(session) = session {
        let count = |has: &dyn Fn(&str) -> bool| listed.iter().filter(|t| has(&t.id)).count();
        println!(
            "{} with a favicon, {} with an image",
            count(&|id| session.icon(id).is_some()),
            count(&|id| session.thumb(id).is_some())
        );
    }
    if all == 0 && read.built {
        println!("the tree is built but shows no tabs: the sidebar is hidden (compact mode)");
    }
}

/// `s` with control characters escaped, so a page's title cannot drive the terminal.
fn printable(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() {
                c.escape_default().to_string()
            } else {
                c.to_string()
            }
        })
        .collect()
}

/// Shows tab `n` (1-based, as `tabs` numbers them) of window `wid` and brings it forward.
fn switch_tab(wid: u32, n: usize) {
    let w = window_or_exit(wid);
    let pressed = {
        let (_tree, read) = tabs::open(w.pid, &w.el);
        let session = zen::session();
        match tabs::nth(tabs::list(w.pid, read.found.tabs, session.as_deref()), n) {
            Some(tab) if tabs::press(&tab.el) => Ok(()),
            Some(_) => Err(format!("the browser did not show tab {n}")),
            None => Err(format!("window {wid} has no tab {n}")),
        }
    };
    // The tree is switched back off before any exit, which would skip its drop.
    if let Err(e) = pressed {
        eprintln!("tabhop: {e}");
        std::process::exit(1);
    }
    windows::focus(&w);
    println!("showed tab {n} of {wid}");
}

/// Window `wid`, read from its own app only, or exits with an error.
fn window_or_exit(wid: u32) -> windows::Window {
    let found = server::cg_windows()
        .into_iter()
        .find(|w| w.wid == wid)
        .and_then(|cg| {
            windows::app_windows(cg.pid, &HashSet::from([wid]))
                .into_iter()
                .find(|w| w.wid == wid)
        });
    found.unwrap_or_else(|| {
        eprintln!("tabhop: no window {wid}");
        std::process::exit(1);
    })
}

#[cfg(test)]
mod tests {
    use super::printable;

    #[test]
    fn printable_escapes_control_characters_only() {
        assert_eq!(printable("a\u{1b}]0;x\u{7}b"), "a\\u{1b}]0;x\\u{7}b");
        assert_eq!(printable("Tab \"é\" 🙂"), "Tab \"é\" 🙂");
        assert_eq!(printable("a\nb"), "a\\nb");
    }
}
