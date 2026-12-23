//! What the window server knows without any permission: the window list, Spaces, and the
//! private calls that bring a window forward.

use crate::ffi::*;
use std::collections::{HashMap, HashSet};

/// Windows smaller than this on either side are palettes or helpers, never listed.
const MIN_SIDE: f64 = 50.0;

/// One layer-0 window from the CoreGraphics list.
#[derive(Clone, Debug)]
pub struct CgWindow {
    pub wid: u32,
    pub pid: i32,
    pub onscreen: bool,
    /// Size in points.
    pub w: f64,
    pub h: f64,
}

/// All layer-0 windows of reasonable size, front to back, on every Space.
pub fn cg_windows() -> Vec<CgWindow> {
    let Some(list) = Cf::new(unsafe {
        CGWindowListCopyWindowInfo(
            kCGWindowListOptionAll | kCGWindowListExcludeDesktopElements,
            0,
        )
    }) else {
        return Vec::new();
    };
    array_items(list.0)
        .into_iter()
        .filter_map(|d| unsafe {
            if i64_of(CFDictionaryGetValue(d, kCGWindowLayer)) != Some(0) {
                return None;
            }
            let mut b = CGRect::default();
            let bounds = CFDictionaryGetValue(d, kCGWindowBounds);
            if bounds.is_null()
                || !CGRectMakeWithDictionaryRepresentation(bounds, &mut b)
                || b.w < MIN_SIDE
                || b.h < MIN_SIDE
            {
                return None;
            }
            Some(CgWindow {
                wid: i64_of(CFDictionaryGetValue(d, kCGWindowNumber))? as u32,
                pid: i64_of(CFDictionaryGetValue(d, kCGWindowOwnerPID))? as i32,
                onscreen: bool_of(CFDictionaryGetValue(d, kCGWindowIsOnscreen)).unwrap_or(false),
                w: b.w,
                h: b.h,
            })
        })
        .collect()
}

/// A user Space or a fullscreen Space, numbered as Mission Control shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Space {
    pub id: i64,
    /// 1-based position across all displays.
    pub number: usize,
    pub fullscreen: bool,
    pub current: bool,
}

/// Every Space on every display, keyed by id.
pub fn spaces() -> HashMap<i64, Space> {
    let mut out = HashMap::new();
    let Some(sl) = skylight() else { return out };
    let Some(displays) =
        Cf::new(unsafe { (sl.copy_managed_display_spaces)((sl.main_connection_id)()) })
    else {
        return out;
    };
    let key = |s: &str| cfstr(s);
    let (k_spaces, k_current, k_id, k_type) = (
        key("Spaces"),
        key("Current Space"),
        key("id64"),
        key("type"),
    );
    for disp in array_items(displays.0) {
        let current = unsafe {
            let cur = CFDictionaryGetValue(disp, k_current.0);
            (!cur.is_null()).then(|| i64_of(CFDictionaryGetValue(cur, k_id.0)))
        }
        .flatten();
        for sp in array_items(unsafe { CFDictionaryGetValue(disp, k_spaces.0) }) {
            let Some(id) = i64_of(unsafe { CFDictionaryGetValue(sp, k_id.0) }) else {
                continue;
            };
            let number = out.len() + 1;
            out.insert(
                id,
                Space {
                    id,
                    number,
                    fullscreen: i64_of(unsafe { CFDictionaryGetValue(sp, k_type.0) }) == Some(4),
                    current: current == Some(id),
                },
            );
        }
    }
    out
}

/// The Spaces a window is on: none for a minimised window, several for one on all Spaces.
pub fn spaces_of(wid: u32) -> Vec<i64> {
    let Some(sl) = skylight() else {
        return Vec::new();
    };
    let n = cfnum(wid as i64);
    let arr = cfarray(&[&n]);
    // Mask 0x7: current, other and fullscreen Spaces.
    let Some(res) =
        Cf::new(unsafe { (sl.copy_spaces_for_windows)((sl.main_connection_id)(), 0x7, arr.0) })
    else {
        return Vec::new();
    };
    array_items(res.0).into_iter().filter_map(i64_of).collect()
}

/// Makes `wid` the front window of process `pid`, switching Space if it lives on another one.
/// The two event records are what the Dock sends to make a window key (same as AltTab, flick
/// and ztab).
pub fn bring_forward(pid: i32, wid: u32) -> bool {
    let Some(sl) = skylight() else { return false };
    let mut psn = ProcessSerialNumber::default();
    unsafe {
        if GetProcessForPID(pid, &mut psn) != 0 {
            return false;
        }
        const USER_GENERATED: u32 = 0x200;
        if (sl.set_front_process)(&psn, wid, USER_GENERATED) != 0 {
            return false;
        }
        let mut bytes = [0u8; 0xf8];
        bytes[0x04] = 0xf8;
        bytes[0x3a] = 0x10;
        bytes[0x3c..0x40].copy_from_slice(&wid.to_ne_bytes());
        bytes[0x20..0x30].fill(0xff);
        bytes[0x08] = 0x01;
        (sl.post_event_record)(&psn, bytes.as_ptr());
        bytes[0x08] = 0x02;
        (sl.post_event_record)(&psn, bytes.as_ptr());
    }
    true
}

/// Ids of every window the window server still has, on any Space.
pub fn existing_ids() -> Option<HashSet<u32>> {
    let arr = Cf::new(unsafe { CGWindowListCreate(kCGWindowListOptionAll, 0) })?;
    // The slots hold CGWindowIDs themselves, not CF objects.
    (0..unsafe { CFArrayGetCount(arr.0) })
        .map(|i| unsafe { CFArrayGetValueAtIndex(arr.0, i) } as usize as u32)
        .collect::<HashSet<u32>>()
        .into()
}
