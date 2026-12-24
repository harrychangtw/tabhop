//! Encoded images (favicons, Zen's page images) decoded to small CGImages. For worker threads:
//! decoding is what would hold up the panel.

use crate::ffi::*;
use crate::thumbs::scale_to;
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

/// `image` as decoded pixels, scaled down to fit in `room` pixels.
fn decoded(image: &Cf, room: (f64, f64)) -> Option<Cf> {
    let (w, h) = unsafe { (CGImageGetWidth(image.0), CGImageGetHeight(image.0)) };
    scale_to(image, shrink(w as f64, h as f64, room))
}

/// The last chunk of every whole PNG, `IEND`, which is always the same.
const PNG_END: &[u8] = b"\0\0\0\0IEND\xae\x42\x60\x82";

/// The PNG at `path`, scaled down to fit in `room` pixels. `None` if it is missing, not an
/// image, or cut short, which ImageIO would draw part blank.
pub fn png(path: &Path, room: (f64, f64)) -> Option<Cf> {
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
        decoded(&image, room)
    }
}

/// A favicon (PNG, ICO, SVG), scaled down to fit in a square of `side` pixels. `None` if
/// AppKit cannot read it. An SVG is drawn at that size.
pub fn icon(bytes: &[u8], side: f64) -> Option<Cf> {
    autoreleasepool(|_| {
        let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(bytes))?;
        let size = image.size();
        if !image.isValid() || size.width <= 0.0 || size.height <= 0.0 {
            return None;
        }
        let by = side / size.width.max(size.height);
        let mut rect = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(size.width * by, size.height * by),
        );
        let cg = unsafe { image.CGImageForProposedRect_context_hints(&mut rect, None, None) }?;
        decoded(&Cf::retain((&raw const *cg).cast()), (side, side))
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

    fn size(image: &Cf) -> (usize, usize) {
        unsafe { (CGImageGetWidth(image.0), CGImageGetHeight(image.0)) }
    }

    /// `png` on a temporary file holding `bytes`.
    fn read(name: &str, bytes: &[u8]) -> Option<(usize, usize)> {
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
        assert_eq!(read("whole.png", &noise(560, 380)), Some((368, 250)));
    }

    #[test]
    fn a_missing_or_damaged_page_image_is_none() {
        assert!(png(Path::new("/nonexistent/x.png"), (400.0, 250.0)).is_none());
        assert_eq!(read("empty.png", b""), None);
        assert_eq!(read("text.png", b"not an image"), None);
        let whole = noise(560, 380);
        assert_eq!(read("half.png", &whole[..whole.len() / 2]), None);
        assert_eq!(read("head.png", &whole[..60]), None);
        // An end without the image before it.
        assert_eq!(read("end.png", &whole[whole.len() - 40..]), None);
    }

    #[test]
    fn icons_fit_their_square() {
        assert_eq!(
            icon(&noise(256, 128), 96.0).as_ref().map(size),
            Some((96, 48))
        );
        assert_eq!(
            icon(&noise(16, 16), 96.0).as_ref().map(size),
            Some((16, 16))
        );
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16"/></svg>"#;
        assert_eq!(icon(svg, 96.0).as_ref().map(size), Some((96, 96)));
        assert!(icon(b"nope", 96.0).is_none());
    }
}
