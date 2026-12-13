//! What a session shares with its handles: lifecycle state, lease, DDI,
//! stream and HID figures, USB attachment and the secure overlay, behind
//! one lock. Every change the Viewer shows fires the changed callback.

use super::super::input::CdInput;
use super::super::pair;
use super::super::secure::SecureOverlay;
use super::super::video::VideoStats;
use super::{ChangedCallback, LeaseState, SessionState};
use agent_screen_model::ios_coredevice::{
    CdFailure, CdStage, DDI_BUILD, UsbChange, is_ddi_version_acceptable, usb_change,
};
use serde_json::{Value, json};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const DEFAULT_DIMS: (u32, u32) = (1179, 2556);
/// Least time between two reconnects discovery starts after a USB loss.
const RECONNECT_GAP: Duration = Duration::from_secs(8);

#[derive(Clone)]
pub(super) struct SharedTelemetry {
    udid: Arc<str>,
    inner: Arc<Mutex<TelemetryInner>>,
}

struct TelemetryInner {
    state: SessionState,
    lease: LeaseState,
    first_download: bool,
    ddi_build: Option<String>,
    ddi_version: Option<String>,
    video_stats: Option<Arc<VideoStats>>,
    hid_sent: u64,
    hid_p95_ms: f64,
    screen_dims: Option<(u32, u32)>,
    /// usbmuxd `DeviceID` of the USB attachment the open tunnel runs on.
    /// A replug gets a new one, so a different id means the tunnel is dead.
    usb_device_id: Option<u32>,
    /// When discovery last asked the actor to reconnect after a replug.
    last_reconnect: Option<Instant>,
    /// What the stream leaves out while the phone is locked (the passcode
    /// keypad), from the last screenshot.
    secure: Option<Arc<SecureOverlay>>,
    /// The phone refuses its screen's stream while its microphone or camera
    /// is in use.
    media_busy: bool,
    changed: Option<ChangedCallback>,
}

impl SharedTelemetry {
    pub(super) fn new(udid: &str) -> Self {
        Self {
            udid: udid.into(),
            inner: Arc::new(Mutex::new(TelemetryInner {
                state: SessionState::Idle,
                lease: LeaseState::Off,
                first_download: false,
                ddi_build: None,
                ddi_version: None,
                video_stats: None,
                hid_sent: 0,
                hid_p95_ms: 0.0,
                screen_dims: None,
                usb_device_id: None,
                last_reconnect: None,
                secure: None,
                media_busy: false,
                changed: None,
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, TelemetryInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run `update` under the lock; when it returns true, fire the changed
    /// callback once the lock is released.
    fn update(&self, update: impl FnOnce(&mut TelemetryInner) -> bool) {
        let cb = {
            let mut g = self.lock();
            if update(&mut g) {
                g.changed.clone()
            } else {
                None
            }
        };
        if let Some(cb) = cb {
            cb();
        }
    }

    pub(super) fn set_changed(&self, cb: Option<ChangedCallback>) {
        self.lock().changed = cb;
    }

    pub(super) fn set_state(&self, next: SessionState) {
        self.update(|g| {
            if g.state == next {
                return false;
            }
            match &next {
                SessionState::Preparing(CdStage::Downloading { .. }) => g.first_download = true,
                SessionState::Idle | SessionState::Ready | SessionState::Failed(_) => {
                    g.first_download = false;
                }
                SessionState::Preparing(_) => {}
            }
            g.state = next;
            true
        });
    }

    pub(super) fn set_lease(&self, next: LeaseState) {
        self.update(|g| {
            let flipped = g.lease != next;
            g.lease = next;
            flipped
        });
    }

    pub(super) fn set_ddi(&self, version: String) {
        let mut g = self.lock();
        let build = if is_ddi_version_acceptable(&version) {
            DDI_BUILD.to_string()
        } else {
            version.clone()
        };
        g.ddi_build = Some(build);
        g.ddi_version = Some(version);
    }

    pub(super) fn set_video_stats(&self, stats: Option<Arc<VideoStats>>) {
        self.lock().video_stats = stats;
    }

    pub(super) fn sync_hid(&self, input: &CdInput) {
        let m = input.metrics();
        let mut g = self.lock();
        g.hid_sent = m.sent;
        g.hid_p95_ms = m.p95_ms();
    }

    pub(super) fn set_screen_dims(&self, dims: (u32, u32)) {
        if dims.0 > 0 && dims.1 > 0 {
            self.lock().screen_dims = Some(dims);
        }
    }

    /// Replace the secure overlay; tells the UI when one appears or goes.
    pub(super) fn set_secure(&self, next: Option<Arc<SecureOverlay>>) {
        self.update(|g| {
            let flipped = g.secure.is_some() != next.is_some();
            g.secure = next;
            flipped
        });
    }

    /// Mark whether the phone refuses its stream while its microphone or
    /// camera is in use; tells the UI when that changes.
    pub(super) fn set_media_busy(&self, busy: bool) {
        self.update(|g| {
            let flipped = g.media_busy != busy;
            g.media_busy = busy;
            flipped
        });
    }

    pub(super) fn media_busy(&self) -> bool {
        self.lock().media_busy
    }

    pub(super) fn secure(&self) -> Option<Arc<SecureOverlay>> {
        self.lock().secure.clone()
    }

    pub(super) fn set_usb_device_id(&self, id: Option<u32>) {
        self.lock().usb_device_id = id;
    }

    /// Apply [`usb_change`] for a discovery pass that saw the phone's usbmuxd
    /// id `seen` (`None`: not attached). The state changes here at once, so
    /// the same pass stops calling a dead session ready.
    pub(super) fn usb_change(&self, seen: Option<u32>) -> Option<UsbChange> {
        let mut change = None;
        self.update(|g| {
            let lost = matches!(g.state, SessionState::Failed(CdFailure::UsbLost { .. }));
            let due = g
                .last_reconnect
                .is_none_or(|t| t.elapsed() >= RECONNECT_GAP);
            change = usb_change(g.usb_device_id, seen, lost, due);
            match change {
                Some(UsbChange::Unplugged) => {
                    g.state = SessionState::Failed(CdFailure::UsbLost {
                        detail: "iPhone USB cable unplugged".into(),
                    });
                    g.first_download = false;
                    g.usb_device_id = None;
                }
                Some(UsbChange::Replugged) => {
                    g.state = SessionState::Preparing(CdStage::Checking);
                    g.usb_device_id = None;
                    g.last_reconnect = Some(Instant::now());
                }
                None => {}
            }
            change.is_some()
        });
        change
    }

    /// The screen's size in pixels, the space of screenshots and agent
    /// coordinates: from the last screenshot, else from lockdown, turned to
    /// the stream's orientation. The stream's own size only when neither is
    /// known, since it carries block padding.
    pub(super) fn known_dims(&self) -> Option<(u32, u32)> {
        let (screen, video) = {
            let g = self.lock();
            (
                g.screen_dims,
                g.video_stats.as_ref().and_then(|vs| vs.dims()),
            )
        };
        let screen = screen.or_else(|| pair::screen_size(&self.udid));
        match (screen, video) {
            (Some((sw, sh)), Some((vw, vh))) if (sw > sh) != (vw > vh) => Some((sh, sw)),
            (screen, video) => screen.or(video),
        }
    }

    pub(super) fn current_dims(&self) -> (u32, u32) {
        self.known_dims().unwrap_or(DEFAULT_DIMS)
    }

    pub(super) fn state(&self) -> SessionState {
        self.lock().state.clone()
    }

    pub(super) fn is_first_download(&self) -> bool {
        self.lock().first_download
    }

    pub(super) fn frames_decoded(&self) -> u64 {
        self.lock()
            .video_stats
            .as_ref()
            .map_or(0, |vs| vs.frames_decoded.load(Ordering::Relaxed))
    }

    pub(super) fn debug_json(&self) -> Value {
        let g = self.lock();
        let (fps, frames_decoded, decode_errors, dims) = match &g.video_stats {
            Some(vs) => (
                (vs.fps() * 10.0).round() / 10.0,
                vs.frames_decoded.load(Ordering::Relaxed),
                vs.decode_errors.load(Ordering::Relaxed),
                vs.dims().or(g.screen_dims).unwrap_or(DEFAULT_DIMS),
            ),
            None => (0.0, 0, 0, g.screen_dims.unwrap_or(DEFAULT_DIMS)),
        };
        let failure = match &g.state {
            SessionState::Failed(f) => Some(json!({
                "code": f.setup_code(),
                "summary": f.summary_en(),
            })),
            _ => None,
        };
        json!({
            "stage": g.state.stage_tag(),
            "ddi": g.ddi_build,
            "ddiVersion": g.ddi_version,
            "lease": g.lease.as_str(),
            "fps": fps,
            "framesDecoded": frames_decoded,
            "decodeErrors": decode_errors,
            "dims": [dims.0, dims.1],
            "hid": {
                "sent": g.hid_sent,
                "p95Ms": (g.hid_p95_ms * 100.0).round() / 100.0,
            },
            "failure": failure,
            "secureRegions": g.secure.as_ref().map_or(0, |o| o.rects.len()),
            "mediaBusy": g.media_busy,
        })
    }
}
