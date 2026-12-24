//! Encoded images (favicons, Zen's page images) decoded to small CGImages. For worker threads:
//! decoding is what would hold up the panel.

use crate::ffi::*;
use crate::thumbs::{draw_on, scale_to};
use objc2::AnyThread;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSImage;
use objc2_foundation::{NSData, NSPoint, NSRect, NSSize};
use std::path::Path;

/// The size of a `w` by `h` image scaled down to fit in `room` (w, h), never up. At least 1x1.
fn shrink(w: f64, h: f64, room: (f64, f64)) -> (usize, usize) {
    let by = (room.0 / w).min(room.1 / h).min(1.0);
    let side = |s: f64| (s * by).round().max(1.0) as usize;
    (side(w), side(h))
}

fn size(image: &Cf) -> (f64, f64) {
    unsafe {
        (
            CGImageGetWidth(image.0) as f64,
            CGImageGetHeight(image.0) as f64,
        )
    }
}

/// The last chunk of every whole PNG, `IEND`, which is always the same.
const PNG_END: &[u8] = b"\0\0\0\0IEND\xae\x42\x60\x82";

/// The most pixels decoded for one small image, and bytes read: Zen's are 560 by 380. A
/// damaged file can claim any size.
const MOST_PIXELS: f64 = 16e6;
const MOST_BYTES: u64 = 32 << 20;

/// The PNG at `path`, scaled down to fit in `room` pixels. `None` if it is missing, not an
/// image, far too large, or cut short, which ImageIO would draw part blank.
pub fn png(path: &Path, room: (f64, f64)) -> Option<Cf> {
    if std::fs::metadata(path).ok()?.len() > MOST_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if !bytes.ends_with(PNG_END) {
        return None;
    }
    unsafe {
        let data = Cf::new(CFDataCreate(
            std::ptr::null(),
            bytes.as_ptr(),
            bytes.len() as isize,
        ))?;
        let source = Cf::new(CGImageSourceCreateWithData(data.0, std::ptr::null()))?;
        let image = Cf::new(CGImageSourceCreateImageAtIndex(
            source.0,
            0,
            std::ptr::null(),
        ))?;
        // Known without decoding.
        let (w, h) = size(&image);
        if w * h > MOST_PIXELS {
            return None;
        }
        scale_to(&image, shrink(w, h, room))
    }
}

/// How much of an app icon's square its picture fills; the rest is a clear margin.
const ICON_FILL: f64 = 824.0 / 1024.0;

/// A favicon (PNG, ICO, SVG) on a clear square of at most `side` pixels, with the margin app
/// icons have, so both look the same size. `None` if AppKit cannot read it. An SVG is drawn
/// at that size; a small bitmap is not enlarged.
pub fn icon(bytes: &[u8], side: f64) -> Option<Cf> {
    autoreleasepool(|_| {
        let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(bytes))?;
        let points = image.size();
        if !image.isValid() || points.width <= 0.0 || points.height <= 0.0 {
            return None;
        }
        let room = side * ICON_FILL;
        let by = room / points.width.max(points.height);
        let mut rect = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(points.width * by, points.height * by),
        );
        let cg = unsafe { image.CGImageForProposedRect_context_hints(&mut rect, None, None) }?;
        let cg = Cf::retain((&raw const *cg).cast());
        let (w, h) = size(&cg);
        if w * h > MOST_PIXELS {
            return None;
        }
        let by = (room / w.max(h)).min(1.0);
        let (w, h) = (w * by, h * by);
        let canvas = (w.max(h) / ICON_FILL).round().max(1.0);
        let at = CGRect {
            x: (canvas - w) / 2.0,
            y: (canvas - h) / 2.0,
            w,
            h,
        };
        draw_on((canvas as usize, canvas as usize), &cg, at)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `w` by `h` PNG.
    fn noise(w: usize, h: usize) -> Vec<u8> {
        use objc2_app_kit::{NSBitmapImageFileType, NSBitmapImageRep, NSDeviceRGBColorSpace};
        use objc2_foundation::NSDictionary;
        let rep = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(), std::ptr::null_mut(), w as isize, h as isize, 8, 4, true, false,
                NSDeviceRGBColorSpace, 0, 0,
            )
        }
        .unwrap();
        // Noise, so the file has a body worth cutting.
        let len = rep.bytesPerRow() as usize * h;
        let px = unsafe { std::slice::from_raw_parts_mut(rep.bitmapData(), len) };
        let mut x = 1u32;
        for (i, b) in px.iter_mut().enumerate() {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *b = if i % 4 == 3 { 255 } else { (x >> 24) as u8 };
        }
        unsafe {
            rep.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
        }
        .unwrap()
        .to_vec()
    }

    /// `png` on a temporary file holding `bytes`.
    fn read(name: &str, bytes: &[u8]) -> Option<(f64, f64)> {
        let path = std::env::temp_dir().join(format!("tabhop-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let out = png(&path, (400.0, 250.0));
        std::fs::remove_file(&path).unwrap();
        out.as_ref().map(size)
    }

    #[test]
    fn shrink_keeps_aspect_and_never_grows() {
        assert_eq!(shrink(560.0, 380.0, (400.0, 250.0)), (368, 250));
        assert_eq!(shrink(16.0, 16.0, (96.0, 96.0)), (16, 16));
        assert_eq!(shrink(10_000.0, 1.0, (100.0, 100.0)), (100, 1));
    }

    #[test]
    fn a_page_image_is_decoded_at_tile_size() {
        assert_eq!(read("whole.png", &noise(560, 380)), Some((368.0, 250.0)));
    }

    #[test]
    fn a_missing_or_damaged_page_image_is_none() {
        assert!(png(Path::new("/nonexistent/x.png"), (400.0, 250.0)).is_none());
        assert_eq!(read("empty.png", b""), None);
        assert_eq!(read("text.png", b"not an image"), None);
        let whole = noise(560, 380);
        assert_eq!(read("half.png", &whole[..whole.len() / 2]), None);
        assert_eq!(read("head.png", &whole[..60]), None);
        // Whole, but claiming to be 30000 by 30000.
        let mut huge = whole.clone();
        huge[16..20].copy_from_slice(&30_000u32.to_be_bytes());
        huge[20..24].copy_from_slice(&30_000u32.to_be_bytes());
        assert_eq!(read("huge.png", &huge), None);
        // An end without the image before it.
        assert_eq!(read("end.png", &whole[whole.len() - 40..]), None);
    }

    #[test]
    fn icons_are_squares_no_larger_than_asked() {
        let side = |bytes: &[u8]| icon(bytes, 96.0).as_ref().map(size);
        assert_eq!(side(&noise(256, 128)), Some((96.0, 96.0)));
        // 16 pixels are kept as they are, with the margin around them.
        assert_eq!(side(&noise(16, 16)), Some((20.0, 20.0)));
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16"/></svg>"#;
        assert_eq!(side(svg), Some((96.0, 96.0)));
        assert_eq!(side(b"nope"), None);
    }
}
