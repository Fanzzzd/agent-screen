//! Native macOS CoreMediaIO + `AVFoundation` 60 FPS capture for USB-connected
//! iPhones.
//!
//! Delivers hardware-decoded, IOSurface-backed `420f` `CVPixelBuffer`s directly
//! into GPUI's Metal `surface()` pipeline with zero WDA screenshot IPC.
//! Gracefully falls back to Tier 2 WDA MJPEG whenever camera TCC is not
//! authorized, another app holds the device, or the iPhone is locked/idle.

use core_foundation::base::TCFType;
use core_video::pixel_buffer::{CVPixelBuffer, CVPixelBufferRef};
use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};

type FrameCallback = extern "C" fn(CVPixelBufferRef, *mut c_void);
type CameraAccessCallback = extern "C" fn(i32, *mut c_void);

unsafe extern "C" {
    fn as_ios_prepare_cmio();
    fn as_ios_camera_auth_status() -> i32;
    fn as_ios_request_camera_access(
        callback: Option<CameraAccessCallback>,
        ctx: *mut c_void,
    ) -> i32;
    fn as_ios_capture_start(
        udid: *const c_char,
        device_name: *const c_char,
        total_usb_iphones: u32,
        fps: u32,
        callback: FrameCallback,
        ctx: *mut c_void,
        err_code_out: *mut i32,
        err_buf: *mut c_char,
        err_buf_len: usize,
    ) -> *mut c_void;
    fn as_ios_capture_set_fps(
        handle: *mut c_void,
        fps: u32,
        err_buf: *mut c_char,
        err_buf_len: usize,
    ) -> i32;
    fn as_ios_capture_is_broken(handle: *mut c_void) -> i32;
    fn as_ios_capture_broken_reason(handle: *mut c_void, buf: *mut c_char, buf_len: usize) -> i32;
    fn as_ios_capture_stop(handle: *mut c_void);
    fn as_ios_capture_destroy(handle: *mut c_void);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CameraAuth {
    Authorized,
    NotDetermined,
    Denied,
    Restricted,
}

impl CameraAuth {
    pub(crate) fn from_raw(raw: i32) -> Self {
        match raw {
            1 => Self::Authorized,
            0 => Self::NotDetermined,
            3 => Self::Restricted,
            _ => Self::Denied,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Authorized => "authorized",
            Self::NotDetermined => "not_determined",
            Self::Denied => "denied",
            Self::Restricted => "restricted",
        }
    }
}

/// Structured failure cause returned by [`IosUsbCapture::start`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaptureErrorKind {
    InvalidArg,
    CameraNotDetermined,
    CameraDenied,
    CameraRestricted,
    InUseByOtherApp,
    AmbiguousDevice,
    DeviceNotFound,
    SessionFailed,
}

impl CaptureErrorKind {
    pub(crate) fn from_raw(code: i32) -> Self {
        match code {
            1 => Self::InvalidArg,
            2 => Self::CameraNotDetermined,
            3 => Self::CameraDenied,
            4 => Self::CameraRestricted,
            5 => Self::InUseByOtherApp,
            6 => Self::AmbiguousDevice,
            7 => Self::DeviceNotFound,
            _ => Self::SessionFailed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CaptureStartError {
    pub kind: CaptureErrorKind,
    pub message: String,
}

impl fmt::Display for CaptureStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

/// Opt into CoreMediaIO iOS screen capture devices lazily when the `"cmio"`
/// stream tier opens (never during discovery and never on `IosCoreDevice`
/// routes, so CoreDevice phones never touch macOS Camera/CoreMediaIO).
pub(crate) fn prepare_cmio() {
    static PREPARED: AtomicBool = AtomicBool::new(false);
    if PREPARED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_ok()
    {
        tracing::info!("ios_capture: prepare_cmio");
        // SAFETY: `as_ios_prepare_cmio` takes no arguments and only sets a CoreMediaIO system
        // property; the atomic above runs it once.
        unsafe { as_ios_prepare_cmio() };
    }
}

/// Camera TCC authorization status (`AVMediaTypeVideo`, never `AVMediaTypeMuxed`).
pub(crate) fn camera_auth_status() -> CameraAuth {
    // SAFETY: `as_ios_camera_auth_status` takes no arguments and only reads the AVFoundation
    // authorization status.
    CameraAuth::from_raw(unsafe { as_ios_camera_auth_status() })
}

extern "C" fn camera_access_trampoline(granted: i32, _ctx: *mut c_void) {
    if granted != 0 {
        tracing::info!(
            "ios_capture: macOS Camera permission granted; 60 FPS CoreMediaIO capture is now allowed"
        );
    } else {
        tracing::warn!(
            "ios_capture: macOS Camera permission denied by user; USB iPhone capture will use slower WDA MJPEG fallback"
        );
    }
}

/// Ask macOS for Camera access at most once per app run (non-blocking) and log
/// both immediate skips (missing plist key / already decided) and the user's
/// prompt outcome.
pub(crate) fn request_camera_access_once() {
    static REQUESTED: AtomicBool = AtomicBool::new(false);
    if REQUESTED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
        .is_ok()
    {
        // SAFETY: the callback is a plain `extern "C" fn` that ignores its context, so a null
        // context is valid.
        let rc = unsafe {
            as_ios_request_camera_access(Some(camera_access_trampoline), std::ptr::null_mut())
        };
        match rc {
            0 => {
                tracing::info!("ios_capture: requested macOS Camera TCC permission prompt");
            }
            1 => {
                tracing::debug!("ios_capture: Camera TCC already authorized");
            }
            2 => {
                tracing::warn!(
                    "ios_capture: Camera TCC already denied; user must enable it in System Settings -> Privacy & Security -> Camera"
                );
            }
            3 => {
                tracing::warn!(
                    "ios_capture: Camera TCC is restricted by macOS policy; 60 FPS CoreMediaIO capture unavailable"
                );
            }
            -1 => {
                tracing::warn!(
                    "ios_capture: skipping Camera TCC prompt because NSCameraUsageDescription is missing from Info.plist"
                );
            }
            other => {
                tracing::warn!(
                    "ios_capture: unexpected as_ios_request_camera_access return code {other}"
                );
            }
        }
    }
}

struct CallbackBox {
    on_frame: Box<dyn Fn(CVPixelBuffer) + Send + 'static>,
}

extern "C" fn trampoline(pb_ref: CVPixelBufferRef, ctx: *mut c_void) {
    if pb_ref.is_null() {
        return;
    }
    // `IosCapture.m` calls `CVPixelBufferRetain(pb)` before invoking the C callback.
    // SAFETY: `trampoline` only runs from `IosCapture.m`, which retains `pb_ref` before the
    // call, so taking it under the create rule balances that retain.
    let pb = unsafe { CVPixelBuffer::wrap_under_create_rule(pb_ref) };
    if ctx.is_null() {
        return;
    }
    // SAFETY: `ctx` is the `Box<CallbackBox>` that `start` leaked; `Drop` frees it only after
    // `as_ios_capture_destroy` drained the queue that calls this.
    let state = unsafe { &*(ctx as *const CallbackBox) };
    (state.on_frame)(pb);
}

/// Running CoreMediaIO / `AVCaptureSession` for one USB iPhone.
pub(crate) struct IosUsbCapture {
    handle: *mut c_void,
    callback_ctx: *mut CallbackBox,
}

// SAFETY: The underlying Objective-C `ASIosCaptureHandle` uses atomic state
// and drains its serial dispatch queue synchronously on stop/destroy; the
// Rust callback is `Send + 'static` and freed strictly after destroy completes.
unsafe impl Send for IosUsbCapture {}

impl IosUsbCapture {
    /// Start capturing the USB iPhone matching `udid` (or unique `device_name` /
    /// sole USB iPhone when macOS 26+ scopes `AVCaptureDevice.uniqueID` to a
    /// privacy UUID) at `fps`. Blocking: call off the main thread.
    pub(crate) fn start<F>(
        udid: &str,
        device_name: &str,
        total_usb_iphones: u32,
        fps: u32,
        on_frame: F,
    ) -> Result<Self, CaptureStartError>
    where
        F: Fn(CVPixelBuffer) + Send + 'static,
    {
        let c_udid = CString::new(udid).map_err(|_| CaptureStartError {
            kind: CaptureErrorKind::InvalidArg,
            message: "USB iPhone UDID contains NUL byte".to_string(),
        })?;
        let c_name = match CString::new(device_name) {
            Ok(s) => Some(s),
            Err(err) => {
                tracing::warn!(
                    "ios_capture: ignoring USB iPhone device name containing NUL byte for {udid}: {err}"
                );
                None
            }
        };
        let callback_ctx = Box::into_raw(Box::new(CallbackBox {
            on_frame: Box::new(on_frame),
        }));
        let mut err_code: i32 = 0;
        let mut err_buf = [0 as c_char; 512];
        // SAFETY: the C strings and `err_buf` outlive the call, `err_buf.len()` is its real
        // size, and `callback_ctx` stays alive until `Drop` (or the error path below) frees it.
        let handle = unsafe {
            as_ios_capture_start(
                c_udid.as_ptr(),
                c_name.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
                total_usb_iphones,
                fps.clamp(1, 60),
                trampoline,
                callback_ctx.cast(),
                &raw mut err_code,
                err_buf.as_mut_ptr(),
                err_buf.len(),
            )
        };
        if handle.is_null() {
            // SAFETY: Objective-C never retained or invoked `callback_ctx` on error.
            unsafe { drop(Box::from_raw(callback_ctx)) };
            // SAFETY: `err_buf` starts zeroed and `ASWriteError` writes it with `snprintf`, so
            // it always holds a NUL-terminated string.
            let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
                .to_string_lossy()
                .trim()
                .to_string();
            let message = if msg.is_empty() {
                "CoreMediaIO capture start failed".into()
            } else {
                msg
            };
            return Err(CaptureStartError {
                kind: CaptureErrorKind::from_raw(err_code),
                message,
            });
        }
        Ok(Self {
            handle,
            callback_ctx,
        })
    }

    /// Update the live capture frame rate without tearing down the session.
    pub(crate) fn set_fps(&self, fps: u32) -> Result<(), String> {
        if self.handle.is_null() {
            return Err("CoreMediaIO capture handle is null".into());
        }
        let mut err_buf = [0 as c_char; 256];
        // SAFETY: `self.handle` is non-null and live until `Drop`; `err_buf` outlives the call
        // and `err_buf.len()` is its real size.
        let rc = unsafe {
            as_ios_capture_set_fps(
                self.handle,
                fps.clamp(1, 60),
                err_buf.as_mut_ptr(),
                err_buf.len(),
            )
        };
        if rc == 0 {
            return Ok(());
        }
        // SAFETY: `err_buf` starts zeroed and `ASWriteError` writes it with `snprintf`, so it
        // always holds a NUL-terminated string.
        let msg = unsafe { CStr::from_ptr(err_buf.as_ptr()) }
            .to_string_lossy()
            .trim()
            .to_string();
        Err(if msg.is_empty() {
            format!("CoreMediaIO set_fps({fps}) failed (rc={rc})")
        } else {
            msg
        })
    }

    /// Whether the session hit a runtime error, interruption, or USB disconnect.
    pub(crate) fn is_broken(&self) -> bool {
        if self.handle.is_null() {
            return true;
        }
        // SAFETY: `self.handle` is non-null and stays live until `Drop` destroys it.
        unsafe { as_ios_capture_is_broken(self.handle) != 0 }
    }

    /// Diagnostic reason recorded when the session broke, if available.
    pub(crate) fn broken_reason(&self) -> Option<String> {
        if self.handle.is_null() {
            return Some("CoreMediaIO capture handle is null".into());
        }
        let mut buf = [0 as c_char; 512];
        // SAFETY: `self.handle` is non-null and live until `Drop`; `buf` outlives the call and
        // `buf.len()` is its real size.
        let has_reason =
            unsafe { as_ios_capture_broken_reason(self.handle, buf.as_mut_ptr(), buf.len()) };
        if has_reason == 0 {
            return None;
        }
        // SAFETY: `buf` starts zeroed and `ASWriteError` writes it with `snprintf`, so it
        // always holds a NUL-terminated string.
        let msg = unsafe { CStr::from_ptr(buf.as_ptr()) }
            .to_string_lossy()
            .trim()
            .to_string();
        (!msg.is_empty()).then_some(msg)
    }

    /// Stop delivering frames and drain the capture queue synchronously.
    pub(crate) fn stop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` is non-null and stays live until `Drop` destroys it;
            // stopping twice is a no-op in `IosCapture.m`.
            unsafe { as_ios_capture_stop(self.handle) };
        }
    }
}

impl Drop for IosUsbCapture {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            let handle = std::mem::replace(&mut self.handle, std::ptr::null_mut());
            // Drains the serial delegate queue before releasing the ObjC object.
            // SAFETY: `handle` came from `as_ios_capture_start`, and swapping in null above
            // makes this the only destroy.
            unsafe { as_ios_capture_destroy(handle) };
        }
        if !self.callback_ctx.is_null() {
            let ctx = std::mem::replace(&mut self.callback_ctx, std::ptr::null_mut());
            // SAFETY: `as_ios_capture_destroy` has already drained the delegate
            // queue and cleared `_callback`, so no thread can dereference `ctx`.
            unsafe { drop(Box::from_raw(ctx)) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Mirrors `ASNormalizeUdidString` in `IosCapture.m`.
    fn normalize_cmio_udid(raw: &str) -> String {
        raw.bytes()
            .filter(|&b| b != b'-')
            .map(|b| (b.to_ascii_lowercase()) as char)
            .collect()
    }

    #[test]
    fn normalize_cmio_udid_handles_dashed_undashed_and_legacy_40_char() {
        assert_eq!(
            normalize_cmio_udid("00008130-00125586187A8D3A"),
            "0000813000125586187a8d3a"
        );
        assert_eq!(
            normalize_cmio_udid("0000813000125586187A8D3A"),
            "0000813000125586187a8d3a"
        );
        assert_eq!(
            normalize_cmio_udid("00008130-00125586187A8D3A"),
            normalize_cmio_udid("0000813000125586187a8d3a")
        );
        assert_eq!(
            normalize_cmio_udid("2B6F0CC904D137BE2E1730235F5664094B831186"),
            "2b6f0cc904d137be2e1730235f5664094b831186"
        );
        assert_eq!(normalize_cmio_udid(""), "");
    }

    #[test]
    fn camera_auth_and_capture_error_codes_decode_cleanly() {
        assert_eq!(CameraAuth::from_raw(0), CameraAuth::NotDetermined);
        assert_eq!(CameraAuth::from_raw(1), CameraAuth::Authorized);
        assert_eq!(CameraAuth::from_raw(2), CameraAuth::Denied);
        assert_eq!(CameraAuth::from_raw(3), CameraAuth::Restricted);
        assert_eq!(CameraAuth::from_raw(99), CameraAuth::Denied);

        assert_eq!(CaptureErrorKind::from_raw(1), CaptureErrorKind::InvalidArg);
        assert_eq!(
            CaptureErrorKind::from_raw(2),
            CaptureErrorKind::CameraNotDetermined
        );
        assert_eq!(
            CaptureErrorKind::from_raw(3),
            CaptureErrorKind::CameraDenied
        );
        assert_eq!(
            CaptureErrorKind::from_raw(4),
            CaptureErrorKind::CameraRestricted
        );
        assert_eq!(
            CaptureErrorKind::from_raw(5),
            CaptureErrorKind::InUseByOtherApp
        );
        assert_eq!(
            CaptureErrorKind::from_raw(6),
            CaptureErrorKind::AmbiguousDevice
        );
        assert_eq!(
            CaptureErrorKind::from_raw(7),
            CaptureErrorKind::DeviceNotFound
        );
        assert_eq!(
            CaptureErrorKind::from_raw(8),
            CaptureErrorKind::SessionFailed
        );
        assert_eq!(
            CaptureErrorKind::from_raw(-1),
            CaptureErrorKind::SessionFailed
        );
    }
}
