//! Raw bindings to the C APIs Tabhop needs: Accessibility, CoreGraphics window lists and event
//! taps, CoreFoundation, and a few private SkyLight calls loaded at run time.
#![allow(non_upper_case_globals, non_snake_case, dead_code)]

use std::ffi::{c_char, c_int, c_void};
use std::sync::OnceLock;

pub type CFTypeRef = *const c_void;
pub type CGEventRef = *mut c_void;
pub type AXError = i32;
pub type AXObserverRef = *mut c_void;

pub const kAXErrorSuccess: AXError = 0;
pub const kAXErrorNotificationAlreadyRegistered: AXError = -25209;

pub const kCGWindowListOptionAll: u32 = 0;
pub const kCGWindowListOptionOnScreenOnly: u32 = 1 << 0;
pub const kCGWindowListExcludeDesktopElements: u32 = 1 << 4;

pub const kCGSessionEventTap: u32 = 1;
pub const kCGHeadInsertEventTap: u32 = 0;
pub const kCGEventTapOptionDefault: u32 = 0;
pub const kCGEventKeyDown: u32 = 10;
pub const kCGEventKeyUp: u32 = 11;
pub const kCGEventFlagsChanged: u32 = 12;
pub const kCGEventTapDisabledByTimeout: u32 = 0xFFFF_FFFE;
pub const kCGEventTapDisabledByUserInput: u32 = 0xFFFF_FFFF;
pub const kCGKeyboardEventKeycode: u32 = 9;
pub const kCGKeyboardEventAutorepeat: u32 = 8;
pub const kCGEventSourceStateCombinedSessionState: i32 = 0;

pub const kCGEventFlagMaskShift: u64 = 0x0002_0000;
pub const kCGEventFlagMaskControl: u64 = 0x0004_0000;
pub const kCGEventFlagMaskAlternate: u64 = 0x0008_0000;
pub const kCGEventFlagMaskCommand: u64 = 0x0010_0000;

pub const kCGImageAlphaPremultipliedFirst: u32 = 2;
pub const kCGBitmapByteOrder32Little: u32 = 2 << 12;
pub const kCGColorSpaceModelRGB: i32 = 1;
pub const kCGInterpolationMedium: i32 = 4;

pub const kCFNumberSInt64Type: i32 = 4;
pub const kCFStringEncodingUTF8: u32 = 0x0800_0100;

pub type TapCallback =
    extern "C" fn(proxy: *mut c_void, ty: u32, event: CGEventRef, info: *mut c_void) -> CGEventRef;
pub type AXObserverCallback =
    extern "C" fn(obs: AXObserverRef, el: CFTypeRef, name: CFTypeRef, info: *mut c_void);

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    pub fn AXIsProcessTrusted() -> bool;
    pub fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> bool;
    pub static kAXTrustedCheckOptionPrompt: CFTypeRef;
    pub fn AXUIElementCreateApplication(pid: i32) -> CFTypeRef;
    pub fn AXUIElementCreateSystemWide() -> CFTypeRef;
    pub fn AXUIElementCopyAttributeValue(
        el: CFTypeRef,
        attr: CFTypeRef,
        out: *mut CFTypeRef,
    ) -> AXError;
    pub fn AXUIElementCopyMultipleAttributeValues(
        el: CFTypeRef,
        attrs: CFTypeRef,
        options: u32,
        out: *mut CFTypeRef,
    ) -> AXError;
    pub fn AXUIElementSetAttributeValue(
        el: CFTypeRef,
        attr: CFTypeRef,
        value: CFTypeRef,
    ) -> AXError;
    pub fn AXUIElementPerformAction(el: CFTypeRef, action: CFTypeRef) -> AXError;
    pub fn AXUIElementSetMessagingTimeout(el: CFTypeRef, seconds: f32) -> AXError;
    pub fn AXObserverCreate(pid: i32, cb: AXObserverCallback, out: *mut AXObserverRef) -> AXError;
    pub fn AXObserverAddNotification(
        obs: AXObserverRef,
        el: CFTypeRef,
        name: CFTypeRef,
        info: *mut c_void,
    ) -> AXError;
    pub fn AXObserverGetRunLoopSource(obs: AXObserverRef) -> CFTypeRef;
    /// Private, stable for years: the CGWindowID behind an AX window element.
    pub fn _AXUIElementGetWindow(el: CFTypeRef, wid: *mut u32) -> AXError;
    /// Private: an AX element from a remote token. Reaches windows on other Spaces.
    pub fn _AXUIElementCreateWithRemoteToken(token: CFTypeRef) -> CFTypeRef;
    pub fn GetProcessForPID(pid: i32, psn: *mut ProcessSerialNumber) -> i32;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    pub fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> CFTypeRef;
    /// Window ids only, stored directly in the array's slots: far cheaper than the info list.
    pub fn CGWindowListCreate(option: u32, relative_to: u32) -> CFTypeRef;
    pub fn CGEventSourceFlagsState(state: i32) -> u64;
    pub static kCGWindowNumber: CFTypeRef;
    pub static kCGWindowOwnerPID: CFTypeRef;
    pub static kCGWindowLayer: CFTypeRef;
    pub static kCGWindowBounds: CFTypeRef;
    pub static kCGWindowIsOnscreen: CFTypeRef;
    pub fn CGEventTapCreate(
        tap: u32,
        place: u32,
        options: u32,
        events_of_interest: u64,
        callback: TapCallback,
        info: *mut c_void,
    ) -> CFTypeRef;
    pub fn CGEventTapEnable(tap: CFTypeRef, enable: bool);
    pub fn CGEventGetFlags(event: CGEventRef) -> u64;
    pub fn CGEventGetIntegerValueField(event: CGEventRef, field: u32) -> i64;
    pub fn CGEventGetTimestamp(event: CGEventRef) -> u64;
    pub fn CGEventCreate(source: CFTypeRef) -> CGEventRef;
    pub fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    pub fn CGEventSetDoubleValueField(event: CGEventRef, field: u32, value: f64);
    pub fn CGEventGetDoubleValueField(event: CGEventRef, field: u32) -> f64;
    pub fn CGEventCreateData(alloc: CFTypeRef, event: CGEventRef) -> CFTypeRef;
    pub fn CGEventCreateFromData(alloc: CFTypeRef, data: CFTypeRef) -> CGEventRef;
    pub fn CGEventPost(tap: u32, event: CGEventRef);
    pub fn CGRectMakeWithDictionaryRepresentation(dict: CFTypeRef, rect: *mut CGRect) -> bool;
    pub fn CGColorSpaceCreateDeviceRGB() -> CFTypeRef;
    pub fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: CFTypeRef,
        info: u32,
    ) -> CFTypeRef;
    pub fn CGBitmapContextCreateImage(ctx: CFTypeRef) -> CFTypeRef;
    pub fn CGContextDrawImage(ctx: CFTypeRef, rect: CGRect, image: CFTypeRef);
    pub fn CGImageGetColorSpace(image: CFTypeRef) -> CFTypeRef;
    pub fn CGColorSpaceGetModel(space: CFTypeRef) -> i32;
    pub fn CGColorSpaceSupportsOutput(space: CFTypeRef) -> bool;
    pub fn CGColorSpaceUsesExtendedRange(space: CFTypeRef) -> bool;
    pub fn CGColorSpaceUsesITUR_2100TF(space: CFTypeRef) -> bool;
    pub fn CGImageGetWidth(image: CFTypeRef) -> usize;
    pub fn CGImageGetHeight(image: CFTypeRef) -> usize;
    pub fn CGContextSetInterpolationQuality(ctx: CFTypeRef, quality: i32);
    pub fn CGPreflightScreenCaptureAccess() -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub static kCFBooleanTrue: CFTypeRef;
    pub static kCFBooleanFalse: CFTypeRef;
    pub static kCFRunLoopCommonModes: CFTypeRef;
    pub static kCFRunLoopDefaultMode: CFTypeRef;
    pub static kCFTypeDictionaryKeyCallBacks: c_void;
    pub static kCFTypeDictionaryValueCallBacks: c_void;
    pub static kCFTypeArrayCallBacks: c_void;
    pub fn CFRelease(cf: CFTypeRef);
    pub fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    pub fn CFGetTypeID(cf: CFTypeRef) -> usize;
    pub fn CFStringGetTypeID() -> usize;
    pub fn CFBooleanGetTypeID() -> usize;
    pub fn CFArrayGetTypeID() -> usize;
    pub fn CFArrayGetCount(arr: CFTypeRef) -> isize;
    pub fn CFArrayGetValueAtIndex(arr: CFTypeRef, idx: isize) -> CFTypeRef;
    pub fn CFArrayCreate(
        alloc: CFTypeRef,
        values: *const CFTypeRef,
        n: isize,
        cb: *const c_void,
    ) -> CFTypeRef;
    pub fn CFDictionaryGetValue(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    pub fn CFDictionaryCreate(
        alloc: CFTypeRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        n: isize,
        key_cb: *const c_void,
        val_cb: *const c_void,
    ) -> CFTypeRef;
    pub fn CFNumberCreate(alloc: CFTypeRef, ty: i32, value: *const c_void) -> CFTypeRef;
    pub fn CFNumberGetValue(num: CFTypeRef, ty: i32, out: *mut c_void) -> bool;
    pub fn CFBooleanGetValue(b: CFTypeRef) -> bool;
    pub fn CFStringCreateWithBytes(
        alloc: CFTypeRef,
        bytes: *const u8,
        len: isize,
        encoding: u32,
        external: bool,
    ) -> CFTypeRef;
    pub fn CFStringGetLength(s: CFTypeRef) -> isize;
    pub fn CFStringGetMaximumSizeForEncoding(len: isize, encoding: u32) -> isize;
    pub fn CFStringGetCString(s: CFTypeRef, buf: *mut c_char, size: isize, encoding: u32) -> bool;
    pub fn CFDataGetBytePtr(data: CFTypeRef) -> *const u8;
    pub fn CFDataGetLength(data: CFTypeRef) -> isize;
    pub fn CFDataCreate(alloc: CFTypeRef, bytes: *const u8, len: isize) -> CFTypeRef;
    pub static kCFPreferencesAnyApplication: CFTypeRef;
    pub fn CFPreferencesGetAppBooleanValue(
        key: CFTypeRef,
        app: CFTypeRef,
        valid: *mut bool,
    ) -> bool;
    pub fn CFMachPortCreateRunLoopSource(
        alloc: CFTypeRef,
        port: CFTypeRef,
        order: isize,
    ) -> CFTypeRef;
    pub fn CFRunLoopGetCurrent() -> CFTypeRef;
    pub fn CFRunLoopGetMain() -> CFTypeRef;
    pub fn CFRunLoopAddSource(rl: CFTypeRef, source: CFTypeRef, mode: CFTypeRef);
    pub fn CFRunLoopRemoveSource(rl: CFTypeRef, source: CFTypeRef, mode: CFTypeRef);
    pub fn CFRunLoopRun();
    pub fn CFRunLoopRunInMode(mode: CFTypeRef, seconds: f64, return_after_source: bool) -> i32;
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    pub fn CGImageSourceCreateWithData(data: CFTypeRef, options: CFTypeRef) -> CFTypeRef;
    pub fn CGImageSourceCreateImageAtIndex(
        source: CFTypeRef,
        index: usize,
        options: CFTypeRef,
    ) -> CFTypeRef;
}

unsafe extern "C" {
    pub fn mach_absolute_time() -> u64;
    /// Gives freed memory back to the system; a null zone is all of them, a goal of 0 as much
    /// as possible.
    pub fn malloc_zone_pressure_relief(zone: *mut c_void, goal: usize) -> usize;
    /// CommonCrypto's MD5, 16 bytes into `digest`.
    pub fn CC_MD5(data: *const c_void, len: u32, digest: *mut u8) -> *mut u8;
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CGRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub struct ProcessSerialNumber {
    pub high: u32,
    pub low: u32,
}

/// An owned CoreFoundation object, released on drop.
pub struct Cf(pub CFTypeRef);

impl Cf {
    /// Takes ownership of a +1 reference; `None` for null.
    pub fn new(ptr: CFTypeRef) -> Option<Cf> {
        // Lazily: a `Cf` built from null would be released on drop.
        (!ptr.is_null()).then(|| Cf(ptr))
    }

    /// Retains a borrowed reference.
    pub fn retain(ptr: CFTypeRef) -> Cf {
        Cf(unsafe { CFRetain(ptr) })
    }
}

impl Clone for Cf {
    fn clone(&self) -> Cf {
        Cf::retain(self.0)
    }
}

impl Drop for Cf {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}

// SAFETY: the CF objects Tabhop holds (AX elements, strings, arrays) are immutable and their
// retain counts are atomic.
unsafe impl Send for Cf {}
unsafe impl Sync for Cf {}

/// A new CFString.
pub fn cfstr(s: &str) -> Cf {
    Cf(unsafe {
        CFStringCreateWithBytes(
            std::ptr::null(),
            s.as_ptr(),
            s.len() as isize,
            kCFStringEncodingUTF8,
            false,
        )
    })
}

/// The text of a CFString, `None` if `ptr` is not one.
pub fn string_of(ptr: CFTypeRef) -> Option<String> {
    unsafe {
        if ptr.is_null() || CFGetTypeID(ptr) != CFStringGetTypeID() {
            return None;
        }
        let size =
            CFStringGetMaximumSizeForEncoding(CFStringGetLength(ptr), kCFStringEncodingUTF8) + 1;
        let mut buf = vec![0u8; size as usize];
        if !CFStringGetCString(ptr, buf.as_mut_ptr().cast(), size, kCFStringEncodingUTF8) {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        buf.truncate(end);
        String::from_utf8(buf).ok()
    }
}

pub fn i64_of(num: CFTypeRef) -> Option<i64> {
    if num.is_null() {
        return None;
    }
    let mut v: i64 = 0;
    unsafe { CFNumberGetValue(num, kCFNumberSInt64Type, (&mut v as *mut i64).cast()) }.then_some(v)
}

pub fn bool_of(ptr: CFTypeRef) -> Option<bool> {
    unsafe {
        (!ptr.is_null() && CFGetTypeID(ptr) == CFBooleanGetTypeID()).then(|| CFBooleanGetValue(ptr))
    }
}

pub fn cfnum(v: i64) -> Cf {
    Cf(unsafe {
        CFNumberCreate(
            std::ptr::null(),
            kCFNumberSInt64Type,
            (&v as *const i64).cast(),
        )
    })
}

/// A CFArray holding `items` (retained by the array).
pub fn cfarray(items: &[&Cf]) -> Cf {
    let ptrs: Vec<CFTypeRef> = items.iter().map(|c| c.0).collect();
    Cf(unsafe {
        CFArrayCreate(
            std::ptr::null(),
            ptrs.as_ptr(),
            ptrs.len() as isize,
            &kCFTypeArrayCallBacks as *const c_void,
        )
    })
}

/// Borrowed elements of a CFArray.
pub fn array_items(arr: CFTypeRef) -> Vec<CFTypeRef> {
    unsafe {
        if arr.is_null() || CFGetTypeID(arr) != CFArrayGetTypeID() {
            return Vec::new();
        }
        (0..CFArrayGetCount(arr))
            .map(|i| CFArrayGetValueAtIndex(arr, i))
            .collect()
    }
}

/// `rusage_info_v0` from `<libproc.h>`.
#[repr(C)]
#[derive(Default)]
struct RusageInfoV0 {
    uuid: [u8; 16],
    user_time: u64,
    system_time: u64,
    pkg_idle_wkups: u64,
    interrupt_wkups: u64,
    pageins: u64,
    wired_size: u64,
    resident_size: u64,
    phys_footprint: u64,
    proc_start_abstime: u64,
    proc_exit_abstime: u64,
}

unsafe extern "C" {
    fn proc_pid_rusage(pid: c_int, flavor: c_int, buffer: *mut RusageInfoV0) -> c_int;
}

/// This process's physical footprint in bytes.
pub fn phys_footprint() -> Option<u64> {
    let mut info = RusageInfoV0::default();
    let pid = std::process::id() as c_int;
    (unsafe { proc_pid_rusage(pid, 0, &mut info) } == 0).then_some(info.phys_footprint)
}

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    /// `handler` is a function pointer or `SIG_IGN`.
    pub fn signal(sig: c_int, handler: usize) -> usize;
}

pub const SIGINT: c_int = 2;
pub const SIGTERM: c_int = 15;
pub const SIG_IGN: usize = 1;

// Linked for its classes, which are looked up by name.
#[link(name = "ScreenCaptureKit", kind = "framework")]
unsafe extern "C" {}

/// A symbol of the library at `lib`, `None` if either is missing.
pub fn sym(lib: &std::ffi::CStr, name: &std::ffi::CStr) -> Option<*mut c_void> {
    unsafe {
        let h = dlopen(lib.as_ptr(), 1);
        if h.is_null() {
            return None;
        }
        let p = dlsym(h, name.as_ptr());
        (!p.is_null()).then_some(p)
    }
}

type MainConnectionId = unsafe extern "C" fn() -> c_int;
type CopySpacesForWindows = unsafe extern "C" fn(c_int, c_int, CFTypeRef) -> CFTypeRef;
type CopyManagedDisplaySpaces = unsafe extern "C" fn(c_int) -> CFTypeRef;
type SetFrontProcess = unsafe extern "C" fn(*const ProcessSerialNumber, u32, u32) -> i32;
type PostEventRecord = unsafe extern "C" fn(*const ProcessSerialNumber, *const u8) -> i32;

/// Private SkyLight (window server) calls. Every one may be missing on a future macOS.
pub struct SkyLight {
    pub main_connection_id: MainConnectionId,
    pub copy_spaces_for_windows: CopySpacesForWindows,
    pub copy_managed_display_spaces: CopyManagedDisplaySpaces,
    pub set_front_process: SetFrontProcess,
    pub post_event_record: PostEventRecord,
}

/// The SkyLight calls, or `None` if any is missing.
pub fn skylight() -> Option<&'static SkyLight> {
    static SL: OnceLock<Option<SkyLight>> = OnceLock::new();
    SL.get_or_init(|| unsafe {
        let h = dlopen(
            c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight".as_ptr(),
            1,
        );
        if h.is_null() {
            return None;
        }
        let sym = |name: &std::ffi::CStr| {
            let p = dlsym(h, name.as_ptr());
            (!p.is_null()).then_some(p)
        };
        Some(SkyLight {
            main_connection_id: std::mem::transmute::<*mut c_void, MainConnectionId>(sym(
                c"SLSMainConnectionID",
            )?),
            copy_spaces_for_windows: std::mem::transmute::<*mut c_void, CopySpacesForWindows>(
                sym(c"SLSCopySpacesForWindows")?,
            ),
            copy_managed_display_spaces: std::mem::transmute::<
                *mut c_void,
                CopyManagedDisplaySpaces,
            >(sym(c"SLSCopyManagedDisplaySpaces")?),
            set_front_process: std::mem::transmute::<*mut c_void, SetFrontProcess>(sym(
                c"_SLPSSetFrontProcessWithOptions",
            )?),
            post_event_record: std::mem::transmute::<*mut c_void, PostEventRecord>(sym(
                c"SLPSPostEventRecordTo",
            )?),
        })
    })
    .as_ref()
}
