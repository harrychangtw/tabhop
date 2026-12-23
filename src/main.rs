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
mod thumbs;
mod windows;

use std::collections::HashMap;

const USAGE: &str = "usage: flit [list [--titles] | focus WID | thumbs | bench [N] | dummies N]";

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
        ["thumbs"] => thumbs(),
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

/// Captures every listed window once with each capture call still present, 1, 4 and 8 at a
/// time and all at once, and prints the timings. Never saves an image.
fn thumbs() {
    if !thumbs::granted() {
        eprintln!("flit: Screen Recording is not granted");
        thumbs::request();
        std::process::exit(2);
    }
    let scale = objc2::MainThreadMarker::new()
        .and_then(objc2_app_kit::NSScreen::mainScreen)
        .map_or(2.0, |s| s.backingScaleFactor());
    let apps = windows::regular_apps();
    let (wins, _) = windows::all_windows(&apps);
    let names: HashMap<i32, &str> = apps.iter().map(|a| (a.pid, a.name.as_str())).collect();
    let spaces = server::spaces();
    let wids: Vec<u32> = wins.iter().map(|w| w.wid).collect();
    println!("{} windows, scale {scale}", wids.len());
    let t = std::time::Instant::now();
    let known = thumbs::sck_windows();
    println!(
        "sck shareable content: {} windows in {:.1} ms",
        known.as_ref().map_or(0, |k| k.len()),
        t.elapsed().as_secs_f64() * 1e3
    );
    for backend in thumbs::Backend::ALL {
        if !backend.available() {
            println!("{}: not available", backend.name());
            continue;
        }
        for workers in [1, 4, 8, wids.len()] {
            let shots = thumbs::capture(backend, &wids, scale, workers);
            let mode = format!("workers={workers}");
            for (s, w) in shots.iter().zip(&wins) {
                let sp: Vec<String> = server::spaces_of(w.wid)
                    .iter()
                    .map(|id| match spaces.get(id) {
                        Some(s) => format!("{}{}", s.number, if s.current { "*" } else { "" }),
                        None => "?".into(),
                    })
                    .collect();
                let (pw, ph) = s.pixels();
                println!(
                    "{} {mode} {:>7} space={:<4} min={} hidden_app={} done_ms={:.1} image={} blank={} px={pw}x{ph} | {}",
                    backend.name(),
                    s.wid,
                    if sp.is_empty() {
                        "-".into()
                    } else {
                        sp.join(",")
                    },
                    w.minimized as u8,
                    apps.iter().any(|a| a.pid == w.pid && a.hidden) as u8,
                    s.ms,
                    s.image.is_some() as u8,
                    s.blank() as u8,
                    names.get(&w.pid).unwrap_or(&"?"),
                );
            }
            let done: Vec<f64> = shots.iter().map(|s| s.ms).collect();
            let (_, last) = thumbs::median_max(&done);
            println!(
                "{} {mode} last_done_ms={last:.1} images={}/{} blank={}",
                backend.name(),
                shots.iter().filter(|s| s.image.is_some()).count(),
                shots.len(),
                shots.iter().filter(|s| s.blank()).count(),
            );
        }
    }
}

/// Opens `n` plain windows behind every other window and waits until killed, so `bench` can
/// list a known number of windows without opening apps. A separate, regular process:
/// Flit never lists its own windows.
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
            w.setTitle(&NSString::from_str(&format!("Flit bench {}", i + 1)));
            w.orderBack(None);
            w
        })
        .collect();
    app.run();
    drop(keep);
}
