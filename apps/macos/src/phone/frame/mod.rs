//! Decode PNG/JPEG phone screenshots into IOSurface-backed 420f
//! `CVPixelBuffer`s so GPUI's Metal `surface` element draws live phone screens
//! with zero-copy GPU texture binding, identical to virtual Agent Displays.
//!
//! Fast paths:
//! - Orientation-1 JPEGs: VideoToolbox hardware decode ([`jpeg_hw`]).
//! - PNG / rotated JPEG / fallback: ImageIO ([`imageio`]) + thread-local
//!   `CVPixelBufferPool` + `Accelerate/vImage` full-range BT.601 conversion ([`pixel`]).
//! - Android raw screencap: `Accelerate/vImage` scale + `420f` into pooled buffer
//!   ([`android_raw`]).

mod android_raw;
mod imageio;
mod jpeg_hw;
mod pixel;

pub(crate) use android_raw::decode_android_raw_screencap;

use super::WarnThrottle;
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGBitmapContextCreateImage, CGColorSpace, CGContext};
use objc2_core_video::CVPixelBuffer;
use std::time::Duration;

/// Per-frame decode fallbacks log at most once per path in this interval.
static WARN: WarnThrottle = WarnThrottle::new(Duration::from_secs(5));

/// Target size for a `orig_w` x `orig_h` image whose longest side is capped at
/// `max_dim`, rounded down to even sides as `420f` subsampling requires.
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "image sides stay far below 2^52 and the scaled result is positive"
)]
fn compute_target_dims(orig_w: usize, orig_h: usize, max_dim: Option<usize>) -> (usize, usize) {
    let (mut dst_w, mut dst_h) = (orig_w, orig_h);
    if let Some(cap) = max_dim {
        let longest = dst_w.max(dst_h);
        if longest > cap && cap >= 2 {
            let scale = cap as f64 / longest as f64;
            dst_w = ((dst_w as f64 * scale).round() as usize).max(2);
            dst_h = ((dst_h as f64 * scale).round() as usize).max(2);
        }
    }
    ((dst_w & !1).max(2), (dst_h & !1).max(2))
}

/// Fast O(1) PNG dimension parser from the IHDR chunk.
pub(crate) fn png_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    const SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if data.len() < 24 || data[..8] != SIG || &data[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
    let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
    (w > 0 && h > 0).then_some((w, h))
}

/// Decode encoded image bytes (PNG or JPEG) into an IOSurface-backed 420f
/// `CVPixelBuffer` (even dimensions) ready for GPUI `surface()`.
/// Blocking: call off the main thread.
pub(crate) fn decode_to_pixel_buffer(
    bytes: &[u8],
    max_dim: Option<usize>,
) -> Result<(CFRetained<CVPixelBuffer>, u32, u32), String> {
    if bytes.is_empty() {
        return Err("empty image data".into());
    }
    if bytes.starts_with(&[0xFF, 0xD8])
        && let Some(decoded) = jpeg_hw::try_decode(bytes, max_dim)
    {
        return Ok(decoded);
    }
    let (pb, orig_w, orig_h) = imageio::decode(bytes, max_dim)?;
    let side = |v: usize| u32::try_from(v).map_err(|_| format!("image side {v} too large"));
    Ok((pb, side(orig_w)?, side(orig_h)?))
}

#[expect(
    clippy::cast_precision_loss,
    reason = "frame sizes stay far below 2^52 pixels"
)]
fn rect(x: usize, y: f64, w: usize, h: f64) -> CGRect {
    CGRect::new(CGPoint::new(x as f64, y), CGSize::new(w as f64, h))
}

/// Generate a solid dark-slate test PNG for synthetic e2e/debug phones.
#[expect(
    clippy::cast_precision_loss,
    reason = "test frame sizes stay far below 2^52 pixels"
)]
pub(crate) fn solid_test_png(width: u32, height: u32) -> Result<Vec<u8>, String> {
    let w = usize::try_from(width.max(2)).map_err(|e| e.to_string())?;
    let h = usize::try_from(height.max(2)).map_err(|e| e.to_string())?;
    let space = CGColorSpace::new_device_rgb().ok_or("no color space")?;
    // SAFETY: a null data pointer asks CoreGraphics to allocate the bitmap.
    let ctx = unsafe {
        objc2_core_graphics::CGBitmapContextCreate(
            std::ptr::null_mut(),
            w,
            h,
            8,
            0,
            Some(&space),
            objc2_core_graphics::CGImageAlphaInfo::NoneSkipLast.0,
        )
    }
    .ok_or("could not create test bitmap")?;
    let hf = h as f64;
    CGContext::set_rgb_fill_color(Some(&ctx), 0.11, 0.12, 0.15, 1.0);
    CGContext::fill_rect(Some(&ctx), rect(0, 0.0, w, hf));
    // Subtle header accent bar so test frames are visibly non-blank.
    CGContext::set_rgb_fill_color(Some(&ctx), 0.22, 0.45, 0.85, 1.0);
    CGContext::fill_rect(Some(&ctx), rect(0, hf * 0.88, w, hf * 0.12));
    let image = CGBitmapContextCreateImage(Some(&ctx)).ok_or("could not snapshot test bitmap")?;
    let shot = crate::mac::screenshot::encode_cg_image(
        CFRetained::as_ptr(&image).as_ptr().cast(),
        w,
        h,
        crate::mac::screenshot::Format::Png,
    )?;
    Ok(shot.data)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use objc2_core_video::{
        CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth,
        kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
    };

    /// Encode a solid `width` x `height` JPEG through the app's screenshot encoder.
    pub(super) fn encode_test_jpeg(width: u32, height: u32) -> Vec<u8> {
        let (w, h) = (
            usize::try_from(width).unwrap(),
            usize::try_from(height).unwrap(),
        );
        let space = CGColorSpace::new_device_rgb().unwrap();
        // SAFETY: a null data pointer asks CoreGraphics to allocate the bitmap.
        let ctx = unsafe {
            objc2_core_graphics::CGBitmapContextCreate(
                std::ptr::null_mut(),
                w,
                h,
                8,
                0,
                Some(&space),
                objc2_core_graphics::CGImageAlphaInfo::NoneSkipLast.0,
            )
        }
        .unwrap();
        CGContext::set_rgb_fill_color(Some(&ctx), 0.9, 0.2, 0.3, 1.0);
        CGContext::fill_rect(Some(&ctx), rect(0, 0.0, w, f64::from(height)));
        let image = CGBitmapContextCreateImage(Some(&ctx)).unwrap();
        crate::mac::screenshot::encode_cg_image(
            CFRetained::as_ptr(&image).as_ptr().cast(),
            w,
            h,
            crate::mac::screenshot::Format::Jpeg,
        )
        .unwrap()
        .data
    }

    #[test]
    fn parses_png_ihdr_dimensions() {
        let mut fake = vec![137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13];
        fake.extend_from_slice(b"IHDR");
        fake.extend_from_slice(&1080u32.to_be_bytes());
        fake.extend_from_slice(&2400u32.to_be_bytes());
        assert_eq!(png_dimensions(&fake), Some((1080, 2400)));
        assert_eq!(png_dimensions(b"not a png"), None);
    }

    #[test]
    fn decode_takes_the_hardware_jpeg_path_and_downscales() {
        let jpg = encode_test_jpeg(320, 640);
        let (pb, orig_w, orig_h) = decode_to_pixel_buffer(&jpg, Some(320)).expect("decode jpeg");
        assert_eq!((orig_w, orig_h), (320, 640));
        assert_eq!(
            CVPixelBufferGetPixelFormatType(&pb),
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        );
        assert_eq!(
            (CVPixelBufferGetWidth(&pb), CVPixelBufferGetHeight(&pb)),
            (160, 320)
        );
    }
}
