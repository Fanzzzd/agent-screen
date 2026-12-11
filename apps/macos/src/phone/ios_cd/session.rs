//! Per-UDID CoreDevice session actor: userspace `CoreDeviceProxy` + `jktcp`
//! (`mss = 1440`) tunnel, DDI mount + fresh-tunnel RSD discovery, bounded media/HID
//! lease (auto-releasing 15 s after last agent action when no Viewer/Peek holds it),
//! coalesced pointer moves, and structured `debug_state()` telemetry.

use super::ddi::{self, DdiOpError};
use super::input::CdInput;
use super::pair::{self, DevModeStatus};
use super::secure::{self, SecureOverlay};
use super::video::{CdVideoStream, FrameCallback, VideoStats};
use crate::phone::stream::SendPixelBuffer;
use agent_screen_model::ios_coredevice::{
    CdFailure, CdStage, DDI_BUILD, LEASE_IDLE_TIMEOUT, UsbChange, is_ddi_version_acceptable,
    missing_required_services, usb_change,
};
use agent_screen_model::phone::PhoneKey;
use agent_screen_model::touch_scroll::WheelEvent;
use idevice::provider::{RsdProvider, UsbmuxdProvider};
use idevice::services::core_device_proxy::CoreDeviceProxy;
use idevice::services::rsd::RsdHandshake;
use idevice::tcp::handle::AdapterHandle;
use idevice::{IdeviceError, IdeviceService};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, mpsc, oneshot};

/// Phase 1 Fact #1 (NON-NEGOTIABLE): upstream `idevice` defaults MSS to `mtu - 60 = 15940`,
/// which causes 17.2 MB `cryptexd` uploads to time out silently. `1440` completes in 630 ms.
pub(crate) const TUNNEL_MSS: usize = 1440;
const FRESH_TUNNEL_DELAY: Duration = Duration::from_millis(300);
const SCROLL_TICK_INTERVAL: Duration = Duration::from_millis(50);
const DEFAULT_DIMS: (u32, u32) = (1179, 2556);
/// Least time between two reconnects discovery starts after a USB loss.
const RECONNECT_GAP: Duration = Duration::from_secs(8);
/// How often the session looks, while the Viewer shows the phone, whether
/// the locked phone's picture changed and needs a new screenshot.
const SECURE_TICK: Duration = Duration::from_millis(250);
/// How often it asks lockdown whether the phone is locked.
const LOCK_CHECK_GAP: Duration = Duration::from_secs(1);
/// The least time between two screenshots: each is a 9 MB PNG on the
/// tunnel the taps use (iOS 27 refuses JPEG). Short, since the passcode
/// page goes back to the Lock Screen after about 8 s, and a screenshot
/// taken while it still slides up is thrown away.
const SECURE_SHOT_GAP: Duration = Duration::from_secs(1);
/// How often the Viewer's stream is tried again while the phone's
/// microphone or camera is in use.
const MEDIA_BUSY_RETRY: Duration = Duration::from_secs(3);
/// How long the phone gets to start its display stream; under the stream
/// layer's own wait for the Viewer, so the session gives up first.
const VIDEO_START_TIMEOUT: Duration = Duration::from_secs(12);

/// The phone refused its screen's stream (CoreDeviceError 9022): its
/// microphone or camera is in use, as during a phone or FaceTime call.
pub(crate) fn is_media_busy(err: &str) -> bool {
    err.contains("Integer(9022)")
}

/// What the secure check knows between ticks.
#[derive(Default)]
struct SecureWatch {
    locked: bool,
    lock_checked: Option<Instant>,
    /// The stream's luma grid when the last screenshot was compared.
    reference: Option<Vec<u8>>,
    /// The stream's luma grid at the last tick, to wait for it to settle.
    last_grid: Option<Vec<u8>>,
    shot_at: Option<Instant>,
    /// The last overlay found and the stream's grid it was found on: the
    /// passcode page looks the same each time it slides up, so it shows
    /// again at once, with no new screenshot.
    cached: Option<(Vec<u8>, Arc<SecureOverlay>)>,
}

/// The phone backends' shared Tokio runtime. Handle calls and debug ops run on it;
/// each session actor keeps its own single-threaded `LocalSet` thread because
/// `idevice` service futures are not `Send`.
pub(crate) use crate::phone::runtime::rt;

fn process_origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

fn monotonic_now() -> Duration {
    process_origin().elapsed()
}

/// Callback fired on every session state transition so the Viewer refreshes immediately.
pub(crate) type ChangedCallback = Arc<dyn Fn() + Send + Sync>;

/// High-level lifecycle state of a [`CdSessionHandle`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SessionState {
    Idle,
    Preparing(CdStage),
    Ready,
    Failed(CdFailure),
}

impl SessionState {
    pub(crate) fn stage_tag(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Preparing(stage) => stage.as_str(),
            Self::Ready => "ready",
            Self::Failed(_) => "failed",
        }
    }
}

/// Media stream + HID client lease state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeaseState {
    Off,
    Starting,
    On,
}

impl LeaseState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Starting => "starting",
            Self::On => "on",
        }
    }
}

/// An open `CoreDeviceProxy` + `jktcp` (`mss = 1440`) userspace tunnel with completed RSD handshake.
pub(crate) struct TunnelConn {
    pub provider: UsbmuxdProvider,
    pub host_ip: String,
    pub peer_ip: String,
    #[expect(dead_code, reason = "kept from the RSD handshake for diagnostics")]
    pub rsd_port: u16,
    pub handle: AdapterHandle,
    pub handshake: RsdHandshake,
}

impl TunnelConn {
    pub(crate) async fn close(mut self) {
        if let Err(err) = self.handle.close().await {
            log::debug!(
                "ios_cd {}: tunnel close returned error: {err}",
                self.provider.udid
            );
        }
    }
}

/// Open a fresh `CoreDeviceProxy` + `jktcp` (`mss = 1440`) tunnel and run `RsdHandshake`.
pub(crate) async fn open_tunnel(udid: &str) -> Result<TunnelConn, DdiOpError> {
    let provider = pair::provider_for_udid(udid).await.map_err(|e| match e {
        IdeviceError::DeviceNotFound => DdiOpError::Failure(CdFailure::UsbLost {
            detail: format!("USB iPhone {udid} not found in usbmuxd"),
        }),
        other => DdiOpError::Failure(CdFailure::UsbLost {
            detail: format!("usbmuxd lookup failed: {other}"),
        }),
    })?;

    let proxy = CoreDeviceProxy::connect(&provider)
        .await
        .map_err(map_tunnel_err)?;
    let info = proxy.tunnel_info().clone();
    let mut adapter = proxy.create_software_tunnel().map_err(|e| {
        DdiOpError::Failure(CdFailure::UsbLost {
            detail: format!("create_software_tunnel failed: {e}"),
        })
    })?;
    // Phase 1 Fact #1: MUST clamp MSS to 1440 on EVERY userspace tunnel.
    adapter.set_mss(TUNNEL_MSS);

    let mut handle = adapter.to_async_handle();
    let rsd_stream = handle
        .connect_to_service_port(info.server_rsd_port)
        .await
        .map_err(map_tunnel_err)?;
    let handshake = Box::pin(RsdHandshake::new(rsd_stream))
        .await
        .map_err(map_tunnel_err)?;

    Ok(TunnelConn {
        provider,
        host_ip: info.client_address,
        peer_ip: info.server_address,
        rsd_port: info.server_rsd_port,
        handle,
        handshake,
    })
}

fn png_ihdr_dims(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || &png[0..8] != b"\x89PNG\r\n\x1a\n" || &png[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let height = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    (width > 0 && height > 0).then_some((width, height))
}

fn map_tunnel_err(err: IdeviceError) -> DdiOpError {
    match err {
        IdeviceError::DeviceLocked | IdeviceError::PasswordProtected => DdiOpError::Locked,
        IdeviceError::DeveloperModeNotEnabled => DdiOpError::DeveloperModeOff,
        other => DdiOpError::Failure(CdFailure::UsbLost {
            detail: format!("CoreDevice tunnel failed: {other}"),
        }),
    }
}

#[derive(Clone)]
struct SharedTelemetry {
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
    fn new(udid: &str) -> Self {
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

    fn set_changed(&self, cb: Option<ChangedCallback>) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).changed = cb;
    }

    fn set_state(&self, next: SessionState) {
        let cb = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.state == next {
                return;
            }
            match &next {
                SessionState::Preparing(CdStage::Downloading { .. }) => g.first_download = true,
                SessionState::Idle | SessionState::Ready | SessionState::Failed(_) => {
                    g.first_download = false;
                }
                _ => {}
            }
            g.state = next;
            g.changed.clone()
        };
        if let Some(cb) = cb {
            cb();
        }
    }

    fn set_lease(&self, next: LeaseState) {
        let cb = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if g.lease == next {
                return;
            }
            g.lease = next;
            g.changed.clone()
        };
        if let Some(cb) = cb {
            cb();
        }
    }

    fn set_ddi(&self, version: String) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let build = if is_ddi_version_acceptable(&version) {
            DDI_BUILD.to_string()
        } else {
            version.clone()
        };
        g.ddi_build = Some(build);
        g.ddi_version = Some(version);
    }

    fn set_video_stats(&self, stats: Option<Arc<VideoStats>>) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .video_stats = stats;
    }

    fn sync_hid(&self, input: &CdInput) {
        let m = input.metrics();
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.hid_sent = m.sent;
        g.hid_p95_ms = m.p95_ms();
    }

    fn set_screen_dims(&self, dims: (u32, u32)) {
        if dims.0 > 0 && dims.1 > 0 {
            self.inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .screen_dims = Some(dims);
        }
    }

    /// Replace the secure overlay; tells the UI when one appears or goes.
    fn set_secure(&self, next: Option<Arc<SecureOverlay>>) {
        let cb = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let flipped = g.secure.is_some() != next.is_some();
            g.secure = next;
            flipped.then(|| g.changed.clone()).flatten()
        };
        if let Some(cb) = cb {
            cb();
        }
    }

    /// Mark whether the phone refuses its stream while its microphone or
    /// camera is in use; tells the UI when that changes.
    fn set_media_busy(&self, busy: bool) {
        let cb = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let flipped = g.media_busy != busy;
            g.media_busy = busy;
            flipped.then(|| g.changed.clone()).flatten()
        };
        if let Some(cb) = cb {
            cb();
        }
    }

    fn media_busy(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .media_busy
    }

    fn secure(&self) -> Option<Arc<SecureOverlay>> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .secure
            .clone()
    }

    fn set_usb_device_id(&self, id: Option<u32>) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .usb_device_id = id;
    }

    /// Apply [`usb_change`] for a discovery pass that saw the phone's usbmuxd
    /// id `seen` (`None`: not attached). The state changes here at once, so
    /// the same pass stops calling a dead session ready.
    fn usb_change(&self, seen: Option<u32>) -> Option<UsbChange> {
        let (change, cb) = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let lost = matches!(g.state, SessionState::Failed(CdFailure::UsbLost { .. }));
            let due = g
                .last_reconnect
                .is_none_or(|t| t.elapsed() >= RECONNECT_GAP);
            let change = usb_change(g.usb_device_id, seen, lost, due);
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
            (change, change.and(g.changed.clone()))
        };
        if let Some(cb) = cb {
            cb();
        }
        change
    }

    /// The screen's size in pixels, the space of screenshots and agent
    /// coordinates: from the last screenshot, else from lockdown, turned to
    /// the stream's orientation. The stream's own size only when neither is
    /// known, since it carries block padding.
    fn known_dims(&self) -> Option<(u32, u32)> {
        let (screen, video) = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                g.screen_dims,
                g.video_stats.as_ref().and_then(|vs| vs.dims()),
            )
        };
        let screen = screen.or_else(|| super::pair::screen_size(&self.udid));
        match (screen, video) {
            (Some((sw, sh)), Some((vw, vh))) if (sw > sh) != (vw > vh) => Some((sh, sw)),
            (screen, video) => screen.or(video),
        }
    }

    fn current_dims(&self) -> (u32, u32) {
        self.known_dims().unwrap_or(DEFAULT_DIMS)
    }

    fn state(&self) -> SessionState {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .state
            .clone()
    }

    fn is_first_download(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .first_download
    }

    fn frames_decoded(&self) -> u64 {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.video_stats.as_ref().map_or(0, |vs| {
            vs.frames_decoded.load(std::sync::atomic::Ordering::Relaxed)
        })
    }

    fn debug_json(&self) -> Value {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let (fps, frames_decoded, decode_errors, dims) = match &g.video_stats {
            Some(vs) => (
                (vs.fps() * 10.0).round() / 10.0,
                vs.frames_decoded.load(std::sync::atomic::Ordering::Relaxed),
                vs.decode_errors.load(std::sync::atomic::Ordering::Relaxed),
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

#[derive(Clone, Copy, Debug)]
struct PendingMove {
    pt: (f64, f64),
    size: (u32, u32),
}

#[derive(Clone)]
enum HidAction {
    Down((f64, f64), (u32, u32)),
    Move((f64, f64), (u32, u32)),
    Up((f64, f64), (u32, u32)),
    Wheel(WheelEvent, Duration),
    Tap((f64, f64), (u32, u32)),
    DoubleTap((f64, f64), (u32, u32)),
    LongPress((f64, f64), (u32, u32), u64),
    Drag((f64, f64), (f64, f64), (u32, u32), u64),
    Key(PhoneKey, (u32, u32)),
}

impl HidAction {
    /// A whole gesture an agent sent, safe to send again on a fresh tunnel.
    /// Live Viewer pointer events are not: the user's hand has moved on.
    fn retryable(&self) -> bool {
        !matches!(
            self,
            Self::Down(..) | Self::Move(..) | Self::Up(..) | Self::Wheel(..)
        )
    }
}

enum SessionCmd {
    Prepare {
        reply: oneshot::Sender<Result<(), String>>,
    },
    SetViewerHeld {
        held: bool,
        frame_cb: Option<FrameCallback>,
        reply: oneshot::Sender<Result<(), String>>,
    },
    PointerDown {
        pt: (f64, f64),
        size: (u32, u32),
        reply: oneshot::Sender<Result<(), String>>,
    },
    PointerUp {
        pt: (f64, f64),
        size: (u32, u32),
        reply: oneshot::Sender<Result<(), String>>,
    },
    Wheel {
        event: WheelEvent,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Tap {
        pt: (f64, f64),
        size: (u32, u32),
        reply: oneshot::Sender<Result<(), String>>,
    },
    DoubleTap {
        pt: (f64, f64),
        size: (u32, u32),
        reply: oneshot::Sender<Result<(), String>>,
    },
    LongPress {
        pt: (f64, f64),
        size: (u32, u32),
        duration_ms: u64,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Drag {
        from: (f64, f64),
        to: (f64, f64),
        size: (u32, u32),
        duration_ms: u64,
        reply: oneshot::Sender<Result<(), String>>,
    },
    PressKey {
        key: PhoneKey,
        size: (u32, u32),
        reply: oneshot::Sender<Result<(), String>>,
    },
    TypeText {
        text: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    CapturePng {
        reply: oneshot::Sender<Result<Vec<u8>, String>>,
    },
    Release {
        reply: oneshot::Sender<()>,
    },
    /// Discovery saw the phone's USB attachment change: unplugged
    /// (`present` false) or plugged back in under a new usbmuxd id.
    UsbChanged {
        present: bool,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

/// Cloneable handle to one per-UDID `CdSession` actor running on [`rt`].
#[derive(Clone)]
pub(crate) struct CdSessionHandle {
    udid: String,
    tx: mpsc::Sender<SessionCmd>,
    pending_move: Arc<Mutex<Option<PendingMove>>>,
    move_notify: Arc<Notify>,
    telemetry: SharedTelemetry,
}

impl CdSessionHandle {
    fn spawn(udid: String) -> Self {
        let (tx, rx) = mpsc::channel(64);
        let pending_move = Arc::new(Mutex::new(None));
        let move_notify = Arc::new(Notify::new());
        let telemetry = SharedTelemetry::new(&udid);

        let actor = CdSessionActor {
            udid: udid.clone(),
            rx,
            pending_move: pending_move.clone(),
            move_notify: move_notify.clone(),
            telemetry: telemetry.clone(),
            tunnel: None,
            video: None,
            input: None,
            viewer_held: false,
            frame_cb: None,
            last_agent_action: None,
            latest_frame: Arc::new(Mutex::new(None)),
            secure_busy: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            secure_watch: Arc::new(Mutex::new(SecureWatch::default())),
            media_busy_at: None,
        };
        // Drive the actor inside a dedicated single-threaded `LocalSet` runtime so
        // `idevice`'s `#[allow(async_fn_in_trait)]` `IdeviceService::connect` futures
        // (which are not `Send`-bounded in upstream `idevice 0.1.68`) run natively,
        // and the thread exits cleanly when `Shutdown` completes or all handles drop.
        let thread_name = format!("ios-cd-{}", &udid[..udid.len().min(8)]);
        let spawned = std::thread::Builder::new()
            .name(thread_name)
            // macOS spawned threads default to a tiny stack (512 KB–2 MB) while
            // unoptimized debug builds hold large `idevice` async state machines.
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => {
                        let local = tokio::task::LocalSet::new();
                        local.block_on(&runtime, actor.run());
                    }
                    Err(err) => {
                        log::error!("ios_cd: failed to start session runtime: {err}");
                    }
                }
            });
        if let Err(err) = spawned {
            log::error!("ios_cd {udid}: failed to spawn session actor thread: {err}");
        }

        Self {
            udid,
            tx,
            pending_move,
            move_notify,
            telemetry,
        }
    }

    pub(crate) fn state(&self) -> SessionState {
        self.telemetry.state()
    }

    pub(crate) fn set_changed_callback(&self, cb: Option<ChangedCallback>) {
        self.telemetry.set_changed(cb);
    }

    /// Snapshot of `debugPhones.coredevice[udid]` fields (Fable §3c).
    pub(crate) fn debug_state(&self) -> Value {
        self.telemetry.debug_json()
    }

    /// Non-blocking coalesced pointer-move enqueue: overwrites any older unconsumed move
    /// so high-frequency Viewer mouse moves never back up the actor queue.
    pub(crate) fn enqueue_pointer_move(&self, pt: (f64, f64), size: (u32, u32)) {
        *self.pending_move.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(PendingMove { pt, size });
        self.move_notify.notify_one();
    }

    pub(crate) async fn prepare(&self) -> Result<(), String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(SessionCmd::Prepare { reply })
            .await
            .map_err(|_| format!("CoreDevice session {} stopped", self.udid))?;
        rx.await
            .map_err(|_| format!("CoreDevice session {} dropped reply", self.udid))?
    }

    pub(crate) async fn set_viewer_held(
        &self,
        held: bool,
        frame_cb: Option<FrameCallback>,
    ) -> Result<(), String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(SessionCmd::SetViewerHeld {
                held,
                frame_cb,
                reply,
            })
            .await
            .map_err(|_| format!("CoreDevice session {} stopped", self.udid))?;
        rx.await
            .map_err(|_| format!("CoreDevice session {} dropped reply", self.udid))?
    }

    pub(crate) async fn tap(&self, pt: (f64, f64), size: (u32, u32)) -> Result<(), String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(SessionCmd::Tap { pt, size, reply })
            .await
            .map_err(|_| format!("CoreDevice session {} stopped", self.udid))?;
        rx.await
            .map_err(|_| format!("CoreDevice session {} dropped reply", self.udid))?
    }

    pub(crate) async fn double_tap(&self, pt: (f64, f64), size: (u32, u32)) -> Result<(), String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(SessionCmd::DoubleTap { pt, size, reply })
            .await
            .map_err(|_| format!("CoreDevice session {} stopped", self.udid))?;
        rx.await
            .map_err(|_| format!("CoreDevice session {} dropped reply", self.udid))?
    }

    pub(crate) async fn long_press(
        &self,
        pt: (f64, f64),
        size: (u32, u32),
        duration_ms: u64,
    ) -> Result<(), String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(SessionCmd::LongPress {
                pt,
                size,
                duration_ms,
                reply,
            })
            .await
            .map_err(|_| format!("CoreDevice session {} stopped", self.udid))?;
        rx.await
            .map_err(|_| format!("CoreDevice session {} dropped reply", self.udid))?
    }

    /// Clear a `Failed` state back to `Idle` so the next `prepare()` starts over.
    pub(crate) fn clear_failure(&self) {
        if matches!(self.telemetry.state(), SessionState::Failed(_)) {
            self.telemetry.set_state(SessionState::Idle);
        }
    }

    /// Current picture size: decoded stream dimensions when a lease is on,
    /// otherwise the last known or default iPhone portrait size.
    pub(crate) fn known_dims(&self) -> Option<(u32, u32)> {
        self.telemetry.known_dims()
    }

    pub(crate) fn current_dims(&self) -> (u32, u32) {
        self.telemetry.current_dims()
    }

    /// What the stream leaves out while the phone is locked, if anything.
    pub(crate) fn secure_overlay(&self) -> Option<Arc<SecureOverlay>> {
        self.telemetry.secure()
    }

    /// Whether the phone refuses its stream because its microphone or
    /// camera is in use.
    pub(crate) fn media_busy(&self) -> bool {
        self.telemetry.media_busy()
    }

    /// True while a first-time DDI download is part of the current preparation run.
    pub(crate) fn is_first_download(&self) -> bool {
        self.telemetry.is_first_download()
    }

    /// Total HEVC frames decoded during the current media lease.
    pub(crate) fn frames_decoded(&self) -> u64 {
        self.telemetry.frames_decoded()
    }

    /// Non-blocking live pointer down for `PointerMode::Live` (Viewer UI thread).
    pub(crate) fn send_live_down(&self, pt: (f64, f64), size: (u32, u32)) -> Result<(), String> {
        let (reply, _rx) = oneshot::channel();
        self.tx
            .try_send(SessionCmd::PointerDown { pt, size, reply })
            .map_err(|e| format!("CoreDevice session {} live down failed: {e}", self.udid))
    }

    /// Non-blocking live pointer up for `PointerMode::Live` (Viewer UI thread).
    pub(crate) fn send_live_up(&self, pt: (f64, f64), size: (u32, u32)) -> Result<(), String> {
        let (reply, _rx) = oneshot::channel();
        self.tx
            .try_send(SessionCmd::PointerUp { pt, size, reply })
            .map_err(|e| format!("CoreDevice session {} live up failed: {e}", self.udid))
    }

    /// Non-blocking live scroll wheel event for `WheelMode::Live` (Viewer UI thread).
    pub(crate) fn send_live_wheel(&self, event: WheelEvent) -> Result<(), String> {
        let (reply, _rx) = oneshot::channel();
        self.tx
            .try_send(SessionCmd::Wheel { event, reply })
            .map_err(|e| format!("CoreDevice session {} live wheel failed: {e}", self.udid))
    }

    pub(crate) async fn drag(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        size: (u32, u32),
        duration_ms: u64,
    ) -> Result<(), String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(SessionCmd::Drag {
                from,
                to,
                size,
                duration_ms,
                reply,
            })
            .await
            .map_err(|_| format!("CoreDevice session {} stopped", self.udid))?;
        rx.await
            .map_err(|_| format!("CoreDevice session {} dropped reply", self.udid))?
    }

    pub(crate) async fn press_key(&self, key: PhoneKey, size: (u32, u32)) -> Result<(), String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(SessionCmd::PressKey { key, size, reply })
            .await
            .map_err(|_| format!("CoreDevice session {} stopped", self.udid))?;
        rx.await
            .map_err(|_| format!("CoreDevice session {} dropped reply", self.udid))?
    }

    pub(crate) async fn type_text(&self, text: String) -> Result<(), String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(SessionCmd::TypeText { text, reply })
            .await
            .map_err(|_| format!("CoreDevice session {} stopped", self.udid))?;
        rx.await
            .map_err(|_| format!("CoreDevice session {} dropped reply", self.udid))?
    }

    /// Capture a standalone PNG screenshot via `ScreenCaptureServiceClient` without taking a lease.
    pub(crate) async fn capture_png(&self) -> Result<Vec<u8>, String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(SessionCmd::CapturePng { reply })
            .await
            .map_err(|_| format!("CoreDevice session {} stopped", self.udid))?;
        rx.await
            .map_err(|_| format!("CoreDevice session {} dropped reply", self.udid))?
    }

    /// Tell the session what discovery saw of its phone on USB.
    fn observe_usb(&self, seen: Option<u32>) {
        let Some(change) = self.telemetry.usb_change(seen) else {
            return;
        };
        let present = change == UsbChange::Replugged;
        if let Err(err) = self.tx.try_send(SessionCmd::UsbChanged { present }) {
            log::debug!("ios_cd {}: USB change not delivered: {err}", self.udid);
        }
    }

    pub(crate) async fn release(&self) {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(SessionCmd::Release { reply }).await.is_ok() && rx.await.is_err() {
            log::debug!("ios_cd {}: session ended during release", self.udid);
        }
    }

    pub(crate) async fn shutdown(&self) {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(SessionCmd::Shutdown { reply }).await.is_ok() && rx.await.is_err() {
            log::debug!("ios_cd {}: session ended during shutdown", self.udid);
        }
    }
}

struct CdSessionActor {
    udid: String,
    rx: mpsc::Receiver<SessionCmd>,
    pending_move: Arc<Mutex<Option<PendingMove>>>,
    move_notify: Arc<Notify>,
    telemetry: SharedTelemetry,
    tunnel: Option<TunnelConn>,
    video: Option<CdVideoStream>,
    input: Option<CdInput>,
    viewer_held: bool,
    frame_cb: Option<FrameCallback>,
    last_agent_action: Option<Instant>,
    /// The stream's latest frame, to compare screenshots with.
    latest_frame: Arc<Mutex<Option<SendPixelBuffer>>>,
    /// A secure check (lock state, screenshot, comparison) is running.
    secure_busy: Arc<std::sync::atomic::AtomicBool>,
    secure_watch: Arc<Mutex<SecureWatch>>,
    /// When the stream was last refused for a busy microphone or camera.
    media_busy_at: Option<Instant>,
}

impl CdSessionActor {
    async fn run(mut self) {
        let mut tick = tokio::time::interval(SCROLL_TICK_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut secure_tick = tokio::time::interval(SECURE_TICK);
        secure_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                biased;

                cmd = self.rx.recv() => {
                    let Some(cmd) = cmd else {
                        break;
                    };
                    if Box::pin(self.handle_cmd(cmd)).await {
                        break;
                    }
                }

                _ = self.move_notify.notified() => {
                    Box::pin(self.flush_pending_move()).await;
                }

                _ = tick.tick() => {
                    Box::pin(self.handle_tick()).await;
                }

                _ = secure_tick.tick() => {
                    self.retry_media_busy().await;
                    self.check_secure();
                }
            }
        }

        Box::pin(self.teardown_all()).await;
    }

    async fn handle_cmd(&mut self, cmd: SessionCmd) -> bool {
        match cmd {
            SessionCmd::Prepare { reply } => {
                let res = Box::pin(self.ensure_prepared()).await;
                send_reply(reply, res);
            }
            SessionCmd::SetViewerHeld {
                held,
                frame_cb,
                reply,
            } => {
                // A closing stream's release that lands after a newer stream
                // took the hold would stop the newer stream's frames.
                if !held
                    && let (Some(closing), Some(current)) = (&frame_cb, &self.frame_cb)
                    && !Arc::ptr_eq(closing, current)
                {
                    send_reply(reply, Ok(()));
                    return false;
                }
                let frame_cb = if held { frame_cb } else { None };
                self.viewer_held = held;
                self.frame_cb = frame_cb.clone();
                if let Some(ref video) = self.video {
                    video.set_frame_callback(self.video_frame_cb());
                }
                let res = if held {
                    Box::pin(self.ensure_lease()).await
                } else {
                    if let Some(ref mut input) = self.input {
                        let dims = self.telemetry.current_dims();
                        if let Err(err) = Box::pin(input.release_active_touches(dims)).await {
                            log::debug!(
                                "ios_cd {}: release_active_touches on viewer close failed: {err}",
                                self.udid
                            );
                        }
                    }
                    if self
                        .last_agent_action
                        .is_none_or(|t| t.elapsed() >= LEASE_IDLE_TIMEOUT)
                    {
                        Box::pin(self.release_lease()).await;
                    }
                    Ok(())
                };
                send_reply(reply, res);
            }
            SessionCmd::PointerDown { pt, size, reply } => {
                // Discard any stale move queued before this new press.
                *self.pending_move.lock().unwrap_or_else(|e| e.into_inner()) = None;
                let res = Box::pin(self.run_hid_action(HidAction::Down(pt, size))).await;
                send_reply(reply, res);
            }
            SessionCmd::PointerUp { pt, size, reply } => {
                // Flush the latest move before lifting so fast drags land at their endpoint.
                Box::pin(self.flush_pending_move()).await;
                let res = Box::pin(self.run_hid_action(HidAction::Up(pt, size))).await;
                send_reply(reply, res);
            }
            SessionCmd::Wheel { event, reply } => {
                let now = monotonic_now();
                let res = Box::pin(self.run_hid_action(HidAction::Wheel(event, now))).await;
                send_reply(reply, res);
            }
            SessionCmd::Tap { pt, size, reply } => {
                let res = Box::pin(self.run_hid_action(HidAction::Tap(pt, size))).await;
                send_reply(reply, res);
            }
            SessionCmd::DoubleTap { pt, size, reply } => {
                let res = Box::pin(self.run_hid_action(HidAction::DoubleTap(pt, size))).await;
                send_reply(reply, res);
            }
            SessionCmd::LongPress {
                pt,
                size,
                duration_ms,
                reply,
            } => {
                let res =
                    Box::pin(self.run_hid_action(HidAction::LongPress(pt, size, duration_ms)))
                        .await;
                send_reply(reply, res);
            }
            SessionCmd::Drag {
                from,
                to,
                size,
                duration_ms,
                reply,
            } => {
                let res =
                    Box::pin(self.run_hid_action(HidAction::Drag(from, to, size, duration_ms)))
                        .await;
                send_reply(reply, res);
            }
            SessionCmd::PressKey { key, size, reply } => {
                let res = Box::pin(self.run_hid_action(HidAction::Key(key, size))).await;
                send_reply(reply, res);
            }
            SessionCmd::TypeText { text, reply } => {
                let res = Box::pin(self.handle_type_text(&text)).await;
                send_reply(reply, res);
            }
            SessionCmd::CapturePng { reply } => {
                let res = Box::pin(self.handle_capture_png()).await;
                send_reply(reply, res);
            }
            SessionCmd::Release { reply } => {
                *self.pending_move.lock().unwrap_or_else(|e| e.into_inner()) = None;
                self.viewer_held = false;
                self.frame_cb = None;
                self.last_agent_action = None;
                Box::pin(self.release_lease()).await;
                send_reply(reply, ());
            }
            SessionCmd::UsbChanged { present } => {
                Box::pin(self.on_usb_changed(present)).await;
            }
            SessionCmd::Shutdown { reply } => {
                *self.pending_move.lock().unwrap_or_else(|e| e.into_inner()) = None;
                Box::pin(self.teardown_all()).await;
                send_reply(reply, ());
                return true;
            }
        }
        false
    }

    async fn flush_pending_move(&mut self) {
        let next = self
            .pending_move
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let Some(mv) = next else {
            return;
        };
        if let Err(err) = Box::pin(self.run_hid_action(HidAction::Move(mv.pt, mv.size))).await {
            log::warn!("ios_cd {}: pointer move failed: {err}", self.udid);
        }
    }

    async fn handle_tick(&mut self) {
        if let Some(ref mut input) = self.input
            && input.has_active_scroll()
        {
            let dims = self.telemetry.current_dims();
            let res = Box::pin(input.on_scroll_tick(monotonic_now(), dims)).await;
            self.telemetry.sync_hid(input);
            if let Err(err) = res {
                log::warn!("ios_cd {}: scroll tick lift failed: {err}", self.udid);
                Box::pin(self.fail_transport(err)).await;
                return;
            }
        }

        // Auto-release media + HID lease 15 s after the last agent action when no Viewer/Peek holds it.
        if (self.video.is_some() || self.input.is_some())
            && !self.viewer_held
            && self
                .last_agent_action
                .is_none_or(|t| t.elapsed() >= LEASE_IDLE_TIMEOUT)
        {
            log::info!(
                "ios_cd {}: releasing CoreDevice media/HID lease after {}s idle (tunnel stays up)",
                self.udid,
                LEASE_IDLE_TIMEOUT.as_secs()
            );
            Box::pin(self.release_lease()).await;
        }
    }

    async fn run_hid_action(&mut self, action: HidAction) -> Result<(), String> {
        let retryable = action.retryable();
        let first = Box::pin(self.try_hid_action(action.clone())).await;
        if first.is_err() && retryable && self.lost_but_attached().await {
            return Box::pin(self.try_hid_action(action)).await;
        }
        first
    }

    async fn try_hid_action(&mut self, action: HidAction) -> Result<(), String> {
        Box::pin(self.ensure_lease()).await?;
        self.last_agent_action = Some(Instant::now());
        let Some(input) = self.input.as_mut() else {
            return Err("CoreDevice HID client is not connected".into());
        };
        let res = match action {
            HidAction::Down(pt, size) => Box::pin(input.touch_down(pt, size)).await,
            HidAction::Move(pt, size) => Box::pin(input.touch_move(pt, size)).await,
            HidAction::Up(pt, size) => Box::pin(input.touch_up(pt, size)).await,
            HidAction::Wheel(event, now) => Box::pin(input.on_wheel(event, now)).await,
            HidAction::Tap(pt, size) => Box::pin(input.tap(pt, size)).await,
            HidAction::DoubleTap(pt, size) => Box::pin(input.double_tap(pt, size)).await,
            HidAction::LongPress(pt, size, duration_ms) => {
                Box::pin(input.long_press(pt, size, duration_ms)).await
            }
            HidAction::Drag(from, to, size, duration_ms) => {
                Box::pin(input.drag(from, to, size, duration_ms)).await
            }
            HidAction::Key(key, size) => Box::pin(input.press_key(key, size)).await,
        };
        self.telemetry.sync_hid(input);
        if let Err(ref err) = res {
            log::warn!("ios_cd {}: HID send failed: {err}", self.udid);
            Box::pin(self.fail_transport(err.clone())).await;
        }
        res
    }

    async fn handle_type_text(&mut self, text: &str) -> Result<(), String> {
        let first = Box::pin(self.try_type_text(text)).await;
        if first.is_err() && self.lost_but_attached().await {
            return Box::pin(self.try_type_text(text)).await;
        }
        first
    }

    async fn try_type_text(&mut self, text: &str) -> Result<(), String> {
        Box::pin(self.ensure_lease()).await?;
        self.last_agent_action = Some(Instant::now());
        let (Some(input), Some(tunnel)) = (self.input.as_mut(), self.tunnel.as_mut()) else {
            return Err("CoreDevice session is not ready for text input".into());
        };
        let res = Box::pin(input.type_text(&mut tunnel.handle, &mut tunnel.handshake, text)).await;
        self.telemetry.sync_hid(input);
        if let Err(ref err) = res {
            log::warn!("ios_cd {}: pasteboard type_text failed: {err}", self.udid);
            Box::pin(self.fail_transport(err.clone())).await;
        }
        res
    }

    async fn handle_capture_png(&mut self) -> Result<Vec<u8>, String> {
        let first = Box::pin(self.try_capture_png()).await;
        if first.is_err() && self.lost_but_attached().await {
            return Box::pin(self.try_capture_png()).await;
        }
        first
    }

    async fn try_capture_png(&mut self) -> Result<Vec<u8>, String> {
        // Standalone screenshot does NOT take the displaystream/HID lease (Fable §1a).
        Box::pin(self.ensure_prepared()).await?;
        let Some(tunnel) = self.tunnel.as_mut() else {
            return Err("CoreDevice tunnel is not connected".into());
        };
        let res = Box::pin(super::input::take_screenshot(
            &mut tunnel.handle,
            &mut tunnel.handshake,
        ))
        .await;
        match &res {
            Ok(png) => {
                if let Some(dims) = png_ihdr_dims(png) {
                    self.telemetry.set_screen_dims(dims);
                }
            }
            Err(err) => {
                log::warn!("ios_cd {}: take_screenshot failed: {err}", self.udid);
                Box::pin(self.fail_transport(err.clone())).await;
            }
        }
        res
    }

    /// Ensure AMFI Developer Mode is on, tunnel (`mss=1440`) is open, `27B52` DDI is mounted
    /// (with fresh tunnel reopen after mount), and required RSD services are present.
    async fn ensure_prepared(&mut self) -> Result<(), String> {
        if let Some(ref tunnel) = self.tunnel {
            let missing =
                missing_required_services(tunnel.handshake.services.keys().map(String::as_str));
            if missing.is_empty() {
                return Ok(());
            }
        }

        self.telemetry
            .set_state(SessionState::Preparing(CdStage::Checking));

        match pair::check_developer_mode(&self.udid).await {
            DevModeStatus::Enabled => {}
            DevModeStatus::Disabled => {
                self.telemetry
                    .set_state(SessionState::Preparing(CdStage::DeveloperModeOff));
                return Err("Developer Mode is turned off on this iPhone".into());
            }
            DevModeStatus::Locked => {
                self.telemetry
                    .set_state(SessionState::Preparing(CdStage::Locked));
                return Err("iPhone is locked; unlock it to continue".into());
            }
            DevModeStatus::NotConnected(detail) => {
                let fail = CdFailure::UsbLost { detail };
                let msg = fail.summary_en();
                self.telemetry.set_state(SessionState::Failed(fail));
                return Err(msg);
            }
            DevModeStatus::Failed(detail) => {
                log::warn!(
                    "ios_cd {}: AMFI status check failed ({detail}); continuing to tunnel probe",
                    self.udid
                );
            }
        }

        if self.tunnel.is_none() {
            match Box::pin(open_tunnel(&self.udid)).await {
                Ok(t) => self.set_tunnel(t),
                Err(err) => return Err(self.apply_ddi_err(err)),
            }
        }

        let telemetry_cb = self.telemetry.clone();
        let on_stage: Arc<dyn Fn(CdStage) + Send + Sync> = Arc::new(move |stage: CdStage| {
            telemetry_cb.set_state(SessionState::Preparing(stage));
        });

        let mount_res = {
            let tunnel = self.tunnel.as_mut().expect("tunnel opened above");
            Box::pin(ddi::ensure_ddi_mounted(
                &self.udid,
                &tunnel.provider,
                &mut tunnel.handle,
                &mut tunnel.handshake,
                None,
                false,
                on_stage,
            ))
            .await
        };

        let report = match mount_res {
            Ok(r) => r,
            Err(err) => {
                self.close_tunnel().await;
                return Err(self.apply_ddi_err(err));
            }
        };
        self.telemetry.set_ddi(report.installed_version.clone());

        // Phase 1 Fact #3 (NON-NEGOTIABLE): same-tunnel RsdHandshake fails after DDI mount.
        // Always close and open a fresh tunnel (`mss = 1440`) + RsdHandshake.
        if report.installed_fresh {
            self.close_tunnel().await;
            tokio::time::sleep(FRESH_TUNNEL_DELAY).await;
            match Box::pin(open_tunnel(&self.udid)).await {
                Ok(t) => self.set_tunnel(t),
                Err(err) => return Err(self.apply_ddi_err(err)),
            }
        }

        let missing: Vec<String> = self
            .tunnel
            .as_ref()
            .map(|t| {
                missing_required_services(t.handshake.services.keys().map(String::as_str))
                    .into_iter()
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default();

        if !missing.is_empty() {
            let fail = CdFailure::NoServices {
                ios_build: "iOS 27+".into(),
                ddi_build: report.installed_version,
                missing,
            };
            let msg = fail.summary_en();
            self.telemetry.set_state(SessionState::Failed(fail));
            return Err(msg);
        }

        self.telemetry.set_state(SessionState::Ready);
        Ok(())
    }

    async fn ensure_lease(&mut self) -> Result<(), String> {
        if self.video.is_some() && self.input.is_some() {
            return Ok(());
        }
        Box::pin(self.ensure_prepared()).await?;

        // A retry while the microphone or camera is busy leaves the state
        // alone, so the Viewer keeps saying why there is no picture.
        if !self.telemetry.media_busy() {
            self.telemetry.set_lease(LeaseState::Starting);
            self.telemetry
                .set_state(SessionState::Preparing(CdStage::Starting));
        }

        let frame_cb = self.video_frame_cb();
        let Some(tunnel) = self.tunnel.as_mut() else {
            return Err("CoreDevice tunnel unavailable".into());
        };

        // A phone that never answers would hold the actor, and every tap
        // queued behind it, for good: give up, and the next try opens a
        // fresh tunnel.
        let started = Box::pin(tokio::time::timeout(
            VIDEO_START_TIMEOUT,
            CdVideoStream::start(
                &self.udid,
                &mut tunnel.handle,
                &mut tunnel.handshake,
                &tunnel.host_ip,
                &tunnel.peer_ip,
                frame_cb,
            ),
        ))
        .await
        .unwrap_or_else(|_| {
            Err(format!(
                "the phone's display stream did not start within {} s",
                VIDEO_START_TIMEOUT.as_secs()
            ))
        });
        let video = match started {
            Ok(v) => v,
            Err(err) if is_media_busy(&err) => {
                // Not a transport failure: the tunnel stays, and the stream
                // is tried again (`retry_media_busy`) until the phone frees
                // its microphone or camera.
                if self.media_busy_at.is_none() {
                    log::info!(
                        "ios_cd {}: the phone's microphone or camera is in use; no stream until it is free",
                        self.udid
                    );
                }
                self.media_busy_at = Some(Instant::now());
                self.telemetry.set_media_busy(true);
                self.telemetry.set_lease(LeaseState::Off);
                self.telemetry.set_state(SessionState::Ready);
                return Err(
                    "the iPhone's microphone or camera is in use (a phone or FaceTime call); its screen streams again when the call ends"
                        .into(),
                );
            }
            Err(err) => {
                Box::pin(self.fail_transport(err.clone())).await;
                return Err(err);
            }
        };
        self.media_busy_at = None;
        self.telemetry.set_media_busy(false);

        let input = match Box::pin(CdInput::connect(
            &self.udid,
            &mut tunnel.handle,
            &mut tunnel.handshake,
        ))
        .await
        {
            Ok(i) => i,
            Err(err) => {
                Box::pin(video.stop()).await;
                Box::pin(self.fail_transport(err.clone())).await;
                return Err(err);
            }
        };

        self.telemetry.set_video_stats(Some(video.stats().clone()));
        self.telemetry.sync_hid(&input);
        self.video = Some(video);
        self.input = Some(input);
        self.telemetry.set_lease(LeaseState::On);
        self.telemetry.set_state(SessionState::Ready);
        Ok(())
    }

    /// While the Viewer is open and the phone refused its stream for a busy
    /// microphone or camera, try the stream again every [`MEDIA_BUSY_RETRY`].
    async fn retry_media_busy(&mut self) {
        let due = self
            .media_busy_at
            .is_some_and(|t| t.elapsed() >= MEDIA_BUSY_RETRY);
        if !due || !self.viewer_held || self.video.is_some() {
            return;
        }
        if let Err(err) = Box::pin(self.ensure_lease()).await
            && self.media_busy_at.is_none()
        {
            log::info!("ios_cd {}: stream retry failed: {err}", self.udid);
        }
    }

    /// The Viewer's frame callback, keeping each frame as the latest too.
    fn video_frame_cb(&self) -> Option<FrameCallback> {
        let cb = self.frame_cb.clone()?;
        let latest = self.latest_frame.clone();
        Some(Arc::new(move |pb| {
            *latest.lock().unwrap_or_else(|e| e.into_inner()) = Some(SendPixelBuffer(pb.clone()));
            cb(pb);
        }))
    }

    /// While the Viewer streams a locked phone, show what iOS leaves out of
    /// the stream (the passcode keypad) from a screenshot. A screenshot is
    /// taken only when the locked phone's picture changed since the last
    /// one, so taps on the keypad never queue behind one. Runs beside the
    /// actor, on its own connections.
    fn check_secure(&mut self) {
        use std::sync::atomic::Ordering;
        let streaming = self.viewer_held && self.video.is_some();
        let Some(tunnel) = self.tunnel.as_ref().filter(|_| streaming) else {
            *self.latest_frame.lock().unwrap_or_else(|e| e.into_inner()) = None;
            let mut w = self.secure_watch.lock().unwrap_or_else(|e| e.into_inner());
            // Keep the cached keypad for the next time the Viewer opens.
            *w = SecureWatch {
                cached: w.cached.take(),
                ..SecureWatch::default()
            };
            drop(w);
            self.telemetry.set_secure(None);
            return;
        };
        if self.secure_busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let (udid, telemetry, latest, busy, watch) = (
            self.udid.clone(),
            self.telemetry.clone(),
            self.latest_frame.clone(),
            self.secure_busy.clone(),
            self.secure_watch.clone(),
        );
        let (mut handle, mut handshake) = (tunnel.handle.clone(), tunnel.handshake.clone());
        tokio::task::spawn_local(async move {
            Box::pin(secure_step(
                &udid,
                &telemetry,
                &latest,
                &watch,
                &mut handle,
                &mut handshake,
            ))
            .await;
            busy.store(false, Ordering::Release);
        });
    }

    async fn release_lease(&mut self) {
        let dims = self.telemetry.current_dims();
        if let Some(mut input) = self.input.take() {
            Box::pin(input.shutdown(dims)).await;
            self.telemetry.sync_hid(&input);
        }
        if let Some(video) = self.video.take() {
            Box::pin(video.stop()).await;
        }
        self.telemetry.set_video_stats(None);
        self.telemetry.set_lease(LeaseState::Off);
    }

    fn set_tunnel(&mut self, tunnel: TunnelConn) {
        self.telemetry
            .set_usb_device_id(Some(tunnel.provider.device_id));
        self.tunnel = Some(tunnel);
    }

    async fn close_tunnel(&mut self) {
        self.telemetry.set_usb_device_id(None);
        if let Some(tunnel) = self.tunnel.take() {
            tunnel.close().await;
        }
    }

    /// After an operation failed: whether it failed because the tunnel died
    /// while the phone is still (or again) attached over USB, as after a
    /// replug between two discovery passes. The caller then runs it once
    /// more, which opens a fresh tunnel.
    async fn lost_but_attached(&self) -> bool {
        matches!(
            self.telemetry.state(),
            SessionState::Failed(CdFailure::UsbLost { .. })
        ) && pair::find_usb_device(&self.udid).await.is_ok()
    }

    /// Discovery saw the USB attachment change. The open tunnel belongs to
    /// the old attachment, so it goes. Plugged back in, the session comes
    /// back up by itself, with the Viewer's stream when the Viewer holds it.
    async fn on_usb_changed(&mut self, present: bool) {
        if self.tunnel.is_some() || self.video.is_some() || self.input.is_some() {
            log::info!(
                "ios_cd {}: USB attachment changed (present: {present}); dropping the old tunnel",
                self.udid
            );
            Box::pin(self.fail_transport("iPhone USB cable unplugged".into())).await;
        }
        if !present {
            return;
        }
        log::info!("ios_cd {}: iPhone is back on USB; reconnecting", self.udid);
        let res = if self.viewer_held {
            Box::pin(self.ensure_lease()).await
        } else {
            Box::pin(self.ensure_prepared()).await
        };
        if let Err(err) = res {
            log::info!("ios_cd {}: reconnect after replug failed: {err}", self.udid);
        }
    }

    async fn teardown_all(&mut self) {
        Box::pin(self.release_lease()).await;
        self.close_tunnel().await;
        self.telemetry.set_state(SessionState::Idle);
    }

    async fn fail_transport(&mut self, detail: String) {
        Box::pin(self.release_lease()).await;
        self.close_tunnel().await;
        self.telemetry
            .set_state(SessionState::Failed(CdFailure::UsbLost { detail }));
    }

    fn apply_ddi_err(&self, err: DdiOpError) -> String {
        match err {
            DdiOpError::Locked => {
                self.telemetry
                    .set_state(SessionState::Preparing(CdStage::Locked));
                "iPhone is locked; unlock it and try again".into()
            }
            DdiOpError::DeveloperModeOff => {
                self.telemetry
                    .set_state(SessionState::Preparing(CdStage::DeveloperModeOff));
                "Developer Mode is turned off on this iPhone".into()
            }
            DdiOpError::Failure(f) => {
                let msg = f.summary_en();
                self.telemetry.set_state(SessionState::Failed(f));
                msg
            }
        }
    }
}

fn send_reply<T>(tx: oneshot::Sender<T>, val: T) {
    if tx.send(val).is_err() {
        log::debug!("ios_cd: session command caller dropped before receiving reply");
    }
}

// MARK: - Per-UDID session registry

fn sessions() -> &'static Mutex<HashMap<String, CdSessionHandle>> {
    static MAP: OnceLock<Mutex<HashMap<String, CdSessionHandle>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Get the existing session actor for `udid`, or spawn one lazily.
pub(crate) fn get_or_create(udid: &str) -> CdSessionHandle {
    let mut guard = sessions().lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(udid.to_string())
        .or_insert_with(|| CdSessionHandle::spawn(udid.to_string()))
        .clone()
}

/// Look up an already-running session actor for `udid` without creating one.
pub(crate) fn get(udid: &str) -> Option<CdSessionHandle> {
    sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(udid)
        .cloned()
}

/// Discovery's view of USB, every attached phone's usbmuxd `DeviceID` by
/// UDID: a session whose tunnel runs on an attachment that is gone, or whose
/// phone is back after a USB loss, drops or rebuilds its tunnel.
pub(crate) fn observe_usb(attached: &HashMap<String, u32>) {
    let handles: Vec<CdSessionHandle> = sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .cloned()
        .collect();
    for handle in handles {
        handle.observe_usb(attached.get(&handle.udid).copied());
    }
}

/// Stop and remove the session actor for `udid`, awaiting clean teardown.
pub(crate) async fn stop(udid: &str) -> bool {
    let handle = sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(udid);
    if let Some(h) = handle {
        h.shutdown().await;
        true
    } else {
        false
    }
}

/// Stop and remove every active CoreDevice session actor.
pub(crate) async fn stop_all() -> Vec<String> {
    let all: Vec<(String, CdSessionHandle)> = {
        let mut guard = sessions().lock().unwrap_or_else(|e| e.into_inner());
        guard.drain().collect()
    };
    let mut stopped = Vec::with_capacity(all.len());
    for (udid, handle) in all {
        handle.shutdown().await;
        stopped.push(udid);
    }
    stopped
}

/// Snapshot of every active CoreDevice session keyed by UDID (`debugPhones.coredevice`).
pub(crate) fn debug_all() -> Value {
    let handles: Vec<(String, CdSessionHandle)> = sessions()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let mut map = serde_json::Map::new();
    for (udid, handle) in handles {
        map.insert(udid, handle.debug_state());
    }
    Value::Object(map)
}

/// One look by [`CdSessionActor::check_secure`].
async fn secure_step(
    udid: &str,
    telemetry: &SharedTelemetry,
    latest: &Arc<Mutex<Option<SendPixelBuffer>>>,
    watch: &Arc<Mutex<SecureWatch>>,
    handle: &mut AdapterHandle,
    handshake: &mut RsdHandshake,
) {
    let lock_due = watch
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .lock_checked
        .is_none_or(|t| t.elapsed() >= LOCK_CHECK_GAP);
    if lock_due {
        let locked = match secure::is_locked(udid).await {
            Ok(locked) => locked,
            Err(err) => {
                log::debug!("ios_cd {udid}: lock check failed: {err}");
                false
            }
        };
        let mut w = watch.lock().unwrap_or_else(|e| e.into_inner());
        w.locked = locked;
        w.lock_checked = Some(Instant::now());
    }
    let latest_frame = || {
        latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|f| SendPixelBuffer(f.0.clone()))
    };
    let (locked, reference, shot_at) = {
        let w = watch.lock().unwrap_or_else(|e| e.into_inner());
        (w.locked, w.reference.clone(), w.shot_at)
    };
    if !locked {
        let mut w = watch.lock().unwrap_or_else(|e| e.into_inner());
        w.reference = None;
        drop(w);
        telemetry.set_secure(None);
        return;
    }
    let Some(now) = latest_frame().and_then(|f| secure::luma_grid(&f.0)) else {
        return;
    };
    let settled = {
        let mut w = watch.lock().unwrap_or_else(|e| e.into_inner());
        let settled = w
            .last_grid
            .as_ref()
            .is_some_and(|last| !agent_screen_model::hidden::scene_changed(last, &now));
        w.last_grid = Some(now.clone());
        settled
    };
    if let Some(reference) = &reference
        && !agent_screen_model::hidden::scene_changed(reference, &now)
    {
        return;
    }
    let cached = watch
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .cached
        .clone()
        .filter(|(grid, _)| !agent_screen_model::hidden::scene_changed(grid, &now));
    if let Some((grid, overlay)) = cached {
        log::debug!("ios_cd {udid}: secure overlay from cache");
        watch.lock().unwrap_or_else(|e| e.into_inner()).reference = Some(grid);
        telemetry.set_secure(Some(overlay));
        return;
    }
    if reference.is_some() {
        // The picture moved on: what the last screenshot found is stale.
        telemetry.set_secure(None);
    }
    // A screenshot mid-animation, as the passcode page slides up, would
    // put the keys where they no longer are.
    if !settled || shot_at.is_some_and(|t| t.elapsed() < SECURE_SHOT_GAP) {
        return;
    }
    watch.lock().unwrap_or_else(|e| e.into_inner()).shot_at = Some(Instant::now());
    let Some(before) = latest_frame() else {
        return;
    };
    let Some((overlay, frame)) =
        Box::pin(secure_shot(udid, handle, handshake, before, latest_frame)).await
    else {
        return;
    };
    let after = secure::luma_grid(&frame.0);
    if after
        .as_ref()
        .is_none_or(|after| agent_screen_model::hidden::scene_changed(&now, after))
    {
        // The picture changed while the screenshot was taken; look again.
        log::debug!("ios_cd {udid}: secure screenshot discarded: the picture changed meanwhile");
        return;
    }
    {
        let mut w = watch.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(grid), Some(overlay)) = (&after, &overlay) {
            w.cached = Some((grid.clone(), overlay.clone()));
        }
        w.reference = after;
    }
    telemetry.set_secure(overlay);
}

/// A screenshot of the locked phone and what the stream lacks of it, with
/// the stream frame it was compared with.
async fn secure_shot(
    udid: &str,
    handle: &mut AdapterHandle,
    handshake: &mut RsdHandshake,
    before: SendPixelBuffer,
    latest_frame: impl Fn() -> Option<SendPixelBuffer>,
) -> Option<(Option<Arc<SecureOverlay>>, SendPixelBuffer)> {
    let started = Instant::now();
    // iOS 27 refuses `jpeg` ("Cannot initialize ScreenshotImageFormat from
    // invalid String value jpeg"), so this is the full PNG.
    let png = match Box::pin(super::input::take_screenshot(handle, handshake)).await {
        Ok(png) => png,
        Err(err) => {
            log::debug!("ios_cd {udid}: secure screenshot failed: {err}");
            return None;
        }
    };
    let shot_ms = started.elapsed().as_millis();
    let frame = latest_frame()?;
    let compared = tokio::task::spawn_blocking(move || {
        // The whole wrappers, not their fields: only the wrapper is `Send`.
        let (before, frame) = (before, frame);
        let (shot, _, _) = crate::phone::frame::decode_to_pixel_buffer(&png, None).ok()?;
        // Against the frames before and after the screenshot, so what moved
        // meanwhile (a scrolling carrier name) is not taken for hidden.
        let rects = secure::hidden_in(&before.0, &frame.0, &shot);
        Some((SendPixelBuffer(shot), rects, frame))
    })
    .await
    .ok()
    .flatten();
    let (shot, rects, frame) = compared?;
    log::info!(
        "ios_cd {udid}: locked; screenshot in {shot_ms} ms, {} hidden region(s), {} ms total",
        rects.len(),
        started.elapsed().as_millis()
    );
    let overlay = (!rects.is_empty()).then(|| Arc::new(SecureOverlay { shot, rects }));
    Some((overlay, frame))
}
