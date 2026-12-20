//! Software decode for PNGs, rotated JPEGs and hardware fallbacks: ImageIO
//! (`ShouldCache=false`, thumbnail decode when downscaling, matched RGB
//! colorspace) drawn into thread-local scratch pixels, then vImage `420f`.

use super::pixel::{
    BGRA_PERMUTE_TO_ARGB, CfGuard, aligned_bytes_per_row, pixels_to_420f_pixel_buffer, with_scratch,
};
use super::{WARN, compute_target_dims};
use core_foundation::base::{CFType, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::data::CFData;
use core_foundation::dictionary::CFDictionary;
use core_foundation::number::CFNumber;
use core_foundation::string::CFString;
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_video::CVPixelBuffer;
use std::ffi::c_void;

// kCGBitmapByteOrder32Little (2 << 12) | kCGImageAlphaNoneSkipFirst (6) -> native BGRA8.
const BITMAP_INFO_BGRA_SKIP_FIRST: u32 = (2 << 12) | 6;
// kCGInterpolationLow = 1.
const CG_INTERPOLATION_LOW: i32 = 1;
// kCGColorSpaceModelRGB = 1.
const CG_COLOR_SPACE_MODEL_RGB: i32 = 1;
// kCFNumberSInt64Type = 4.
const CF_NUMBER_SINT64_TYPE: isize = 4;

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
    fn CGContextDrawImage(context: *const c_void, rect: CGRect, image: *const c_void);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
    fn CFNumberGetValue(number: *const c_void, the_type: isize, value_ptr: *mut c_void) -> bool;
}

fn cf_dict_i64(dict: *const c_void, key: &'static str) -> Option<i64> {
    if dict.is_null() {
        return None;
    }
    let cf_key = CFString::from_static_string(key);
    // SAFETY: `dict` is a live CFDictionary and `cf_key` outlives the call.
    let val = unsafe { CFDictionaryGetValue(dict, cf_key.as_concrete_TypeRef().cast()) };
    if val.is_null() {
        return None;
    }
    let mut out = 0i64;
    // SAFETY: `val` is a CFNumber from the properties dictionary and `out`
    // is a valid i64 for `kCFNumberSInt64Type`.
    let ok = unsafe {
        CFNumberGetValue(
            val,
            CF_NUMBER_SINT64_TYPE,
            std::ptr::from_mut(&mut out).cast(),
        )
    };
    ok.then_some(out)
}

fn cf_bool_pair(key: &'static str, value: bool) -> (CFString, CFType) {
    let value = if value {
        CFBoolean::true_value()
    } else {
        CFBoolean::false_value()
    };
    (CFString::from_static_string(key), value.as_CFType())
}

/// Pixel size ImageIO reports for the first image, after EXIF rotation.
fn display_size(
    source: *const c_void,
    opts: *const c_void,
    len: usize,
) -> (Option<usize>, Option<usize>) {
    // SAFETY: `source` is a live CGImageSource and `opts` a live CFDictionary.
    let props = unsafe { CGImageSourceCopyPropertiesAtIndex(source, 0, opts) };
    if props.is_null() {
        WARN.warn_steady("image-props", || {
            format!(
                "frame: CGImageSourceCopyPropertiesAtIndex returned null (len={len}); decoding full image without thumbnail"
            )
        });
    }
    let _props_guard = CfGuard(props);
    let mut w = cf_dict_i64(props, "PixelWidth").and_then(|v| usize::try_from(v).ok());
    let mut h = cf_dict_i64(props, "PixelHeight").and_then(|v| usize::try_from(v).ok());
    if matches!(cf_dict_i64(props, "Orientation").unwrap_or(1), 5..=8) {
        std::mem::swap(&mut w, &mut h);
    }
    (w, h)
}

/// Decode a downscaled thumbnail no larger than `cap`, or `None` when ImageIO
/// cannot.
fn create_thumbnail(source: *const c_void, cap: usize) -> Option<*mut c_void> {
    let thumb_opts = CFDictionary::from_CFType_pairs(&[
        cf_bool_pair("kCGImageSourceCreateThumbnailFromImageAlways", true),
        (
            CFString::from_static_string("kCGImageSourceThumbnailMaxPixelSize"),
            CFNumber::from(i64::try_from(cap).unwrap_or(i64::MAX)).as_CFType(),
        ),
        cf_bool_pair("kCGImageSourceCreateThumbnailWithTransform", true),
        cf_bool_pair("kCGImageSourceShouldCache", false),
        cf_bool_pair("kCGImageSourceShouldCacheImmediately", false),
    ]);
    // SAFETY: `source` is a live CGImageSource and the options outlive the call.
    let thumb = unsafe {
        CGImageSourceCreateThumbnailAtIndex(source, 0, thumb_opts.as_concrete_TypeRef().cast())
    };
    (!thumb.is_null()).then_some(thumb)
}

/// The colorspace to draw `cg_image` in: its own RGB space when it has one
/// (skipping a ~3.5 ms ColorSync conversion), else a new `DeviceRGB` space
/// owned by the returned guard.
fn draw_space(cg_image: *const c_void) -> Result<(*const c_void, CfGuard), String> {
    // SAFETY: `cg_image` is a live CGImage; the space is borrowed, not owned.
    let img_space = unsafe { CGImageGetColorSpace(cg_image) };
    let is_rgb = !img_space.is_null()
        // SAFETY: `img_space` is a live colorspace, checked non-null above.
        && unsafe {
            CGColorSpaceGetModel(img_space) == CG_COLOR_SPACE_MODEL_RGB
                && CGColorSpaceGetNumberOfComponents(img_space) == 3
        };
    if is_rgb {
        return Ok((img_space, CfGuard(std::ptr::null_mut())));
    }
    // SAFETY: creates a new +1 colorspace that the guard releases.
    let dev_rgb = unsafe { CGColorSpaceCreateDeviceRGB() };
    if dev_rgb.is_null() {
        return Err("no RGB color space".into());
    }
    Ok((dev_rgb.cast_const(), CfGuard(dev_rgb)))
}

#[expect(
    clippy::cast_precision_loss,
    reason = "frame sizes stay far below 2^52 pixels"
)]
fn cg_rect(w: usize, h: usize) -> CGRect {
    CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(w as f64, h as f64))
}

/// Draw `cg_image` scaled to `dst_w` x `dst_h` BGRA and convert it to `420f`.
fn draw_to_420f(
    cg_image: *const c_void,
    dst_w: usize,
    dst_h: usize,
) -> Result<CFRetained<CVPixelBuffer>, String> {
    let (space, _space_guard) = draw_space(cg_image)?;
    let bytes_per_row = aligned_bytes_per_row(dst_w);
    with_scratch(bytes_per_row * dst_h, |buf| {
        // SAFETY: `buf` holds `bytes_per_row * dst_h` bytes and outlives the context.
        let ctx = unsafe {
            CGBitmapContextCreate(
                buf.as_mut_ptr().cast(),
                dst_w,
                dst_h,
                8,
                bytes_per_row,
                space,
                BITMAP_INFO_BGRA_SKIP_FIRST,
            )
        };
        if ctx.is_null() {
            return Err("could not create bitmap context for phone frame".into());
        }
        let _ctx_guard = CfGuard(ctx);
        // SAFETY: `ctx` and `cg_image` are live for the duration of the draw.
        unsafe {
            CGContextSetInterpolationQuality(ctx, CG_INTERPOLATION_LOW);
            CGContextDrawImage(ctx, cg_rect(dst_w, dst_h), cg_image);
        }
        pixels_to_420f_pixel_buffer(buf, dst_w, dst_h, bytes_per_row, &BGRA_PERMUTE_TO_ARGB)
    })
}

/// Decode `bytes` (PNG or JPEG) through ImageIO into a `420f` buffer.
/// Returns the buffer and the image's original pixel size.
pub(super) fn decode(
    bytes: &[u8],
    max_dim: Option<usize>,
) -> Result<(CFRetained<CVPixelBuffer>, usize, usize), String> {
    let cf_data = CFData::from_buffer(bytes);
    let no_cache_opts =
        CFDictionary::from_CFType_pairs(&[cf_bool_pair("kCGImageSourceShouldCache", false)]);
    let no_cache = no_cache_opts.as_concrete_TypeRef().cast::<c_void>();
    // SAFETY: `cf_data` and the options outlive the call.
    let source =
        unsafe { CGImageSourceCreateWithData(cf_data.as_concrete_TypeRef().cast(), no_cache) };
    if source.is_null() {
        return Err("could not create CGImageSource".into());
    }
    let _source_guard = CfGuard(source);

    // Inspect dimensions before decoding so we only use thumbnail decode when
    // actually downscaling (avoids extra thumbnail overhead at 1:1).
    let (prop_w, prop_h) = display_size(source, no_cache, bytes.len());
    let thumbnail_cap = match (prop_w, prop_h, max_dim) {
        (Some(w), Some(h), Some(cap)) if cap >= 2 && w.max(h) > cap => Some(cap),
        _ => None,
    };
    let thumbnail = thumbnail_cap.and_then(|cap| {
        let thumb = create_thumbnail(source, cap);
        if thumb.is_none() {
            WARN.warn_steady("thumbnail", || {
                format!(
                    "frame: ImageIO thumbnail decode returned null (max_dim={cap}, orig={prop_w:?}x{prop_h:?}); falling back to full-image decode"
                )
            });
        }
        thumb
    });
    let cg_image = match thumbnail {
        Some(thumb) => thumb,
        // SAFETY: `source` is a live CGImageSource and the options outlive the call.
        None => unsafe { CGImageSourceCreateImageAtIndex(source, 0, no_cache) },
    };
    if cg_image.is_null() {
        return Err("could not decode phone screenshot image".into());
    }
    let _image_guard = CfGuard(cg_image);

    // SAFETY: `cg_image` is a live CGImage.
    let (img_w, img_h) = unsafe { (CGImageGetWidth(cg_image), CGImageGetHeight(cg_image)) };
    if img_w == 0 || img_h == 0 {
        return Err("decoded phone image has zero dimensions".into());
    }
    let (orig_w, orig_h) = match (prop_w, prop_h) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
        _ => (img_w, img_h),
    };
    let (dst_w, dst_h) = compute_target_dims(img_w, img_h, max_dim);
    let pb = draw_to_420f(cg_image, dst_w, dst_h)?;
    Ok((pb, orig_w, orig_h))
}
