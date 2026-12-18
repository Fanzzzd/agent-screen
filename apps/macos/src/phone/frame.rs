//! Decode PNG/JPEG phone screenshots into IOSurface-backed 420f
//! `CVPixelBuffer`s so GPUI's Metal `surface` element draws live phone screens
//! with zero-copy GPU texture binding, identical to virtual Agent Displays.

use objc2_core_foundation::{CFData, CFDictionary, CFRetained, CFString};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddressOfPlane,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
};
use std::ffi::c_void;
use std::ptr::NonNull;

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageSourceCreateWithData(data: *const c_void, options: *const c_void) -> *mut c_void;
    fn CGImageSourceCreateImageAtIndex(
        source: *const c_void,
        index: usize,
        options: *const c_void,
    ) -> *mut c_void;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGImageGetWidth(image: *const c_void) -> usize;
    fn CGImageGetHeight(image: *const c_void) -> usize;
    fn CGContextDrawImage(
        context: *const c_void,
        rect: objc2_core_foundation::CGRect,
        image: *const c_void,
    );
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
}

struct CfGuard(*mut c_void);
impl Drop for CfGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

/// Fast O(1) PNG dimension parser from the IHDR chunk.
pub fn png_dimensions(data: &[u8]) -> Option<(u32, u32)> {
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
pub fn decode_to_pixel_buffer(
    bytes: &[u8],
    max_dim: Option<usize>,
) -> Result<(CFRetained<CVPixelBuffer>, u32, u32), String> {
    if bytes.is_empty() {
        return Err("empty image data".into());
    }
    let cf_data = CFData::from_bytes(bytes);
    let source = unsafe {
        CGImageSourceCreateWithData(
            CFRetained::as_ptr(&cf_data).as_ptr().cast(),
            std::ptr::null(),
        )
    };
    if source.is_null() {
        return Err("could not create CGImageSource".into());
    }
    let _source_guard = CfGuard(source);

    let cg_image = unsafe { CGImageSourceCreateImageAtIndex(source, 0, std::ptr::null()) };
    if cg_image.is_null() {
        return Err("could not decode phone screenshot image".into());
    }
    let _image_guard = CfGuard(cg_image);

    let orig_w = unsafe { CGImageGetWidth(cg_image) };
    let orig_h = unsafe { CGImageGetHeight(cg_image) };
    if orig_w == 0 || orig_h == 0 {
        return Err("decoded phone image has zero dimensions".into());
    }

    let (mut dst_w, mut dst_h) = (orig_w, orig_h);
    if let Some(cap) = max_dim {
        let longest = dst_w.max(dst_h);
        if longest > cap && cap >= 2 {
            let scale = cap as f64 / longest as f64;
            dst_w = ((dst_w as f64 * scale).round() as usize).max(2);
            dst_h = ((dst_h as f64 * scale).round() as usize).max(2);
        }
    }
    // 420f subsampling requires even width and height.
    dst_w = (dst_w & !1).max(2);
    dst_h = (dst_h & !1).max(2);

    let bytes_per_row = dst_w * 4;
    let mut rgba = vec![0u8; bytes_per_row * dst_h];
    let space = objc2_core_graphics::CGColorSpace::new_device_rgb().ok_or("no RGB color space")?;
    let ctx = unsafe {
        objc2_core_graphics::CGBitmapContextCreate(
            rgba.as_mut_ptr().cast(),
            dst_w,
            dst_h,
            8,
            bytes_per_row,
            Some(&space),
            objc2_core_graphics::CGImageAlphaInfo::PremultipliedLast.0,
        )
    }
    .ok_or("could not create bitmap context for phone frame")?;

    unsafe {
        CGContextDrawImage(
            objc2_core_foundation::CFRetained::as_ptr(&ctx)
                .as_ptr()
                .cast(),
            objc2_core_foundation::CGRect::new(
                objc2_core_foundation::CGPoint::new(0.0, 0.0),
                objc2_core_foundation::CGSize::new(dst_w as f64, dst_h as f64),
            ),
            cg_image,
        );
    }

    let pb = rgba_to_nv12_pixel_buffer(&rgba, dst_w, dst_h)?;
    Ok((pb, orig_w as u32, orig_h as u32))
}

/// Convert RGBA8 pixels (`width` × `height`, both even) into an IOSurface-backed
/// `kCVPixelFormatType_420YpCbCr8BiPlanarFullRange` `CVPixelBuffer`.
pub fn rgba_to_nv12_pixel_buffer(
    rgba: &[u8],
    width: usize,
    height: usize,
) -> Result<CFRetained<CVPixelBuffer>, String> {
    let iosurface_key = CFString::from_static_str("IOSurfaceProperties");
    let empty_dict = CFDictionary::<CFString, CFString>::empty();
    let attrs = CFDictionary::from_slices(&[&*iosurface_key], &[&*empty_dict]);

    let mut raw: *mut CVPixelBuffer = std::ptr::null_mut();
    let status = unsafe {
        CVPixelBufferCreate(
            None,
            width,
            height,
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            Some(attrs.as_opaque()),
            NonNull::from(&mut raw),
        )
    };
    let Some(ptr) = NonNull::new(raw).filter(|_| status == 0) else {
        return Err(format!("CVPixelBufferCreate failed ({status})"));
    };
    struct PixelBufferLock<'a>(&'a CVPixelBuffer);
    impl Drop for PixelBufferLock<'_> {
        fn drop(&mut self) {
            unsafe {
                CVPixelBufferUnlockBaseAddress(self.0, CVPixelBufferLockFlags::empty());
            }
        }
    }

    let pb = unsafe { CFRetained::from_raw(ptr) };
    if unsafe { CVPixelBufferLockBaseAddress(&pb, CVPixelBufferLockFlags::empty()) } != 0 {
        return Err("could not lock CVPixelBuffer".into());
    }
    let _lock = PixelBufferLock(&pb);

    let y_stride = CVPixelBufferGetBytesPerRowOfPlane(&pb, 0);
    let uv_stride = CVPixelBufferGetBytesPerRowOfPlane(&pb, 1);
    let y_base = CVPixelBufferGetBaseAddressOfPlane(&pb, 0).cast::<u8>();
    let uv_base = CVPixelBufferGetBaseAddressOfPlane(&pb, 1).cast::<u8>();

    if y_base.is_null() || uv_base.is_null() {
        return Err("could not map CVPixelBuffer plane addresses".into());
    }
    // Full-range BT.601 RGB -> YCbCr conversion (matches GPUI's Metal 420f shader).
    for y in 0..height {
        let row = &rgba[y * width * 4..(y + 1) * width * 4];
        let y_row = unsafe { std::slice::from_raw_parts_mut(y_base.add(y * y_stride), width) };
        for x in 0..width {
            let r = row[x * 4] as i32;
            let g = row[x * 4 + 1] as i32;
            let b = row[x * 4 + 2] as i32;
            let yv = ((77 * r + 150 * g + 29 * b + 128) >> 8).clamp(0, 255) as u8;
            y_row[x] = yv;
        }
        if y % 2 == 0 {
            let uv_row =
                unsafe { std::slice::from_raw_parts_mut(uv_base.add((y / 2) * uv_stride), width) };
            let next_row = &rgba[(y + 1) * width * 4..(y + 2) * width * 4];
            for x in (0..width).step_by(2) {
                let r = (row[x * 4] as i32
                    + row[(x + 1) * 4] as i32
                    + next_row[x * 4] as i32
                    + next_row[(x + 1) * 4] as i32)
                    >> 2;
                let g = (row[x * 4 + 1] as i32
                    + row[(x + 1) * 4 + 1] as i32
                    + next_row[x * 4 + 1] as i32
                    + next_row[(x + 1) * 4 + 1] as i32)
                    >> 2;
                let b = (row[x * 4 + 2] as i32
                    + row[(x + 1) * 4 + 2] as i32
                    + next_row[x * 4 + 2] as i32
                    + next_row[(x + 1) * 4 + 2] as i32)
                    >> 2;
                let cb = (((-43 * r - 85 * g + 128 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                let cr = (((128 * r - 107 * g - 21 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
                uv_row[x] = cb;
                uv_row[x + 1] = cr;
            }
        }
    }
    drop(_lock);
    Ok(pb)
}

/// Parse Android's uncompressed `adb exec-out screencap` output directly into an
/// IOSurface-backed 420f `CVPixelBuffer`, bypassing slow on-device PNG compression
/// and host-side PNG decoding (3–5x faster for live preview).
///
/// Android screencap binary header:
/// - Android <= 8: 12 bytes `[width: u32 LE, height: u32 LE, format: u32 LE]`
/// - Android >= 9: 16 bytes `[width: u32 LE, height: u32 LE, format: u32 LE, colorspace: u32 LE]`
///
/// Only `format == 1` (`PIXEL_FORMAT_RGBA_8888`) is decoded here.
pub fn decode_android_raw_screencap(
    bytes: &[u8],
    max_dim: Option<usize>,
) -> Result<(CFRetained<CVPixelBuffer>, u32, u32), String> {
    let (w, h, pixels) = parse_android_raw_header(bytes)?;
    let (mut dst_w, mut dst_h) = (w, h);
    if let Some(cap) = max_dim {
        let longest = dst_w.max(dst_h);
        if longest > cap && cap >= 2 {
            let scale = cap as f64 / longest as f64;
            dst_w = ((dst_w as f64 * scale).round() as usize).max(2);
            dst_h = ((dst_h as f64 * scale).round() as usize).max(2);
        }
    }
    dst_w = (dst_w & !1).max(2);
    dst_h = (dst_h & !1).max(2);

    let pb = if dst_w == w && dst_h == h {
        rgba_to_nv12_pixel_buffer(pixels, dst_w, dst_h)?
    } else {
        let mut scaled = vec![0u8; dst_w * dst_h * 4];
        for dy in 0..dst_h {
            let sy = (dy * h) / dst_h;
            let src_row = &pixels[sy * w * 4..(sy + 1) * w * 4];
            let dst_row = &mut scaled[dy * dst_w * 4..(dy + 1) * dst_w * 4];
            for dx in 0..dst_w {
                let sx = (dx * w) / dst_w;
                let si = sx * 4;
                let di = dx * 4;
                dst_row[di..di + 4].copy_from_slice(&src_row[si..si + 4]);
            }
        }
        rgba_to_nv12_pixel_buffer(&scaled, dst_w, dst_h)?
    };
    Ok((pb, w as u32, h as u32))
}

fn parse_android_raw_header(bytes: &[u8]) -> Result<(usize, usize, &[u8]), String> {
    if bytes.len() < 16 {
        return Err("android raw screencap too short".into());
    }
    let w = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let h = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    let format = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if format != 1 || w == 0 || h == 0 || w > 8192 || h > 8192 {
        return Err(format!(
            "unsupported android raw screencap header ({w}x{h}, fmt={format})"
        ));
    }
    let payload_len = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .ok_or("android raw screencap dimensions overflow")?;
    for header_len in [16usize, 12usize] {
        if bytes.len() >= header_len + payload_len && bytes.len() <= header_len + payload_len + 64 {
            return Ok((w, h, &bytes[header_len..header_len + payload_len]));
        }
    }
    Err(format!(
        "android raw screencap size mismatch: got {}, expected {} + 12/16",
        bytes.len(),
        payload_len
    ))
}

/// Generate a solid dark-slate test PNG for synthetic e2e/debug phones.
pub fn solid_test_png(width: u32, height: u32) -> Result<Vec<u8>, String> {
    use objc2_core_graphics::{CGBitmapContextCreateImage, CGContext};
    let (w, h) = (width.max(2) as usize, height.max(2) as usize);
    let space = objc2_core_graphics::CGColorSpace::new_device_rgb().ok_or("no color space")?;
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
    CGContext::set_rgb_fill_color(Some(&ctx), 0.11, 0.12, 0.15, 1.0);
    CGContext::fill_rect(
        Some(&ctx),
        objc2_core_foundation::CGRect::new(
            objc2_core_foundation::CGPoint::new(0.0, 0.0),
            objc2_core_foundation::CGSize::new(w as f64, h as f64),
        ),
    );
    // Subtle header accent bar so test frames are visibly non-blank.
    CGContext::set_rgb_fill_color(Some(&ctx), 0.22, 0.45, 0.85, 1.0);
    CGContext::fill_rect(
        Some(&ctx),
        objc2_core_foundation::CGRect::new(
            objc2_core_foundation::CGPoint::new(0.0, (h as f64) * 0.88),
            objc2_core_foundation::CGSize::new(w as f64, (h as f64) * 0.12),
        ),
    );
    let image = CGBitmapContextCreateImage(Some(&ctx)).ok_or("could not snapshot test bitmap")?;
    let shot = crate::mac::screenshot::encode_cg_image(
        objc2_core_foundation::CFRetained::as_ptr(&image)
            .as_ptr()
            .cast(),
        w,
        h,
        crate::mac::screenshot::Format::Png,
    )?;
    Ok(shot.data)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn parses_android_raw_screencap_12_and_16_byte_headers() {
        let pixels = vec![128u8; 4 * 4 * 4];
        let mut raw16 = Vec::new();
        raw16.extend_from_slice(&4u32.to_le_bytes());
        raw16.extend_from_slice(&4u32.to_le_bytes());
        raw16.extend_from_slice(&1u32.to_le_bytes());
        raw16.extend_from_slice(&0u32.to_le_bytes());
        raw16.extend_from_slice(&pixels);
        let (w, h, body) = parse_android_raw_header(&raw16).unwrap();
        assert_eq!((w, h, body.len()), (4, 4, 64));

        let mut raw12 = Vec::new();
        raw12.extend_from_slice(&4u32.to_le_bytes());
        raw12.extend_from_slice(&4u32.to_le_bytes());
        raw12.extend_from_slice(&1u32.to_le_bytes());
        raw12.extend_from_slice(&pixels);
        let (w, h, body) = parse_android_raw_header(&raw12).unwrap();
        assert_eq!((w, h, body.len()), (4, 4, 64));

        // Non-RGBA format (e.g. RGB_565 = 4) is rejected so caller falls back to PNG.
        let mut bad = raw16.clone();
        bad[8..12].copy_from_slice(&4u32.to_le_bytes());
        assert!(parse_android_raw_header(&bad).is_err());
    }
}
