//! Agent Screen: the surface shader picks its YCbCr matrix from the buffer's
//! own tag. Zed's shader always used BT.601, so a BT.709 stream (an iPhone's
//! screen over CoreDevice, most HD H.264 and HEVC) showed its greens and reds
//! oversaturated: system green 53,199,89 came out 64,222,91.
//!
//! Kept out of `metal_renderer.rs`, which cbindgen reads for the shaders' header.

use std::{ffi::c_void, ptr};

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVImageBufferYCbCrMatrixKey: core_foundation::string::CFStringRef;
    static kCVImageBufferYCbCrMatrix_ITU_R_709_2: core_foundation::string::CFStringRef;
    fn CVBufferCopyAttachment(
        buffer: *const c_void,
        key: core_foundation::string::CFStringRef,
        mode: *mut u32,
    ) -> core_foundation::base::CFTypeRef;
}

/// Whether `buffer` is tagged with the BT.709 YCbCr matrix. An untagged
/// buffer is BT.601, as JPEG and the app's own RGB conversions are.
pub(crate) fn is_bt709(buffer: *const c_void) -> bool {
    unsafe {
        let matrix = CVBufferCopyAttachment(buffer, kCVImageBufferYCbCrMatrixKey, ptr::null_mut());
        if matrix.is_null() {
            return false;
        }
        let bt709 = core_foundation::base::CFEqual(
            matrix,
            kCVImageBufferYCbCrMatrix_ITU_R_709_2 as core_foundation::base::CFTypeRef,
        ) != 0;
        core_foundation::base::CFRelease(matrix);
        bt709
    }
}
