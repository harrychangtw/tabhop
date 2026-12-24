//! The keyboard event tap that takes over Cmd+Tab and Cmd+backtick. It lives in this process only, so when
//! Tabhop quits or crashes the system's own shortcuts work again with nothing to undo.
#![allow(non_upper_case_globals)]

use crate::ffi::*;
use crate::keys::{Command, Input, Switch};
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::time::Instant;

/// Receives each command with the moment its key event reached the tap.
pub type Sink = fn(Command, Instant);

static SINK: OnceLock<Sink> = OnceLock::new();
static TAP: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

thread_local! {
    static SWITCH: RefCell<Switch> = RefCell::new(Switch::default());
}

fn cmd_held(flags: u64) -> bool {
    flags & kCGEventFlagMaskCommand != 0
}

fn input_of(ty: u32, event: CGEventRef) -> Option<Input> {
    let flags = unsafe { CGEventGetFlags(event) };
    let key = || unsafe { CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode) } as u16;
    match ty {
        kCGEventKeyDown => Some(Input::Down {
            key: key(),
            cmd: cmd_held(flags),
            shift: flags & kCGEventFlagMaskShift != 0,
            other: flags & (kCGEventFlagMaskControl | kCGEventFlagMaskAlternate) != 0,
            repeat: unsafe { CGEventGetIntegerValueField(event, kCGKeyboardEventAutorepeat) } != 0,
        }),
        kCGEventKeyUp => Some(Input::Up { key: key() }),
        kCGEventFlagsChanged => Some(Input::Flags {
            cmd: cmd_held(flags),
            key: key(),
        }),
        _ => None,
    }
}

fn feed(input: Input, at: Instant) -> bool {
    let v = SWITCH.with_borrow_mut(|s| s.feed(input));
    if let (Some(c), Some(sink)) = (v.command, SINK.get()) {
        sink(c, at);
    }
    v.swallow
}

extern "C" fn on_event(_: *mut c_void, ty: u32, event: CGEventRef, _: *mut c_void) -> CGEventRef {
    let at = Instant::now();
    if ty == kCGEventTapDisabledByTimeout || ty == kCGEventTapDisabledByUserInput {
        if !unsafe { AXIsProcessTrusted() } {
            // The grant is gone: leave, so the tap goes with the process.
            crate::tabs::release();
            std::process::exit(0);
        }
        let tap = TAP.load(Ordering::SeqCst);
        if !tap.is_null() {
            unsafe { CGEventTapEnable(tap, true) };
        }
        // A Cmd release may have been missed while the tap was off.
        let flags = unsafe { CGEventSourceFlagsState(kCGEventSourceStateCombinedSessionState) };
        feed(
            Input::Flags {
                cmd: cmd_held(flags),
                key: 0,
            },
            at,
        );
        return event;
    }
    match input_of(ty, event) {
        Some(input) if feed(input, at) => std::ptr::null_mut(),
        _ => event,
    }
}

/// Whether the tap is installed.
pub fn running() -> bool {
    !TAP.load(Ordering::SeqCst).is_null()
}

/// Installs the tap on its own thread, so a busy main thread never delays typing.
/// Returns false if macOS refuses it (Accessibility not granted).
pub fn start(sink: Sink) -> bool {
    let _ = SINK.set(sink);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("tabhop-tap".into())
        .spawn(move || unsafe {
            let mask = (1u64 << kCGEventKeyDown)
                | (1u64 << kCGEventKeyUp)
                | (1u64 << kCGEventFlagsChanged);
            let tap = CGEventTapCreate(
                kCGSessionEventTap,
                kCGHeadInsertEventTap,
                kCGEventTapOptionDefault,
                mask,
                on_event,
                std::ptr::null_mut(),
            );
            if tap.is_null() {
                let _ = tx.send(false);
                return;
            }
            TAP.store(tap as *mut c_void, Ordering::SeqCst);
            let src = CFMachPortCreateRunLoopSource(std::ptr::null(), tap, 0);
            CFRunLoopAddSource(CFRunLoopGetCurrent(), src, kCFRunLoopCommonModes);
            CGEventTapEnable(tap, true);
            let _ = tx.send(true);
            CFRunLoopRun();
        })
        .is_ok()
        && rx.recv().unwrap_or(false)
}
