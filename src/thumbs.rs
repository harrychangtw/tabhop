//! Window thumbnails: one capture per window, on demand only. SkyLight's private hardware
//! capture is the only call that returns minimised and other-Space windows, so it is
//! used whenever this macOS has it; ScreenCaptureKit's screenshot call is the fallback. Both
//! need the Screen Recording permission. Nothing here keeps a timer, stream or observer: a
//! capture runs on its own thread and ends.

use crate::ffi::*;
use crate::server;
use block2::RcBlock;
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Thumbnail width in points, about a panel row's.
pub const WIDTH_PT: f64 = 200.0;
/// Longest wait for ScreenCaptureKit's list of windows, and for one of its captures.
const TIMEOUT: Duration = Duration::from_secs(2);
/// Captures in flight at once in the panel: each holds a full-size image until scaled.
pub const WORKERS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// SkyLight `SLSHWCaptureWindowList`, private. Full size, scaled here.
    Sl,
    /// ScreenCaptureKit, `SCScreenshotManager`. Public; returns the image at thumbnail size,
    /// but never a window on another Space.
    Sck,
}

impl Backend {
    /// The call to use on this macOS, `None` if neither is present.
    pub fn pick() -> Option<Backend> {
        if sl_capture().is_some() && skylight().is_some() {
            Some(Backend::Sl)
        } else if AnyClass::get(c"SCScreenshotManager").is_some() {
            Some(Backend::Sck)
        } else {
            None
        }
    }
}

/// A window to capture: its id and its size in points.
#[derive(Clone, Copy, Debug)]
struct Target {
    wid: u32,
    w: f64,
    h: f64,
}

/// One window's capture.
pub struct Shot {
    pub wid: u32,
    /// A CGImage at thumbnail size, `None` when nothing came back.
    pub image: Option<Cf>,
}

/// The pixel size of a thumbnail `width_pt` wide on a `scale`x screen, keeping the window's
/// aspect. At least 1x1.
pub fn fit(win_w: f64, win_h: f64, width_pt: f64, scale: f64) -> (usize, usize) {
    if win_w <= 0.0 || win_h <= 0.0 {
        return (1, 1);
    }
    let w = (width_pt * scale).round().max(1.0);
    let h = (w * win_h / win_w).round().max(1.0);
    (w as usize, h as usize)
}

/// Whether Screen Recording is granted, without asking.
pub fn granted() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() }
}

/// Stops a batch of captures: windows not yet captured or scaled are skipped, and their
/// shots never reported. A capture already in the window server finishes.
#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Captures windows `wids` at `WIDTH_PT` on a `scale`x screen, off the calling thread, and
/// calls `on_shot` once per window as each image is ready, in any order. A window the
/// window server gives no size for is reported without an image. SkyLight captures run on
/// `WORKERS` threads, ScreenCaptureKit's likewise. The returned handle stops the batch.
pub fn start(
    backend: Backend,
    wids: Vec<u32>,
    scale: f64,
    on_shot: impl Fn(Shot) + Send + Sync + 'static,
) -> Cancel {
    let cancel = Cancel::default();
    let stop = cancel.clone();
    std::thread::spawn(move || {
        let sizes: HashMap<u32, (f64, f64)> = server::cg_windows()
            .into_iter()
            .map(|w| (w.wid, (w.w, w.h)))
            .collect();
        let mut wins = Vec::new();
        for wid in wids {
            match sizes.get(&wid) {
                Some(&(w, h)) => wins.push(Target { wid, w, h }),
                None => on_shot(Shot { wid, image: None }),
            }
        }
        let size = |w: &Target| fit(w.w, w.h, WIDTH_PT, scale);
        match backend {
            Backend::Sck => sck_batch(&wins, size, &stop, on_shot),
            Backend::Sl => {
                let next = AtomicUsize::new(0);
                let work = || {
                    while let Some(w) = wins.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if stop.cancelled() {
                            return;
                        }
                        let image = sl_grab(w.wid).and_then(|i| scale_to(&i, size(w)));
                        if !stop.cancelled() {
                            on_shot(Shot { wid: w.wid, image });
                        }
                    }
                };
                std::thread::scope(|s| {
                    for _ in 0..WORKERS {
                        s.spawn(work);
                    }
                });
            }
        }
    });
    cancel
}

/// A full-size capture by SkyLight.
fn sl_grab(wid: u32) -> Option<Cf> {
    let f = sl_capture()?;
    unsafe {
        let cid = (skylight()?.main_connection_id)();
        // Ignore the global clip shape (other Spaces, minimised) and capture at 1x.
        const IGNORE_CLIP: u32 = 1 << 11;
        const NOMINAL: u32 = 1 << 9;
        let arr = Cf::new(f(cid, &wid, 1, IGNORE_CLIP | NOMINAL))?;
        let first = *array_items(arr.0).first()?;
        (!first.is_null()).then(|| Cf::retain(first))
    }
}

/// An empty 8-bit canvas of `size` pixels, in the colour space of `image`: converting every
/// pixel to another costs more than scaling them. Device RGB if that space is not one such a
/// canvas can have, or is an HDR one.
fn canvas(size: (usize, usize), image: &Cf) -> Option<Cf> {
    unsafe {
        let new = |space: CFTypeRef| {
            Cf::new(CGBitmapContextCreate(
                std::ptr::null_mut(),
                size.0,
                size.1,
                8,
                0,
                space,
                kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little,
            ))
        };
        let own = CGImageGetColorSpace(image.0);
        let fits = !own.is_null()
            && CGColorSpaceGetModel(own) == kCGColorSpaceModelRGB
            && CGColorSpaceSupportsOutput(own)
            && !CGColorSpaceUsesExtendedRange(own)
            && !CGColorSpaceUsesITUR_2100TF(own);
        fits.then(|| new(own))
            .flatten()
            .or_else(|| new(Cf::new(CGColorSpaceCreateDeviceRGB())?.0))
    }
}

/// `image` redrawn at `size` pixels, so a held thumbnail costs kilobytes, not megabytes.
pub fn scale_to(image: &Cf, size: (usize, usize)) -> Option<Cf> {
    let whole = CGRect {
        x: 0.0,
        y: 0.0,
        w: size.0 as f64,
        h: size.1 as f64,
    };
    draw_on(size, image, whole)
}

/// A clear canvas of `size` pixels with `image` drawn in `at`.
pub fn draw_on(size: (usize, usize), image: &Cf, at: CGRect) -> Option<Cf> {
    unsafe {
        let ctx = canvas(size, image)?;
        CGContextSetInterpolationQuality(ctx.0, kCGInterpolationMedium);
        CGContextDrawImage(ctx.0, at, image.0);
        Cf::new(CGBitmapContextCreateImage(ctx.0))
    }
}

type SlCapture = unsafe extern "C" fn(c_int, *const u32, c_int, u32) -> CFTypeRef;

/// SkyLight's capture call, looked up at run time: it may be gone on a newer macOS.
fn sl_capture() -> Option<SlCapture> {
    static P: OnceLock<Option<SlCapture>> = OnceLock::new();
    *P.get_or_init(|| unsafe {
        sym(
            c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight",
            c"SLSHWCaptureWindowList",
        )
        .map(|p| std::mem::transmute::<*mut c_void, SlCapture>(p))
    })
}

/// One ScreenCaptureKit window.
pub struct SckWindow(Retained<AnyObject>);
// SAFETY: SCShareableContent and SCWindow are immutable value objects.
unsafe impl Send for SckWindow {}
unsafe impl Sync for SckWindow {}

/// The ScreenCaptureKit window objects by id, every Space included. A round trip to the
/// window server, paid on every open with this backend.
pub fn sck_windows() -> Option<HashMap<u32, SckWindow>> {
    let cls = AnyClass::get(c"SCShareableContent")?;
    let (tx, rx) = mpsc::channel::<Option<SckWindow>>();
    let block = RcBlock::new(move |content: *mut AnyObject, _err: *mut AnyObject| {
        let _ = tx.send(unsafe { Retained::retain(content) }.map(SckWindow));
    });
    unsafe {
        let _: () = msg_send![
            cls,
            getShareableContentExcludingDesktopWindows: Bool::YES,
            onScreenWindowsOnly: Bool::NO,
            completionHandler: &*block
        ];
    }
    let content = rx.recv_timeout(TIMEOUT).ok()??.0;
    let arr: Retained<AnyObject> = unsafe { msg_send![&content, windows] };
    let n: usize = unsafe { msg_send![&arr, count] };
    let mut out = HashMap::new();
    for i in 0..n {
        let w: Retained<AnyObject> = unsafe { msg_send![&arr, objectAtIndex: i] };
        let id: u32 = unsafe { msg_send![&w, windowID] };
        out.insert(id, SckWindow(w));
    }
    Some(out)
}

/// Captures every window in `wins` with ScreenCaptureKit, `WORKERS` at a time, each worker
/// waiting for its capture before starting the next, so a cancelled batch starts no more.
fn sck_batch(
    wins: &[Target],
    size: impl Fn(&Target) -> (usize, usize) + Sync,
    stop: &Cancel,
    on_shot: impl Fn(Shot) + Send + Sync + 'static,
) {
    let on_shot = Arc::new(on_shot);
    let Some(known) = sck_windows() else {
        wins.iter().for_each(|w| {
            on_shot(Shot {
                wid: w.wid,
                image: None,
            })
        });
        return;
    };
    let next = AtomicUsize::new(0);
    let work = || {
        while let Some(w) = wins.get(next.fetch_add(1, Ordering::Relaxed)) {
            if stop.cancelled() {
                return;
            }
            let (wid, (tx, rx)) = (w.wid, mpsc::channel::<Option<Cf>>());
            let done = move |image: Option<Cf>| {
                let _ = tx.send(image);
            };
            let image = if sck_one(&known, wid, size(w), done) {
                // A capture that never answers counts as no image.
                rx.recv_timeout(TIMEOUT).ok().flatten()
            } else {
                None
            };
            if !stop.cancelled() {
                on_shot(Shot { wid, image });
            }
        }
    };
    std::thread::scope(|s| {
        for _ in 0..WORKERS {
            s.spawn(work);
        }
    });
}

/// Starts one ScreenCaptureKit capture at `size` pixels; `done` runs on ScreenCaptureKit's
/// queue. False if ScreenCaptureKit does not know the window.
fn sck_one(
    known: &HashMap<u32, SckWindow>,
    wid: u32,
    size: (usize, usize),
    done: impl FnOnce(Option<Cf>) + Send + 'static,
) -> bool {
    let (Some(win), Some(filter_cls), Some(config_cls), Some(mgr)) = (
        known.get(&wid),
        AnyClass::get(c"SCContentFilter"),
        AnyClass::get(c"SCStreamConfiguration"),
        AnyClass::get(c"SCScreenshotManager"),
    ) else {
        return false;
    };
    let done = Mutex::new(Some(done));
    let block = RcBlock::new(move |image: CFTypeRef, _err: *mut AnyObject| {
        let img = (!image.is_null()).then(|| Cf::retain(image));
        if let Some(f) = done.lock().ok().and_then(|mut d| d.take()) {
            f(img);
        }
    });
    unsafe {
        let filter: Retained<AnyObject> = msg_send![
            msg_send![filter_cls, alloc],
            initWithDesktopIndependentWindow: &*win.0
        ];
        let config: Retained<AnyObject> = msg_send![config_cls, new];
        let _: () = msg_send![&config, setWidth: size.0];
        let _: () = msg_send![&config, setHeight: size.1];
        let _: () = msg_send![&config, setShowsCursor: Bool::NO];
        let _: () = msg_send![&config, setIgnoreShadowsSingleWindow: Bool::YES];
        let _: () = msg_send![
            mgr,
            captureImageWithFilter: &*filter,
            configuration: &*config,
            completionHandler: &*block
        ];
    }
    true
}

/// Median and worst of `xs`, NaNs ignored; (0, 0) for none.
pub fn median_max(xs: &[f64]) -> (f64, f64) {
    let mut v: Vec<f64> = xs.iter().copied().filter(|x| !x.is_nan()).collect();
    if v.is_empty() {
        return (0.0, 0.0);
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    let med = if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    };
    (med, v[n - 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_aspect_at_scale() {
        assert_eq!(fit(1600.0, 1000.0, 200.0, 2.0), (400, 250));
        assert_eq!(fit(1000.0, 1000.0, 200.0, 1.0), (200, 200));
    }

    #[test]
    fn fit_never_zero() {
        assert_eq!(fit(0.0, 500.0, 200.0, 2.0), (1, 1));
        assert_eq!(fit(100_000.0, 1.0, 200.0, 1.0), (200, 1));
    }

    #[test]
    fn median_max_odd_even_empty_nan() {
        assert_eq!(median_max(&[3.0, 1.0, 2.0]), (2.0, 3.0));
        assert_eq!(median_max(&[4.0, 1.0, 2.0, 3.0]), (2.5, 4.0));
        assert_eq!(median_max(&[]), (0.0, 0.0));
        assert_eq!(median_max(&[7.0, f64::NAN]), (7.0, 7.0));
    }

    #[test]
    fn cancel_reaches_every_clone() {
        let c = Cancel::default();
        let seen = c.clone();
        assert!(!seen.cancelled());
        c.cancel();
        assert!(seen.cancelled());
    }

    #[test]
    fn images_in_any_colour_space_are_scaled() {
        unsafe extern "C" {
            static kCGColorSpaceDisplayP3: CFTypeRef;
            static kCGColorSpaceExtendedLinearSRGB: CFTypeRef;
            static kCGColorSpaceITUR_2100_PQ: CFTypeRef;
            static kCGColorSpaceGenericGrayGamma2_2: CFTypeRef;
            fn CGColorSpaceCreateWithName(name: CFTypeRef) -> CFTypeRef;
            fn CFEqual(a: CFTypeRef, b: CFTypeRef) -> u8;
        }
        // 16-bit float RGBA, as HDR captures are, and 8-bit gray without alpha.
        const FLOAT: (usize, u32) = (16, 1 | 1 << 8 | 1 << 12);
        const GRAY: (usize, u32) = (8, 0);
        unsafe {
            for (name, (bits, info), keeps) in [
                (kCGColorSpaceDisplayP3, FLOAT, true),
                (kCGColorSpaceExtendedLinearSRGB, FLOAT, false),
                (kCGColorSpaceITUR_2100_PQ, FLOAT, false),
                (kCGColorSpaceGenericGrayGamma2_2, GRAY, false),
            ] {
                let space = Cf::new(CGColorSpaceCreateWithName(name)).unwrap();
                let none = std::ptr::null_mut();
                let ctx = Cf::new(CGBitmapContextCreate(none, 8, 8, bits, 0, space.0, info));
                let image = Cf::new(CGBitmapContextCreateImage(ctx.unwrap().0)).unwrap();
                let small = scale_to(&image, (4, 4)).unwrap();
                let same = CFEqual(CGImageGetColorSpace(small.0), space.0) != 0;
                assert_eq!((CGImageGetWidth(small.0), same), (4, keeps));
            }
        }
    }
}
