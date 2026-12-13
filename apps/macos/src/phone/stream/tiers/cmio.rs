//! Tier `cmio`: `CoreMediaIO` / `AVFoundation` capture at up to 60 FPS for local
//! USB iPhones on the `IosWda` route. The only tier that opts into
//! `CoreMediaIO` or reads macOS Camera permission.

use super::{StreamCtx, StreamFault, StreamHealth, StreamTransport, SurfaceMode};
use crate::phone::ios_capture::{
    self, CameraAuth, CaptureErrorKind, CaptureStartError, IosUsbCapture,
};
use crate::phone::ios_usb;
use crate::phone::stream::PhoneStreamNotice;
use crate::phone::stream::slot::FrameSink;
use agent_screen_model::phone::PhoneInfo;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

const CMIO_VIEWER_FPS: u32 = 60;
const CMIO_PEEK_FPS: u32 = 15;
const CMIO_FIRST_FRAME_DEADLINE: Duration = Duration::from_secs(2);

const fn cmio_fps(mode: SurfaceMode) -> u32 {
    match mode {
        SurfaceMode::Viewer => CMIO_VIEWER_FPS,
        SurfaceMode::Peek => CMIO_PEEK_FPS,
    }
}

fn last_logged_camera_auth() -> &'static Mutex<HashMap<String, CameraAuth>> {
    static MAP: OnceLock<Mutex<HashMap<String, CameraAuth>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cmio_notice_for_auth(auth: CameraAuth) -> Option<PhoneStreamNotice> {
    match auth {
        CameraAuth::Authorized => None,
        CameraAuth::Denied => Some(PhoneStreamNotice::CameraPermissionDenied),
        CameraAuth::Restricted => Some(PhoneStreamNotice::CameraPermissionRestricted),
        CameraAuth::NotDetermined => Some(PhoneStreamNotice::CameraPermissionPending),
    }
}

fn cmio_notice_for_error(err: &CaptureStartError) -> PhoneStreamNotice {
    match err.kind {
        CaptureErrorKind::CameraDenied => PhoneStreamNotice::CameraPermissionDenied,
        CaptureErrorKind::CameraRestricted => PhoneStreamNotice::CameraPermissionRestricted,
        CaptureErrorKind::CameraNotDetermined => PhoneStreamNotice::CameraPermissionPending,
        CaptureErrorKind::InUseByOtherApp => PhoneStreamNotice::CmioInUseByOtherApp,
        CaptureErrorKind::AmbiguousDevice => PhoneStreamNotice::CmioAmbiguousDevice,
        CaptureErrorKind::DeviceNotFound
        | CaptureErrorKind::SessionFailed
        | CaptureErrorKind::InvalidArg => PhoneStreamNotice::CmioUnavailable(err.message.clone()),
    }
}

/// Refuse to open without Camera permission, asking for it once when the
/// Viewer shows the phone. Logs each serial's permission state once per change.
fn require_camera(info: &PhoneInfo, mode: SurfaceMode) -> Result<(), StreamFault> {
    let auth = ios_capture::camera_auth_status();
    let logged = || {
        last_logged_camera_auth()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    };
    if auth == CameraAuth::Authorized {
        logged().remove(&info.serial);
        return Ok(());
    }
    if auth == CameraAuth::NotDetermined && mode == SurfaceMode::Viewer {
        ios_capture::request_camera_access_once();
    }
    let changed = logged().insert(info.serial.clone(), auth) != Some(auth);
    if changed {
        log::warn!(
            "phone stream {}: macOS Camera permission is {}; cannot use 60 FPS CoreMediaIO, falling back to WDA MJPEG",
            info.serial,
            auth.as_str()
        );
    }
    Err(StreamFault {
        notice: cmio_notice_for_auth(auth),
        detail: format!("macOS Camera permission is {}", auth.as_str()),
    })
}

struct CmioTransport {
    udid: String,
    capture: IosUsbCapture,
    sink: FrameSink,
    fps: u32,
    started_at: Instant,
    ever_live: bool,
}

pub(super) fn open(
    info: &PhoneInfo,
    ctx: StreamCtx,
) -> Result<Box<dyn StreamTransport>, StreamFault> {
    // Only the `"cmio"` tier (used solely by `PhoneRoute::IosWda`) opts into
    // CoreMediaIO or inspects macOS Camera TCC, so `PhoneRoute::IosCoreDevice`
    // never triggers a Camera prompt or DAL plugin activation.
    ios_capture::prepare_cmio();
    require_camera(info, ctx.mode)?;

    let usb_count = ios_usb::connected_usb_count().max(1);
    let target_fps = cmio_fps(ctx.mode);
    let sink_cb = ctx.sink.clone();
    let capture =
        IosUsbCapture::start(&info.serial, &info.name, usb_count, target_fps, move |pb| {
            sink_cb.publish(pb);
        })
        .map_err(|err| {
            log::warn!(
                "phone stream {}: CoreMediaIO capture unavailable ({:?}: {}); falling back to WDA MJPEG",
                info.serial,
                err.kind,
                err.message
            );
            StreamFault {
                notice: Some(cmio_notice_for_error(&err)),
                detail: err.message,
            }
        })?;

    Ok(Box::new(CmioTransport {
        udid: info.serial.clone(),
        capture,
        sink: ctx.sink,
        fps: target_fps,
        started_at: Instant::now(),
        ever_live: false,
    }))
}

impl CmioTransport {
    fn broken_fault(&self) -> StreamFault {
        let reason = self.capture.broken_reason().unwrap_or_else(|| {
            if self.ever_live {
                "CoreMediaIO capture session interrupted or disconnected".into()
            } else {
                "CoreMediaIO capture interrupted before first frame".into()
            }
        });
        if self.ever_live {
            log::warn!(
                "phone stream {}: active CoreMediaIO capture broke ({reason}); falling back to WDA MJPEG",
                self.udid
            );
        } else {
            log::warn!(
                "phone stream {}: CoreMediaIO capture broke before first frame ({reason}); falling back to WDA MJPEG",
                self.udid
            );
        }
        StreamFault {
            notice: Some(PhoneStreamNotice::CmioUnavailable(reason.clone())),
            detail: reason,
        }
    }
}

impl StreamTransport for CmioTransport {
    fn health(&mut self) -> StreamHealth {
        if self.capture.is_broken() {
            return StreamHealth::Ended(self.broken_fault());
        }
        if self.ever_live || self.sink.published_count() > 0 {
            self.ever_live = true;
            return StreamHealth::Live;
        }
        if self.started_at.elapsed() >= CMIO_FIRST_FRAME_DEADLINE {
            log::warn!(
                "phone stream {}: CoreMediaIO capture sent no frame within 2s (phone may be locked or idle); falling back to WDA MJPEG",
                self.udid
            );
            return StreamHealth::Ended(StreamFault {
                notice: Some(PhoneStreamNotice::CmioNoFramesTimeout),
                detail: "CoreMediaIO capture sent no frame within 2s".into(),
            });
        }
        StreamHealth::Starting
    }

    fn set_mode(&mut self, mode: SurfaceMode) -> bool {
        let target_fps = cmio_fps(mode);
        if self.fps != target_fps && !self.capture.is_broken() {
            match self.capture.set_fps(target_fps) {
                Ok(()) => self.fps = target_fps,
                Err(err) => {
                    log::warn!(
                        "phone stream {}: CoreMediaIO set_fps({target_fps}) failed: {err}",
                        self.udid
                    );
                }
            }
        }
        true
    }
}

impl Drop for CmioTransport {
    fn drop(&mut self) {
        self.sink.halt();
        self.capture.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmio_auth_and_error_notices_map_to_actionable_viewer_states() {
        assert_eq!(cmio_notice_for_auth(CameraAuth::Authorized), None);
        assert_eq!(
            cmio_notice_for_auth(CameraAuth::Denied),
            Some(PhoneStreamNotice::CameraPermissionDenied)
        );
        assert_eq!(
            cmio_notice_for_auth(CameraAuth::Restricted),
            Some(PhoneStreamNotice::CameraPermissionRestricted)
        );
        assert_eq!(
            cmio_notice_for_auth(CameraAuth::NotDetermined),
            Some(PhoneStreamNotice::CameraPermissionPending)
        );

        let error = |kind, message: &str| CaptureStartError {
            kind,
            message: message.into(),
        };
        let in_use = error(CaptureErrorKind::InUseByOtherApp, "busy");
        assert_eq!(
            cmio_notice_for_error(&in_use),
            PhoneStreamNotice::CmioInUseByOtherApp
        );
        assert!(!cmio_notice_for_error(&in_use).is_camera_permission());
        assert_eq!(cmio_notice_for_error(&in_use).code(), "cmio_in_use");

        let ambig = error(CaptureErrorKind::AmbiguousDevice, "two phones");
        assert_eq!(
            cmio_notice_for_error(&ambig),
            PhoneStreamNotice::CmioAmbiguousDevice
        );

        let denied = error(CaptureErrorKind::CameraDenied, "denied");
        assert!(cmio_notice_for_error(&denied).is_camera_permission());
    }
}
