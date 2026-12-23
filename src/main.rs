//! Flit: a light Cmd+Tab window switcher for macOS.

mod app;
mod ax;
mod favicons;
mod ffi;
mod keys;
mod model;
mod mru;
mod observe;
mod panel;
mod server;
mod tabs;
mod tap;
mod windows;

use std::collections::{HashMap, HashSet};

const USAGE: &str = "usage: flit [list [--titles] | focus WID | tabs WID [--titles] | tab WID N]";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    ax::set_global_timeout();
    if args.is_empty() {
        app::run();
        return;
    }
    if !ax::trusted() {
        eprintln!("flit: Accessibility is not granted");
        ax::prompt_for_trust();
        std::process::exit(2);
    }
    match args.as_slice() {
        ["list"] => list(false),
        ["list", "--titles"] => list(true),
        ["focus", wid] => focus(wid.parse().unwrap_or(0)),
        ["tabs", wid] => list_tabs(wid.parse().unwrap_or(0), false),
        ["tabs", wid, "--titles"] => list_tabs(wid.parse().unwrap_or(0), true),
        ["tab", wid, n] => switch_tab(wid.parse().unwrap_or(0), n.parse().unwrap_or(0)),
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

/// Brings window `wid` forward, wherever it is.
fn focus(wid: u32) {
    windows::focus(&window_or_exit(wid));
    println!("focused {wid}");
}

/// Prints the tabs of browser window `wid` and how long reading them took. Titles show as
/// their length unless `titles`.
fn list_tabs(wid: u32, titles: bool) {
    let w = window_or_exit(wid);
    let t = std::time::Instant::now();
    let (tree, read) = tabs::open(w.pid, &w.el);
    let walked = t.elapsed();
    let found = read.found;
    for (i, tab) in found.tabs.iter().enumerate() {
        let title = tabs::title(tab);
        println!(
            "{:>3} {}{}",
            i + 1,
            if tabs::selected(tab) { "* " } else { "  " },
            if titles {
                printable(&title)
            } else {
                format!("<{} chars>", title.chars().count())
            }
        );
    }
    println!(
        "{} tabs in {:.1} ms ({} nodes, {} {}; with titles {:.1} ms)",
        found.tabs.len(),
        walked.as_secs_f64() * 1e3,
        found.visited,
        read.walks,
        if tree.switched_on() {
            "walks, the first before switching the tree on"
        } else {
            "walks, tree already on"
        },
        t.elapsed().as_secs_f64() * 1e3
    );
    let ids: Vec<String> = tabs::list(w.pid, found.tabs.clone())
        .into_iter()
        .map(|t| t.id)
        .collect();
    for _ in 0..2 {
        let t = std::time::Instant::now();
        let icons = favicons::for_tabs(&ids);
        println!(
            "{} of {} favicons in {:.1} ms",
            icons.len(),
            ids.len(),
            t.elapsed().as_secs_f64() * 1e3
        );
    }
    if found.tabs.is_empty() && read.built {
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
        match tabs::nth(read.found.tabs, n) {
            Some(tab) if tabs::press(&tab) => Ok(()),
            Some(_) => Err(format!("the browser did not show tab {n}")),
            None => Err(format!("window {wid} has no tab {n}")),
        }
    };
    // The tree is switched back off before any exit, which would skip its drop.
    if let Err(e) = pressed {
        eprintln!("flit: {e}");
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
        eprintln!("flit: no window {wid}");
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
