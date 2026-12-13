use super::{Format, Shot};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSDictionary, NSMutableData, NSNumber, NSString};
use screencapturekit::screenshot_manager::CGImage;
use std::ffi::c_void;

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    fn CGImageDestinationCreateWithData(
        data: *const c_void,
        kind: *const c_void,
        count: usize,
        options: *const c_void,
    ) -> *mut c_void;
    fn CGImageDestinationAddImage(
        destination: *mut c_void,
        image: *const c_void,
        properties: *const c_void,
    );
    fn CGImageDestinationFinalize(destination: *mut c_void) -> bool;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    pub(super) fn CGContextDrawImage(
        context: *const c_void,
        rect: objc2_core_foundation::CGRect,
        image: *const c_void,
    );
    pub(super) fn CGImageCreateWithImageInRect(
        image: *const c_void,
        rect: objc2_core_foundation::CGRect,
    ) -> *const c_void;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub(super) fn CFRelease(object: *const c_void);
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    fn VTCreateCGImageFromCVPixelBuffer(
        pixel_buffer: *const c_void,
        options: *const c_void,
        image_out: *mut *mut c_void,
    ) -> i32;
}

/// A size in points or pixels as a whole number of pixels, for ScreenCaptureKit:
/// fractions are dropped and anything negative is 0.
pub(super) fn whole(value: f64) -> u32 {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a float to int cast saturates, and display sizes are far below u32::MAX"
    )]
    let pixels = value as u32;
    pixels
}

/// A pixel count for ScreenCaptureKit's `u32` sizes.
pub(super) fn px(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// A pixel count as a coordinate.
pub(super) fn coordinate(count: usize) -> f64 {
    f64::from(px(count))
}

pub(super) fn rgb_bitmap_context(
    width: usize,
    height: usize,
    bytes_per_row: usize,
    error: &str,
) -> Result<objc2_core_foundation::CFRetained<objc2_core_graphics::CGContext>, String> {
    let space = objc2_core_graphics::CGColorSpace::new_device_rgb().ok_or("no color space")?;
    // SAFETY: a null data pointer asks CoreGraphics to allocate the bitmap
    // itself, and `space` is a live color space for the call; the context
    // retains it.
    unsafe {
        objc2_core_graphics::CGBitmapContextCreate(
            std::ptr::null_mut(),
            width,
            height,
            8,
            bytes_per_row,
            Some(&space),
            objc2_core_graphics::CGImageAlphaInfo::NoneSkipLast.0,
        )
    }
    .ok_or_else(|| error.to_string())
}

pub(super) unsafe fn draw_and_encode(
    image: *const c_void,
    width: usize,
    height: usize,
    format: Format,
    error: &str,
) -> Result<Shot, String> {
    use objc2_core_foundation::{CGPoint, CGRect, CGSize};
    let context = rgb_bitmap_context(width, height, 0, error)?;
    // SAFETY: the caller guarantees `image` is a live CGImage for the call.
    // `context` is a live bitmap context, which `CGContextDrawImage` and
    // `CGBitmapContextCreateImage` accept, and the drawn image it makes is
    // +1 owned by the `CFRetained` it comes in.
    unsafe {
        CGContextDrawImage(
            objc2_core_foundation::CFRetained::as_ptr(&context)
                .as_ptr()
                .cast(),
            CGRect::new(
                CGPoint::new(0.0, 0.0),
                CGSize::new(coordinate(width), coordinate(height)),
            ),
            image,
        );
        let drawn = objc2_core_graphics::CGBitmapContextCreateImage(Some(&context))
            .ok_or_else(|| error.to_string())?;
        encode_raw(
            objc2_core_foundation::CFRetained::as_ptr(&drawn)
                .as_ptr()
                .cast(),
            width,
            height,
            format,
        )
    }
}

/// Convert a 420f `CVPixelBuffer` from `Capture` into a JPEG or PNG, scaling
/// down proportionally when wider than `max_width`. Blocking: call off the
/// main thread.
pub(crate) fn encode_pixel_buffer(
    buffer: &core_video::pixel_buffer::CVPixelBuffer,
    max_width: usize,
    format: Format,
) -> Result<Shot, String> {
    use core_foundation::base::TCFType;

    struct CfImage(*mut c_void);
    impl Drop for CfImage {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a non-null +1 CGImage from
                // `VTCreateCGImageFromCVPixelBuffer`, released only here.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    let src_w = buffer.get_width();
    let src_h = buffer.get_height();
    if src_w == 0 || src_h == 0 {
        return Err("empty pixel buffer".into());
    }
    let mut raw_image: *mut c_void = std::ptr::null_mut();
    // SAFETY: the buffer pointer is a live CVPixelBuffer for the call, null
    // options are allowed, and `raw_image` is a valid out-pointer.
    let status = unsafe {
        VTCreateCGImageFromCVPixelBuffer(
            buffer.as_concrete_TypeRef().cast(),
            std::ptr::null(),
            &raw mut raw_image,
        )
    };
    if status != 0 || raw_image.is_null() {
        return Err(format!("could not convert pixel buffer ({status})"));
    }
    let image = CfImage(raw_image);

    let max_w = max_width.max(1);
    if src_w <= max_w {
        return encode_raw(image.0, src_w, src_h, format);
    }
    let dst_w = max_w;
    let dst_h = ((src_h * dst_w + (src_w / 2)) / src_w).max(1);
    // SAFETY: `image.0` is the live, non-null CGImage that `image` owns until
    // the end of this function.
    unsafe { draw_and_encode(image.0, dst_w, dst_h, format, "could not draw scaled frame") }
}

/// The empty desktop agents see: the background color, at the capture's
/// size.
pub(super) fn plain(size: (f64, f64), format: Format) -> Result<Shot, String> {
    use objc2_core_graphics::{CGBitmapContextCreateImage, CGContext};
    let (width, height) = (whole(size.0) as usize, whole(size.1) as usize);
    let context = rgb_bitmap_context(width, height, 0, "could not draw the screenshot")?;
    CGContext::set_rgb_fill_color(Some(&context), 0.13, 0.13, 0.14, 1.0);
    CGContext::fill_rect(
        Some(&context),
        objc2_core_foundation::CGRect::new(
            objc2_core_foundation::CGPoint::new(0.0, 0.0),
            objc2_core_foundation::CGSize::new(size.0, size.1),
        ),
    );
    let image =
        CGBitmapContextCreateImage(Some(&context)).ok_or("could not draw the screenshot")?;
    encode_raw(
        objc2_core_foundation::CFRetained::as_ptr(&image)
            .as_ptr()
            .cast(),
        width,
        height,
        format,
    )
}

/// JPEG at quality 0.8, or PNG, through ImageIO.
pub(crate) fn encode(image: &CGImage, format: Format) -> Result<Shot, String> {
    encode_raw(image.as_ptr().cast(), image.width(), image.height(), format)
}

/// Encode a raw `CGImageRef` pointer to PNG or JPEG through ImageIO.
pub(crate) fn encode_cg_image(
    image: *const c_void,
    width: usize,
    height: usize,
    format: Format,
) -> Result<Shot, String> {
    encode_raw(image, width, height, format)
}

fn encode_raw(
    image: *const c_void,
    width: usize,
    height: usize,
    format: Format,
) -> Result<Shot, String> {
    let (kind, mime_type) = match format {
        Format::Png => ("public.png", "image/png"),
        Format::Jpeg => ("public.jpeg", "image/jpeg"),
    };
    let data = NSMutableData::new();
    let kind = NSString::from_str(kind);
    let options: Option<Retained<NSDictionary<NSString, AnyObject>>> = (format == Format::Jpeg)
        .then(|| {
            NSDictionary::from_retained_objects(
                &[&*NSString::from_str(
                    "kCGImageDestinationLossyCompressionQuality",
                )],
                &[Retained::into_super(Retained::into_super(NSNumber::new_f64(0.8))).into()],
            )
        });
    // SAFETY: `data` and `kind` are live NSMutableData and NSString objects
    // (toll-free bridged to CFMutableData and CFString) for the call; `image`
    // is a live CGImage the caller owns; `destination` is checked non-null and
    // released exactly once, after it is finalized.
    unsafe {
        let destination = CGImageDestinationCreateWithData(
            Retained::as_ptr(&data).cast(),
            Retained::as_ptr(&kind).cast(),
            1,
            std::ptr::null(),
        );
        if destination.is_null() {
            return Err("could not encode the screenshot".into());
        }
        let properties = options
            .as_ref()
            .map_or(std::ptr::null(), |o| Retained::as_ptr(o).cast());
        CGImageDestinationAddImage(destination, image, properties);
        let ok = CGImageDestinationFinalize(destination);
        CFRelease(destination);
        if !ok {
            return Err("could not encode the screenshot".into());
        }
    }
    Ok(Shot {
        data: data.to_vec(),
        mime_type,
        width,
        height,
    })
}
