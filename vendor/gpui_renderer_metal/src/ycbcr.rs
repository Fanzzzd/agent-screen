//! Agent Screen: the surface shader picks its YCbCr matrix from the buffer's
//! own tag. Zed's shader always used BT.601, so a BT.709 stream (an iPhone's
//! screen over CoreDevice, most HD H.264 and HEVC) showed its greens and reds
//! oversaturated: system green 53,199,89 came out 64,222,91.
//!
//! Kept out of `metal_renderer.rs`, which cbindgen reads for the shaders' header.

use objc2_core_foundation::CFString;
use objc2_core_video::{
    CVBuffer, CVPixelBuffer, kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVImageBufferYCbCrMatrixKey,
};
use std::ptr;

/// Whether `buffer` is tagged with the BT.709 YCbCr matrix. An untagged
/// buffer is BT.601, as JPEG and the app's own RGB conversions are.
pub(crate) fn is_bt709(buffer: &CVPixelBuffer) -> bool {
    let buffer: &CVBuffer = buffer;
    // SAFETY: `kCVImageBufferYCbCrMatrixKey` and `kCVImageBufferYCbCrMatrix_ITU_R_709_2`
    // are immutable CoreVideo CFString constants, and `attachment_mode` may be null.
    let (matrix, bt709) = unsafe {
        (
            buffer.attachment(kCVImageBufferYCbCrMatrixKey, ptr::null_mut()),
            kCVImageBufferYCbCrMatrix_ITU_R_709_2,
        )
    };
    matrix
        .and_then(|value| value.downcast::<CFString>().ok())
        .is_some_and(|value| &*value == bt709)
}
