//! Accessibility helpers: attributes, actions, window ids, and the remote-token sweep that
//! reaches windows on other Spaces.

use crate::ffi::*;
use std::collections::HashSet;
use std::ffi::c_void;
use std::time::{Duration, Instant};

/// How long one AX call may block on an unresponsive app.
pub const TIMEOUT_S: f32 = 0.2;

pub fn trusted() -> bool {
    unsafe { AXIsProcessTrusted() }
}

/// Shows the system prompt that points the user at the Accessibility list.
pub fn prompt_for_trust() {
    unsafe {
        let keys = [kAXTrustedCheckOptionPrompt];
        let vals = [kCFBooleanTrue];
        if let Some(opts) = Cf::new(CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            vals.as_ptr(),
            1,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        )) {
            AXIsProcessTrustedWithOptions(opts.0);
        }
    }
}

/// Sets the default timeout for every AX element in this process, so no call to a hung
/// app blocks for the system's default of about six seconds.
pub fn set_global_timeout() {
    if let Some(sys) = Cf::new(unsafe { AXUIElementCreateSystemWide() }) {
        unsafe { AXUIElementSetMessagingTimeout(sys.0, TIMEOUT_S) };
    }
}

/// The AX element of an app, with the short messaging timeout set.
pub fn app_element(pid: i32) -> Cf {
    let el = Cf(unsafe { AXUIElementCreateApplication(pid) });
    unsafe { AXUIElementSetMessagingTimeout(el.0, TIMEOUT_S) };
    el
}

pub fn attr(el: &Cf, name: &str) -> Option<Cf> {
    let key = cfstr(name);
    let mut out: CFTypeRef = std::ptr::null();
    let err = unsafe { AXUIElementCopyAttributeValue(el.0, key.0, &mut out) };
    if err == kAXErrorSuccess {
        Cf::new(out)
    } else {
        None
    }
}

/// Several attributes in one round trip: a CFArray in the order of `names` (a CFArray of
/// CFStrings), holding an error value for each one missing.
pub fn attrs(el: &Cf, names: &Cf) -> Option<Cf> {
    let mut out: CFTypeRef = std::ptr::null();
    let err = unsafe { AXUIElementCopyMultipleAttributeValues(el.0, names.0, 0, &mut out) };
    if err == kAXErrorSuccess {
        Cf::new(out)
    } else {
        None
    }
}

pub fn attr_string(el: &Cf, name: &str) -> Option<String> {
    attr(el, name).and_then(|v| string_of(v.0))
}

pub fn attr_bool(el: &Cf, name: &str) -> bool {
    attr(el, name).and_then(|v| bool_of(v.0)).unwrap_or(false)
}

pub fn set_bool(el: &Cf, name: &str, value: bool) -> AXError {
    let key = cfstr(name);
    let v = unsafe {
        if value {
            kCFBooleanTrue
        } else {
            kCFBooleanFalse
        }
    };
    unsafe { AXUIElementSetAttributeValue(el.0, key.0, v) }
}

pub fn perform(el: &Cf, action: &str) -> AXError {
    let a = cfstr(action);
    unsafe { AXUIElementPerformAction(el.0, a.0) }
}

/// The CGWindowID of a window element.
pub fn window_id(el: &Cf) -> Option<u32> {
    let mut wid = 0u32;
    let err = unsafe { _AXUIElementGetWindow(el.0, &mut wid) };
    (err == kAXErrorSuccess && wid != 0).then_some(wid)
}

/// The elements of `AXWindows`: windows on the current Space, minimised ones and hidden apps'.
pub fn windows(app: &Cf) -> Vec<Cf> {
    attr(app, "AXWindows")
        .map(|arr| array_items(arr.0).into_iter().map(Cf::retain).collect())
        .unwrap_or_default()
}

/// The app's focused window, if it has one.
pub fn focused_window(pid: i32) -> Option<Cf> {
    attr(&app_element(pid), "AXFocusedWindow")
}

/// Whether a window element is an ordinary document window (not a panel, sheet or popover).
pub fn is_standard(el: &Cf) -> bool {
    attr_string(el, "AXSubrole").as_deref() == Some("AXStandardWindow")
}

/// Element ids probed per app by `token_sweep`.
const SWEEP_IDS: u64 = 1000;

/// Finds the elements of the windows in `wanted` by probing remote tokens
/// `(pid, 0, 'coco', id)`. `AXWindows` omits windows on other Spaces; this finds them.
/// Found ids are removed from `wanted`; the sweep stops when it is empty or after `budget`.
pub fn token_sweep(pid: i32, wanted: &mut HashSet<u32>, budget: Duration) -> Vec<(u32, Cf)> {
    let start = Instant::now();
    let mut found = Vec::new();
    let mut token = [0u8; 20];
    token[0..4].copy_from_slice(&pid.to_ne_bytes());
    token[8..12].copy_from_slice(&0x636f_636fu32.to_ne_bytes());
    for id in 0..SWEEP_IDS {
        if wanted.is_empty() || start.elapsed() > budget {
            break;
        }
        token[12..20].copy_from_slice(&id.to_ne_bytes());
        let Some(data) = Cf::new(unsafe {
            CFDataCreate(std::ptr::null(), token.as_ptr(), token.len() as isize)
        }) else {
            continue;
        };
        let Some(el) = Cf::new(unsafe { _AXUIElementCreateWithRemoteToken(data.0) }) else {
            continue;
        };
        unsafe { AXUIElementSetMessagingTimeout(el.0, TIMEOUT_S) };
        // Children of a window report its id too; only the window itself will do.
        if let Some(wid) = window_id(&el)
            && wanted.contains(&wid)
            && attr_string(&el, "AXRole").as_deref() == Some("AXWindow")
        {
            wanted.remove(&wid);
            found.push((wid, el));
        }
    }
    found
}
