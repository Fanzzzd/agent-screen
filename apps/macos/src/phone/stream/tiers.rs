//! Route-to-stream-tier table and `StreamTransport` adapters.
//!
//! Dispatches strictly by [`PhoneRoute`] (never `PhonePlatform`):
//! - `IosCoreDevice`: `["cd-hevc"]` (stubbed until Phase 3a wires `ios_cd::video`;
//!   never touches CoreMediaIO or macOS Camera TCC).
//! - `IosWda`: `["cmio", "wda-mjpeg"]`.
//! - `IosWdaEndpoint`: `["wda-mjpeg"]`.
//! - `Adb | AdbEndpoint`: `["scrcpy", "poll"]`.
//! - `IphoneMirroring | IosSimulator`: `["sc-window", "poll"]`.
//! - `Synthetic`: `["poll"]`.
//! - `IosUsbPending`: `[]`.

use super::{FrameSink, PhoneStreamNotice, STREAM_WARN_INTERVAL};
use crate::phone::frame::{self, WarnThrottle};
use crate::phone::ios_capture::{
    self, CameraAuth, CaptureErrorKind, CaptureStartError, IosUsbCapture,
};
use crate::phone::{
    android, enqueue_viewer_job, ios_cd, ios_mirroring, ios_sim, ios_usb, runtime, scrcpy,
};
use agent_screen_model::phone::{PhoneId, PhoneInfo, PhoneRoute, mjpeg_max_dim};
use core_foundation::base::TCFType;
use core_video::pixel_buffer::{CVPixelBuffer, CVPixelBufferRef};
use screencapturekit::cm::{CMTime, SCFrameStatus};
use screencapturekit::prelude::*;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

static WARN_MJPEG_DECODE: WarnThrottle = WarnThrottle::new();
static WARN_MJPEG_PARSE: WarnThrottle = WarnThrottle::new();
static WARN_WINDOW_START: WarnThrottle = WarnThrottle::new();
static WARN_POLL_CAPTURE: WarnThrottle = WarnThrottle::new();

/// Surface driving stream resolution and frame-rate budgets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SurfaceMode {
    Viewer,
    Peek,
}

/// Context passed into each tier's `open` constructor.
pub(crate) struct StreamCtx {
    pub sink: FrameSink,
    pub mode: SurfaceMode,
}

/// Liveness snapshot returned by [`StreamTransport::health`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum StreamHealth {
    /// Transport is connecting or waiting for its first (or resumed) frame.
    Starting,
    /// Transport is actively streaming frames.
    Live,
    /// Transport failed or disconnected and must be torn down.
    Ended(StreamFault),
}

/// Failure detail reported when a tier cannot open or ends unexpectedly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StreamFault {
    pub notice: Option<PhoneStreamNotice>,
    pub detail: String,
}

/// Uniform interface for every phone live-video transport.
///
/// Dropping a transport stops it and guarantees no further frames publish
/// into its [`FrameSink`].
pub(crate) trait StreamTransport: Send {
    /// Poll liveness off the main thread (at most every 250 ms once live).
    fn health(&mut self) -> StreamHealth;

    /// Apply a Peek <-> Viewer mode switch in place; returning `false` asks
    /// the supervisor to reopen the tier for the new mode.
    fn set_mode(&mut self, _mode: SurfaceMode) -> bool {
        true
    }
}

/// Constructor function for one stream tier.
pub(crate) type TierOpener =
    fn(&PhoneInfo, StreamCtx) -> Result<Box<dyn StreamTransport>, StreamFault>;

/// Static descriptor for one capture tier in a route's fallback chain.
#[derive(Clone, Copy)]
pub(crate) struct StreamTier {
    pub name: &'static str,
    pub open: TierOpener,
}

const TIER_CD_HEVC: StreamTier = StreamTier {
    name: "cd-hevc",
    open: open_cd_hevc,
};
const TIER_CMIO: StreamTier = StreamTier {
    name: "cmio",
    open: open_cmio,
};
const TIER_WDA_MJPEG: StreamTier = StreamTier {
    name: "wda-mjpeg",
    open: open_wda_mjpeg,
};
const TIER_SCRCPY: StreamTier = StreamTier {
    name: "scrcpy",
    open: open_scrcpy,
};
const TIER_SC_WINDOW: StreamTier = StreamTier {
    name: "sc-window",
    open: open_sc_window,
};
const TIER_POLL: StreamTier = StreamTier {
    name: "poll",
    open: open_poll,
};

static TIERS_CD_HEVC: [StreamTier; 1] = [TIER_CD_HEVC];
static TIERS_IOS_WDA: [StreamTier; 2] = [TIER_CMIO, TIER_WDA_MJPEG];
static TIERS_WDA_MJPEG: [StreamTier; 1] = [TIER_WDA_MJPEG];
static TIERS_ANDROID: [StreamTier; 2] = [TIER_SCRCPY, TIER_POLL];
static TIERS_WINDOW: [StreamTier; 2] = [TIER_SC_WINDOW, TIER_POLL];
static TIERS_POLL: [StreamTier; 1] = [TIER_POLL];
static TIERS_EMPTY: [StreamTier; 0] = [];

/// Ordered stream tiers for `route` (highest quality first).
pub(crate) fn tiers(route: PhoneRoute) -> &'static [StreamTier] {
    match route {
        PhoneRoute::IosCoreDevice => &TIERS_CD_HEVC,
        PhoneRoute::IosWda => &TIERS_IOS_WDA,
        PhoneRoute::IosWdaEndpoint => &TIERS_WDA_MJPEG,
        PhoneRoute::Adb | PhoneRoute::AdbEndpoint => &TIERS_ANDROID,
        PhoneRoute::IphoneMirroring | PhoneRoute::IosSimulator => &TIERS_WINDOW,
        PhoneRoute::Synthetic => &TIERS_POLL,
        PhoneRoute::IosUsbPending => &TIERS_EMPTY,
    }
}

/// Whether `tier_name` is a real-time push stream (as opposed to screenshot
/// polling), used by `has_live_stream()` and `debugPhones.live`.
pub(crate) fn is_push_tier(tier_name: &str) -> bool {
    tier_name != "poll"
}

/// Backward-compatible `debugPhones.phoneStreams[id].transport` label for a
/// [`StreamTier::name`].
pub(crate) fn transport_label(tier_name: &'static str) -> &'static str {
    match tier_name {
        "wda-mjpeg" => "mjpeg",
        "sc-window" => "window",
        other => other,
    }
}

// MARK: Tier "cd-hevc" (CoreDevice displayservice RTP/HEVC -> VideoToolbox)

const CD_HEVC_OPEN_TIMEOUT: Duration = Duration::from_secs(15);

struct CdHevcTransport {
    udid: String,
    handle: ios_cd::session::CdSessionHandle,
    /// This stream's frame callback: its release lets go of the hold only
    /// while the session still feeds this stream.
    frame_cb: ios_cd::video::FrameCallback,
    sink: FrameSink,
    ever_live: bool,
}

impl StreamTransport for CdHevcTransport {
    fn health(&mut self) -> StreamHealth {
        if let ios_cd::session::SessionState::Failed(failure) = self.handle.state() {
            return StreamHealth::Ended(StreamFault {
                notice: None,
                detail: failure.summary_en(),
            });
        }
        if self.sink.published_count() > 0 || self.handle.frames_decoded() > 0 {
            self.ever_live = true;
            return StreamHealth::Live;
        }
        if self.ever_live {
            return StreamHealth::Live;
        }
        StreamHealth::Starting
    }
}

impl Drop for CdHevcTransport {
    fn drop(&mut self) {
        let handle = self.handle.clone();
        let udid = self.udid.clone();
        let frame_cb = self.frame_cb.clone();
        runtime::rt().spawn(async move {
            if let Err(err) = handle.set_viewer_held(false, Some(frame_cb)).await {
                log::debug!("phone stream {udid}: release cd-hevc viewer hold failed: {err}");
            }
        });
    }
}

fn open_cd_hevc(info: &PhoneInfo, ctx: StreamCtx) -> Result<Box<dyn StreamTransport>, StreamFault> {
    let udid = info.serial.clone();
    let handle = ios_cd::session::get_or_create(&udid);
    let sink_cb = ctx.sink.clone();
    let frame_cb: ios_cd::video::FrameCallback = Arc::new(move |pb| {
        sink_cb.publish(pb);
    });
    let h = handle.clone();
    let held_cb = frame_cb.clone();
    let res = runtime::rt().block_on(async move {
        tokio::time::timeout(CD_HEVC_OPEN_TIMEOUT, h.set_viewer_held(true, Some(held_cb))).await
    });
    match res {
        Ok(Ok(())) => Ok(Box::new(CdHevcTransport {
            udid,
            handle,
            frame_cb,
            sink: ctx.sink,
            ever_live: false,
        })),
        Ok(Err(detail)) => {
            log::warn!("phone stream {udid}: cd-hevc open failed: {detail}");
            Err(StreamFault {
                notice: None,
                detail,
            })
        }
        Err(_) => {
            log::warn!("phone stream {udid}: cd-hevc open timed out");
            Err(StreamFault {
                notice: None,
                detail: "CoreDevice display stream timed out starting".into(),
            })
        }
    }
}

// MARK: Tier "cmio" (CoreMediaIO / AVFoundation 60 FPS for local USB WDA iOS)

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

struct CmioTransport {
    udid: String,
    capture: IosUsbCapture,
    sink: FrameSink,
    fps: u32,
    started_at: Instant,
    ever_live: bool,
}

fn open_cmio(info: &PhoneInfo, ctx: StreamCtx) -> Result<Box<dyn StreamTransport>, StreamFault> {
    // Only the `"cmio"` tier (used solely by `PhoneRoute::IosWda`) opts into
    // CoreMediaIO or inspects macOS Camera TCC, so `PhoneRoute::IosCoreDevice`
    // never triggers a Camera prompt or DAL plugin activation.
    ios_capture::prepare_cmio();

    let auth = ios_capture::camera_auth_status();
    if auth != CameraAuth::Authorized {
        if auth == CameraAuth::NotDetermined && ctx.mode == SurfaceMode::Viewer {
            ios_capture::request_camera_access_once();
        }
        let should_log = {
            let mut map = last_logged_camera_auth()
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if map.get(&info.serial).copied() != Some(auth) {
                map.insert(info.serial.clone(), auth);
                true
            } else {
                false
            }
        };
        if should_log {
            log::warn!(
                "phone stream {}: macOS Camera permission is {}; cannot use 60 FPS CoreMediaIO, falling back to WDA MJPEG",
                info.serial,
                auth.as_str()
            );
        }
        return Err(StreamFault {
            notice: cmio_notice_for_auth(auth),
            detail: format!("macOS Camera permission is {}", auth.as_str()),
        });
    }
    last_logged_camera_auth()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&info.serial);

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

impl StreamTransport for CmioTransport {
    fn health(&mut self) -> StreamHealth {
        if self.capture.is_broken() {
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
            return StreamHealth::Ended(StreamFault {
                notice: Some(PhoneStreamNotice::CmioUnavailable(reason.clone())),
                detail: reason,
            });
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

// MARK: Tier "wda-mjpeg" (decoupled async WDA port 9100 MJPEG pipeline)

const MJPEG_RECYCLE_CAP: usize = 3;
const MJPEG_MAX_RECYCLE_BYTES: usize = 2 * 1024 * 1024;
const MJPEG_MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
const MJPEG_FIRST_FRAME_DEADLINE: Duration = Duration::from_secs(2);
const MJPEG_STALL_IDLE_TIMEOUTS: u32 = 8; // ~4s at 500ms read timeout
const MJPEG_STALL_BREAK_TIMEOUTS: u32 = 20; // ~10s at 500ms read timeout

struct LatestJpegSlot {
    latest: Option<Vec<u8>>,
    closed: bool,
}

/// 1-slot latest-frame handoff with a 3-buffer recycle pool between the async
/// WDA MJPEG reader and the dedicated VideoToolbox decode thread.
///
/// Unconsumed stale JPEGs are overwritten immediately and their `Vec<u8>`
/// returned to `recycle`, so socket buffers never back up and steady-state
/// streaming allocates zero frame buffers.
struct LatestJpeg {
    state: Mutex<LatestJpegSlot>,
    recycle: Mutex<Vec<Vec<u8>>>,
    cv: Condvar,
}

impl LatestJpeg {
    fn new() -> Self {
        Self {
            state: Mutex::new(LatestJpegSlot {
                latest: None,
                closed: false,
            }),
            recycle: Mutex::new(Vec::with_capacity(MJPEG_RECYCLE_CAP)),
            cv: Condvar::new(),
        }
    }

    fn take_buf(&self, min_cap: usize) -> Vec<u8> {
        let mut buf = self
            .recycle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(min_cap.max(128 * 1024)));
        buf.clear();
        if buf.capacity() < min_cap {
            buf.reserve(min_cap - buf.capacity());
        }
        buf
    }

    fn recycle_buf(&self, mut buf: Vec<u8>) {
        buf.clear();
        if buf.capacity() > MJPEG_MAX_RECYCLE_BYTES {
            return;
        }
        let mut pool = self.recycle.lock().unwrap_or_else(|e| e.into_inner());
        if pool.len() < MJPEG_RECYCLE_CAP {
            pool.push(buf);
        }
    }

    fn publish(&self, frame: Vec<u8>) -> bool {
        let evicted = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed {
                drop(st);
                self.recycle_buf(frame);
                return false;
            }
            let prev = st.latest.replace(frame);
            self.cv.notify_one();
            prev
        };
        if let Some(old) = evicted {
            self.recycle_buf(old);
        }
        true
    }

    fn take(&self) -> Option<Vec<u8>> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(frame) = st.latest.take() {
                return Some(frame);
            }
            if st.closed {
                return None;
            }
            st = self.cv.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn close(&self) {
        let leftover = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.closed = true;
            let prev = st.latest.take();
            self.cv.notify_all();
            prev
        };
        if let Some(buf) = leftover {
            self.recycle_buf(buf);
        }
    }
}

/// Marks an MJPEG decode worker as ended and no longer pushing, however it exits.
struct MjpegEndGuard {
    ended: Arc<AtomicBool>,
    push_active: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
    latest_jpeg: Arc<LatestJpeg>,
}

impl Drop for MjpegEndGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.push_active.store(false, Ordering::Relaxed);
        self.ended.store(true, Ordering::Release);
        self.stop_notify.notify_one();
        self.latest_jpeg.close();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MjpegTimeoutAction {
    Continue,
    MarkInactive,
    Break,
}

fn mjpeg_timeout_action(consecutive_timeouts: u32, push_active: bool) -> MjpegTimeoutAction {
    if consecutive_timeouts >= MJPEG_STALL_BREAK_TIMEOUTS {
        MjpegTimeoutAction::Break
    } else if consecutive_timeouts >= MJPEG_STALL_IDLE_TIMEOUTS && push_active {
        MjpegTimeoutAction::MarkInactive
    } else {
        MjpegTimeoutAction::Continue
    }
}

/// Stateful multipart MJPEG parser that parses `Content-Length` once per part
/// and fills recycled `Vec<u8>` buffers directly without re-scanning headers or
/// `memmove`-draining partial JPEG payloads on every socket chunk.
enum MjpegParseState {
    Header(Vec<u8>),
    Body { buf: Vec<u8>, target: usize },
}

struct MjpegStreamParser {
    state: MjpegParseState,
    warned_no_content_length: bool,
}

impl MjpegStreamParser {
    fn new() -> Self {
        Self {
            state: MjpegParseState::Header(Vec::with_capacity(4096)),
            warned_no_content_length: false,
        }
    }

    fn reset(&mut self, latest: &LatestJpeg) {
        let old = std::mem::replace(
            &mut self.state,
            MjpegParseState::Header(Vec::with_capacity(4096)),
        );
        self.warned_no_content_length = false;
        if let MjpegParseState::Body { buf, .. } = old {
            latest.recycle_buf(buf);
        }
    }

    /// Feed incoming socket bytes, calling `on_frame` for each completed JPEG.
    /// Returns `false` if `on_frame` asked to stop.
    fn feed(
        &mut self,
        mut input: &[u8],
        latest: &LatestJpeg,
        mut on_frame: impl FnMut(Vec<u8>) -> bool,
    ) -> bool {
        while !input.is_empty() {
            match &mut self.state {
                MjpegParseState::Body { buf, target } => {
                    let need = target.saturating_sub(buf.len());
                    let take = need.min(input.len());
                    buf.extend_from_slice(&input[..take]);
                    input = &input[take..];
                    if buf.len() == *target {
                        let completed = match std::mem::replace(
                            &mut self.state,
                            MjpegParseState::Header(Vec::with_capacity(4096)),
                        ) {
                            MjpegParseState::Body { buf, .. } => buf,
                            MjpegParseState::Header(_) => unreachable!(),
                        };
                        if completed.len() >= 4 && completed[0] == 0xFF && completed[1] == 0xD8 {
                            if !on_frame(completed) {
                                return false;
                            }
                        } else {
                            if let Some(suppressed) =
                                WARN_MJPEG_PARSE.should_log(STREAM_WARN_INTERVAL)
                            {
                                log::warn!(
                                    "phone stream: MJPEG part body ({} bytes) missing JPEG SOI header; discarding (suppressed={suppressed})",
                                    completed.len()
                                );
                            }
                            latest.recycle_buf(completed);
                        }
                    }
                }
                MjpegParseState::Header(hdr) => {
                    hdr.extend_from_slice(input);
                    input = &[];
                    if hdr.len() > MJPEG_MAX_FRAME_BYTES {
                        if let Some(suppressed) = WARN_MJPEG_PARSE.should_log(STREAM_WARN_INTERVAL)
                        {
                            log::warn!(
                                "phone stream: MJPEG header buffer exceeded {MJPEG_MAX_FRAME_BYTES} bytes ({}); clearing buffer (suppressed={suppressed})",
                                hdr.len()
                            );
                        }
                        hdr.clear();
                        return true;
                    }
                    loop {
                        let header_sep = hdr.windows(4).position(|w| w == b"\r\n\r\n");
                        let soi = hdr.windows(2).position(|w| w == [0xFF, 0xD8]);

                        if let Some(sep) = header_sep
                            && soi.is_none_or(|s| sep < s)
                        {
                            let headers = String::from_utf8_lossy(&hdr[..sep]);
                            let is_multipart_outer = headers.lines().any(|line| {
                                line.split_once(':').is_some_and(|(k, v)| {
                                    k.trim().eq_ignore_ascii_case("content-type")
                                        && v.to_ascii_lowercase().contains("multipart/")
                                })
                            });
                            let raw_content_len = if is_multipart_outer {
                                None
                            } else {
                                headers.lines().find_map(|line| {
                                    let (k, v) = line.split_once(':')?;
                                    k.trim()
                                        .eq_ignore_ascii_case("content-length")
                                        .then(|| v.trim())
                                })
                            };
                            let content_len = match raw_content_len {
                                Some(raw) => match raw.parse::<usize>() {
                                    Ok(cl) if cl > 0 && cl <= MJPEG_MAX_FRAME_BYTES => Some(cl),
                                    Ok(cl) => {
                                        if let Some(suppressed) =
                                            WARN_MJPEG_PARSE.should_log(STREAM_WARN_INTERVAL)
                                        {
                                            log::warn!(
                                                "phone stream: MJPEG part Content-Length out of bounds ({cl}); falling back to SOI/EOI scan (suppressed={suppressed})"
                                            );
                                        }
                                        None
                                    }
                                    Err(err) => {
                                        if let Some(suppressed) =
                                            WARN_MJPEG_PARSE.should_log(STREAM_WARN_INTERVAL)
                                        {
                                            log::warn!(
                                                "phone stream: invalid MJPEG Content-Length '{raw}' ({err}); falling back to SOI/EOI scan (suppressed={suppressed})"
                                            );
                                        }
                                        None
                                    }
                                },
                                None => None,
                            };
                            let body_start = sep + 4;
                            if let Some(cl) = content_len {
                                let leftover_len = hdr.len() - body_start;
                                if leftover_len >= cl {
                                    let body = &hdr[body_start..body_start + cl];
                                    if body.len() >= 4 && body[0] == 0xFF && body[1] == 0xD8 {
                                        let mut frame = latest.take_buf(cl);
                                        frame.extend_from_slice(body);
                                        hdr.drain(..body_start + cl);
                                        if !on_frame(frame) {
                                            return false;
                                        }
                                        continue;
                                    }
                                    if let Some(suppressed) =
                                        WARN_MJPEG_PARSE.should_log(STREAM_WARN_INTERVAL)
                                    {
                                        log::warn!(
                                            "phone stream: inline MJPEG part ({cl} bytes) missing JPEG SOI header; discarding (suppressed={suppressed})"
                                        );
                                    }
                                    hdr.drain(..body_start + cl);
                                    continue;
                                }
                                let mut buf = latest.take_buf(cl);
                                buf.extend_from_slice(&hdr[body_start..]);
                                self.state = MjpegParseState::Body { buf, target: cl };
                                break;
                            }
                            hdr.drain(..body_start);
                            continue;
                        }

                        // Fallback when a server omits Content-Length: scan FF D8..FF D9.
                        let Some(s) = soi else {
                            if hdr.len() > 16 * 1024 {
                                let keep = hdr.len().saturating_sub(4096);
                                hdr.drain(..keep);
                            }
                            break;
                        };
                        if s > 0 {
                            hdr.drain(..s);
                        }
                        let Some(eoi_rel) = hdr[2..].windows(2).position(|w| w == [0xFF, 0xD9])
                        else {
                            break;
                        };
                        if !self.warned_no_content_length {
                            self.warned_no_content_length = true;
                            log::warn!(
                                "phone stream: MJPEG server omitted Content-Length; using SOI/EOI marker scan fallback"
                            );
                        }
                        let end = 2 + eoi_rel + 2;
                        let mut frame = latest.take_buf(end);
                        frame.extend_from_slice(&hdr[..end]);
                        hdr.drain(..end);
                        if !on_frame(frame) {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }
}

fn record_mjpeg_error(slot: &Mutex<Option<String>>, msg: String) {
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
}

#[expect(
    clippy::too_many_arguments,
    reason = "one call site passes each value it already holds"
)]
fn spawn_wda_mjpeg_pipeline(
    udid: String,
    max_dim: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
    push_active: Arc<AtomicBool>,
    latest_jpeg: Arc<LatestJpeg>,
    last_error: Arc<Mutex<Option<String>>>,
    sink: FrameSink,
    guard: MjpegEndGuard,
) {
    let reader_udid = udid;
    let reader_stop = stop.clone();
    let reader_notify = stop_notify;
    let reader_active = push_active.clone();
    let reader_latest = latest_jpeg.clone();
    runtime::rt().spawn(async move {
        run_wda_mjpeg_reader_async(
            &reader_udid,
            &reader_stop,
            &reader_notify,
            &reader_active,
            &reader_latest,
            &last_error,
        )
        .await;
        reader_latest.close();
    });

    std::thread::spawn(move || {
        let _guard = guard;
        while !stop.load(Ordering::Acquire) {
            let Some(jpg) = latest_jpeg.take() else {
                break;
            };
            if stop.load(Ordering::Acquire) {
                latest_jpeg.recycle_buf(jpg);
                break;
            }
            let cap = max_dim.load(Ordering::Relaxed) as usize;
            let decoded = frame::decode_to_pixel_buffer(&jpg, Some(cap));
            latest_jpeg.recycle_buf(jpg);
            match decoded {
                Ok((pb, _, _)) => {
                    if !sink.publish(pb) {
                        break;
                    }
                    push_active.store(true, Ordering::Relaxed);
                }
                Err(err) => {
                    if let Some(suppressed) = WARN_MJPEG_DECODE.should_log(STREAM_WARN_INTERVAL) {
                        log::warn!(
                            "phone stream {}: WDA MJPEG frame decode failed: {err} (suppressed={suppressed})",
                            sink.phone_id()
                        );
                    }
                }
            }
        }
    });
}

async fn run_wda_mjpeg_reader_async(
    udid: &str,
    stop: &AtomicBool,
    stop_notify: &Notify,
    push_active: &AtomicBool,
    latest_jpeg: &LatestJpeg,
    last_error: &Mutex<Option<String>>,
) {
    ios_usb::ensure_mjpeg_tuned_async(udid).await;
    if stop.load(Ordering::Acquire) {
        return;
    }

    let mut empty_route_changes = 0u32;
    let mut chunk = vec![0u8; 128 * 1024];
    let mut parser = MjpegStreamParser::new();

    while !stop.load(Ordering::Acquire) {
        let (mut socket, route, host) =
            match ios_usb::open_mjpeg_socket(udid, Duration::from_millis(800)).await {
                Ok(conn) => conn,
                Err(err) => {
                    log::warn!("phone stream {udid}: failed to open WDA MJPEG socket: {err}");
                    record_mjpeg_error(last_error, err);
                    return;
                }
            };
        if !ios_usb::mjpeg_route_is_valid(udid, route) {
            empty_route_changes += 1;
            log::warn!(
                "phone stream {udid}: WDA MJPEG route invalidated before HTTP request ({empty_route_changes}/3)"
            );
            if empty_route_changes >= 3 {
                record_mjpeg_error(
                    last_error,
                    "WDA MJPEG route invalidated before HTTP request".into(),
                );
                return;
            }
            continue;
        }
        let req = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: keep-alive\r\n\r\n");
        match tokio::time::timeout(Duration::from_millis(500), socket.write_all(req.as_bytes()))
            .await
        {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                log::warn!("phone stream {udid}: WDA MJPEG HTTP request write failed: {err}");
                record_mjpeg_error(last_error, format!("MJPEG request write failed: {err}"));
                return;
            }
            Err(_) => {
                log::warn!(
                    "phone stream {udid}: WDA MJPEG HTTP request write timed out after 500ms"
                );
                record_mjpeg_error(
                    last_error,
                    "WDA MJPEG HTTP request write timed out".to_string(),
                );
                return;
            }
        }

        parser.reset(latest_jpeg);
        let mut consecutive_timeouts = 0u32;
        let mut route_changed = false;
        let mut published_any = false;

        while !stop.load(Ordering::Acquire) {
            if !ios_usb::mjpeg_route_is_valid(udid, route) {
                route_changed = true;
                break;
            }
            let read_res = tokio::select! {
                biased;
                _ = stop_notify.notified() => break,
                res = tokio::time::timeout(Duration::from_millis(500), socket.read(&mut chunk)) => res,
            };
            match read_res {
                Ok(Ok(0)) => {
                    if !ios_usb::mjpeg_route_is_valid(udid, route) {
                        route_changed = true;
                    }
                    if !stop.load(Ordering::Acquire) {
                        log::warn!(
                            "phone stream {udid}: WDA MJPEG socket closed (EOF, route_changed={route_changed}, published_any={published_any})"
                        );
                        record_mjpeg_error(last_error, "WDA MJPEG socket closed (EOF)".into());
                    }
                    break;
                }
                Ok(Ok(n)) => {
                    consecutive_timeouts = 0;
                    if !ios_usb::mjpeg_route_is_valid(udid, route) {
                        route_changed = true;
                        break;
                    }
                    let keep_going = parser.feed(&chunk[..n], latest_jpeg, |jpg| {
                        if stop.load(Ordering::Acquire)
                            || !ios_usb::mjpeg_route_is_valid(udid, route)
                        {
                            latest_jpeg.recycle_buf(jpg);
                            return false;
                        }
                        if !latest_jpeg.publish(jpg) {
                            return false;
                        }
                        published_any = true;
                        empty_route_changes = 0;
                        true
                    });
                    if !keep_going {
                        if !ios_usb::mjpeg_route_is_valid(udid, route) {
                            route_changed = true;
                        }
                        break;
                    }
                }
                Err(_) => {
                    if !ios_usb::mjpeg_route_is_valid(udid, route) {
                        route_changed = true;
                        break;
                    }
                    consecutive_timeouts += 1;
                    match mjpeg_timeout_action(
                        consecutive_timeouts,
                        push_active.load(Ordering::Relaxed),
                    ) {
                        MjpegTimeoutAction::Continue => {}
                        MjpegTimeoutAction::MarkInactive => {
                            log::warn!(
                                "phone stream {udid}: WDA MJPEG stalled for ~4s; marking push stream inactive"
                            );
                            push_active.store(false, Ordering::Relaxed);
                        }
                        MjpegTimeoutAction::Break => {
                            log::warn!(
                                "phone stream {udid}: WDA MJPEG stalled for ~10s; closing stream"
                            );
                            record_mjpeg_error(
                                last_error,
                                "WDA MJPEG stream stalled for 10s".into(),
                            );
                            break;
                        }
                    }
                }
                Ok(Err(e)) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Ok(Err(err)) => {
                    if !ios_usb::mjpeg_route_is_valid(udid, route) {
                        route_changed = true;
                    }
                    if !stop.load(Ordering::Acquire) {
                        log::warn!(
                            "phone stream {udid}: WDA MJPEG socket read error: {err} (route_changed={route_changed})"
                        );
                        record_mjpeg_error(last_error, format!("WDA MJPEG read error: {err}"));
                    }
                    break;
                }
            }
        }
        parser.reset(latest_jpeg);
        push_active.store(false, Ordering::Relaxed);
        if !route_changed {
            return;
        }
        if !published_any {
            empty_route_changes += 1;
            log::warn!(
                "phone stream {udid}: WDA MJPEG route changed before any frame ({empty_route_changes}/3)"
            );
            if empty_route_changes >= 3 {
                record_mjpeg_error(
                    last_error,
                    "WDA MJPEG route changed repeatedly before first frame".into(),
                );
                return;
            }
        }
    }
}

struct WdaMjpegTransport {
    serial: String,
    max_dim: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
    push_active: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    latest_jpeg: Arc<LatestJpeg>,
    last_error: Arc<Mutex<Option<String>>>,
    sink: FrameSink,
    started_at: Instant,
    ever_live: bool,
}

fn open_wda_mjpeg(
    info: &PhoneInfo,
    ctx: StreamCtx,
) -> Result<Box<dyn StreamTransport>, StreamFault> {
    let max_dim = Arc::new(AtomicU32::new(mjpeg_max_dim(
        ctx.mode == SurfaceMode::Viewer,
    )));
    let stop = Arc::new(AtomicBool::new(false));
    let push_active = Arc::new(AtomicBool::new(false));
    let ended = Arc::new(AtomicBool::new(false));
    let latest_jpeg = Arc::new(LatestJpeg::new());
    let stop_notify = Arc::new(Notify::new());
    let last_error = Arc::new(Mutex::new(None));

    let guard = MjpegEndGuard {
        ended: ended.clone(),
        push_active: push_active.clone(),
        stop: stop.clone(),
        stop_notify: stop_notify.clone(),
        latest_jpeg: latest_jpeg.clone(),
    };
    spawn_wda_mjpeg_pipeline(
        info.serial.clone(),
        max_dim.clone(),
        stop.clone(),
        stop_notify.clone(),
        push_active.clone(),
        latest_jpeg.clone(),
        last_error.clone(),
        ctx.sink.clone(),
        guard,
    );

    Ok(Box::new(WdaMjpegTransport {
        serial: info.serial.clone(),
        max_dim,
        stop,
        stop_notify,
        push_active,
        ended,
        latest_jpeg,
        last_error,
        sink: ctx.sink,
        started_at: Instant::now(),
        ever_live: false,
    }))
}

impl WdaMjpegTransport {
    fn last_error_or(&self, default: &str) -> String {
        self.last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default)
            .to_string()
    }
}

impl StreamTransport for WdaMjpegTransport {
    fn health(&mut self) -> StreamHealth {
        if self.ended.load(Ordering::Acquire) {
            let reason = self.last_error_or("WDA MJPEG stream closed");
            log::warn!(
                "phone stream {}: WDA MJPEG stream ended ({reason}); backing off 15s (HTTP /screenshot polling disabled)",
                self.serial
            );
            return StreamHealth::Ended(StreamFault {
                notice: Some(PhoneStreamNotice::StreamUnavailable {
                    detail: reason.clone(),
                    needs_camera: false,
                }),
                detail: reason,
            });
        }
        if self.sink.published_count() > 0 {
            self.ever_live = true;
            if self.push_active.load(Ordering::Relaxed) {
                return StreamHealth::Live;
            }
            // Stalled (~4 s) but not yet broken (~10 s): mark non-live cleanly.
            return StreamHealth::Starting;
        }
        if !self.ever_live && self.started_at.elapsed() >= MJPEG_FIRST_FRAME_DEADLINE {
            let reason = self.last_error_or("WDA MJPEG port 9100 produced no frame within 2s");
            log::warn!(
                "phone stream {}: WDA MJPEG unavailable ({reason}); backing off 15s (HTTP /screenshot polling disabled)",
                self.serial
            );
            return StreamHealth::Ended(StreamFault {
                notice: Some(PhoneStreamNotice::StreamUnavailable {
                    detail: reason.clone(),
                    needs_camera: false,
                }),
                detail: reason,
            });
        }
        StreamHealth::Starting
    }

    fn set_mode(&mut self, mode: SurfaceMode) -> bool {
        self.max_dim.store(
            mjpeg_max_dim(mode == SurfaceMode::Viewer),
            Ordering::Relaxed,
        );
        true
    }
}

impl Drop for WdaMjpegTransport {
    fn drop(&mut self) {
        self.sink.halt();
        self.stop.store(true, Ordering::Release);
        self.push_active.store(false, Ordering::Relaxed);
        self.stop_notify.notify_one();
        self.latest_jpeg.close();
    }
}

// MARK: Tier "scrcpy" (Android H.264 -> VideoToolbox)

const SCRCPY_RESET_AFTER: Duration = Duration::from_secs(3);
const SCRCPY_FIRST_FRAME_DEADLINE: Duration = Duration::from_secs(6);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScrcpyWaitAction {
    Wait,
    SendReset,
    Timeout,
}

fn scrcpy_wait_action(elapsed: Duration, sent_reset: bool) -> ScrcpyWaitAction {
    if elapsed >= SCRCPY_FIRST_FRAME_DEADLINE {
        ScrcpyWaitAction::Timeout
    } else if !sent_reset && elapsed >= SCRCPY_RESET_AFTER {
        ScrcpyWaitAction::SendReset
    } else {
        ScrcpyWaitAction::Wait
    }
}

struct ScrcpyTransport {
    session: Option<scrcpy::Session>,
    phone_id: PhoneId,
    serial: String,
    sink: FrameSink,
    started_at: Instant,
    sent_reset: bool,
    ever_live: bool,
}

fn open_scrcpy(info: &PhoneInfo, ctx: StreamCtx) -> Result<Box<dyn StreamTransport>, StreamFault> {
    let sink_cb = ctx.sink.clone();
    let session = scrcpy::Session::start(&info.serial, move |pb| {
        sink_cb.publish(pb);
    })
    .map_err(|err| {
        log::warn!(
            "scrcpy stream of {} unavailable, polling screencap: {err}",
            info.serial
        );
        StreamFault {
            notice: None,
            detail: err,
        }
    })?;

    Ok(Box::new(ScrcpyTransport {
        session: Some(session),
        phone_id: info.id.clone(),
        serial: info.serial.clone(),
        sink: ctx.sink,
        started_at: Instant::now(),
        sent_reset: false,
        ever_live: false,
    }))
}

impl StreamTransport for ScrcpyTransport {
    fn health(&mut self) -> StreamHealth {
        if self.session.as_ref().is_none_or(scrcpy::Session::ended) {
            if self.ever_live {
                log::warn!(
                    "phone stream {}: scrcpy session ended; backing off 15s and falling back to screencap polling",
                    self.serial
                );
            } else {
                log::warn!(
                    "scrcpy stream of {} sent no frame, polling screencap",
                    self.serial
                );
            }
            return StreamHealth::Ended(StreamFault {
                notice: None,
                detail: "scrcpy session ended".into(),
            });
        }
        if self.ever_live || self.sink.published_count() > 0 {
            self.ever_live = true;
            return StreamHealth::Live;
        }
        match scrcpy_wait_action(self.started_at.elapsed(), self.sent_reset) {
            ScrcpyWaitAction::Timeout => {
                log::warn!(
                    "scrcpy stream of {} sent no frame, polling screencap",
                    self.serial
                );
                StreamHealth::Ended(StreamFault {
                    notice: None,
                    detail: "scrcpy sent no frame within 6s".into(),
                })
            }
            ScrcpyWaitAction::SendReset => {
                self.sent_reset = true;
                if let Some(ctrl) = scrcpy::control(&self.serial)
                    && let Err(e) = ctrl.reset_video()
                {
                    log::warn!("scrcpy reset_video nudge for {} failed: {e}", self.serial);
                }
                StreamHealth::Starting
            }
            ScrcpyWaitAction::Wait => StreamHealth::Starting,
        }
    }
}

impl Drop for ScrcpyTransport {
    fn drop(&mut self) {
        self.sink.halt();
        if let Some(session) = self.session.take() {
            // Teardown waits on adb: hand off via the phone's FIFO input queue
            // so any already-queued Viewer PointerUp writes to scrcpy before
            // the session closes.
            let phone_id = self.phone_id.clone();
            enqueue_viewer_job(&phone_id, move || {
                std::thread::spawn(move || drop(session));
            });
        }
    }
}

// MARK: Tier "sc-window" (native zero-copy SCStream for Mirroring & Simulator)

const WINDOW_CHECK_INTERVAL: Duration = Duration::from_millis(800);

fn window_stream_config(
    pixels: (u32, u32),
    source_rect: (f64, f64, f64, f64),
    fps: i32,
) -> SCStreamConfiguration {
    let w = (pixels.0 & !1).max(2);
    let h = (pixels.1 & !1).max(2);
    let mut config = SCStreamConfiguration::new()
        .with_width(w)
        .with_height(h)
        .with_pixel_format(PixelFormat::YCbCr_420f)
        .with_minimum_frame_interval(&CMTime::new(1, fps.clamp(1, 60)))
        .with_shows_cursor(false)
        .with_queue_depth(4);
    if let Err(err) = config.set_ignores_shadows_single_window(true) {
        log::warn!("phone window stream: set_ignores_shadows_single_window failed: {err}");
    }
    if let Err(err) = config.set_capture_resolution_type(
        screencapturekit::stream::configuration::SCCaptureResolutionType::Best,
    ) {
        log::warn!("phone window stream: set_capture_resolution_type(Best) failed: {err}");
    }
    config.set_background_color(0.0, 0.0, 0.0);
    let (sx, sy, sw, sh) = source_rect;
    if sw > 20.0 && sh > 20.0 {
        config.set_source_rect(screencapturekit::cg::CGRect::new(sx, sy, sw, sh));
    }
    config
}

fn target_window_pixels(source_rect: (f64, f64, f64, f64), mode: SurfaceMode) -> (u32, u32) {
    let src_w = source_rect.2.max(2.0);
    let src_h = source_rect.3.max(2.0);
    let (scale, max_dim) = match mode {
        SurfaceMode::Viewer => (2.0, 1680.0),
        SurfaceMode::Peek => (1.0, 480.0),
    };
    let mut w = src_w * scale;
    let mut h = src_h * scale;
    let longest = w.max(h);
    if longest > max_dim {
        let factor = max_dim / longest;
        w *= factor;
        h *= factor;
    }
    (
        ((w.round() as u32) & !1).max(2),
        ((h.round() as u32) & !1).max(2),
    )
}

const fn window_fps(mode: SurfaceMode) -> i32 {
    match mode {
        SurfaceMode::Viewer => 60,
        SurfaceMode::Peek => 10,
    }
}

enum StreamWindow {
    Unique(u32, (f64, f64, f64, f64)),
    NotFound,
    /// Ambiguous match, failed peer check, or an iOS Simulator whose booted
    /// UDID/window is no longer verified: tear down any active SCStream and
    /// fall back to UDID-based polling immediately.
    Invalid(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowCapAction {
    Healthy,
    Reconfigure,
    Start,
    StopAndPoll,
}

fn source_rect_changed(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> bool {
    (a.0 - b.0).abs() > 1.0
        || (a.1 - b.1).abs() > 1.0
        || (a.2 - b.2).abs() > 1.0
        || (a.3 - b.3).abs() > 1.0
}

fn window_cap_action(
    broken: bool,
    current_wid: u32,
    current_rect: (f64, f64, f64, f64),
    lookup: &StreamWindow,
) -> WindowCapAction {
    match lookup {
        StreamWindow::Unique(wid, rect) if !broken && *wid == current_wid => {
            if source_rect_changed(current_rect, *rect) {
                WindowCapAction::Reconfigure
            } else {
                WindowCapAction::Healthy
            }
        }
        StreamWindow::Unique(_, _) => WindowCapAction::Start,
        StreamWindow::Invalid(_) => WindowCapAction::StopAndPoll,
        StreamWindow::NotFound if broken => WindowCapAction::StopAndPoll,
        StreamWindow::NotFound => WindowCapAction::Healthy,
    }
}

fn lookup_stream_window(info: &PhoneInfo) -> StreamWindow {
    match info.route {
        PhoneRoute::IphoneMirroring => match ios_mirroring::stream_window() {
            Some((wid, rect)) => StreamWindow::Unique(wid, rect),
            None => StreamWindow::NotFound,
        },
        PhoneRoute::IosSimulator => {
            match ios_sim::stream_window_checked(
                &info.serial,
                &info.name,
                info.os_version.as_deref(),
            ) {
                Ok((wid, sz)) => {
                    let inset = 28.0_f64.min(sz.1 as f64 * 0.10);
                    StreamWindow::Unique(
                        wid,
                        (0.0, inset, sz.0 as f64, (sz.1 as f64 - inset).max(2.0)),
                    )
                }
                Err(err) => StreamWindow::Invalid(format!("{err:?}")),
            }
        }
        _ => StreamWindow::NotFound,
    }
}

/// Live window-level `SCStream` capturing a macOS phone window (`iPhone Mirroring`
/// or `Simulator.app`) straight to GPU-backed 420f `CVPixelBuffer`s.
struct WindowCapture {
    stream: SCStream,
    window_id: u32,
    source_rect: (f64, f64, f64, f64),
    broken: Arc<AtomicBool>,
    stopped: AtomicBool,
    sink: FrameSink,
}

impl WindowCapture {
    fn start(
        window_id: u32,
        pixels: (u32, u32),
        source_rect: (f64, f64, f64, f64),
        fps: i32,
        sink: FrameSink,
    ) -> Result<Self, String> {
        let content = SCShareableContent::create()
            .with_on_screen_windows_only(true)
            .get()
            .map_err(|e| format!("could not list windows for phone stream: {e}"))?;
        let window = content
            .windows()
            .into_iter()
            .find(|w| w.window_id() == window_id)
            .ok_or_else(|| format!("phone window {window_id} is not capturable"))?;

        let filter = SCContentFilter::create()
            .with_window(&window)
            .build()
            .map_err(|e| e.to_string())?;

        let broken = Arc::new(AtomicBool::new(false));
        let broken_flag = broken.clone();
        let delegate =
            screencapturekit::stream::delegate_trait::StreamCallbacks::new().on_stop(move |err| {
                if let Some(err) = err {
                    log::warn!("phone window stream {window_id} stopped with error: {err}");
                } else {
                    log::debug!("phone window stream {window_id} stopped");
                }
                broken_flag.store(true, Ordering::Release);
            });

        let config = window_stream_config(pixels, source_rect, fps);
        let mut stream = SCStream::new_with_delegate(&filter, &config, delegate)
            .map_err(|e| format!("SCStream creation failed: {e}"))?;

        let broken_out = broken.clone();
        let sink_out = sink.clone();
        stream
            .add_output_handler(
                move |sample: CMSampleBuffer, kind: SCStreamOutputType| {
                    if broken_out.load(Ordering::Acquire)
                        || kind != SCStreamOutputType::Screen
                        || sample.frame_status() != Some(SCFrameStatus::Complete)
                    {
                        return;
                    }
                    let raw = sample.image_buffer_ptr_borrowed();
                    if raw.is_null() {
                        return;
                    }
                    let buffer =
                        unsafe { CVPixelBuffer::wrap_under_get_rule(raw as CVPixelBufferRef) };
                    sink_out.publish_if_not_broken(buffer, &broken_out);
                },
                SCStreamOutputType::Screen,
            )
            .map_err(|e| format!("add_output_handler failed: {e}"))?;

        stream
            .start_capture()
            .map_err(|e| format!("start_capture failed: {e}"))?;

        Ok(Self {
            stream,
            window_id,
            source_rect,
            broken,
            stopped: AtomicBool::new(false),
            sink,
        })
    }

    fn is_broken(&self) -> bool {
        self.broken.load(Ordering::Acquire)
    }

    fn stop(&mut self) {
        self.sink.halt_flag(&self.broken);
        if !self.stopped.swap(true, Ordering::AcqRel)
            && let Err(err) = self.stream.stop_capture()
        {
            log::warn!(
                "phone window stream {} stop_capture failed: {err}",
                self.window_id
            );
        }
    }

    fn reconfigure(
        &mut self,
        pixels: (u32, u32),
        source_rect: (f64, f64, f64, f64),
        fps: i32,
    ) -> Result<(), String> {
        let config = window_stream_config(pixels, source_rect, fps);
        self.stream
            .update_configuration(&config)
            .map_err(|e| format!("update_configuration failed: {e}"))?;
        self.source_rect = source_rect;
        Ok(())
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        self.sink.halt_flag(&self.broken);
        if !self.stopped.swap(true, Ordering::AcqRel)
            && let Err(err) = self.stream.stop_capture()
        {
            log::warn!(
                "phone window stream {} stop_capture failed on drop: {err}",
                self.window_id
            );
        }
    }
}

struct WindowTransport {
    info: PhoneInfo,
    cap: WindowCapture,
    sink: FrameSink,
    mode: SurfaceMode,
    last_check: Instant,
}

fn open_sc_window(
    info: &PhoneInfo,
    ctx: StreamCtx,
) -> Result<Box<dyn StreamTransport>, StreamFault> {
    let (wid, source_rect) = match lookup_stream_window(info) {
        StreamWindow::Unique(wid, rect) => (wid, rect),
        StreamWindow::Invalid(why) => {
            let detail = format!("phone window lookup unavailable or ambiguous ({why})");
            if let Some(suppressed) = WARN_WINDOW_START.should_log(STREAM_WARN_INTERVAL) {
                log::warn!(
                    "phone stream {}: SCStream start failed ({detail}); falling back to polling (suppressed={suppressed})",
                    info.id
                );
            }
            return Err(StreamFault {
                notice: None,
                detail,
            });
        }
        StreamWindow::NotFound => {
            let detail = "phone window not found".to_string();
            if let Some(suppressed) = WARN_WINDOW_START.should_log(STREAM_WARN_INTERVAL) {
                log::warn!(
                    "phone stream {}: SCStream start failed ({detail}); falling back to polling (suppressed={suppressed})",
                    info.id
                );
            }
            return Err(StreamFault {
                notice: None,
                detail,
            });
        }
    };

    let target_px = target_window_pixels(source_rect, ctx.mode);
    let fps = window_fps(ctx.mode);
    let cap = WindowCapture::start(wid, target_px, source_rect, fps, ctx.sink.clone()).map_err(
        |err| {
            if let Some(suppressed) = WARN_WINDOW_START.should_log(STREAM_WARN_INTERVAL) {
                log::warn!(
                    "phone stream {}: SCStream start failed ({err}); falling back to polling (suppressed={suppressed})",
                    info.id
                );
            }
            StreamFault {
                notice: None,
                detail: err,
            }
        },
    )?;

    Ok(Box::new(WindowTransport {
        info: info.clone(),
        cap,
        sink: ctx.sink,
        mode: ctx.mode,
        last_check: Instant::now(),
    }))
}

impl StreamTransport for WindowTransport {
    fn health(&mut self) -> StreamHealth {
        let broken = self.cap.is_broken();
        if !broken && self.last_check.elapsed() < WINDOW_CHECK_INTERVAL {
            return StreamHealth::Live;
        }
        self.last_check = Instant::now();

        let lookup = lookup_stream_window(&self.info);
        match window_cap_action(broken, self.cap.window_id, self.cap.source_rect, &lookup) {
            WindowCapAction::Healthy => StreamHealth::Live,
            WindowCapAction::Reconfigure => {
                if let StreamWindow::Unique(_, source_rect) = lookup {
                    let target_px = target_window_pixels(source_rect, self.mode);
                    let fps = window_fps(self.mode);
                    match self.cap.reconfigure(target_px, source_rect, fps) {
                        Ok(()) => return StreamHealth::Live,
                        Err(err) => {
                            log::warn!(
                                "phone stream {}: SCStream reconfigure failed ({err}); tearing down to recover",
                                self.info.id
                            );
                            return StreamHealth::Ended(StreamFault {
                                notice: None,
                                detail: format!("SCStream reconfigure failed: {err}"),
                            });
                        }
                    }
                }
                StreamHealth::Live
            }
            WindowCapAction::Start => {
                if let StreamWindow::Unique(new_wid, new_rect) = lookup {
                    let target_px = target_window_pixels(new_rect, self.mode);
                    let fps = window_fps(self.mode);
                    self.cap.stop();
                    match WindowCapture::start(new_wid, target_px, new_rect, fps, self.sink.clone())
                    {
                        Ok(new_cap) => {
                            self.cap = new_cap;
                            return StreamHealth::Live;
                        }
                        Err(err) => {
                            log::warn!(
                                "phone stream {}: SCStream retarget failed ({err}); falling back to polling",
                                self.info.id
                            );
                            return StreamHealth::Ended(StreamFault {
                                notice: None,
                                detail: err,
                            });
                        }
                    }
                }
                StreamHealth::Ended(StreamFault {
                    notice: None,
                    detail: "SCStream window changed".into(),
                })
            }
            WindowCapAction::StopAndPoll => {
                let reason = match lookup {
                    StreamWindow::Invalid(why) => why,
                    StreamWindow::NotFound => "window disappeared after SCStream broke".into(),
                    StreamWindow::Unique(_, _) => "window capture stopped".into(),
                };
                log::warn!(
                    "phone stream {}: stopping SCStream and falling back to polling ({reason})",
                    self.info.id
                );
                StreamHealth::Ended(StreamFault {
                    notice: None,
                    detail: reason,
                })
            }
        }
    }

    fn set_mode(&mut self, mode: SurfaceMode) -> bool {
        if self.mode == mode {
            return true;
        }
        self.mode = mode;
        match lookup_stream_window(&self.info) {
            StreamWindow::Unique(wid, source_rect) => {
                if self.cap.is_broken() || self.cap.window_id != wid {
                    return false;
                }
                let target_px = target_window_pixels(source_rect, mode);
                let fps = window_fps(mode);
                if let Err(err) = self.cap.reconfigure(target_px, source_rect, fps) {
                    log::warn!(
                        "phone stream {}: live SCStream reconfigure failed ({err}); reopening",
                        self.info.id
                    );
                    return false;
                }
                true
            }
            StreamWindow::Invalid(reason) => {
                log::warn!(
                    "phone stream {}: window lookup became invalid during refit ({reason}); reopening",
                    self.info.id
                );
                false
            }
            StreamWindow::NotFound => true,
        }
    }
}

impl Drop for WindowTransport {
    fn drop(&mut self) {
        self.sink.halt();
        self.cap.stop();
    }
}

// MARK: Tier "poll" (Android screencap, window fallback, and synthetic phones)

const POLL_VIEWER_INTERVAL: Duration = Duration::from_millis(90);
const POLL_PEEK_INTERVAL: Duration = Duration::from_millis(500);

struct PollWakeState {
    stop: bool,
    wake_seq: u64,
}

struct PollEndGuard {
    ended: Arc<AtomicBool>,
}

impl Drop for PollEndGuard {
    fn drop(&mut self) {
        self.ended.store(true, Ordering::Release);
    }
}

struct PollTransport {
    is_viewer: Arc<AtomicBool>,
    wake: Arc<(Mutex<PollWakeState>, Condvar)>,
    ended: Arc<AtomicBool>,
    sink: FrameSink,
}

fn open_poll(info: &PhoneInfo, ctx: StreamCtx) -> Result<Box<dyn StreamTransport>, StreamFault> {
    if info.route != PhoneRoute::Synthetic {
        log::warn!(
            "phone stream {} ({}): entering screenshot polling fallback",
            info.id,
            info.route.as_str()
        );
    }

    let is_viewer = Arc::new(AtomicBool::new(ctx.mode == SurfaceMode::Viewer));
    let wake = Arc::new((
        Mutex::new(PollWakeState {
            stop: false,
            wake_seq: 0,
        }),
        Condvar::new(),
    ));
    let ended = Arc::new(AtomicBool::new(false));

    let worker_info = info.clone();
    let worker_viewer = is_viewer.clone();
    let worker_wake = wake.clone();
    let worker_ended = ended.clone();
    let worker_sink = ctx.sink.clone();

    std::thread::Builder::new()
        .name(format!("phone-poll-{}", info.id))
        .spawn(move || {
            let _guard = PollEndGuard {
                ended: worker_ended,
            };
            loop {
                if worker_sink.is_halted()
                    || worker_wake
                        .0
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .stop
                {
                    break;
                }
                let viewer = worker_viewer.load(Ordering::Relaxed);
                let max_dim = if viewer { 1080 } else { 420 };
                let decoded = match worker_info.route {
                    PhoneRoute::Adb | PhoneRoute::AdbEndpoint => {
                        android::capture_pixel_buffer(&worker_info.serial, Some(max_dim))
                    }
                    _ => crate::phone::capture(&worker_info)
                        .and_then(|shot| frame::decode_to_pixel_buffer(&shot.png, Some(max_dim))),
                };
                if worker_wake
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .stop
                {
                    break;
                }
                match decoded {
                    Ok((pb, _, _)) => {
                        if !worker_sink.publish(pb) {
                            break;
                        }
                    }
                    Err(err) => {
                        if let Some(suppressed) =
                            WARN_POLL_CAPTURE.should_log(STREAM_WARN_INTERVAL)
                        {
                            log::warn!(
                                "phone stream {} ({}): fallback screenshot capture/decode failed: {err} (suppressed={suppressed})",
                                worker_info.id,
                                worker_info.route.as_str()
                            );
                        }
                    }
                }
                let interval = if worker_viewer.load(Ordering::Relaxed) {
                    POLL_VIEWER_INTERVAL
                } else {
                    POLL_PEEK_INTERVAL
                };
                let (lock, cv) = &*worker_wake;
                let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
                let seq = st.wake_seq;
                if st.stop {
                    break;
                }
                let (st_after, _) = cv
                    .wait_timeout_while(st, interval, |s| !s.stop && s.wake_seq == seq)
                    .unwrap_or_else(|e| e.into_inner());
                st = st_after;
                if st.stop {
                    break;
                }
            }
        })
        .map_err(|err| StreamFault {
            notice: None,
            detail: format!("failed to spawn screenshot poll worker: {err}"),
        })?;

    Ok(Box::new(PollTransport {
        is_viewer,
        wake,
        ended,
        sink: ctx.sink,
    }))
}

impl StreamTransport for PollTransport {
    fn health(&mut self) -> StreamHealth {
        if self.ended.load(Ordering::Acquire) {
            StreamHealth::Ended(StreamFault {
                notice: None,
                detail: "screenshot polling worker exited".into(),
            })
        } else {
            StreamHealth::Live
        }
    }

    fn set_mode(&mut self, mode: SurfaceMode) -> bool {
        self.is_viewer
            .store(mode == SurfaceMode::Viewer, Ordering::Relaxed);
        let (lock, cv) = &*self.wake;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.wake_seq = st.wake_seq.wrapping_add(1);
        cv.notify_all();
        true
    }
}

impl Drop for PollTransport {
    fn drop(&mut self) {
        self.sink.halt();
        let (lock, cv) = &*self.wake;
        let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
        st.stop = true;
        cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone::stream::LatestPhoneFrame;
    use futures::channel::mpsc;

    fn sample_info_for_route(route: PhoneRoute) -> PhoneInfo {
        let platform = route
            .platform()
            .unwrap_or_else(|| PhoneRoute::Adb.platform().unwrap());
        PhoneInfo {
            id: format!("test:{}", route.as_str()),
            platform,
            route,
            name: "Test Phone".into(),
            serial: "serial-1".into(),
            os_version: None,
            screen_size: (390, 844),
            available: true,
            status_note: None,
            is_physical: true,
        }
    }

    fn dummy_sink() -> FrameSink {
        let latest = Arc::new(LatestPhoneFrame::new());
        let (tx, _rx) = mpsc::unbounded();
        FrameSink::new(latest, 0, tx, "test:phone".into())
    }

    #[test]
    fn route_tier_table_matches_design_for_every_route() {
        let names = |route: PhoneRoute| -> Vec<&'static str> {
            tiers(route).iter().map(|t| t.name).collect()
        };

        assert_eq!(names(PhoneRoute::IosCoreDevice), vec!["cd-hevc"]);
        assert_eq!(names(PhoneRoute::IosWda), vec!["cmio", "wda-mjpeg"]);
        assert_eq!(names(PhoneRoute::IosWdaEndpoint), vec!["wda-mjpeg"]);
        assert_eq!(names(PhoneRoute::Adb), vec!["scrcpy", "poll"]);
        assert_eq!(names(PhoneRoute::AdbEndpoint), vec!["scrcpy", "poll"]);
        assert_eq!(
            names(PhoneRoute::IphoneMirroring),
            vec!["sc-window", "poll"]
        );
        assert_eq!(names(PhoneRoute::IosSimulator), vec!["sc-window", "poll"]);
        assert_eq!(names(PhoneRoute::Synthetic), vec!["poll"]);
        assert!(names(PhoneRoute::IosUsbPending).is_empty());

        assert_eq!(transport_label("cd-hevc"), "cd-hevc");
        assert_eq!(transport_label("cmio"), "cmio");
        assert_eq!(transport_label("wda-mjpeg"), "mjpeg");
        assert_eq!(transport_label("scrcpy"), "scrcpy");
        assert_eq!(transport_label("sc-window"), "window");
        assert_eq!(transport_label("poll"), "poll");

        assert!(is_push_tier("cd-hevc"));
        assert!(is_push_tier("cmio"));
        assert!(is_push_tier("wda-mjpeg"));
        assert!(is_push_tier("scrcpy"));
        assert!(is_push_tier("sc-window"));
        assert!(!is_push_tier("poll"));
    }

    #[test]
    fn cd_hevc_open_fails_cleanly_without_camera_or_wda_notice_when_disconnected() {
        let info = sample_info_for_route(PhoneRoute::IosCoreDevice);
        let ctx = StreamCtx {
            sink: dummy_sink(),
            mode: SurfaceMode::Viewer,
        };
        let tier = &tiers(PhoneRoute::IosCoreDevice)[0];
        let err = match (tier.open)(&info, ctx) {
            Ok(_) => panic!("disconnected fake CoreDevice serial must fail to open"),
            Err(err) => err,
        };
        assert_eq!(err.notice, None);
        assert!(!err.detail.is_empty());
        runtime::rt().block_on(ios_cd::session::stop(&info.serial));
    }

    #[test]
    fn window_cap_action_reconfigures_on_resize_or_rotation_and_handles_ambiguity() {
        let portrait = (9.0, 39.0, 428.0, 930.0);
        let jitter = (9.5, 39.4, 428.5, 929.5);
        let landscape = (9.0, 39.0, 930.0, 428.0);
        assert_eq!(
            window_cap_action(false, 42, portrait, &StreamWindow::Unique(42, portrait)),
            WindowCapAction::Healthy
        );
        assert_eq!(
            window_cap_action(false, 42, portrait, &StreamWindow::Unique(42, jitter)),
            WindowCapAction::Healthy
        );
        assert_eq!(
            window_cap_action(false, 42, portrait, &StreamWindow::Unique(42, landscape)),
            WindowCapAction::Reconfigure
        );
        assert_eq!(
            window_cap_action(false, 42, portrait, &StreamWindow::Unique(99, portrait)),
            WindowCapAction::Start
        );
        assert_eq!(
            window_cap_action(true, 42, portrait, &StreamWindow::Unique(42, portrait)),
            WindowCapAction::Start
        );
        assert_eq!(
            window_cap_action(
                false,
                42,
                portrait,
                &StreamWindow::Invalid("ambiguous".into())
            ),
            WindowCapAction::StopAndPoll
        );
        assert_eq!(
            window_cap_action(true, 42, portrait, &StreamWindow::Invalid("simctl".into())),
            WindowCapAction::StopAndPoll
        );
        assert_eq!(
            window_cap_action(true, 42, portrait, &StreamWindow::NotFound),
            WindowCapAction::StopAndPoll
        );
        assert_eq!(
            window_cap_action(false, 42, portrait, &StreamWindow::NotFound),
            WindowCapAction::Healthy
        );
    }

    #[test]
    fn mjpeg_timeout_action_clears_push_active_at_4s_and_breaks_at_10s_even_if_active() {
        assert_eq!(mjpeg_timeout_action(1, true), MjpegTimeoutAction::Continue);
        assert_eq!(mjpeg_timeout_action(7, true), MjpegTimeoutAction::Continue);
        assert_eq!(
            mjpeg_timeout_action(8, true),
            MjpegTimeoutAction::MarkInactive
        );
        assert_eq!(mjpeg_timeout_action(8, false), MjpegTimeoutAction::Continue);
        assert_eq!(
            mjpeg_timeout_action(19, false),
            MjpegTimeoutAction::Continue
        );
        assert_eq!(mjpeg_timeout_action(20, true), MjpegTimeoutAction::Break);
        assert_eq!(mjpeg_timeout_action(20, false), MjpegTimeoutAction::Break);
    }

    #[test]
    fn scrcpy_wait_action_nudges_at_3s_and_times_out_at_6s() {
        assert_eq!(
            scrcpy_wait_action(Duration::from_millis(2999), false),
            ScrcpyWaitAction::Wait
        );
        assert_eq!(
            scrcpy_wait_action(Duration::from_secs(3), false),
            ScrcpyWaitAction::SendReset
        );
        assert_eq!(
            scrcpy_wait_action(Duration::from_secs(3), true),
            ScrcpyWaitAction::Wait
        );
        assert_eq!(
            scrcpy_wait_action(Duration::from_millis(5999), true),
            ScrcpyWaitAction::Wait
        );
        assert_eq!(
            scrcpy_wait_action(Duration::from_secs(6), true),
            ScrcpyWaitAction::Timeout
        );
    }

    #[test]
    fn latest_jpeg_overwrites_stale_frames_and_recycles_buffers() {
        let slot = LatestJpeg::new();
        let mut f1 = slot.take_buf(16);
        f1.extend_from_slice(b"\xFF\xD8frame1\xFF\xD9");
        let ptr1 = f1.as_ptr() as usize;
        assert!(slot.publish(f1));

        let mut f2 = slot.take_buf(16);
        f2.extend_from_slice(b"\xFF\xD8frame2\xFF\xD9");
        assert!(slot.publish(f2));

        let taken = slot.take().expect("should yield latest frame");
        assert_eq!(taken, b"\xFF\xD8frame2\xFF\xD9");
        slot.recycle_buf(taken);

        let reused = slot.take_buf(16);
        assert!(reused.is_empty());
        assert!(
            reused.as_ptr() as usize == ptr1 || reused.capacity() >= 16,
            "recycle pool should hand back cleared buffer"
        );
        slot.recycle_buf(reused);

        slot.close();
        assert_eq!(slot.take(), None);
        assert!(!slot.publish(b"\xFF\xD8late\xFF\xD9".to_vec()));
    }

    #[test]
    fn mjpeg_stream_parser_parses_content_length_and_fallback_soi_eoi() {
        let slot = LatestJpeg::new();
        let mut parser = MjpegStreamParser::new();
        let mut frames = Vec::new();

        let jpg_exif = b"\xFF\xD8\xFF\xE1\x00\x0A\xFF\xD8EXIF\xFF\xD9BODY\xFF\xD9".to_vec();
        let stream_bytes = format!(
            "HTTP/1.0 200 OK\r\nContent-Type: multipart/x-mixed-replace;boundary=--B\r\n\r\n\
             --B\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
            jpg_exif.len()
        );
        let mut wire = stream_bytes.into_bytes();
        wire.extend_from_slice(&jpg_exif);
        wire.extend_from_slice(b"\r\n--B\r\nContent-Type: image/jpeg\r\n\r\n\xFF\xD8NO_CL\xFF\xD9");

        for chunk in wire.chunks(7) {
            assert!(parser.feed(chunk, &slot, |f| {
                frames.push(f);
                true
            }));
        }
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0], jpg_exif);
        assert_eq!(frames[1], b"\xFF\xD8NO_CL\xFF\xD9");
    }

    #[test]
    fn mjpeg_set_mode_updates_max_dim_in_place_without_restarting() {
        let max_dim = Arc::new(AtomicU32::new(mjpeg_max_dim(false)));
        let stop = Arc::new(AtomicBool::new(false));
        let mut transport = WdaMjpegTransport {
            serial: "udid-1".into(),
            max_dim: max_dim.clone(),
            stop: stop.clone(),
            stop_notify: Arc::new(Notify::new()),
            push_active: Arc::new(AtomicBool::new(true)),
            ended: Arc::new(AtomicBool::new(false)),
            latest_jpeg: Arc::new(LatestJpeg::new()),
            last_error: Arc::new(Mutex::new(None)),
            sink: dummy_sink(),
            started_at: Instant::now(),
            ever_live: true,
        };

        assert_eq!(max_dim.load(Ordering::Relaxed), 420);
        assert!(transport.set_mode(SurfaceMode::Viewer));
        assert_eq!(max_dim.load(Ordering::Relaxed), 1440);
        assert!(
            !stop.load(Ordering::Acquire),
            "switching Peek -> Viewer must not stop or reconnect MJPEG"
        );
        assert!(transport.set_mode(SurfaceMode::Peek));
        assert_eq!(max_dim.load(Ordering::Relaxed), 420);
        assert!(!stop.load(Ordering::Acquire));
    }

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

        let in_use = CaptureStartError {
            kind: CaptureErrorKind::InUseByOtherApp,
            message: "busy".into(),
        };
        assert_eq!(
            cmio_notice_for_error(&in_use),
            PhoneStreamNotice::CmioInUseByOtherApp
        );
        assert!(!cmio_notice_for_error(&in_use).is_camera_permission());
        assert_eq!(cmio_notice_for_error(&in_use).code(), "cmio_in_use");

        let ambig = CaptureStartError {
            kind: CaptureErrorKind::AmbiguousDevice,
            message: "two phones".into(),
        };
        assert_eq!(
            cmio_notice_for_error(&ambig),
            PhoneStreamNotice::CmioAmbiguousDevice
        );

        let denied = CaptureStartError {
            kind: CaptureErrorKind::CameraDenied,
            message: "denied".into(),
        };
        assert!(cmio_notice_for_error(&denied).is_camera_permission());
    }
}
