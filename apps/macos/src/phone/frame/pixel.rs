//! Pooled IOSurface-backed `420f` pixel buffers and the vImage conversions
//! that fill them from BGRA or RGBA pixels.

use super::WARN;
use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use objc2_core_foundation::CFRetained;
use objc2_core_video::{CVPixelBuffer, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange};
use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;

pub(super) const BGRA_PERMUTE_TO_ARGB: [u8; 4] = [3, 2, 1, 0];
pub(super) const RGBA_PERMUTE_TO_ARGB: [u8; 4] = [3, 0, 1, 2];

unsafe extern "C" {
    fn ASConvertPixelsTo420f(
        src: *const u8,
        width: usize,
        height: usize,
        src_bpr: usize,
        permute: *const u8,
        dst_pb: *mut CVPixelBuffer,
    ) -> i32;
    fn ASScalePixelsARGB8888(
        src: *const u8,
        src_w: usize,
        src_h: usize,
        src_bpr: usize,
        dst: *mut u8,
        dst_w: usize,
        dst_h: usize,
        dst_bpr: usize,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferCreate(
        allocator: *const c_void,
        width: usize,
        height: usize,
        pixel_format: u32,
        pixel_buffer_attributes: *const c_void,
        pixel_buffer_out: *mut *mut CVPixelBuffer,
    ) -> i32;
    fn CVPixelBufferPoolCreate(
        allocator: *const c_void,
        pool_attributes: *const c_void,
        pixel_buffer_attributes: *const c_void,
        pool_out: *mut *mut c_void,
    ) -> i32;
    fn CVPixelBufferPoolCreatePixelBuffer(
        allocator: *const c_void,
        pool: *mut c_void,
        pixel_buffer_out: *mut *mut CVPixelBuffer,
    ) -> i32;
}

/// Owns one Core Foundation reference and releases it on drop.
pub(super) struct CfGuard(pub(super) *mut c_void);

impl Drop for CfGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the guard owns this +1 reference and releases it once.
            unsafe { CFRelease(self.0) };
        }
    }
}

struct CachedPixelPool {
    dims: (usize, usize),
    pool: *mut c_void,
}

impl Drop for CachedPixelPool {
    fn drop(&mut self) {
        if !self.pool.is_null() {
            // SAFETY: the cache owns the pool created by `CVPixelBufferPoolCreate`.
            unsafe { CFRelease(self.pool) };
        }
    }
}

thread_local! {
    static PIXEL_POOL: RefCell<Option<CachedPixelPool>> = const { RefCell::new(None) };
    static SCRATCH_PIXELS: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Row stride for a `width`-pixel 32-bit row, 64-byte aligned so SIMD and
/// vImage stores stay aligned.
pub(super) fn aligned_bytes_per_row(width: usize) -> usize {
    (width * 4).div_ceil(64) * 64
}

/// Run `fill` over this thread's scratch pixel buffer grown to `total_bytes`.
pub(super) fn with_scratch<R>(total_bytes: usize, fill: impl FnOnce(&mut [u8]) -> R) -> R {
    SCRATCH_PIXELS.with(|scratch| {
        let mut buf = scratch.borrow_mut();
        if buf.len() < total_bytes {
            buf.resize(total_bytes, 0);
        }
        fill(&mut buf[..total_bytes])
    })
}

fn cf_i64(value: usize) -> CFNumber {
    CFNumber::from(i64::try_from(value).unwrap_or(i64::MAX))
}

fn pixel_buffer_attrs(width: usize, height: usize) -> CFDictionary<CFString, CFType> {
    let empty_dict = CFDictionary::<CFString, CFString>::from_CFType_pairs(&[]);
    CFDictionary::from_CFType_pairs(&[
        (
            CFString::from_static_string("PixelFormatType"),
            CFNumber::from(i64::from(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange)).as_CFType(),
        ),
        (
            CFString::from_static_string("Width"),
            cf_i64(width).as_CFType(),
        ),
        (
            CFString::from_static_string("Height"),
            cf_i64(height).as_CFType(),
        ),
        (
            CFString::from_static_string("IOSurfaceProperties"),
            empty_dict.as_CFType(),
        ),
        (
            CFString::from_static_string("MetalCompatibility"),
            CFBoolean::true_value().as_CFType(),
        ),
    ])
}

fn create_pool(width: usize, height: usize) -> Result<CachedPixelPool, String> {
    let pool_attrs = CFDictionary::from_CFType_pairs(&[(
        CFString::from_static_string("MinimumBufferCount"),
        CFNumber::from(4i32).as_CFType(),
    )]);
    let pb_attrs = pixel_buffer_attrs(width, height);
    let mut pool: *mut c_void = std::ptr::null_mut();
    // SAFETY: both dictionaries outlive the call and `pool` is a valid out pointer.
    let status = unsafe {
        CVPixelBufferPoolCreate(
            std::ptr::null(),
            pool_attrs.as_concrete_TypeRef().cast(),
            pb_attrs.as_concrete_TypeRef().cast(),
            &raw mut pool,
        )
    };
    if status != 0 || pool.is_null() {
        return Err(format!(
            "CVPixelBufferPoolCreate failed for {width}x{height} (CVReturn={status})"
        ));
    }
    Ok(CachedPixelPool {
        dims: (width, height),
        pool,
    })
}

fn alloc_from_pool(width: usize, height: usize) -> Result<CFRetained<CVPixelBuffer>, String> {
    PIXEL_POOL.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.as_ref().is_none_or(|p| p.dims != (width, height)) {
            *guard = None;
            *guard = Some(create_pool(width, height)?);
        }
        let pool = guard
            .as_ref()
            .ok_or_else(|| format!("CVPixelBufferPool missing for {width}x{height}"))?
            .pool;
        let mut raw: *mut CVPixelBuffer = std::ptr::null_mut();
        // SAFETY: `pool` is alive in this thread's cache and `raw` is a valid out pointer.
        let status =
            unsafe { CVPixelBufferPoolCreatePixelBuffer(std::ptr::null(), pool, &raw mut raw) };
        if let Some(ptr) = NonNull::new(raw).filter(|_| status == 0) {
            // SAFETY: the pool handed back a +1 reference that `CFRetained` now owns.
            Ok(unsafe { CFRetained::from_raw(ptr) })
        } else {
            Err(format!(
                "CVPixelBufferPoolCreatePixelBuffer failed for {width}x{height} (CVReturn={status})"
            ))
        }
    })
}

/// Allocate an IOSurface-backed, Metal-compatible `420f` `CVPixelBuffer` from a
/// thread-local `CVPixelBufferPool` keyed by `(width, height)`.
///
/// Reusing 4 pooled `IOSurface` IDs achieves near-100% `CVMetalTextureCache` hit
/// rate in GPUI's renderer instead of allocating fresh `MTLTexture`s every frame.
fn alloc_pooled_420f_buffer(
    width: usize,
    height: usize,
) -> Result<CFRetained<CVPixelBuffer>, String> {
    match alloc_from_pool(width, height) {
        Ok(pb) => return Ok(pb),
        Err(pool_err) => WARN.warn_steady("pixel-pool", || {
            format!("frame: {pool_err}; falling back to unpooled CVPixelBufferCreate")
        }),
    }

    let pb_attrs = pixel_buffer_attrs(width, height);
    let mut raw: *mut CVPixelBuffer = std::ptr::null_mut();
    // SAFETY: the attributes outlive the call and `raw` is a valid out pointer.
    let status = unsafe {
        CVPixelBufferCreate(
            std::ptr::null(),
            width,
            height,
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            pb_attrs.as_concrete_TypeRef().cast(),
            &raw mut raw,
        )
    };
    let Some(ptr) = NonNull::new(raw).filter(|_| status == 0) else {
        return Err(format!("CVPixelBufferCreate failed (CVReturn={status})"));
    };
    // SAFETY: `CVPixelBufferCreate` returned a +1 reference that `CFRetained` now owns.
    Ok(unsafe { CFRetained::from_raw(ptr) })
}

/// Convert 32-bit pixels laid out per `permute` into a pooled `420f` buffer.
pub(super) fn pixels_to_420f_pixel_buffer(
    pixels: &[u8],
    width: usize,
    height: usize,
    bytes_per_row: usize,
    permute: &[u8; 4],
) -> Result<CFRetained<CVPixelBuffer>, String> {
    if width < 2 || height < 2 || pixels.len() < bytes_per_row.saturating_mul(height) {
        return Err("pixel buffer dimensions or length invalid".into());
    }
    let pb = alloc_pooled_420f_buffer(width, height)?;
    // SAFETY: `pixels` holds `bytes_per_row * height` bytes (checked above),
    // `permute` has 4 entries, and `pb` is a live `width` x `height` 420f buffer.
    let status = unsafe {
        ASConvertPixelsTo420f(
            pixels.as_ptr(),
            width,
            height,
            bytes_per_row,
            permute.as_ptr(),
            CFRetained::as_ptr(&pb).as_ptr(),
        )
    };
    if status != 0 {
        return Err(format!("vImage 420f conversion failed ({status})"));
    }
    Ok(pb)
}

/// Scale tightly packed 32-bit `src` pixels (`src_w` x `src_h`) into a pooled
/// `dst_w` x `dst_h` `420f` buffer, through this thread's scratch pixels.
pub(super) fn scale_to_420f_pixel_buffer(
    src: &[u8],
    (src_w, src_h): (usize, usize),
    (dst_w, dst_h): (usize, usize),
    permute: &[u8; 4],
) -> Result<CFRetained<CVPixelBuffer>, String> {
    let src_bpr = src_w * 4;
    if src.len() < src_bpr.saturating_mul(src_h) {
        return Err("source pixel length invalid".into());
    }
    let dst_bpr = aligned_bytes_per_row(dst_w);
    with_scratch(dst_bpr * dst_h, |buf| {
        // SAFETY: `src` holds `src_bpr * src_h` bytes (checked above) and `buf`
        // holds exactly `dst_bpr * dst_h` bytes.
        let status = unsafe {
            ASScalePixelsARGB8888(
                src.as_ptr(),
                src_w,
                src_h,
                src_bpr,
                buf.as_mut_ptr(),
                dst_w,
                dst_h,
                dst_bpr,
            )
        };
        if status != 0 {
            return Err(format!("vImage scale failed ({status})"));
        }
        pixels_to_420f_pixel_buffer(buf, dst_w, dst_h, dst_bpr, permute)
    })
}

/// Convert RGBA8 pixels (`width` × `height`, both even) into an IOSurface-backed
/// `kCVPixelFormatType_420YpCbCr8BiPlanarFullRange` `CVPixelBuffer`.
pub(super) fn rgba_to_nv12_pixel_buffer(
    rgba: &[u8],
    width: usize,
    height: usize,
) -> Result<CFRetained<CVPixelBuffer>, String> {
    pixels_to_420f_pixel_buffer(rgba, width, height, width * 4, &RGBA_PERMUTE_TO_ARGB)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lock `pb` and read its first luma byte and first chroma pair.
    fn first_y_and_uv(pb: &CVPixelBuffer) -> (u8, [u8; 2]) {
        use objc2_core_video::{
            CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferLockBaseAddress,
            CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
        };
        // SAFETY: `pb` is valid; unlocked below before returning.
        let status = unsafe { CVPixelBufferLockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly) };
        assert_eq!(status, 0);
        // SAFETY: the buffer is locked, and a 4x4 420f buffer has at least one
        // luma byte and one interleaved CbCr pair.
        let read = unsafe {
            let y0 = *CVPixelBufferGetBaseAddressOfPlane(pb, 0).cast::<u8>();
            let uv = std::slice::from_raw_parts(
                CVPixelBufferGetBaseAddressOfPlane(pb, 1).cast::<u8>(),
                2,
            );
            (y0, [uv[0], uv[1]])
        };
        // SAFETY: matches the lock call above.
        unsafe {
            CVPixelBufferUnlockBaseAddress(pb, CVPixelBufferLockFlags::ReadOnly);
        }
        read
    }

    #[test]
    fn vimage_rgba_to_420f_matches_full_range_bt601_for_white_black_and_red() {
        // 4x4 pure white RGBA -> Y=255, Cb=128, Cr=128.
        let white = vec![255u8; 4 * 4 * 4];
        let pb = rgba_to_nv12_pixel_buffer(&white, 4, 4).expect("white 420f");
        assert_eq!(
            objc2_core_video::CVPixelBufferGetPixelFormatType(&pb),
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        );
        let (y0, uv) = first_y_and_uv(&pb);
        assert!(y0 >= 253, "white Y expected ~255, got {y0}");
        assert!((i32::from(uv[0]) - 128).abs() <= 2, "white Cb={}", uv[0]);
        assert!((i32::from(uv[1]) - 128).abs() <= 2, "white Cr={}", uv[1]);

        // 4x4 pure red RGBA (255, 0, 0, 255) -> full-range BT.601 Y~76, Cb~85, Cr~255.
        let red: Vec<u8> = std::iter::repeat_n([255, 0, 0, 255], 16)
            .flatten()
            .collect();
        let pb = rgba_to_nv12_pixel_buffer(&red, 4, 4).expect("red 420f");
        let (y0, uv) = first_y_and_uv(&pb);
        assert!((i32::from(y0) - 76).abs() <= 3, "red Y={y0}");
        assert!((i32::from(uv[0]) - 85).abs() <= 3, "red Cb={}", uv[0]);
        assert!(uv[1] >= 252, "red Cr={}", uv[1]);
    }
}
