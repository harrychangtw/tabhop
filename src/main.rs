//! Flit: a light Cmd+Tab window switcher for macOS.

mod app;
mod ax;
mod ffi;
mod keys;
mod model;
mod mru;
mod observe;
mod panel;
mod server;
mod tap;
mod windows;

use std::collections::HashMap;

const USAGE: &str = "usage: flit [list [--titles] | focus WID]";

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
            w.title.clone()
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
    let apps = windows::regular_apps();
    let (wins, _) = windows::all_windows(&apps);
    match wins.iter().find(|w| w.wid == wid) {
        Some(w) => {
            windows::focus(w);
            println!("focused {wid}");
        }
        None => {
            eprintln!("flit: no window {wid}");
            std::process::exit(1);
        }
    }
}
