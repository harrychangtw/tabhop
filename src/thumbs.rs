//! Window thumbnails, for the 010 spike: one capture per window, on demand only. Three
//! ways to capture, compared by `flit thumbs`: ScreenCaptureKit's screenshot call, the
//! deprecated `CGWindowListCreateImage`, and SkyLight's private hardware capture. All need
//! the Screen Recording permission. Nothing here keeps a timer, stream or observer: a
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
use std::time::{Duration, Instant};

/// Thumbnail width in points, about a panel row's.
pub const WIDTH_PT: f64 = 200.0;
/// Longest a batch of captures may take before the missing ones count as failed.
const TIMEOUT: Duration = Duration::from_secs(2);
/// Captures in flight at once in the panel: each holds a full-size image until scaled.
pub const WORKERS: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// ScreenCaptureKit, `SCScreenshotManager`. Public; returns the image at thumbnail size.
    Sck,
    /// `CGWindowListCreateImage`, deprecated since macOS 14. Full size, scaled here.
    Cg,
    /// SkyLight `SLSHWCaptureWindowList`, private. Full size, scaled here.
    Sl,
}

impl Backend {
    pub const ALL: [Backend; 3] = [Backend::Sck, Backend::Cg, Backend::Sl];

    pub fn parse(s: &str) -> Option<Backend> {
        Backend::ALL.into_iter().find(|b| b.name() == s)
    }

    pub fn name(self) -> &'static str {
        match self {
            Backend::Sck => "sck",
            Backend::Cg => "cg",
            Backend::Sl => "sl",
        }
    }

    /// Whether this macOS still has the call.
    pub fn available(self) -> bool {
        match self {
            Backend::Sck => AnyClass::get(c"SCScreenshotManager").is_some(),
            Backend::Cg => private().cg_create_image.is_some(),
            Backend::Sl => private().sl_capture.is_some() && skylight().is_some(),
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
    /// From the start of the batch to this image (or its failure), scaling included.
    pub ms: f64,
}

impl Shot {
    /// Pixel width and height of the image, (0, 0) for none.
    pub fn pixels(&self) -> (usize, usize) {
        self.image.as_ref().map_or((0, 0), |i| unsafe {
            (CGImageGetWidth(i.0), CGImageGetHeight(i.0))
        })
    }

    /// Whether the image is one flat colour, as a window the server no longer draws gives.
    pub fn blank(&self) -> bool {
        self.image.as_ref().is_some_and(|i| flat(&samples(i)))
    }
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

/// Whether every sampled pixel is the same. No samples counts as flat.
pub fn flat(px: &[u32]) -> bool {
    px.windows(2).all(|p| p[0] == p[1])
}

/// Whether Screen Recording is granted, without asking.
pub fn granted() -> bool {
    unsafe { CGPreflightScreenCaptureAccess() }
}

/// Asks for Screen Recording; macOS adds the app to the list in System Settings.
pub fn request() -> bool {
    unsafe { CGRequestScreenCaptureAccess() }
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
/// window server gives no size for is reported without an image. CoreGraphics and SkyLight
/// captures run on `workers` threads (1: one after another in list order);
/// ScreenCaptureKit's run all at once unless `workers` is 1. The returned handle stops the
/// batch.
pub fn start(
    backend: Backend,
    wids: Vec<u32>,
    scale: f64,
    workers: usize,
    on_shot: impl Fn(Shot) + Send + Sync + 'static,
) -> Cancel {
    let cancel = Cancel::default();
    let stop = cancel.clone();
    std::thread::spawn(move || {
        let t = Instant::now();
        let ms = move || t.elapsed().as_secs_f64() * 1e3;
        let sizes: HashMap<u32, (f64, f64)> = server::cg_windows()
            .into_iter()
            .map(|w| (w.wid, (w.w, w.h)))
            .collect();
        let mut wins = Vec::new();
        for wid in wids {
            match sizes.get(&wid) {
                Some(&(w, h)) => wins.push(Target { wid, w, h }),
                None => on_shot(Shot {
                    wid,
                    image: None,
                    ms: ms(),
                }),
            }
        }
        let size = |w: &Target| fit(w.w, w.h, WIDTH_PT, scale);
        match backend {
            Backend::Sck => sck_batch(&wins, size, workers > 1, ms, &stop, on_shot),
            Backend::Cg | Backend::Sl => {
                let next = AtomicUsize::new(0);
                let work = || {
                    while let Some(w) = wins.get(next.fetch_add(1, Ordering::Relaxed)) {
                        if stop.cancelled() {
                            return;
                        }
                        let image = grab(backend, w.wid).and_then(|i| scale_to(&i, size(w)));
                        if !stop.cancelled() {
                            on_shot(Shot {
                                wid: w.wid,
                                image,
                                ms: ms(),
                            });
                        }
                    }
                };
                std::thread::scope(|s| {
                    for _ in 0..workers.max(1) {
                        s.spawn(work);
                    }
                });
            }
        }
    });
    cancel
}

/// `start`, waited on: the shots in `wids` order.
pub fn capture(backend: Backend, wids: &[u32], scale: f64, workers: usize) -> Vec<Shot> {
    let (tx, rx) = mpsc::channel::<Shot>();
    let tx = Mutex::new(tx);
    let _ = start(backend, wids.to_vec(), scale, workers, move |s| {
        if let Ok(tx) = tx.lock() {
            let _ = tx.send(s);
        }
    });
    let mut got: HashMap<u32, Shot> = HashMap::new();
    while got.len() < wids.len() {
        match rx.recv_timeout(TIMEOUT * 2) {
            Ok(s) => {
                got.insert(s.wid, s);
            }
            Err(_) => break,
        }
    }
    wids.iter()
        .map(|&wid| {
            got.remove(&wid).unwrap_or(Shot {
                wid,
                image: None,
                ms: f64::NAN,
            })
        })
        .collect()
}

/// A full-size capture by CoreGraphics or SkyLight.
fn grab(backend: Backend, wid: u32) -> Option<Cf> {
    let p = private();
    unsafe {
        match backend {
            Backend::Cg => {
                let f = p.cg_create_image?;
                // CGRectNull: the window's own bounds.
                let null = CGRect {
                    x: f64::INFINITY,
                    y: f64::INFINITY,
                    w: 0.0,
                    h: 0.0,
                };
                const INCLUDING_WINDOW: u32 = 1 << 3;
                const IGNORE_FRAMING: u32 = 1 << 0;
                const NOMINAL: u32 = 1 << 4;
                Cf::new(f(null, INCLUDING_WINDOW, wid, IGNORE_FRAMING | NOMINAL))
            }
            Backend::Sl => {
                let f = p.sl_capture?;
                let cid = (skylight()?.main_connection_id)();
                // Ignore the global clip shape (other Spaces, minimised) and capture at 1x.
                const IGNORE_CLIP: u32 = 1 << 11;
                const NOMINAL: u32 = 1 << 9;
                let arr = Cf::new(f(cid, &wid, 1, IGNORE_CLIP | NOMINAL))?;
                let first = *array_items(arr.0).first()?;
                (!first.is_null()).then(|| Cf::retain(first))
            }
            Backend::Sck => None,
        }
    }
}

/// `image` redrawn at `size` pixels, so a held thumbnail costs kilobytes, not megabytes.
fn scale_to(image: &Cf, size: (usize, usize)) -> Option<Cf> {
    unsafe {
        let cs = Cf::new(CGColorSpaceCreateDeviceRGB())?;
        let ctx = Cf::new(CGBitmapContextCreate(
            std::ptr::null_mut(),
            size.0,
            size.1,
            8,
            0,
            cs.0,
            kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little,
        ))?;
        CGContextSetInterpolationQuality(ctx.0, kCGInterpolationMedium);
        let r = CGRect {
            x: 0.0,
            y: 0.0,
            w: size.0 as f64,
            h: size.1 as f64,
        };
        CGContextDrawImage(ctx.0, r, image.0);
        Cf::new(CGBitmapContextCreateImage(ctx.0))
    }
}

/// An 8x8 grid of pixels of `image`, as raw 32-bit words.
fn samples(image: &Cf) -> Vec<u32> {
    unsafe {
        let (w, h) = (CGImageGetWidth(image.0), CGImageGetHeight(image.0));
        let bpr = CGImageGetBytesPerRow(image.0);
        if CGImageGetBitsPerPixel(image.0) != 32 || w == 0 || h == 0 {
            return Vec::new();
        }
        let Some(data) = Cf::new(CGDataProviderCopyData(CGImageGetDataProvider(image.0))) else {
            return Vec::new();
        };
        let (ptr, len) = (CFDataGetBytePtr(data.0), CFDataGetLength(data.0) as usize);
        let mut out = Vec::with_capacity(64);
        for gy in 0..8 {
            for gx in 0..8 {
                let (x, y) = ((2 * gx + 1) * w / 16, (2 * gy + 1) * h / 16);
                let at = y * bpr + x * 4;
                if at + 4 <= len {
                    let b = std::slice::from_raw_parts(ptr.add(at), 4);
                    out.push(u32::from_ne_bytes([b[0], b[1], b[2], b[3]]));
                }
            }
        }
        out
    }
}

type CgCreateImage = unsafe extern "C" fn(CGRect, u32, u32, u32) -> CFTypeRef;
type SlCapture = unsafe extern "C" fn(c_int, *const u32, c_int, u32) -> CFTypeRef;

struct Private {
    cg_create_image: Option<CgCreateImage>,
    sl_capture: Option<SlCapture>,
}

/// The two capture calls looked up at run time: either may be gone on a newer macOS.
fn private() -> &'static Private {
    static P: OnceLock<Private> = OnceLock::new();
    P.get_or_init(|| unsafe {
        Private {
            cg_create_image: sym(
                c"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics",
                c"CGWindowListCreateImage",
            )
            .map(|p| std::mem::transmute::<*mut c_void, CgCreateImage>(p)),
            sl_capture: sym(
                c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight",
                c"SLSHWCaptureWindowList",
            )
            .map(|p| std::mem::transmute::<*mut c_void, SlCapture>(p)),
        }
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

fn sck_batch(
    wins: &[Target],
    size: impl Fn(&Target) -> (usize, usize),
    parallel: bool,
    ms: impl Fn() -> f64 + Copy + Send + 'static,
    stop: &Cancel,
    on_shot: impl Fn(Shot) + Send + Sync + 'static,
) {
    let on_shot = Arc::new(on_shot);
    let fail = |wid| {
        on_shot(Shot {
            wid,
            image: None,
            ms: ms(),
        })
    };
    let Some(known) = sck_windows() else {
        wins.iter().for_each(|w| fail(w.wid));
        return;
    };
    for w in wins {
        if stop.cancelled() {
            return;
        }
        let (wid, (tx, rx)) = (w.wid, mpsc::channel::<()>());
        let on_shot = on_shot.clone();
        let done = move |image: Option<Cf>| {
            on_shot(Shot {
                wid,
                image,
                ms: ms(),
            });
            let _ = tx.send(());
        };
        if !sck_one(&known, wid, size(w), done) {
            fail(wid);
        } else if !parallel {
            // A capture that never answers is reported missing by the caller.
            let _ = rx.recv_timeout(TIMEOUT);
        }
    }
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
    fn flat_detects_one_colour() {
        assert!(flat(&[5, 5, 5]));
        assert!(flat(&[]));
        assert!(!flat(&[5, 5, 6]));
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
    fn backend_names_round_trip() {
        for b in Backend::ALL {
            assert_eq!(Backend::parse(b.name()), Some(b));
        }
        assert_eq!(Backend::parse("x"), None);
    }
}
