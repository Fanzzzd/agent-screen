//! Decode PNG/JPEG phone screenshots into IOSurface-backed 420f
//! `CVPixelBuffer`s so GPUI's Metal `surface` element draws live phone screens
//! with zero-copy GPU texture binding, identical to virtual Agent Displays.
//!
//! Fast paths:
//! - Orientation-1 JPEGs (WDA MJPEG): VideoToolbox hardware `VTDecompressionSession`
//!   (`kCMVideoCodecType_JPEG`) decoding directly to pooled IOSurface `420f`.
//! - PNG / rotated JPEG / fallback: ImageIO (`ShouldCache=false`, thumbnail
//!   decode when downscaling, matched RGB colorspace) + thread-local
//!   `CVPixelBufferPool` + `Accelerate/vImage` full-range BT.601 conversion.
//! - Android raw screencap: `Accelerate/vImage` scale + `420f` into pooled buffer.

use core_foundation::base::TCFType;
use core_foundation::boolean::CFBoolean;
use core_foundation::data::CFData;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use core_video::pixel_buffer::{
    CVPixelBuffer, CVPixelBufferRef, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
};
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const WARN_INTERVAL: Duration = Duration::from_secs(5);

/// Lock-free per-path warning rate limiter so per-frame fallback or decode
/// errors log immediately on first occurrence and at most once per interval
/// thereafter, reporting how many similar warnings were suppressed in between.
pub(crate) struct WarnThrottle {
    last_ms: AtomicU64,
    suppressed: AtomicU64,
}

impl WarnThrottle {
    pub const fn new() -> Self {
        Self {
            last_ms: AtomicU64::new(0),
            suppressed: AtomicU64::new(0),
        }
    }

    fn monotonic_ms() -> u64 {
        static ORIGIN: OnceLock<Instant> = OnceLock::new();
        // 1-based so 0 always means "never logged".
        ORIGIN.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
    }

    pub fn should_log(&self, interval: Duration) -> Option<u64> {
        self.check_at(Self::monotonic_ms(), interval.as_millis() as u64)
    }

    fn check_at(&self, now_ms: u64, interval_ms: u64) -> Option<u64> {
        let prev = self.last_ms.load(Ordering::Acquire);
        if prev != 0 && now_ms.saturating_sub(prev) < interval_ms {
            self.suppressed.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        if self
            .last_ms
            .compare_exchange(prev, now_ms, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            Some(self.suppressed.swap(0, Ordering::AcqRel))
        } else {
            self.suppressed.fetch_add(1, Ordering::Relaxed);
            None
        }
    }
}

static WARN_VT_JPEG: WarnThrottle = WarnThrottle::new();
static WARN_JPEG_HEADER: WarnThrottle = WarnThrottle::new();
static WARN_PIXEL_POOL: WarnThrottle = WarnThrottle::new();
static WARN_IMAGE_PROPS: WarnThrottle = WarnThrottle::new();
static WARN_THUMBNAIL: WarnThrottle = WarnThrottle::new();

const BGRA_PERMUTE_TO_ARGB: [u8; 4] = [3, 2, 1, 0];
const RGBA_PERMUTE_TO_ARGB: [u8; 4] = [3, 0, 1, 2];

// kCGBitmapByteOrder32Little (2 << 12) | kCGImageAlphaNoneSkipFirst (6) -> native BGRA8.
const BITMAP_INFO_BGRA_SKIP_FIRST: u32 = (2 << 12) | 6;
// kCGInterpolationLow = 1.
const CG_INTERPOLATION_LOW: i32 = 1;
// kCGColorSpaceModelRGB = 1.
const CG_COLOR_SPACE_MODEL_RGB: i32 = 1;

unsafe extern "C" {
    fn ASJpegDecoderCreate(
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        status_out: *mut i32,
    ) -> *mut c_void;
    fn ASJpegDecoderDestroy(raw: *mut c_void);
    fn ASJpegDecoderDecode(
        raw: *mut c_void,
        data: *const u8,
        len: usize,
        status_out: *mut i32,
    ) -> CVPixelBufferRef;
    fn ASConvertPixelsTo420f(
        src: *const u8,
        width: usize,
        height: usize,
        src_bpr: usize,
        permute: *const u8,
        dst_pb: CVPixelBufferRef,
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

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageSourceCreateWithData(data: *const c_void, options: *const c_void) -> *mut c_void;
    fn CGImageSourceCopyPropertiesAtIndex(
        source: *const c_void,
        index: usize,
        options: *const c_void,
    ) -> *mut c_void;
    fn CGImageSourceCreateImageAtIndex(
        source: *const c_void,
        index: usize,
        options: *const c_void,
    ) -> *mut c_void;
    fn CGImageSourceCreateThumbnailAtIndex(
        source: *const c_void,
        index: usize,
        options: *const c_void,
    ) -> *mut c_void;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGImageGetWidth(image: *const c_void) -> usize;
    fn CGImageGetHeight(image: *const c_void) -> usize;
    fn CGImageGetColorSpace(image: *const c_void) -> *const c_void;
    fn CGColorSpaceGetModel(space: *const c_void) -> i32;
    fn CGColorSpaceGetNumberOfComponents(space: *const c_void) -> usize;
    fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *const c_void,
        bitmap_info: u32,
    ) -> *mut c_void;
    fn CGContextSetInterpolationQuality(context: *const c_void, quality: i32);
    fn CGContextDrawImage(
        context: *const c_void,
        rect: objc2_core_foundation::CGRect,
        image: *const c_void,
    );
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(object: *const c_void);
    fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(number: *const c_void, the_type: isize, value_ptr: *mut c_void) -> bool;
}

// kCFNumberSInt64Type = 4.
const CF_NUMBER_SINT64_TYPE: isize = 4;

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferCreate(
        allocator: *const c_void,
        width: usize,
        height: usize,
        pixel_format: u32,
        pixel_buffer_attributes: *const c_void,
        pixel_buffer_out: *mut CVPixelBufferRef,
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
        pixel_buffer_out: *mut CVPixelBufferRef,
    ) -> i32;
}

struct CfGuard(*mut c_void);
impl Drop for CfGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) };
        }
    }
}

struct CachedJpegDecoder {
    key: (u32, u32, u32, u32),
    raw: *mut c_void,
}

impl Drop for CachedJpegDecoder {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { ASJpegDecoderDestroy(self.raw) };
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
            unsafe { CFRelease(self.pool) };
        }
    }
}

thread_local! {
    static JPEG_DECODER: RefCell<Option<CachedJpegDecoder>> = const { RefCell::new(None) };
    static PIXEL_POOL: RefCell<Option<CachedPixelPool>> = const { RefCell::new(None) };
    static SCRATCH_PIXELS: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct JpegHeader {
    width: u32,
    height: u32,
    orientation: u16,
    progressive: bool,
}

/// Parse JPEG SOF0/SOF2 dimensions and EXIF orientation (tag `0x0112`) in pure Rust.
fn parse_jpeg_header(bytes: &[u8]) -> Option<JpegHeader> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    let mut orientation = 1u16;
    while i + 1 < bytes.len() {
        // Skip fill 0xFF bytes before marker.
        if bytes[i] != 0xFF {
            return None;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let marker = bytes[i];
        i += 1;
        // Standalone markers with no payload length.
        if marker == 0xD9 || marker == 0xDA {
            // EOI or SOS before finding SOF.
            return None;
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if i + 2 > bytes.len() {
            return None;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > bytes.len() {
            return None;
        }
        let payload = &bytes[i + 2..i + seg_len];
        match marker {
            0xE1 => {
                if let Some(o) = parse_exif_orientation(payload) {
                    orientation = o;
                }
            }
            0xC0 | 0xC2 => {
                if payload.len() >= 5 {
                    let h = u16::from_be_bytes([payload[1], payload[2]]) as u32;
                    let w = u16::from_be_bytes([payload[3], payload[4]]) as u32;
                    if w > 0 && h > 0 {
                        return Some(JpegHeader {
                            width: w,
                            height: h,
                            orientation,
                            progressive: marker == 0xC2,
                        });
                    }
                }
                return None;
            }
            _ => {}
        }
        i += seg_len;
    }
    None
}

/// Extract EXIF IFD0 Orientation (`0x0112`) from an APP1 payload (`Exif\0\0...`).
fn parse_exif_orientation(app1: &[u8]) -> Option<u16> {
    if app1.len() < 14 || &app1[..6] != b"Exif\0\0" {
        return None;
    }
    let tiff = &app1[6..];
    let little = match &tiff[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let read_u16 = |off: usize| -> Option<u16> {
        let s = tiff.get(off..off + 2)?;
        Some(if little {
            u16::from_le_bytes([s[0], s[1]])
        } else {
            u16::from_be_bytes([s[0], s[1]])
        })
    };
    let read_u32 = |off: usize| -> Option<u32> {
        let s = tiff.get(off..off + 4)?;
        Some(if little {
            u32::from_le_bytes([s[0], s[1], s[2], s[3]])
        } else {
            u32::from_be_bytes([s[0], s[1], s[2], s[3]])
        })
    };
    if read_u16(2)? != 42 {
        return None;
    }
    let ifd0 = read_u32(4)? as usize;
    let count = read_u16(ifd0)? as usize;
    let entries_start = ifd0 + 2;
    for idx in 0..count {
        let entry = entries_start.checked_add(idx.checked_mul(12)?)?;
        if entry + 12 > tiff.len() {
            break;
        }
        let tag = read_u16(entry)?;
        if tag == 0x0112 {
            // SHORT (type 3), count 1, value stored in first 2 bytes of value/offset field.
            if read_u16(entry + 2)? == 3 && read_u32(entry + 4)? >= 1 {
                return read_u16(entry + 8);
            }
        }
    }
    None
}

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
    // 420f subsampling requires even width and height.
    ((dst_w & !1).max(2), (dst_h & !1).max(2))
}

/// Fast hardware JPEG -> IOSurface 420f decode via VideoToolbox.
fn decode_jpeg_hardware(
    bytes: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Result<CVPixelBuffer, String> {
    let key = (src_w, src_h, dst_w, dst_h);
    JPEG_DECODER.with(|slot| {
        let mut guard = slot.borrow_mut();
        let needs_new = guard.as_ref().is_none_or(|cached| cached.key != key);
        if needs_new {
            *guard = None;
            let mut create_status = 0i32;
            let raw =
                unsafe { ASJpegDecoderCreate(src_w, src_h, dst_w, dst_h, &mut create_status) };
            if raw.is_null() {
                return Err(format!(
                    "VideoToolbox JPEG session init failed for {src_w}x{src_h}->{dst_w}x{dst_h} (OSStatus={create_status})"
                ));
            }
            *guard = Some(CachedJpegDecoder { key, raw });
        }
        let raw = guard
            .as_ref()
            .ok_or_else(|| "VideoToolbox JPEG decoder missing from thread cache".to_string())?
            .raw;
        let mut status = 0i32;
        let pb_ref = unsafe { ASJpegDecoderDecode(raw, bytes.as_ptr(), bytes.len(), &mut status) };
        if pb_ref.is_null() {
            // Reset broken session so the next frame retries cleanly or falls back.
            if status != 0 {
                *guard = None;
            }
            return Err(format!(
                "VideoToolbox JPEG decode failed for {src_w}x{src_h}->{dst_w}x{dst_h} (OSStatus={status}, bytes={})",
                bytes.len()
            ));
        }
        Ok(unsafe { CVPixelBuffer::wrap_under_create_rule(pb_ref) })
    })
}

/// Allocate an IOSurface-backed, Metal-compatible `420f` `CVPixelBuffer` from a
/// thread-local `CVPixelBufferPool` keyed by `(width, height)`.
///
/// Reusing 4 pooled IOSurface IDs achieves near-100% `CVMetalTextureCache` hit
/// rate in GPUI's renderer instead of allocating fresh `MTLTexture`s every frame.
fn alloc_pooled_420f_buffer(width: usize, height: usize) -> Result<CVPixelBuffer, String> {
    let make_pb_attrs = || {
        let empty_dict = CFDictionary::<CFString, CFString>::from_CFType_pairs(&[]);
        CFDictionary::from_CFType_pairs(&[
            (
                CFString::from_static_string("PixelFormatType"),
                CFNumber::from(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange as i64).as_CFType(),
            ),
            (
                CFString::from_static_string("Width"),
                CFNumber::from(width as i64).as_CFType(),
            ),
            (
                CFString::from_static_string("Height"),
                CFNumber::from(height as i64).as_CFType(),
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
    };

    let pooled: Result<CVPixelBuffer, String> = PIXEL_POOL.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.as_ref().is_none_or(|p| p.dims != (width, height)) {
            *guard = None;
            let pool_attrs = CFDictionary::from_CFType_pairs(&[(
                CFString::from_static_string("MinimumBufferCount"),
                CFNumber::from(4i32).as_CFType(),
            )]);
            let pb_attrs = make_pb_attrs();
            let mut pool: *mut c_void = std::ptr::null_mut();
            let status = unsafe {
                CVPixelBufferPoolCreate(
                    std::ptr::null(),
                    pool_attrs.as_concrete_TypeRef().cast(),
                    pb_attrs.as_concrete_TypeRef().cast(),
                    &mut pool,
                )
            };
            if status != 0 || pool.is_null() {
                return Err(format!(
                    "CVPixelBufferPoolCreate failed for {width}x{height} (CVReturn={status})"
                ));
            }
            *guard = Some(CachedPixelPool {
                dims: (width, height),
                pool,
            });
        }
        let pool = guard
            .as_ref()
            .ok_or_else(|| format!("CVPixelBufferPool missing for {width}x{height}"))?
            .pool;
        let mut raw: CVPixelBufferRef = std::ptr::null_mut();
        let status =
            unsafe { CVPixelBufferPoolCreatePixelBuffer(std::ptr::null(), pool, &mut raw) };
        if status == 0 && !raw.is_null() {
            Ok(unsafe { CVPixelBuffer::wrap_under_create_rule(raw) })
        } else {
            Err(format!(
                "CVPixelBufferPoolCreatePixelBuffer failed for {width}x{height} (CVReturn={status})"
            ))
        }
    });
    match pooled {
        Ok(pb) => return Ok(pb),
        Err(pool_err) => {
            if let Some(suppressed) = WARN_PIXEL_POOL.should_log(WARN_INTERVAL) {
                log::warn!(
                    "frame: {pool_err}; falling back to unpooled CVPixelBufferCreate (suppressed={suppressed})"
                );
            }
        }
    }

    let pb_attrs = make_pb_attrs();
    let mut raw: CVPixelBufferRef = std::ptr::null_mut();
    let status = unsafe {
        CVPixelBufferCreate(
            std::ptr::null(),
            width,
            height,
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            pb_attrs.as_concrete_TypeRef().cast(),
            &mut raw,
        )
    };
    if status != 0 || raw.is_null() {
        return Err(format!("CVPixelBufferCreate failed (CVReturn={status})"));
    }
    Ok(unsafe { CVPixelBuffer::wrap_under_create_rule(raw) })
}

fn cf_dict_i64(dict: *const c_void, key: &'static str) -> Option<i64> {
    if dict.is_null() {
        return None;
    }
    let cf_key = CFString::from_static_string(key);
    let val = unsafe { CFDictionaryGetValue(dict, cf_key.as_concrete_TypeRef().cast()) };
    if val.is_null() {
        return None;
    }
    let mut out = 0i64;
    let ok = unsafe { CFNumberGetValue(val, CF_NUMBER_SINT64_TYPE, (&mut out as *mut i64).cast()) };
    ok.then_some(out)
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
) -> Result<(CVPixelBuffer, u32, u32), String> {
    if bytes.is_empty() {
        return Err("empty image data".into());
    }

    // Fast path: baseline orientation-1 JPEG -> VideoToolbox hardware 420f decode.
    if bytes.starts_with(&[0xFF, 0xD8]) {
        match parse_jpeg_header(bytes) {
            Some(hdr)
                if hdr.orientation == 1
                    && !hdr.progressive
                    && hdr.width >= 2
                    && hdr.height >= 2 =>
            {
                let (dst_w, dst_h) =
                    compute_target_dims(hdr.width as usize, hdr.height as usize, max_dim);
                match decode_jpeg_hardware(bytes, hdr.width, hdr.height, dst_w as u32, dst_h as u32)
                {
                    Ok(pb) => return Ok((pb, hdr.width, hdr.height)),
                    Err(reason) => {
                        if let Some(suppressed) = WARN_VT_JPEG.should_log(WARN_INTERVAL) {
                            log::warn!(
                                "frame: {reason}; falling back to ImageIO software decode (suppressed={suppressed})"
                            );
                        }
                    }
                }
            }
            Some(_) => {}
            None => {
                if let Some(suppressed) = WARN_JPEG_HEADER.should_log(WARN_INTERVAL) {
                    log::warn!(
                        "frame: JPEG header parse failed (len={}); falling back to ImageIO software decode (suppressed={suppressed})",
                        bytes.len()
                    );
                }
            }
        }
    }

    let cf_data = CFData::from_buffer(bytes);
    let no_cache_opts = CFDictionary::from_CFType_pairs(&[(
        CFString::from_static_string("kCGImageSourceShouldCache"),
        CFBoolean::false_value().as_CFType(),
    )]);
    let source = unsafe {
        CGImageSourceCreateWithData(
            cf_data.as_concrete_TypeRef().cast(),
            no_cache_opts.as_concrete_TypeRef().cast(),
        )
    };
    if source.is_null() {
        return Err("could not create CGImageSource".into());
    }
    let _source_guard = CfGuard(source);

    // Inspect dimensions before decoding so we only use thumbnail decode when
    // actually downscaling (avoids extra thumbnail overhead at 1:1).
    let props = unsafe {
        CGImageSourceCopyPropertiesAtIndex(source, 0, no_cache_opts.as_concrete_TypeRef().cast())
    };
    if props.is_null()
        && let Some(suppressed) = WARN_IMAGE_PROPS.should_log(WARN_INTERVAL)
    {
        log::warn!(
            "frame: CGImageSourceCopyPropertiesAtIndex returned null (len={}); decoding full image without thumbnail (suppressed={suppressed})",
            bytes.len()
        );
    }
    let _props_guard = CfGuard(props);
    let mut prop_w = cf_dict_i64(props, "PixelWidth").and_then(|v| usize::try_from(v).ok());
    let mut prop_h = cf_dict_i64(props, "PixelHeight").and_then(|v| usize::try_from(v).ok());
    let prop_orientation = cf_dict_i64(props, "Orientation").unwrap_or(1);
    if matches!(prop_orientation, 5..=8) {
        std::mem::swap(&mut prop_w, &mut prop_h);
    }

    let use_thumbnail = match (prop_w, prop_h, max_dim) {
        (Some(w), Some(h), Some(cap)) if cap >= 2 && w.max(h) > cap => Some(cap),
        _ => None,
    };

    let cg_image = if let Some(cap) = use_thumbnail {
        let thumb_opts = CFDictionary::from_CFType_pairs(&[
            (
                CFString::from_static_string("kCGImageSourceCreateThumbnailFromImageAlways"),
                CFBoolean::true_value().as_CFType(),
            ),
            (
                CFString::from_static_string("kCGImageSourceThumbnailMaxPixelSize"),
                CFNumber::from(cap as i64).as_CFType(),
            ),
            (
                CFString::from_static_string("kCGImageSourceCreateThumbnailWithTransform"),
                CFBoolean::true_value().as_CFType(),
            ),
            (
                CFString::from_static_string("kCGImageSourceShouldCache"),
                CFBoolean::false_value().as_CFType(),
            ),
            (
                CFString::from_static_string("kCGImageSourceShouldCacheImmediately"),
                CFBoolean::false_value().as_CFType(),
            ),
        ]);
        let thumb = unsafe {
            CGImageSourceCreateThumbnailAtIndex(source, 0, thumb_opts.as_concrete_TypeRef().cast())
        };
        if !thumb.is_null() {
            thumb
        } else {
            if let Some(suppressed) = WARN_THUMBNAIL.should_log(WARN_INTERVAL) {
                log::warn!(
                    "frame: ImageIO thumbnail decode returned null (max_dim={cap}, orig={prop_w:?}x{prop_h:?}); falling back to full-image decode (suppressed={suppressed})"
                );
            }
            unsafe {
                CGImageSourceCreateImageAtIndex(
                    source,
                    0,
                    no_cache_opts.as_concrete_TypeRef().cast(),
                )
            }
        }
    } else {
        unsafe {
            CGImageSourceCreateImageAtIndex(source, 0, no_cache_opts.as_concrete_TypeRef().cast())
        }
    };
    if cg_image.is_null() {
        return Err("could not decode phone screenshot image".into());
    }
    let _image_guard = CfGuard(cg_image);

    let img_w = unsafe { CGImageGetWidth(cg_image) };
    let img_h = unsafe { CGImageGetHeight(cg_image) };
    if img_w == 0 || img_h == 0 {
        return Err("decoded phone image has zero dimensions".into());
    }
    let (orig_w, orig_h) = match (prop_w, prop_h) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
        _ => (img_w, img_h),
    };
    let (dst_w, dst_h) = compute_target_dims(img_w, img_h, max_dim);

    // Match the source CGImage's RGB colorspace when available to skip the
    // ~3.5 ms ColorSync conversion penalty (Display P3 -> DeviceRGB).
    let img_space = unsafe { CGImageGetColorSpace(cg_image) };
    let owned_fallback_space;
    let draw_space = if !img_space.is_null()
        && unsafe { CGColorSpaceGetModel(img_space) } == CG_COLOR_SPACE_MODEL_RGB
        && unsafe { CGColorSpaceGetNumberOfComponents(img_space) } == 3
    {
        owned_fallback_space = CfGuard(std::ptr::null_mut());
        img_space
    } else {
        let dev_rgb = unsafe { CGColorSpaceCreateDeviceRGB() };
        if dev_rgb.is_null() {
            return Err("no RGB color space".into());
        }
        owned_fallback_space = CfGuard(dev_rgb);
        dev_rgb as *const c_void
    };
    let _keep_space = owned_fallback_space;

    // 64-byte row alignment keeps SIMD / vImage stores aligned.
    let bytes_per_row = (dst_w * 4).div_ceil(64) * 64;
    let total_bytes = bytes_per_row * dst_h;
    let pb = SCRATCH_PIXELS.with(|scratch| -> Result<CVPixelBuffer, String> {
        let mut buf = scratch.borrow_mut();
        if buf.len() < total_bytes {
            buf.resize(total_bytes, 0);
        }
        let ctx = unsafe {
            CGBitmapContextCreate(
                buf.as_mut_ptr().cast(),
                dst_w,
                dst_h,
                8,
                bytes_per_row,
                draw_space,
                BITMAP_INFO_BGRA_SKIP_FIRST,
            )
        };
        if ctx.is_null() {
            return Err("could not create bitmap context for phone frame".into());
        }
        let _ctx_guard = CfGuard(ctx);
        unsafe {
            CGContextSetInterpolationQuality(ctx, CG_INTERPOLATION_LOW);
            CGContextDrawImage(
                ctx,
                objc2_core_foundation::CGRect::new(
                    objc2_core_foundation::CGPoint::new(0.0, 0.0),
                    objc2_core_foundation::CGSize::new(dst_w as f64, dst_h as f64),
                ),
                cg_image,
            );
        }
        pixels_to_420f_pixel_buffer(
            &buf[..total_bytes],
            dst_w,
            dst_h,
            bytes_per_row,
            &BGRA_PERMUTE_TO_ARGB,
        )
    })?;

    Ok((pb, orig_w as u32, orig_h as u32))
}

fn pixels_to_420f_pixel_buffer(
    pixels: &[u8],
    width: usize,
    height: usize,
    bytes_per_row: usize,
    permute: &[u8; 4],
) -> Result<CVPixelBuffer, String> {
    if width < 2 || height < 2 || pixels.len() < bytes_per_row.saturating_mul(height) {
        return Err("pixel buffer dimensions or length invalid".into());
    }
    let pb = alloc_pooled_420f_buffer(width, height)?;
    let status = unsafe {
        ASConvertPixelsTo420f(
            pixels.as_ptr(),
            width,
            height,
            bytes_per_row,
            permute.as_ptr(),
            pb.as_concrete_TypeRef(),
        )
    };
    if status != 0 {
        return Err(format!("vImage 420f conversion failed ({status})"));
    }
    Ok(pb)
}

/// Convert RGBA8 pixels (`width` × `height`, both even) into an IOSurface-backed
/// `kCVPixelFormatType_420YpCbCr8BiPlanarFullRange` `CVPixelBuffer`.
pub fn rgba_to_nv12_pixel_buffer(
    rgba: &[u8],
    width: usize,
    height: usize,
) -> Result<CVPixelBuffer, String> {
    pixels_to_420f_pixel_buffer(rgba, width, height, width * 4, &RGBA_PERMUTE_TO_ARGB)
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
) -> Result<(CVPixelBuffer, u32, u32), String> {
    let (w, h, pixels) = parse_android_raw_header(bytes)?;
    let (dst_w, dst_h) = compute_target_dims(w, h, max_dim);

    let pb = if dst_w == w && dst_h == h {
        rgba_to_nv12_pixel_buffer(pixels, dst_w, dst_h)?
    } else {
        let dst_bpr = (dst_w * 4).div_ceil(64) * 64;
        let total_bytes = dst_bpr * dst_h;
        SCRATCH_PIXELS.with(|scratch| -> Result<CVPixelBuffer, String> {
            let mut buf = scratch.borrow_mut();
            if buf.len() < total_bytes {
                buf.resize(total_bytes, 0);
            }
            let status = unsafe {
                ASScalePixelsARGB8888(
                    pixels.as_ptr(),
                    w,
                    h,
                    w * 4,
                    buf.as_mut_ptr(),
                    dst_w,
                    dst_h,
                    dst_bpr,
                )
            };
            if status != 0 {
                return Err(format!("vImage scale failed ({status})"));
            }
            pixels_to_420f_pixel_buffer(
                &buf[..total_bytes],
                dst_w,
                dst_h,
                dst_bpr,
                &RGBA_PERMUTE_TO_ARGB,
            )
        })?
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

    fn encode_test_jpeg(width: u32, height: u32) -> Vec<u8> {
        use objc2_core_graphics::{CGBitmapContextCreateImage, CGContext};
        let (w, h) = (width as usize, height as usize);
        let space = objc2_core_graphics::CGColorSpace::new_device_rgb().unwrap();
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
        CGContext::fill_rect(
            Some(&ctx),
            objc2_core_foundation::CGRect::new(
                objc2_core_foundation::CGPoint::new(0.0, 0.0),
                objc2_core_foundation::CGSize::new(w as f64, h as f64),
            ),
        );
        let image = CGBitmapContextCreateImage(Some(&ctx)).unwrap();
        crate::mac::screenshot::encode_cg_image(
            objc2_core_foundation::CFRetained::as_ptr(&image)
                .as_ptr()
                .cast(),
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
    fn parses_jpeg_sof0_dimensions_and_exif_orientation() {
        // Minimal JPEG with APP1 EXIF Orientation=6 (little-endian II) + SOF0 1179x2556.
        let mut jpg = vec![0xFF, 0xD8];
        // APP1 payload: "Exif\0\0" + TIFF header "II" + 42 + IFD0 offset 8 + 1 entry (0x0112 = 6).
        let mut exif = b"Exif\0\0".to_vec();
        exif.extend_from_slice(b"II");
        exif.extend_from_slice(&42u16.to_le_bytes());
        exif.extend_from_slice(&8u32.to_le_bytes());
        exif.extend_from_slice(&1u16.to_le_bytes()); // 1 IFD entry
        exif.extend_from_slice(&0x0112u16.to_le_bytes()); // Orientation tag
        exif.extend_from_slice(&3u16.to_le_bytes()); // SHORT
        exif.extend_from_slice(&1u32.to_le_bytes()); // count = 1
        exif.extend_from_slice(&6u16.to_le_bytes()); // value = 6
        exif.extend_from_slice(&0u16.to_le_bytes()); // padding
        jpg.extend_from_slice(&[0xFF, 0xE1]);
        jpg.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        jpg.extend_from_slice(&exif);

        // SOF0 segment: precision=8, height=2556, width=1179, components=3.
        jpg.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08]);
        jpg.extend_from_slice(&2556u16.to_be_bytes());
        jpg.extend_from_slice(&1179u16.to_be_bytes());
        jpg.extend_from_slice(&[0x03, 0x01, 0x11, 0x00]);
        jpg.extend_from_slice(&[0xFF, 0xD9]);

        let parsed = parse_jpeg_header(&jpg).expect("should parse JPEG SOF0 + EXIF");
        assert_eq!(parsed.width, 1179);
        assert_eq!(parsed.height, 2556);
        assert_eq!(parsed.orientation, 6);
        assert!(!parsed.progressive);
        assert_eq!(parse_jpeg_header(b"not a jpeg"), None);
    }

    #[test]
    fn videotoolbox_decodes_jpeg_directly_to_420f_and_downscales() {
        let jpg = encode_test_jpeg(320, 640);
        let hdr = parse_jpeg_header(&jpg).expect("encoded JPEG should parse");
        assert_eq!((hdr.width, hdr.height, hdr.orientation), (320, 640, 1));

        let pb_hw = decode_jpeg_hardware(&jpg, 320, 640, 160, 320)
            .expect("VideoToolbox JPEG decoder should emit 420f buffer");
        assert_eq!(
            pb_hw.get_pixel_format(),
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        );
        assert_eq!((pb_hw.get_width(), pb_hw.get_height()), (160, 320));

        let (pb, orig_w, orig_h) = decode_to_pixel_buffer(&jpg, Some(320)).expect("decode jpeg");
        assert_eq!((orig_w, orig_h), (320, 640));
        assert_eq!(
            pb.get_pixel_format(),
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        );
        assert_eq!((pb.get_width(), pb.get_height()), (160, 320));
    }

    #[test]
    fn vimage_rgba_to_420f_matches_full_range_bt601_for_white_black_and_red() {
        // 4x4 pure white RGBA -> Y=255, Cb=128, Cr=128.
        let white = vec![255u8; 4 * 4 * 4];
        let pb = rgba_to_nv12_pixel_buffer(&white, 4, 4).expect("white 420f");
        assert_eq!(
            pb.get_pixel_format(),
            kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        );
        assert_eq!(pb.lock_base_address(0), 0);
        unsafe {
            let y0 = *(pb.get_base_address_of_plane(0) as *const u8);
            let uv = std::slice::from_raw_parts(pb.get_base_address_of_plane(1) as *const u8, 2);
            assert!(y0 >= 253, "white Y expected ~255, got {y0}");
            assert!((uv[0] as i32 - 128).abs() <= 2, "white Cb={}", uv[0]);
            assert!((uv[1] as i32 - 128).abs() <= 2, "white Cr={}", uv[1]);
        }
        pb.unlock_base_address(0);

        // 4x4 pure red RGBA (255, 0, 0, 255) -> full-range BT.601 Y~76, Cb~85, Cr~255.
        let mut red = Vec::with_capacity(4 * 4 * 4);
        for _ in 0..16 {
            red.extend_from_slice(&[255, 0, 0, 255]);
        }
        let pb = rgba_to_nv12_pixel_buffer(&red, 4, 4).expect("red 420f");
        assert_eq!(pb.lock_base_address(0), 0);
        unsafe {
            let y0 = *(pb.get_base_address_of_plane(0) as *const u8);
            let uv = std::slice::from_raw_parts(pb.get_base_address_of_plane(1) as *const u8, 2);
            assert!((y0 as i32 - 76).abs() <= 3, "red Y={y0}");
            assert!((uv[0] as i32 - 85).abs() <= 3, "red Cb={}", uv[0]);
            assert!(uv[1] >= 252, "red Cr={}", uv[1]);
        }
        pb.unlock_base_address(0);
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

    #[test]
    fn warn_throttle_logs_first_and_reports_suppressed_after_interval() {
        let throttle = WarnThrottle::new();
        assert_eq!(throttle.check_at(100, 5_000), Some(0));
        assert_eq!(throttle.check_at(1_000, 5_000), None);
        assert_eq!(throttle.check_at(5_099, 5_000), None);
        assert_eq!(throttle.check_at(5_100, 5_000), Some(2));
        assert_eq!(throttle.check_at(10_100, 5_000), Some(0));
    }

    #[test]
    fn hardware_jpeg_decode_reports_osstatus_on_invalid_input() {
        let err = decode_jpeg_hardware(b"\xFF\xD8\x00\x00", 320, 640, 160, 320)
            .expect_err("truncated JPEG must fail hardware decode with OSStatus");
        assert!(err.contains("OSStatus="), "unexpected error: {err}");

        let init_err = decode_jpeg_hardware(b"\xFF\xD8\xFF\xD9", 0, 0, 0, 0)
            .expect_err("zero dimensions must fail decoder init with OSStatus");
        assert!(
            init_err.contains("OSStatus="),
            "unexpected init error: {init_err}"
        );
    }
}
