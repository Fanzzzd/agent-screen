//! High-performance live frame engine for connected phones.
//!
//! Uses the fastest zero-copy / streaming transport available per platform:
//! - **iPhone Mirroring & iOS Simulator**: native window-level `SCStream`
//!   delivering GPU-backed 420f `CVPixelBuffer`s directly at up to 60 FPS
//!   (zero PNG encode/decode, zero CPU YUV conversion, dark background so
//!   rounded bezels never show white corner artifacts).
//! - **iPhone USB**: Tier 1 native macOS CoreMediaIO / `AVFoundation` capture
//!   delivering hardware-decoded 420f `CVPixelBuffer`s at 60 FPS, falling back
//!   loudly to Tier 2 decoupled async WDA MJPEG on port 9100 (also the primary
//!   transport for remote TCP iPhones). Real iOS devices never fall back to
//!   HTTP `/screenshot` polling (which stalls WDA); if MJPEG is also
//!   unavailable, an explicit stream notice is surfaced in the Viewer.
//! - **Android (ADB)**: scrcpy-server v5.0.1 streaming H.264 that VideoToolbox
//!   decodes into GPU-backed 420f `CVPixelBuffer`s at up to 60 FPS, falling
//!   back to `screencap -p` polling (retrying scrcpy every 15 s) when the
//!   server can't start.

pub(crate) mod tiers;

use super::frame::{self, WarnThrottle};
use super::ios_capture::{self, CameraAuth, CaptureErrorKind, CaptureStartError, IosUsbCapture};
use super::{android, ios_mirroring, ios_sim, ios_usb, scrcpy};
use agent_screen_model::phone::{
    MjpegAction, PhoneId, PhoneInfo, PhonePlatform, mjpeg_action, mjpeg_max_dim,
};
use agent_screen_model::remote_phone::parse_remote_ios_serial;
use core_foundation::base::TCFType;
use core_video::pixel_buffer::{CVPixelBuffer, CVPixelBufferRef};
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{Context, Entity, EventEmitter, WeakEntity};
use screencapturekit::cm::{CMTime, SCFrameStatus};
use screencapturekit::prelude::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;

/// Owning wrapper to transfer an unlocked `CVPixelBuffer` across threads.
pub struct SendPixelBuffer(pub CVPixelBuffer);

// SAFETY: `CVPixelBuffer` is reference-counted with atomic retain/release and
// is stored/transferred exclusively after writing completes.
unsafe impl Send for SendPixelBuffer {}
unsafe impl Sync for SendPixelBuffer {}

/// Latest-only frame slot shared between a capture thread (`SCStream`,
/// MJPEG reader, or ADB worker) and GPUI's main thread.
///
/// `epoch` is bumped atomically under `buffer` on [`Self::clear`] so any
/// in-flight async decode or capture started before disconnect/unavailable
/// cannot write a stale frame back after `clear()`.
struct LatestSlot<T> {
    buffer: Mutex<Option<T>>,
    frame_count: AtomicU64,
    epoch: AtomicU64,
    wake_pending: AtomicBool,
}

impl<T> LatestSlot<T> {
    fn new() -> Self {
        Self {
            buffer: Mutex::new(None),
            frame_count: AtomicU64::new(0),
            epoch: AtomicU64::new(0),
            wake_pending: AtomicBool::new(false),
        }
    }

    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Publish `value` only if `epoch` still matches `expected_epoch`.
    fn store(&self, value: T, expected_epoch: u64) -> bool {
        let mut guard = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
        if self.epoch.load(Ordering::Acquire) != expected_epoch {
            return false;
        }
        *guard = Some(value);
        self.frame_count.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Publish `value` only while `installed` is true, `broken` is false, and
    /// `epoch` still matches `expected_epoch`, synchronized under `self.buffer`
    /// so an un-installed replacement never publishes before registration and
    /// [`Self::halt`] / [`Self::clear`] establish a strict barrier once stopped.
    fn store_if_active(
        &self,
        value: T,
        installed: &AtomicBool,
        broken: &AtomicBool,
        expected_epoch: u64,
    ) -> bool {
        let mut guard = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
        if !installed.load(Ordering::Acquire)
            || broken.load(Ordering::Acquire)
            || self.epoch.load(Ordering::Acquire) != expected_epoch
        {
            return false;
        }
        *guard = Some(value);
        self.frame_count.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Atomically flip `broken` to true under `self.buffer`, guaranteeing no
    /// already-running capture callback can publish a frame afterward.
    fn halt(&self, broken: &AtomicBool) {
        let _guard = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
        broken.store(true, Ordering::Release);
    }

    fn clear(&self) {
        let mut guard = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
        self.epoch.fetch_add(1, Ordering::AcqRel);
        *guard = None;
    }

    fn count(&self) -> u64 {
        self.frame_count.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    fn get_copy(&self) -> Option<T>
    where
        T: Copy,
    {
        *self.buffer.lock().unwrap_or_else(|e| e.into_inner())
    }
}

type LatestPhoneFrame = LatestSlot<SendPixelBuffer>;

impl LatestPhoneFrame {
    fn get(&self) -> Option<CVPixelBuffer> {
        self.buffer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|b| b.0.clone())
    }

    fn store_pb(&self, pb: CVPixelBuffer, expected_epoch: u64) -> bool {
        self.store(SendPixelBuffer(pb), expected_epoch)
    }

    fn store_pb_if_active(
        &self,
        pb: CVPixelBuffer,
        installed: &AtomicBool,
        broken: &AtomicBool,
        expected_epoch: u64,
    ) -> bool {
        self.store_if_active(SendPixelBuffer(pb), installed, broken, expected_epoch)
    }
}

const STREAM_WARN_INTERVAL: Duration = Duration::from_secs(5);
static WARN_WAKE_CLOSED: WarnThrottle = WarnThrottle::new();
static WARN_MJPEG_DECODE: WarnThrottle = WarnThrottle::new();
static WARN_MJPEG_PARSE: WarnThrottle = WarnThrottle::new();
static WARN_WINDOW_START: WarnThrottle = WarnThrottle::new();

/// User-visible reason why an iOS stream is degraded or unavailable (for
/// example macOS Camera permission denied/restricted, CoreMediaIO falling back
/// to slower WDA MJPEG, or WDA MJPEG port 9100 unavailable).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PhoneStreamNotice {
    CameraPermissionDenied,
    CameraPermissionRestricted,
    CameraPermissionPending,
    CmioInUseByOtherApp,
    CmioAmbiguousDevice,
    CmioNoFramesTimeout,
    CmioUnavailable(String),
    /// Both CoreMediaIO (when local USB) and WDA MJPEG (port 9100) are
    /// unavailable; no HTTP `/screenshot` polling is run.
    StreamUnavailable {
        detail: String,
        needs_camera: bool,
    },
}

impl PhoneStreamNotice {
    /// Whether the notice points the user to macOS Camera permission settings.
    pub fn is_camera_permission(&self) -> bool {
        matches!(
            self,
            Self::CameraPermissionDenied
                | Self::CameraPermissionRestricted
                | Self::CameraPermissionPending
                | Self::StreamUnavailable {
                    needs_camera: true,
                    ..
                }
        )
    }

    /// Machine-readable code exposed via `debugPhones` (`phoneStreams[id].notice`).
    pub fn code(&self) -> &'static str {
        match self {
            Self::CameraPermissionDenied => "camera_denied",
            Self::CameraPermissionRestricted => "camera_restricted",
            Self::CameraPermissionPending => "camera_pending",
            Self::CmioInUseByOtherApp => "cmio_in_use",
            Self::CmioAmbiguousDevice => "cmio_ambiguous",
            Self::CmioNoFramesTimeout => "cmio_no_frames",
            Self::CmioUnavailable(_) => "cmio_unavailable",
            Self::StreamUnavailable { .. } => "stream_unavailable",
        }
    }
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

fn ios_stream_unavailable_notice(
    is_local_usb: bool,
    auth: CameraAuth,
    mjpeg_reason: Option<&str>,
) -> PhoneStreamNotice {
    let mjpeg_part = mjpeg_reason
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("WDA MJPEG port 9100 unavailable");
    if is_local_usb && auth != CameraAuth::Authorized {
        return PhoneStreamNotice::StreamUnavailable {
            detail: mjpeg_part.to_string(),
            needs_camera: true,
        };
    }
    PhoneStreamNotice::StreamUnavailable {
        detail: mjpeg_part.to_string(),
        needs_camera: false,
    }
}

struct FrameSink {
    latest: Arc<LatestPhoneFrame>,
    expected_epoch: u64,
    wake_tx: mpsc::UnboundedSender<PhoneId>,
    phone_id: PhoneId,
}

impl FrameSink {
    fn publish(&self, pb: CVPixelBuffer) -> bool {
        if !self.latest.store_pb(pb, self.expected_epoch) {
            return false;
        }
        if self
            .latest
            .wake_pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
            && let Err(err) = self.wake_tx.unbounded_send(self.phone_id.clone())
        {
            self.latest.wake_pending.store(false, Ordering::Release);
            if let Some(suppressed) = WARN_WAKE_CLOSED.should_log(STREAM_WARN_INTERVAL) {
                log::warn!(
                    "phone stream {}: wake channel send failed ({err}, suppressed={suppressed})",
                    self.phone_id
                );
            }
        }
        true
    }
}

/// Live window-level `SCStream` capturing a macOS phone window (`iPhone Mirroring`
/// or `Simulator.app`) straight to GPU-backed 420f `CVPixelBuffer`s.
struct WindowCapture {
    stream: SCStream,
    window_id: u32,
    pixels: (u32, u32),
    source_rect: (f64, f64, f64, f64),
    fps: i32,
    /// Set to `true` only after the main thread verifies generation/wants and
    /// stops any previous transport, so a replacement capture never publishes
    /// frames before registration or after unsubscribe.
    installed: Arc<AtomicBool>,
    broken: Arc<AtomicBool>,
    stopped: AtomicBool,
    latest: Arc<LatestPhoneFrame>,
}

impl WindowCapture {
    fn start(
        window_id: u32,
        pixels: (u32, u32),
        source_rect: (f64, f64, f64, f64),
        fps: i32,
        latest: Arc<LatestPhoneFrame>,
        expected_epoch: u64,
        on_frame: impl Fn() + Send + Sync + 'static,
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

        let installed = Arc::new(AtomicBool::new(false));
        let broken = Arc::new(AtomicBool::new(false));
        let broken_flag = broken.clone();
        let delegate =
            screencapturekit::stream::delegate_trait::StreamCallbacks::new().on_stop(move |err| {
                if let Some(err) = err {
                    log::warn!("phone window stream {window_id} stopped with error: {err}");
                } else {
                    log::debug!("phone window stream {window_id} stopped");
                }
                broken_flag.store(true, Ordering::Relaxed);
            });

        let config = window_stream_config(pixels, source_rect, fps);
        let mut stream = SCStream::new_with_delegate(&filter, &config, delegate)
            .map_err(|e| format!("SCStream creation failed: {e}"))?;

        let installed_out = installed.clone();
        let broken_out = broken.clone();
        let latest_out = latest.clone();
        stream
            .add_output_handler(
                move |sample: CMSampleBuffer, kind: SCStreamOutputType| {
                    if !installed_out.load(Ordering::Acquire)
                        || broken_out.load(Ordering::Acquire)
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
                    if latest_out.store_pb_if_active(
                        buffer,
                        &installed_out,
                        &broken_out,
                        expected_epoch,
                    ) {
                        on_frame();
                    }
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
            pixels,
            source_rect,
            fps,
            installed,
            broken,
            stopped: AtomicBool::new(false),
            latest,
        })
    }

    fn is_broken(&self) -> bool {
        self.broken.load(Ordering::Acquire)
    }

    fn stop(&mut self) {
        self.latest.halt(&self.broken);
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
        self.pixels = pixels;
        self.source_rect = source_rect;
        self.fps = fps;
        Ok(())
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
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

fn target_window_pixels(source_rect: (f64, f64, f64, f64), is_viewer: bool) -> (u32, u32) {
    let src_w = source_rect.2.max(2.0);
    let src_h = source_rect.3.max(2.0);
    let (scale, max_dim) = if is_viewer {
        (2.0, 1680.0)
    } else {
        (1.0, 480.0)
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
    match info.platform {
        PhonePlatform::IphoneMirroring => match ios_mirroring::stream_window() {
            Some((wid, rect)) => StreamWindow::Unique(wid, rect),
            None => StreamWindow::NotFound,
        },
        PhonePlatform::IosSimulator => {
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
                // Any failure for an iOS Simulator (missing booted UDID,
                // missing/renamed window, ambiguity, or simctl error) must
                // tear down an active SCStream and fall back to UDID capture.
                Err(err) => StreamWindow::Invalid(format!("{err:?}")),
            }
        }
        _ => StreamWindow::NotFound,
    }
}

/// Refit a live window capture to the phone window's current rect for the
/// Viewer (60 FPS) or Peek (10 FPS). Blocking: off the main thread. `seq`
/// counts the refits asked for; one overtaken by a later ask (the user
/// toggling Viewer and Peek quickly) is dropped, so the last ask wins.
fn reconfigure_for(
    info: &PhoneInfo,
    cap: &Mutex<WindowCapture>,
    is_viewer: bool,
    seq: &AtomicU64,
    mine: u64,
) {
    match lookup_stream_window(info) {
        StreamWindow::Unique(wid, source_rect) => {
            let target_px = target_window_pixels(source_rect, is_viewer);
            let fps = if is_viewer { 60 } else { 10 };
            let mut guard = cap.lock().unwrap_or_else(|e| {
                log::warn!(
                    "phone stream {}: window capture lock poisoned during refit",
                    info.id
                );
                e.into_inner()
            });
            if seq.load(Ordering::SeqCst) == mine && !guard.is_broken() {
                if guard.window_id == wid {
                    if let Err(err) = guard.reconfigure(target_px, source_rect, fps) {
                        log::warn!(
                            "phone stream {}: live SCStream reconfigure failed ({err}); stopping stream to recover",
                            info.id
                        );
                        guard.stop();
                    }
                } else {
                    guard.stop();
                }
            }
        }
        StreamWindow::Invalid(reason) => {
            // Stop the live SCStream immediately only if this refit is still
            // the latest one (a superseded check must not stop a newer refit).
            let mut guard = cap.lock().unwrap_or_else(|e| {
                log::warn!(
                    "phone stream {}: window capture lock poisoned on invalid lookup",
                    info.id
                );
                e.into_inner()
            });
            if seq.load(Ordering::SeqCst) == mine {
                log::warn!(
                    "phone stream {}: window lookup became invalid during refit ({reason}); stopping SCStream",
                    info.id
                );
                guard.stop();
            }
        }
        StreamWindow::NotFound => {}
    }
}

thread_local! {
    static GLOBAL: RefCell<Option<WeakEntity<PhoneStreams>>> = const { RefCell::new(None) };
}

pub fn set_global(streams: &Entity<PhoneStreams>) {
    GLOBAL.with(|slot| *slot.borrow_mut() = Some(streams.downgrade()));
}

pub fn global() -> Option<Entity<PhoneStreams>> {
    GLOBAL.with(|slot| slot.borrow().as_ref().and_then(WeakEntity::upgrade))
}

const CMIO_VIEWER_FPS: u32 = 60;
const CMIO_PEEK_FPS: u32 = 15;

const fn cmio_fps(is_viewer: bool) -> u32 {
    if is_viewer {
        CMIO_VIEWER_FPS
    } else {
        CMIO_PEEK_FPS
    }
}

fn is_local_ios_usb(info: &PhoneInfo) -> bool {
    info.platform == PhonePlatform::IosUsb
        && !super::is_test_phone(&info.id)
        && parse_remote_ios_serial(&info.serial).is_none()
}

struct CmioCapture {
    udid: String,
    inner: IosUsbCapture,
    fps: u32,
}

impl CmioCapture {
    fn is_broken(&self) -> bool {
        self.inner.is_broken()
    }

    fn broken_reason(&self) -> Option<String> {
        self.inner.broken_reason()
    }

    fn ensure_fps(&mut self, fps: u32) {
        if self.fps != fps && !self.inner.is_broken() {
            match self.inner.set_fps(fps) {
                Ok(()) => self.fps = fps,
                Err(err) => {
                    log::warn!(
                        "phone stream {}: CoreMediaIO set_fps({fps}) failed: {err}",
                        self.udid
                    );
                }
            }
        }
    }

    fn stop(&mut self) {
        self.inner.stop();
    }
}

/// Emitted whenever a connected phone produces a new `CVPixelBuffer` frame.
#[derive(Clone, Debug)]
pub struct PhoneFrame(pub PhoneId);

struct ActiveTransport {
    /// Stop signal shared with any background thread (MJPEG or SCStream owner).
    stop: Arc<AtomicBool>,
    /// True once a real-time push stream (`SCStream`, `CMIO`, `scrcpy`, or `MJPEG`) is delivering frames.
    push_active: Arc<AtomicBool>,
    /// Live `SCStream` handle when streaming a macOS window directly.
    window_capture: Option<Arc<Mutex<WindowCapture>>>,
    /// Shared broken/stopped flag and frame slot of `window_capture`, halted
    /// synchronously under `latest.buffer` on `stop_now()` so no already-running
    /// callback can publish a frame after `stop_now()` returns.
    window_broken: Option<(Arc<AtomicBool>, Arc<LatestPhoneFrame>)>,
    /// Live CoreMediaIO / AVFoundation 60 FPS capture for a local USB iPhone.
    ios_capture: Option<Arc<Mutex<CmioCapture>>>,
    /// Shared halted flag and frame slot of `ios_capture`, halted synchronously
    /// under `latest.buffer` on `stop_now()`.
    ios_capture_halted: Option<(Arc<AtomicBool>, Arc<LatestPhoneFrame>)>,
    /// Live scrcpy session when streaming an Android phone.
    scrcpy: Option<scrcpy::Session>,
    /// Phone id owning `scrcpy`, so teardown drains queued Viewer lifts first.
    scrcpy_phone: Option<PhoneId>,
    /// Live MJPEG pipeline when streaming an iOS device over WDA port 9100.
    mjpeg: Option<MjpegState>,
}

const MJPEG_RECYCLE_CAP: usize = 3;
const MJPEG_MAX_RECYCLE_BYTES: usize = 2 * 1024 * 1024;
const MJPEG_MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;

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

/// The dynamic decode cap, latest-frame slot, last error, and liveness of a WDA MJPEG pipeline.
struct MjpegState {
    max_dim: Arc<AtomicU32>,
    /// Set by the decode thread's drop guard on any exit, panics included.
    ended: Arc<AtomicBool>,
    latest_jpeg: Arc<LatestJpeg>,
    stop_notify: Arc<Notify>,
    last_error: Arc<Mutex<Option<String>>>,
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

impl ActiveTransport {
    fn stop_now(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.push_active.store(false, Ordering::Relaxed);
        if let Some((broken, latest)) = self.window_broken.take() {
            latest.halt(&broken);
        }
        if let Some(cap) = self.window_capture.take() {
            // Stop and drop `SCStream` off the main thread so `stop_capture`
            // never blocks UI and halts immediately even if an in-flight refit
            // still holds a clone of `cap`.
            std::thread::spawn(move || {
                let mut guard = cap.lock().unwrap_or_else(|e| {
                    log::warn!("phone stream: window capture lock poisoned on stop");
                    e.into_inner()
                });
                guard.stop();
                drop(guard);
                drop(cap);
            });
        }
        if let Some((halted, latest)) = self.ios_capture_halted.take() {
            latest.halt(&halted);
        }
        if let Some(cap) = self.ios_capture.take() {
            // Stop and drop `IosUsbCapture` off the main thread so draining
            // AVFoundation's capture queue never blocks GPUI.
            std::thread::spawn(move || {
                let mut guard = cap.lock().unwrap_or_else(|e| {
                    log::warn!("phone stream: CoreMediaIO capture lock poisoned on stop");
                    e.into_inner()
                });
                guard.stop();
                drop(guard);
                drop(cap);
            });
        }
        if let Some(mjpeg) = self.mjpeg.take() {
            mjpeg.stop_notify.notify_one();
            mjpeg.latest_jpeg.close();
        }
        if let Some(session) = self.scrcpy.take() {
            // Teardown waits on adb: never on the main thread. Hand off via the
            // phone's FIFO input queue so any already-queued Viewer PointerUp
            // writes to scrcpy before the session closes.
            if let Some(phone_id) = self.scrcpy_phone.take() {
                super::enqueue_viewer_job(&phone_id, move || {
                    std::thread::spawn(move || drop(session));
                });
            } else {
                std::thread::spawn(move || drop(session));
            }
        }
    }
}

struct PhoneEntry {
    info: PhoneInfo,
    /// Subscribers (`"peek"`, `"viewer"`, `"card"`) mapped to desired interval ms.
    wants: HashMap<&'static str, u64>,
    latest: Arc<LatestPhoneFrame>,
    transport: Option<ActiveTransport>,
    /// User-visible reason when a local USB iPhone cannot run on 60 FPS CoreMediaIO.
    notice: Option<PhoneStreamNotice>,
    running: bool,
    generation: u64,
    /// Bumped whenever `available` transitions `false -> true` or on manual
    /// retry so the active supervisor clears CMIO/MJPEG/scrcpy retry backoff.
    recovery_seq: u64,
    /// Live refits asked for ([`reconfigure_for`] / [`CmioCapture::ensure_fps`]).
    refits: Arc<AtomicU64>,
}

impl PhoneEntry {
    /// Refit the window capture for the Viewer or Peek off the main thread.
    fn refit(&self, cap: Arc<Mutex<WindowCapture>>, is_viewer: bool) {
        let mine = self.refits.fetch_add(1, Ordering::SeqCst) + 1;
        let seq = self.refits.clone();
        let info = self.info.clone();
        std::thread::spawn(move || reconfigure_for(&info, &cap, is_viewer, &seq, mine));
    }

    /// Update a live CoreMediaIO capture's target frame rate (60 FPS Viewer /
    /// 15 FPS Peek) off the main thread without tearing down the session.
    fn update_cmio_fps(&self, cap: Arc<Mutex<CmioCapture>>, is_viewer: bool) {
        let mine = self.refits.fetch_add(1, Ordering::SeqCst) + 1;
        let seq = self.refits.clone();
        let fps = cmio_fps(is_viewer);
        let id = self.info.id.clone();
        std::thread::spawn(move || {
            let mut guard = cap.lock().unwrap_or_else(|e| {
                log::warn!("phone stream {id}: CoreMediaIO lock poisoned during FPS update");
                e.into_inner()
            });
            if seq.load(Ordering::SeqCst) == mine {
                guard.ensure_fps(fps);
            }
        });
    }

    /// Apply a Peek <-> Viewer transition in place on any active push
    /// transport (`WindowCapture`, `IosUsbCapture`, or WDA MJPEG) without
    /// tearing down or reconnecting the underlying stream.
    fn sync_surface_mode(&self, is_viewer: bool) {
        let Some(transport) = self.transport.as_ref() else {
            return;
        };
        if let Some(cap) = transport.window_capture.clone() {
            self.refit(cap, is_viewer);
        }
        if let Some(cap) = transport.ios_capture.clone() {
            self.update_cmio_fps(cap, is_viewer);
        }
        if let Some(mjpeg) = transport.mjpeg.as_ref() {
            mjpeg
                .max_dim
                .store(mjpeg_max_dim(is_viewer), Ordering::Relaxed);
        }
    }
}

pub struct PhoneStreams {
    entries: HashMap<PhoneId, PhoneEntry>,
    wake_tx: Option<mpsc::UnboundedSender<PhoneId>>,
    /// Monotonic supervisor identity across entry removals and recreations.
    next_generation: u64,
}

impl EventEmitter<PhoneFrame> for PhoneStreams {}

impl PhoneStreams {
    pub fn new() -> Self {
        Self {
            entries: HashMap::new(),
            wake_tx: None,
            next_generation: 1,
        }
    }

    fn alloc_generation(counter: &mut u64) -> u64 {
        let g = *counter;
        *counter = counter.wrapping_add(1).max(1);
        g
    }

    fn ensure_wake_pump(&mut self, cx: &mut Context<Self>) -> mpsc::UnboundedSender<PhoneId> {
        if let Some(tx) = &self.wake_tx {
            return tx.clone();
        }
        let (tx, mut rx) = mpsc::unbounded::<PhoneId>();
        self.wake_tx = Some(tx.clone());
        cx.spawn(async move |this, cx| {
            while let Some(id) = rx.next().await {
                if this
                    .update(cx, |streams, cx| {
                        if let Some(entry) = streams.entries.get(&id) {
                            entry.latest.wake_pending.store(false, Ordering::Release);
                        }
                        cx.emit(PhoneFrame(id));
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        tx
    }

    /// Whether Peek, the Viewer or the Help Card shows phone `id`.
    pub fn wanted(&self, id: &str) -> bool {
        self.entries.get(id).is_some_and(|e| !e.wants.is_empty())
    }

    pub fn frame(&self, id: &str) -> Option<CVPixelBuffer> {
        self.entries.get(id).and_then(|e| e.latest.get())
    }

    /// Active capture degradation notice for `id`, when a local USB iPhone
    /// cannot use 60 FPS CoreMediaIO capture.
    pub fn stream_notice(&self, id: &str) -> Option<&PhoneStreamNotice> {
        self.entries.get(id).and_then(|e| e.notice.as_ref())
    }

    /// True while a real-time push stream (`SCStream` 60 FPS or WDA MJPEG) is
    /// actively delivering frames for `id`, so Viewer actions don't need to
    /// block on a synchronous PNG roundtrip.
    pub fn has_live_stream(&self, id: &str) -> bool {
        self.entries.get(id).is_some_and(|e| {
            e.transport
                .as_ref()
                .is_some_and(|t| t.push_active.load(Ordering::Relaxed))
        })
    }

    /// Each phone stream for `debugPhones`: how frames arrive, whether a
    /// push stream is live, and the frames shown so far.
    pub fn debug(&self) -> serde_json::Value {
        let map: serde_json::Map<String, serde_json::Value> = self
            .entries
            .iter()
            .map(|(id, e)| {
                let transport = e.transport.as_ref().map(|t| {
                    if t.scrcpy.is_some() {
                        "scrcpy"
                    } else if t.window_capture.is_some() {
                        "window"
                    } else if t.ios_capture.is_some() {
                        "cmio"
                    } else {
                        "mjpeg"
                    }
                });
                let live = e
                    .transport
                    .as_ref()
                    .is_some_and(|t| t.push_active.load(Ordering::Relaxed));
                let fallback_transport = if !e.running {
                    "none"
                } else if e.info.platform == PhonePlatform::IosUsb && !super::is_test_phone(id) {
                    "unavailable"
                } else {
                    "poll"
                };
                let value = serde_json::json!({
                    "transport": transport.unwrap_or(fallback_transport),
                    "live": live,
                    "frames": e.latest.count(),
                    "wants": e.wants.keys().copied().collect::<Vec<_>>(),
                    "notice": e.notice.as_ref().map(PhoneStreamNotice::code),
                });
                (id.clone(), value)
            })
            .collect();
        serde_json::Value::Object(map)
    }

    /// Store an already-decoded pixel buffer into the live UI frame cache
    /// synchronously on the main thread, so callers that already verified the
    /// phone's `attachment_id` cannot race an async PNG decode against a
    /// detach and reattach.
    pub fn push_pixel_buffer(&mut self, id: PhoneId, pb: SendPixelBuffer, cx: &mut Context<Self>) {
        let tx = self.ensure_wake_pump(cx);
        let latest = self
            .entries
            .entry(id.clone())
            .or_insert_with(|| PhoneEntry {
                info: PhoneInfo {
                    id: id.clone(),
                    platform: PhonePlatform::Android,
                    route: agent_screen_model::phone::PhoneRoute::Adb,
                    name: id.clone(),
                    serial: String::new(),
                    os_version: None,
                    screen_size: (390, 844),
                    available: true,
                    status_note: None,
                    is_physical: true,
                },
                wants: HashMap::new(),
                latest: Arc::new(LatestPhoneFrame::new()),
                transport: None,
                notice: None,
                running: false,
                generation: 0,
                recovery_seq: 0,
                refits: Arc::default(),
            })
            .latest
            .clone();
        let expected_epoch = latest.epoch();
        if latest.store_pb(pb.0, expected_epoch)
            && latest
                .wake_pending
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            && let Err(err) = tx.unbounded_send(id.clone())
        {
            latest.wake_pending.store(false, Ordering::Release);
            log::warn!("phone stream {id}: wake channel send failed in push_pixel_buffer: {err}");
        }
    }

    /// Push a freshly captured PNG (e.g. from an agent tool call) into the
    /// live UI frame cache immediately, off the main thread.
    pub fn push_png(&mut self, id: PhoneId, png: Vec<u8>, cx: &mut Context<Self>) {
        let tx = self.ensure_wake_pump(cx);
        let latest = self
            .entries
            .entry(id.clone())
            .or_insert_with(|| PhoneEntry {
                info: PhoneInfo {
                    id: id.clone(),
                    platform: PhonePlatform::Android,
                    route: agent_screen_model::phone::PhoneRoute::Adb,
                    name: id.clone(),
                    serial: String::new(),
                    os_version: None,
                    screen_size: (390, 844),
                    available: true,
                    status_note: None,
                    is_physical: true,
                },
                wants: HashMap::new(),
                latest: Arc::new(LatestPhoneFrame::new()),
                transport: None,
                notice: None,
                running: false,
                generation: 0,
                recovery_seq: 0,
                refits: Arc::default(),
            })
            .latest
            .clone();
        let sink = FrameSink {
            expected_epoch: latest.epoch(),
            latest,
            wake_tx: tx,
            phone_id: id,
        };

        cx.background_executor()
            .spawn(async move {
                match frame::decode_to_pixel_buffer(&png, Some(1080)) {
                    Ok((pb, _, _)) => {
                        sink.publish(pb);
                    }
                    Err(err) => {
                        log::warn!(
                            "phone stream {}: failed to decode pushed PNG: {err}",
                            sink.phone_id
                        );
                    }
                }
            })
            .detach();
    }

    /// Subscribe or unsubscribe `who` for live streaming of `info`.
    /// `interval_ms == 0` unsubscribes `who`.
    pub fn want(
        &mut self,
        info: PhoneInfo,
        who: &'static str,
        interval_ms: u64,
        cx: &mut Context<Self>,
    ) {
        let tx = self.ensure_wake_pump(cx);
        let id = info.id.clone();
        let entry = self
            .entries
            .entry(id.clone())
            .or_insert_with(|| PhoneEntry {
                info: info.clone(),
                wants: HashMap::new(),
                latest: Arc::new(LatestPhoneFrame::new()),
                transport: None,
                notice: None,
                running: false,
                generation: 0,
                recovery_seq: 0,
                refits: Arc::default(),
            });
        let was_viewer = entry.wants.contains_key("viewer");
        entry.info = info;
        if interval_ms > 0 {
            entry.wants.insert(who, interval_ms);
        } else {
            entry.wants.remove(who);
        }
        if entry.wants.is_empty() {
            entry.generation = Self::alloc_generation(&mut self.next_generation);
            entry.running = false;
            entry.notice = None;
            if let Some(mut t) = entry.transport.take() {
                t.stop_now();
            }
            return;
        }
        let is_viewer = entry.wants.contains_key("viewer");
        if is_local_ios_usb(&entry.info) {
            ios_capture::prepare_cmio();
            if is_viewer && ios_capture::camera_auth_status() == CameraAuth::NotDetermined {
                ios_capture::request_camera_access_once();
            }
        }
        // If a live push stream is already running and viewer state changed
        // (e.g. Peek <-> Viewer), update WindowCapture / CoreMediaIO FPS /
        // MJPEG max_dim in place in 0 ms without tearing down the stream.
        if entry.running && was_viewer != is_viewer {
            entry.sync_surface_mode(is_viewer);
        }

        if !entry.running {
            entry.running = true;
            let generation = Self::alloc_generation(&mut self.next_generation);
            entry.generation = generation;
            self.start_stream_supervisor(id, generation, tx, cx);
        }
    }

    pub fn stop_subscriber(&mut self, who: &'static str) {
        self.keep_subscriber(who, &[]);
    }

    /// Unsubscribe `who` from every phone but `keep`, leaving the streams
    /// of the kept phones running: Peek after it swapped which entry of
    /// one iPhone it shows (#378).
    pub fn keep_subscriber(&mut self, who: &'static str, keep: &[PhoneId]) {
        let next_gen = &mut self.next_generation;
        for (id, entry) in self.entries.iter_mut() {
            if keep.contains(id) || !entry.wants.contains_key(who) {
                continue;
            }
            let was_viewer = entry.wants.contains_key("viewer");
            entry.wants.remove(who);
            if entry.wants.is_empty() {
                entry.generation = Self::alloc_generation(next_gen);
                entry.running = false;
                entry.notice = None;
                if let Some(mut t) = entry.transport.take() {
                    t.stop_now();
                }
            } else if was_viewer && !entry.wants.contains_key("viewer") {
                entry.sync_surface_mode(false);
            }
        }
    }

    /// Apply a fresh discovery `PhoneInfo` to an existing stream entry.
    /// Returns `true` when the phone transitioned `available: true -> false`
    /// and its cached frame was cleared (so callers emit [`PhoneFrame`]).
    fn apply_info_update(&mut self, info: &PhoneInfo) -> bool {
        if let Some(entry) = self.entries.get_mut(&info.id) {
            let became_unavailable = entry.info.available && !info.available;
            let became_available = !entry.info.available && info.available;
            entry.info = info.clone();
            if became_available {
                entry.recovery_seq = entry.recovery_seq.wrapping_add(1);
            }
            if became_unavailable {
                entry.latest.clear();
                entry.notice = None;
                if let Some(mut t) = entry.transport.take() {
                    t.stop_now();
                }
                return true;
            }
        }
        false
    }

    /// A fresh discovery's view of `info`'s phone, for a stream already
    /// running: a phone that was in Setup needed starts its picture once
    /// it answers, while the Viewer stays open on it. When a phone drops back
    /// to unavailable, clear any frozen frame, bump its epoch, stop its
    /// transport, and emit [`PhoneFrame`] so Viewer and Peek immediately clear
    /// stale frames.
    pub fn update_info(&mut self, info: &PhoneInfo, cx: &mut Context<Self>) {
        if self.apply_info_update(info) {
            cx.emit(PhoneFrame(info.id.clone()));
            cx.notify();
        }
    }

    /// Tear down any active transport and bump generation + `recovery_seq` for
    /// `id` while preserving all existing subscribers (`wants`). Returns the
    /// new supervisor generation if any subscriber is active.
    fn prepare_retry(&mut self, id: &str) -> Option<u64> {
        let entry = self.entries.get_mut(id)?;
        if let Some(mut t) = entry.transport.take() {
            t.stop_now();
        }
        entry.notice = None;
        entry.recovery_seq = entry.recovery_seq.wrapping_add(1);
        let generation = Self::alloc_generation(&mut self.next_generation);
        entry.generation = generation;
        if entry.wants.is_empty() {
            entry.running = false;
            None
        } else {
            entry.running = true;
            Some(generation)
        }
    }

    /// Restart streaming for `id` with cleared retry backoff without dropping
    /// active subscribers (`"viewer"`, `"peek"`, `"card"`).
    pub fn retry(&mut self, id: &PhoneId, cx: &mut Context<Self>) {
        if let Some(generation) = self.prepare_retry(id) {
            let tx = self.ensure_wake_pump(cx);
            self.start_stream_supervisor(id.clone(), generation, tx, cx);
        }
    }

    pub fn drop_phone(&mut self, id: &str) {
        if let Some(mut entry) = self.entries.remove(id) {
            entry.generation = entry.generation.wrapping_add(1);
            if let Some(mut t) = entry.transport.take() {
                t.stop_now();
            }
        }
    }

    fn start_stream_supervisor(
        &self,
        id: PhoneId,
        generation: u64,
        wake_tx: mpsc::UnboundedSender<PhoneId>,
        cx: &mut Context<Self>,
    ) {
        struct MjpegSnapshot {
            max_dim: u32,
            ended: bool,
            last_error: Arc<Mutex<Option<String>>>,
        }

        struct SupervisorSnapshot {
            info: PhoneInfo,
            latest: Arc<LatestPhoneFrame>,
            expected_epoch: u64,
            recovery_seq: u64,
            is_viewer: bool,
            min_ms: u64,
            has_transport: bool,
            window_cap: Option<Arc<Mutex<WindowCapture>>>,
            ios_cap: Option<Arc<Mutex<CmioCapture>>>,
            push_active: bool,
            scrcpy_ended: bool,
            mjpeg: Option<MjpegSnapshot>,
        }

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum InstallStatus {
            Installed,
            Unavailable,
            Gone,
        }

        #[derive(Clone, Copy)]
        enum MjpegWaitState {
            Waiting,
            Ready,
            Ended,
            Gone,
        }

        cx.spawn(async move |this, cx| {
            let mut cmio_failed_at: Option<Instant> = None;
            let mut mjpeg_failed_at: Option<Instant> = None;
            let mut scrcpy_failed_at: Option<Instant> = None;
            let mut seen_recovery_seq: Option<u64> = None;
            let mut was_unavailable = false;
            let mut last_logged_camera_auth: Option<CameraAuth> = None;
            let mut in_poll_fallback = false;
            loop {
                let snapshot = this
                    .read_with(cx, |streams, _| {
                        let entry = streams.entries.get(&id)?;
                        if entry.generation != generation || entry.wants.is_empty() {
                            return None;
                        }
                        let is_viewer = entry.wants.contains_key("viewer");
                        let min_ms = entry.wants.values().copied().min().unwrap_or(500);
                        let has_transport = entry.transport.is_some();
                        let window_cap = (entry.info.available
                            && matches!(
                                entry.info.platform,
                                PhonePlatform::IphoneMirroring | PhonePlatform::IosSimulator
                            ))
                        .then(|| {
                            entry
                                .transport
                                .as_ref()
                                .and_then(|t| t.window_capture.clone())
                        })
                        .flatten();
                        let ios_cap = (entry.info.available && is_local_ios_usb(&entry.info))
                            .then(|| {
                                entry
                                    .transport
                                    .as_ref()
                                    .and_then(|t| t.ios_capture.clone())
                            })
                            .flatten();
                        let push_active = entry
                            .transport
                            .as_ref()
                            .is_some_and(|t| t.push_active.load(Ordering::Relaxed));
                        let scrcpy_ended = entry
                            .transport
                            .as_ref()
                            .and_then(|t| t.scrcpy.as_ref())
                            .is_some_and(scrcpy::Session::ended);
                        let mjpeg = entry
                            .transport
                            .as_ref()
                            .and_then(|t| t.mjpeg.as_ref())
                            .map(|m| MjpegSnapshot {
                                max_dim: m.max_dim.load(Ordering::Relaxed),
                                ended: m.ended.load(Ordering::Relaxed),
                                last_error: m.last_error.clone(),
                            });
                        Some(SupervisorSnapshot {
                            info: entry.info.clone(),
                            expected_epoch: entry.latest.epoch(),
                            latest: entry.latest.clone(),
                            recovery_seq: entry.recovery_seq,
                            is_viewer,
                            min_ms,
                            has_transport,
                            window_cap,
                            ios_cap,
                            push_active,
                            scrcpy_ended,
                            mjpeg,
                        })
                    })
                    .ok()
                    .flatten();

                let Some(SupervisorSnapshot {
                    info,
                    latest,
                    expected_epoch,
                    recovery_seq,
                    is_viewer,
                    min_ms,
                    mut has_transport,
                    window_cap,
                    ios_cap,
                    mut push_active,
                    scrcpy_ended,
                    mut mjpeg,
                }) = snapshot
                else {
                    break;
                };

                if seen_recovery_seq.is_some_and(|prev| prev != recovery_seq) {
                    cmio_failed_at = None;
                    mjpeg_failed_at = None;
                    scrcpy_failed_at = None;
                    last_logged_camera_auth = None;
                    in_poll_fallback = false;
                }
                seen_recovery_seq = Some(recovery_seq);

                if !info.available {
                    was_unavailable = true;
                    in_poll_fallback = false;
                    cx.background_executor()
                        .timer(Duration::from_millis(500))
                        .await;
                    continue;
                }

                if was_unavailable {
                    was_unavailable = false;
                    cmio_failed_at = None;
                    mjpeg_failed_at = None;
                    scrcpy_failed_at = None;
                    last_logged_camera_auth = None;
                    in_poll_fallback = false;
                }

                // 1) Native zero-copy 60 FPS SCStream for iPhone Mirroring & iOS Simulator.
                if matches!(
                    info.platform,
                    PhonePlatform::IphoneMirroring | PhonePlatform::IosSimulator
                ) {
                    // The capture's lock and the window lookup wait on
                    // ScreenCaptureKit and WindowServer: never on the main
                    // thread, where they stalled the UI every 800 ms.
                    let (action, reconfig_target, stop_reason) = match window_cap.clone() {
                        None => (WindowCapAction::Start, None, None),
                        Some(cap) => {
                            let info_bg = info.clone();
                            cx.background_executor()
                                .spawn(async move {
                                    let (broken, current_wid, current_rect) = cap
                                        .lock()
                                        .map(|c| (c.is_broken(), c.window_id, c.source_rect))
                                        .unwrap_or_else(|e| {
                                            log::warn!(
                                                "phone stream {}: window capture lock poisoned",
                                                info_bg.id
                                            );
                                            let c = e.into_inner();
                                            (c.is_broken(), c.window_id, c.source_rect)
                                        });
                                    let lookup = lookup_stream_window(&info_bg);
                                    let action = window_cap_action(
                                        broken,
                                        current_wid,
                                        current_rect,
                                        &lookup,
                                    );
                                    let stop_reason = match &lookup {
                                        StreamWindow::Invalid(why) => Some(why.clone()),
                                        StreamWindow::NotFound if broken => {
                                            Some("window disappeared after SCStream broke".into())
                                        }
                                        _ => None,
                                    };
                                    let target = match lookup {
                                        StreamWindow::Unique(wid, rect) => Some((wid, rect)),
                                        _ => None,
                                    };
                                    (action, target, stop_reason)
                                })
                                .await
                        }
                    };

                    match action {
                        WindowCapAction::StopAndPoll => {
                            // Lookup became ambiguous (or the stream broke and
                            // the window vanished): tear down the SCStream and
                            // fall through to UDID-based polling immediately.
                            log::warn!(
                                "phone stream {}: stopping SCStream and falling back to polling ({})",
                                info.id,
                                stop_reason.as_deref().unwrap_or("window lookup invalid")
                            );
                            teardown_transport(&this, &id, generation, cx);
                            has_transport = false;
                            push_active = false;
                        }
                        WindowCapAction::Reconfigure => {
                            let mut reconfigured = false;
                            if let (Some(cap), Some((wid, source_rect))) =
                                (window_cap, reconfig_target)
                            {
                                let target_px = target_window_pixels(source_rect, is_viewer);
                                let fps = if is_viewer { 60 } else { 10 };
                                let phone_id = id.clone();
                                reconfigured = cx
                                    .background_executor()
                                    .spawn(async move {
                                        let mut guard = cap.lock().unwrap_or_else(|e| {
                                            log::warn!(
                                                "phone stream {phone_id}: window capture lock poisoned during reconfigure"
                                            );
                                            e.into_inner()
                                        });
                                        if !guard.is_broken() && guard.window_id == wid {
                                            match guard.reconfigure(target_px, source_rect, fps) {
                                                Ok(()) => true,
                                                Err(err) => {
                                                    log::warn!(
                                                        "phone stream {phone_id}: SCStream reconfigure failed ({err}); tearing down to restart"
                                                    );
                                                    false
                                                }
                                            }
                                        } else {
                                            false
                                        }
                                    })
                                    .await;
                            }
                            if reconfigured {
                                cx.background_executor()
                                    .timer(Duration::from_millis(800))
                                    .await;
                                continue;
                            }
                            teardown_transport(&this, &id, generation, cx);
                            has_transport = false;
                            push_active = false;
                        }
                        WindowCapAction::Start => {
                            let info_bg = info.clone();
                            let latest_bg = latest.clone();
                            let tx_bg = wake_tx.clone();
                            let id_bg = id.clone();
                            let started = cx
                                .background_executor()
                                .spawn(async move {
                                    let (wid, source_rect) = match lookup_stream_window(&info_bg) {
                                        StreamWindow::Unique(wid, rect) => (wid, rect),
                                        StreamWindow::Invalid(why) => {
                                            return Err(format!(
                                                "phone window lookup unavailable or ambiguous ({why})"
                                            ));
                                        }
                                        StreamWindow::NotFound => {
                                            return Err("phone window not found".to_string());
                                        }
                                    };
                                    let target_px = target_window_pixels(source_rect, is_viewer);
                                    let fps = if is_viewer { 60 } else { 10 };
                                    let latest_cb = latest_bg.clone();
                                    WindowCapture::start(
                                        wid,
                                        target_px,
                                        source_rect,
                                        fps,
                                        latest_bg,
                                        expected_epoch,
                                        move || {
                                            if latest_cb
                                                .wake_pending
                                                .compare_exchange(
                                                    false,
                                                    true,
                                                    Ordering::AcqRel,
                                                    Ordering::Relaxed,
                                                )
                                                .is_ok()
                                                && let Err(err) =
                                                    tx_bg.unbounded_send(id_bg.clone())
                                            {
                                                latest_cb
                                                    .wake_pending
                                                    .store(false, Ordering::Release);
                                                if let Some(suppressed) = WARN_WAKE_CLOSED
                                                    .should_log(STREAM_WARN_INTERVAL)
                                                {
                                                    log::warn!(
                                                        "phone stream {id_bg}: window wake channel send failed ({err}, suppressed={suppressed})"
                                                    );
                                                }
                                            }
                                        },
                                    )
                                })
                                .await;

                            match started {
                                Ok(cap) => {
                                    // A rejected capture must not drop on the main
                                    // thread: `SCStream::stop_capture` blocks. It
                                    // stays in `slot` until installed, and any
                                    // leftover (also when the update never ran) is
                                    // dropped on a background thread.
                                    let slot = Arc::new(Mutex::new(Some(cap)));
                                    let slot_in = slot.clone();
                                    let status = this
                                        .update(cx, |streams, _| {
                                            let Some(entry) = streams.entries.get_mut(&id) else {
                                                return InstallStatus::Gone;
                                            };
                                            if entry.generation != generation
                                                || entry.wants.is_empty()
                                            {
                                                return InstallStatus::Gone;
                                            }
                                            if !entry.info.available
                                                || entry.latest.epoch() != expected_epoch
                                            {
                                                return InstallStatus::Unavailable;
                                            }
                                            let Some(cap) = slot_in
                                                .lock()
                                                .unwrap_or_else(|e| e.into_inner())
                                                .take()
                                            else {
                                                return InstallStatus::Gone;
                                            };
                                            if let Some(mut old) = entry.transport.take() {
                                                old.stop_now();
                                            }
                                            let installed = cap.installed.clone();
                                            let window_broken =
                                                (cap.broken.clone(), cap.latest.clone());
                                            entry.transport = Some(ActiveTransport {
                                                stop: Arc::new(AtomicBool::new(false)),
                                                push_active: Arc::new(AtomicBool::new(true)),
                                                window_capture: Some(Arc::new(Mutex::new(cap))),
                                                window_broken: Some(window_broken),
                                                ios_capture: None,
                                                ios_capture_halted: None,
                                                scrcpy: None,
                                                scrcpy_phone: None,
                                                mjpeg: None,
                                            });
                                            installed.store(true, Ordering::Release);
                                            InstallStatus::Installed
                                        })
                                        .unwrap_or(InstallStatus::Gone);
                                    let leftover =
                                        slot.lock().unwrap_or_else(|e| e.into_inner()).take();
                                    if let Some(cap) = leftover {
                                        std::thread::spawn(move || drop(cap));
                                    }
                                    match status {
                                        InstallStatus::Gone => break,
                                        InstallStatus::Unavailable => continue,
                                        InstallStatus::Installed => {
                                            in_poll_fallback = false;
                                            cx.background_executor()
                                                .timer(Duration::from_millis(800))
                                                .await;
                                            continue;
                                        }
                                    }
                                }
                                Err(err) => {
                                    if !super::is_test_phone(&info.id)
                                        && let Some(suppressed) =
                                            WARN_WINDOW_START.should_log(STREAM_WARN_INTERVAL)
                                    {
                                        log::warn!(
                                            "phone stream {}: SCStream start failed ({err}); falling back to polling (suppressed={suppressed})",
                                            info.id
                                        );
                                    }
                                    if has_transport {
                                        // Replacing a broken or retargeted SCStream
                                        // failed (e.g. window became ambiguous): drop
                                        // the stale transport and fall back to polling.
                                        teardown_transport(&this, &id, generation, cx);
                                        has_transport = false;
                                        push_active = false;
                                    }
                                }
                            }
                        }
                        WindowCapAction::Healthy => {
                            // SCStream is healthy and pushing frames at 60 FPS!
                            // Just sleep and periodically verify the window hasn't closed/recreated/resized.
                            in_poll_fallback = false;
                            cx.background_executor()
                                .timer(Duration::from_millis(800))
                                .await;
                            continue;
                        }
                    }
                }

                // 2a) Tier 1 native macOS CoreMediaIO / AVFoundation 60 FPS
                //     capture for local USB iPhones (zero WDA screenshot IPC).
                if is_local_ios_usb(&info) {
                    if let Some(cap) = ios_cap.clone() {
                        let target_fps = cmio_fps(is_viewer);
                        let serial_bg = info.serial.clone();
                        let broken_reason = cx
                            .background_executor()
                            .spawn(async move {
                                let mut guard = cap.lock().unwrap_or_else(|e| {
                                    log::warn!(
                                        "phone stream {serial_bg}: CoreMediaIO capture lock poisoned"
                                    );
                                    e.into_inner()
                                });
                                if guard.is_broken() {
                                    Some(guard.broken_reason().unwrap_or_else(|| {
                                        "CoreMediaIO capture session interrupted or disconnected"
                                            .into()
                                    }))
                                } else {
                                    guard.ensure_fps(target_fps);
                                    None
                                }
                            })
                            .await;
                        if broken_reason.is_none() {
                            in_poll_fallback = false;
                            set_stream_notice(&this, &id, generation, None, cx);
                            cx.background_executor()
                                .timer(Duration::from_millis(600))
                                .await;
                            continue;
                        }
                        let reason = broken_reason.unwrap_or_else(|| {
                            "CoreMediaIO capture session broke unexpectedly".into()
                        });
                        log::warn!(
                            "phone stream {}: active CoreMediaIO capture broke ({reason}); falling back to WDA MJPEG",
                            info.serial
                        );
                        set_stream_notice(
                            &this,
                            &id,
                            generation,
                            Some(PhoneStreamNotice::CmioUnavailable(reason)),
                            cx,
                        );
                        cmio_failed_at = Some(Instant::now());
                        teardown_transport(&this, &id, generation, cx);
                        has_transport = false;
                        push_active = false;
                    } else {
                        let auth = ios_capture::camera_auth_status();
                        if auth != CameraAuth::Authorized {
                            if auth == CameraAuth::NotDetermined && is_viewer {
                                ios_capture::request_camera_access_once();
                            }
                            if last_logged_camera_auth != Some(auth) {
                                log::warn!(
                                    "phone stream {}: macOS Camera permission is {}; cannot use 60 FPS CoreMediaIO, falling back to WDA MJPEG",
                                    info.serial,
                                    auth.as_str()
                                );
                                last_logged_camera_auth = Some(auth);
                            }
                            set_stream_notice(
                                &this,
                                &id,
                                generation,
                                cmio_notice_for_auth(auth),
                                cx,
                            );
                        } else {
                            last_logged_camera_auth = None;
                        }
                        // Also promote an active MJPEG stream to 60 FPS CoreMediaIO
                        // once the user grants Camera access (only if CMIO hasn't
                        // already failed/backed off).
                        let can_promote_mjpeg = has_transport
                            && mjpeg.is_some()
                            && auth == CameraAuth::Authorized
                            && cmio_failed_at.is_none();
                        let cmio_backoff_elapsed =
                            cmio_failed_at.is_none_or(|t| t.elapsed() > Duration::from_secs(15));
                        if auth == CameraAuth::Authorized
                            && ((!has_transport && cmio_backoff_elapsed) || can_promote_mjpeg)
                        {
                            let udid = info.serial.clone();
                            let device_name = info.name.clone();
                            let usb_count = ios_usb::connected_usb_count().max(1);
                            let target_fps = cmio_fps(is_viewer);
                            let installed = Arc::new(AtomicBool::new(false));
                            let halted = Arc::new(AtomicBool::new(false));
                            let push_arc = Arc::new(AtomicBool::new(false));
                            let installed_cb = installed.clone();
                            let halted_cb = halted.clone();
                            let push_cb = push_arc.clone();
                            let latest_cb = latest.clone();
                            let wake_cb = wake_tx.clone();
                            let id_cb = id.clone();

                            let started = cx
                                .background_executor()
                                .spawn(async move {
                                    IosUsbCapture::start(
                                        &udid,
                                        &device_name,
                                        usb_count,
                                        target_fps,
                                        move |pb| {
                                            if latest_cb.store_pb_if_active(
                                                pb,
                                                &installed_cb,
                                                &halted_cb,
                                                expected_epoch,
                                            ) {
                                                push_cb.store(true, Ordering::Relaxed);
                                                if latest_cb
                                                    .wake_pending
                                                    .compare_exchange(
                                                        false,
                                                        true,
                                                        Ordering::AcqRel,
                                                        Ordering::Relaxed,
                                                    )
                                                    .is_ok()
                                                    && let Err(err) =
                                                        wake_cb.unbounded_send(id_cb.clone())
                                                {
                                                    latest_cb
                                                        .wake_pending
                                                        .store(false, Ordering::Release);
                                                    if let Some(suppressed) = WARN_WAKE_CLOSED
                                                        .should_log(STREAM_WARN_INTERVAL)
                                                    {
                                                        log::warn!(
                                                            "phone stream {id_cb}: CMIO wake channel send failed ({err}, suppressed={suppressed})"
                                                        );
                                                    }
                                                }
                                            }
                                        },
                                    )
                                })
                                .await;

                            match started {
                                Ok(cap) => {
                                    let before = latest.count();
                                    let cap_arc = Arc::new(Mutex::new(CmioCapture {
                                        udid: info.serial.clone(),
                                        inner: cap,
                                        fps: target_fps,
                                    }));
                                    let slot = Arc::new(Mutex::new(Some(cap_arc.clone())));
                                    let slot_in = slot.clone();
                                    let status = this
                                        .update(cx, |streams, _| {
                                            let Some(entry) = streams.entries.get_mut(&id) else {
                                                return InstallStatus::Gone;
                                            };
                                            if entry.generation != generation
                                                || entry.wants.is_empty()
                                            {
                                                return InstallStatus::Gone;
                                            }
                                            if !entry.info.available
                                                || entry.latest.epoch() != expected_epoch
                                            {
                                                return InstallStatus::Unavailable;
                                            }
                                            let Some(cap) = slot_in
                                                .lock()
                                                .unwrap_or_else(|e| e.into_inner())
                                                .take()
                                            else {
                                                return InstallStatus::Gone;
                                            };
                                            if let Some(mut old) = entry.transport.take() {
                                                old.stop_now();
                                            }
                                            entry.transport = Some(ActiveTransport {
                                                stop: Arc::new(AtomicBool::new(false)),
                                                push_active: push_arc.clone(),
                                                window_capture: None,
                                                window_broken: None,
                                                ios_capture: Some(cap),
                                                ios_capture_halted: Some((
                                                    halted.clone(),
                                                    latest.clone(),
                                                )),
                                                scrcpy: None,
                                                scrcpy_phone: None,
                                                mjpeg: None,
                                            });
                                            installed.store(true, Ordering::Release);
                                            InstallStatus::Installed
                                        })
                                        .unwrap_or(InstallStatus::Gone);
                                    if let Some(leftover) =
                                        slot.lock().unwrap_or_else(|e| e.into_inner()).take()
                                    {
                                        std::thread::spawn(move || {
                                            let mut g = leftover
                                                .lock()
                                                .unwrap_or_else(|e| e.into_inner());
                                            g.stop();
                                            drop(g);
                                            drop(leftover);
                                        });
                                    }
                                    match status {
                                        InstallStatus::Gone => break,
                                        InstallStatus::Unavailable => continue,
                                        InstallStatus::Installed => {}
                                    }

                                    // 2.0s first-frame watchdog: if the iPhone is
                                    // locked, idle, or CoreMediaIO is blocked, fall
                                    // back loudly to Tier 2 WDA MJPEG.
                                    let deadline = Instant::now() + Duration::from_secs(2);
                                    let mut cmio_ready = false;
                                    let mut cmio_gone = false;
                                    let mut cmio_broken_reason: Option<String> = None;
                                    while Instant::now() < deadline {
                                        if latest.count() > before
                                            || push_arc.load(Ordering::Relaxed)
                                        {
                                            cmio_ready = true;
                                            break;
                                        }
                                        let still_ours = this
                                            .read_with(cx, |streams, _| {
                                                streams.entries.get(&id).is_some_and(|e| {
                                                    e.generation == generation
                                                        && !e.wants.is_empty()
                                                        && e.transport.as_ref().is_some_and(|t| {
                                                            Arc::ptr_eq(&t.push_active, &push_arc)
                                                        })
                                                })
                                            })
                                            .unwrap_or(false);
                                        if !still_ours {
                                            cmio_gone = true;
                                            break;
                                        }
                                        let broken_state = cap_arc
                                            .lock()
                                            .map(|g| {
                                                g.is_broken().then(|| {
                                                    g.broken_reason().unwrap_or_else(|| {
                                                        "CoreMediaIO capture interrupted before first frame"
                                                            .into()
                                                    })
                                                })
                                            })
                                            .unwrap_or_else(|_| {
                                                Some("CoreMediaIO capture lock poisoned".into())
                                            });
                                        if let Some(reason) = broken_state {
                                            cmio_broken_reason = Some(reason);
                                            break;
                                        }
                                        cx.background_executor()
                                            .timer(Duration::from_millis(40))
                                            .await;
                                    }
                                    if cmio_gone {
                                        break;
                                    }
                                    if cmio_ready || latest.count() > before {
                                        in_poll_fallback = false;
                                        set_stream_notice(&this, &id, generation, None, cx);
                                        continue;
                                    }
                                    let notice = if let Some(reason) = cmio_broken_reason {
                                        log::warn!(
                                            "phone stream {}: CoreMediaIO capture broke before first frame ({reason}); falling back to WDA MJPEG",
                                            info.serial
                                        );
                                        PhoneStreamNotice::CmioUnavailable(reason)
                                    } else {
                                        log::warn!(
                                            "phone stream {}: CoreMediaIO capture sent no frame within 2s (phone may be locked or idle); falling back to WDA MJPEG",
                                            info.serial
                                        );
                                        PhoneStreamNotice::CmioNoFramesTimeout
                                    };
                                    set_stream_notice(&this, &id, generation, Some(notice), cx);
                                    cmio_failed_at = Some(Instant::now());
                                    teardown_transport(&this, &id, generation, cx);
                                    has_transport = false;
                                    push_active = false;
                                    mjpeg = None;
                                }
                                Err(err) => {
                                    log::warn!(
                                        "phone stream {}: CoreMediaIO capture unavailable ({:?}: {}); falling back to WDA MJPEG",
                                        info.serial,
                                        err.kind,
                                        err.message
                                    );
                                    set_stream_notice(
                                        &this,
                                        &id,
                                        generation,
                                        Some(cmio_notice_for_error(&err)),
                                        cx,
                                    );
                                    cmio_failed_at = Some(Instant::now());
                                }
                            }
                        }
                    }
                }

                // 2b) Tier 2 decoupled async WDA MJPEG stream (port 9100) for
                //     real iOS USB (fallback) and remote TCP iOS devices.
                //     Real iOS devices never fall back to Tier 3 HTTP `/screenshot`
                //     polling (which stalls WDA's main queue).
                if info.platform == PhonePlatform::IosUsb && !super::is_test_phone(&info.id) {
                    let is_local_usb = is_local_ios_usb(&info);
                    let desired_dim = mjpeg_max_dim(is_viewer);
                    let backoff_elapsed =
                        mjpeg_failed_at.is_none_or(|t| t.elapsed() > Duration::from_secs(15));
                    let action = mjpeg_action(
                        mjpeg.as_ref().map(|m| m.max_dim),
                        mjpeg.as_ref().is_some_and(|m| m.ended),
                        desired_dim,
                        backoff_elapsed,
                    );
                    let max_dim = match action {
                        MjpegAction::Keep => None,
                        MjpegAction::CleanupAndBackoff => {
                            let reason = mjpeg
                                .as_ref()
                                .and_then(|m| {
                                    m.last_error
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .clone()
                                })
                                .unwrap_or_else(|| "WDA MJPEG stream closed".to_string());
                            log::warn!(
                                "phone stream {}: WDA MJPEG stream ended ({reason}); backing off 15s (HTTP /screenshot polling disabled)",
                                info.serial
                            );
                            let auth = if is_local_usb {
                                ios_capture::camera_auth_status()
                            } else {
                                CameraAuth::Authorized
                            };
                            set_stream_notice(
                                &this,
                                &id,
                                generation,
                                Some(ios_stream_unavailable_notice(
                                    is_local_usb,
                                    auth,
                                    Some(&reason),
                                )),
                                cx,
                            );
                            mjpeg_failed_at = Some(Instant::now());
                            teardown_transport(&this, &id, generation, cx);
                            has_transport = false;
                            push_active = false;
                            None
                        }
                        MjpegAction::Start { max_dim } => Some(max_dim),
                    };
                    if let Some(max_dim) = max_dim
                        && !has_transport
                    {
                        let udid = info.serial.clone();
                        let stop = Arc::new(AtomicBool::new(false));
                        let push_arc = Arc::new(AtomicBool::new(false));
                        let ended = Arc::new(AtomicBool::new(false));
                        let max_dim_arc = Arc::new(AtomicU32::new(max_dim));
                        let latest_jpeg = Arc::new(LatestJpeg::new());
                        let stop_notify = Arc::new(Notify::new());
                        let last_error = Arc::new(Mutex::new(None));

                        let guard = MjpegEndGuard {
                            ended: ended.clone(),
                            push_active: push_arc.clone(),
                            stop: stop.clone(),
                            stop_notify: stop_notify.clone(),
                            latest_jpeg: latest_jpeg.clone(),
                        };
                        let sink = FrameSink {
                            latest: latest.clone(),
                            expected_epoch,
                            wake_tx: wake_tx.clone(),
                            phone_id: id.clone(),
                        };

                        let status = this
                            .update(cx, |streams, _| {
                                let Some(entry) = streams.entries.get_mut(&id) else {
                                    return InstallStatus::Gone;
                                };
                                if entry.generation != generation || entry.wants.is_empty() {
                                    return InstallStatus::Gone;
                                }
                                if !entry.info.available || entry.latest.epoch() != expected_epoch {
                                    return InstallStatus::Unavailable;
                                }
                                entry.transport = Some(ActiveTransport {
                                    stop: stop.clone(),
                                    push_active: push_arc.clone(),
                                    window_capture: None,
                                    window_broken: None,
                                    ios_capture: None,
                                    ios_capture_halted: None,
                                    scrcpy: None,
                                    scrcpy_phone: None,
                                    mjpeg: Some(MjpegState {
                                        max_dim: max_dim_arc.clone(),
                                        ended: ended.clone(),
                                        latest_jpeg: latest_jpeg.clone(),
                                        stop_notify: stop_notify.clone(),
                                        last_error: last_error.clone(),
                                    }),
                                });
                                InstallStatus::Installed
                            })
                            .unwrap_or(InstallStatus::Gone);
                        match status {
                            InstallStatus::Gone => break,
                            InstallStatus::Unavailable => continue,
                            InstallStatus::Installed => {}
                        }

                        spawn_wda_mjpeg_pipeline(
                            udid,
                            max_dim_arc,
                            stop,
                            stop_notify,
                            push_arc,
                            latest_jpeg,
                            last_error.clone(),
                            sink,
                            guard,
                        );

                        // Wait up to 2.0s while `!ended` for MJPEG to connect
                        // (800ms connect timeout) and deliver its first frame,
                        // returning early if the worker exits or a frame arrives.
                        let before = latest.count();
                        let deadline = Instant::now() + Duration::from_secs(2);
                        let mut mjpeg_ready = false;
                        let mut mjpeg_gone = false;
                        while Instant::now() < deadline {
                            if latest.count() > before {
                                mjpeg_ready = true;
                                break;
                            }
                            let wait_state = this
                                .read_with(cx, |streams, _| {
                                    let Some(entry) = streams.entries.get(&id) else {
                                        return MjpegWaitState::Gone;
                                    };
                                    if entry.generation != generation || entry.wants.is_empty() {
                                        return MjpegWaitState::Gone;
                                    }
                                    let Some(t) = entry.transport.as_ref() else {
                                        return MjpegWaitState::Gone;
                                    };
                                    if t.push_active.load(Ordering::Relaxed) {
                                        MjpegWaitState::Ready
                                    } else if t
                                        .mjpeg
                                        .as_ref()
                                        .is_none_or(|m| m.ended.load(Ordering::Relaxed))
                                    {
                                        MjpegWaitState::Ended
                                    } else {
                                        MjpegWaitState::Waiting
                                    }
                                })
                                .unwrap_or(MjpegWaitState::Gone);
                            match wait_state {
                                MjpegWaitState::Ready => {
                                    mjpeg_ready = true;
                                    break;
                                }
                                MjpegWaitState::Gone => {
                                    mjpeg_gone = true;
                                    break;
                                }
                                MjpegWaitState::Ended => break,
                                MjpegWaitState::Waiting => {}
                            }
                            cx.background_executor()
                                .timer(Duration::from_millis(40))
                                .await;
                        }
                        if mjpeg_gone {
                            break;
                        }
                        if mjpeg_ready || latest.count() > before {
                            in_poll_fallback = false;
                            // Remote TCP iPhones have no CoreMediaIO tier, so a
                            // healthy MJPEG stream clears any prior unavailable notice.
                            if !is_local_usb {
                                set_stream_notice(&this, &id, generation, None, cx);
                            }
                            continue;
                        }
                        // Port 9100 didn't stream; surface explicit notice and
                        // back off 15s (never fall back to HTTP `/screenshot` polling).
                        let reason = last_error
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone()
                            .unwrap_or_else(|| {
                                "WDA MJPEG port 9100 produced no frame within 2s".to_string()
                            });
                        log::warn!(
                            "phone stream {}: WDA MJPEG unavailable ({reason}); backing off 15s (HTTP /screenshot polling disabled)",
                            info.serial
                        );
                        let auth = if is_local_usb {
                            ios_capture::camera_auth_status()
                        } else {
                            CameraAuth::Authorized
                        };
                        set_stream_notice(
                            &this,
                            &id,
                            generation,
                            Some(ios_stream_unavailable_notice(
                                is_local_usb,
                                auth,
                                Some(&reason),
                            )),
                            cx,
                        );
                        mjpeg_failed_at = Some(Instant::now());
                        teardown_transport(&this, &id, generation, cx);
                        push_active = false;
                    }
                    // Real iOS devices never enter Tier 3 HTTP `/screenshot`
                    // polling: wait cleanly for retry backoff, Camera TCC
                    // approval, or a manual Retry.
                    if !push_active {
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                        continue;
                    }
                }

                // 3) scrcpy-server H.264 stream for Android, decoded by VideoToolbox.
                if info.platform == PhonePlatform::Android && !super::is_test_phone(&info.id) {
                    if scrcpy_ended {
                        // The phone went away or the server died: poll, and
                        // try again after the back-off.
                        log::warn!(
                            "phone stream {}: scrcpy session ended; backing off 15s and falling back to screencap polling",
                            info.serial
                        );
                        scrcpy_failed_at = Some(Instant::now());
                        teardown_transport(&this, &id, generation, cx);
                        has_transport = false;
                        push_active = false;
                    }
                    if !has_transport
                        && scrcpy_failed_at.is_none_or(|t| t.elapsed() > Duration::from_secs(15))
                    {
                        let sink = FrameSink {
                            latest: latest.clone(),
                            expected_epoch,
                            wake_tx: wake_tx.clone(),
                            phone_id: id.clone(),
                        };
                        match start_scrcpy(&this, generation, &info, sink, cx).await {
                            ScrcpyStart::Streaming => {
                                in_poll_fallback = false;
                                continue;
                            }
                            ScrcpyStart::Unavailable => continue,
                            ScrcpyStart::Gone => break,
                            ScrcpyStart::Failed => scrcpy_failed_at = Some(Instant::now()),
                        }
                    }
                }

                if push_active {
                    in_poll_fallback = false;
                    cx.background_executor()
                        .timer(Duration::from_millis(600))
                        .await;
                    continue;
                }

                // 4) Polling fallback (Android screencap, macOS window capture
                //    fallback, and synthetic test phones — never real IosUsb):
                if !in_poll_fallback && !super::is_test_phone(&info.id) {
                    in_poll_fallback = true;
                    log::warn!(
                        "phone stream {} ({:?}): entering screenshot polling fallback",
                        info.id,
                        info.platform
                    );
                }
                let max_dim = if is_viewer { 1080 } else { 420 };
                let info_bg = info.clone();
                let sink = FrameSink {
                    latest: latest.clone(),
                    expected_epoch,
                    wake_tx: wake_tx.clone(),
                    phone_id: id.clone(),
                };
                cx.background_executor()
                    .spawn(async move {
                        let decoded = match info_bg.platform {
                            PhonePlatform::Android => {
                                android::capture_pixel_buffer(&info_bg.serial, Some(max_dim))
                            }
                            _ => super::capture(&info_bg).and_then(|shot| {
                                frame::decode_to_pixel_buffer(&shot.png, Some(max_dim))
                            }),
                        };
                        match decoded {
                            Ok((pb, _, _)) => {
                                sink.publish(pb);
                            }
                            Err(err) => {
                                log::warn!(
                                    "phone stream {} ({:?}): fallback screenshot capture/decode failed: {err}",
                                    info_bg.id,
                                    info_bg.platform
                                );
                            }
                        }
                    })
                    .await;

                cx.background_executor()
                    .timer(Duration::from_millis(min_ms.max(60)))
                    .await;
            }
        })
        .detach();
    }
}

/// Update the phone's user-visible degraded-capture notice and notify the Viewer
/// whenever the notice actually changes.
fn set_stream_notice(
    this: &WeakEntity<PhoneStreams>,
    id: &PhoneId,
    generation: u64,
    notice: Option<PhoneStreamNotice>,
    cx: &mut gpui::AsyncApp,
) {
    let _ = this.update(cx, |streams, cx| {
        if let Some(entry) = streams.entries.get_mut(id)
            && entry.generation == generation
            && entry.notice != notice
        {
            entry.notice = notice;
            cx.emit(PhoneFrame(id.clone()));
            cx.notify();
        }
    });
}

/// Stop and remove the phone's transport, unless a newer supervisor owns it.
fn teardown_transport(
    this: &WeakEntity<PhoneStreams>,
    id: &PhoneId,
    generation: u64,
    cx: &mut gpui::AsyncApp,
) {
    let _ = this.update(cx, |streams, _| {
        if let Some(entry) = streams.entries.get_mut(id)
            && entry.generation == generation
            && let Some(mut t) = entry.transport.take()
        {
            t.stop_now();
        }
    });
}

enum ScrcpyStart {
    /// The session runs and delivered its first frame.
    Streaming,
    /// Nobody wants the phone any more.
    Gone,
    /// Phone became unavailable while starting; wait without backoff penalty.
    Unavailable,
    /// The server didn't start or stream; poll instead.
    Failed,
}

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

/// Start a scrcpy session for an Android phone off the main thread and
/// install it as the phone's transport once it delivers a frame.
async fn start_scrcpy(
    this: &WeakEntity<PhoneStreams>,
    generation: u64,
    info: &PhoneInfo,
    sink: FrameSink,
    cx: &mut gpui::AsyncApp,
) -> ScrcpyStart {
    let push_active = Arc::new(AtomicBool::new(false));
    let serial = info.serial.clone();
    let phone_id = sink.phone_id.clone();
    let expected_epoch = sink.expected_epoch;
    let started = {
        let active = push_active.clone();
        cx.background_executor()
            .spawn(async move {
                scrcpy::Session::start(&serial, move |pb| {
                    if sink.publish(pb) {
                        active.store(true, Ordering::Relaxed);
                    }
                })
            })
            .await
    };
    let session = match started {
        Ok(session) => session,
        Err(e) => {
            log::warn!(
                "scrcpy stream of {} unavailable, polling screencap: {e}",
                info.serial
            );
            return ScrcpyStart::Failed;
        }
    };
    let mut session_slot = Some(session);
    #[derive(Clone, Copy)]
    enum InstallOutcome {
        Installed,
        Unavailable,
        Gone,
    }
    let outcome = this
        .update(cx, |streams, _| {
            let Some(entry) = streams.entries.get_mut(&phone_id) else {
                return InstallOutcome::Gone;
            };
            if entry.generation != generation || entry.wants.is_empty() {
                return InstallOutcome::Gone;
            }
            if !entry.info.available || entry.latest.epoch() != expected_epoch {
                return InstallOutcome::Unavailable;
            }
            if let Some(mut old) = entry.transport.take() {
                old.stop_now();
            }
            entry.transport = Some(ActiveTransport {
                stop: Arc::new(AtomicBool::new(false)),
                push_active: push_active.clone(),
                window_capture: None,
                window_broken: None,
                ios_capture: None,
                ios_capture_halted: None,
                scrcpy: session_slot.take(),
                scrcpy_phone: Some(phone_id.clone()),
                mjpeg: None,
            });
            InstallOutcome::Installed
        })
        .unwrap_or(InstallOutcome::Gone);
    if let Some(session) = session_slot.take() {
        std::thread::spawn(move || drop(session));
    }
    match outcome {
        InstallOutcome::Gone => return ScrcpyStart::Gone,
        InstallOutcome::Unavailable => return ScrcpyStart::Unavailable,
        InstallOutcome::Installed => {}
    }
    // The encoder usually sends its first frame right away; nudge once with
    // `reset_video()` at 3 s and wait up to 6 s before falling back to polling.
    #[derive(Clone, Copy)]
    enum WaitState {
        Waiting,
        Ended,
        Gone,
    }
    let started_wait = Instant::now();
    let mut sent_reset = false;
    while !push_active.load(Ordering::Relaxed) {
        let state = this
            .read_with(cx, |streams, _| {
                let Some(entry) = streams.entries.get(&phone_id) else {
                    return WaitState::Gone;
                };
                if entry.generation != generation {
                    return WaitState::Gone;
                }
                let Some(t) = entry.transport.as_ref() else {
                    return WaitState::Gone;
                };
                if !Arc::ptr_eq(&t.push_active, &push_active) {
                    return WaitState::Gone;
                }
                if t.scrcpy.as_ref().is_some_and(scrcpy::Session::ended) {
                    WaitState::Ended
                } else {
                    WaitState::Waiting
                }
            })
            .unwrap_or(WaitState::Gone);
        match state {
            WaitState::Waiting => {}
            WaitState::Ended => break,
            WaitState::Gone => return ScrcpyStart::Gone,
        }
        match scrcpy_wait_action(started_wait.elapsed(), sent_reset) {
            ScrcpyWaitAction::Timeout => break,
            ScrcpyWaitAction::SendReset => {
                sent_reset = true;
                let serial = info.serial.clone();
                cx.background_executor()
                    .spawn(async move {
                        if let Some(ctrl) = scrcpy::control(&serial)
                            && let Err(e) = ctrl.reset_video()
                        {
                            log::warn!("scrcpy reset_video nudge for {serial} failed: {e}");
                        }
                    })
                    .await;
            }
            ScrcpyWaitAction::Wait => {}
        }
        cx.background_executor()
            .timer(Duration::from_millis(30))
            .await;
    }
    if push_active.load(Ordering::Relaxed) {
        return ScrcpyStart::Streaming;
    }
    log::warn!(
        "scrcpy stream of {} sent no frame, polling screencap",
        info.serial
    );
    let _ = this.update(cx, |streams, _| {
        if let Some(entry) = streams.entries.get_mut(&phone_id)
            && entry.generation == generation
            && entry
                .transport
                .as_ref()
                .is_some_and(|t| Arc::ptr_eq(&t.push_active, &push_active))
            && let Some(mut t) = entry.transport.take()
        {
            t.stop_now();
        }
    });
    ScrcpyStart::Failed
}

const MJPEG_STALL_IDLE_TIMEOUTS: u32 = 8; // ~4s at 500ms read timeout
const MJPEG_STALL_BREAK_TIMEOUTS: u32 = 20; // ~10s at 500ms read timeout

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

/// Spawn the decoupled 2-stage WDA MJPEG pipeline:
/// - Stage A (async task on `ios_usb::rt()`): tunes WDA settings, opens the
///   raw usbmuxd/TCP port-9100 socket, reads 128 KB chunks continuously, and
///   publishes completed JPEGs into the 1-slot `LatestJpeg` (dropping stale
///   unconsumed frames at zero decode cost).
/// - Stage B (dedicated decode thread): takes only the newest JPEG from
///   `LatestJpeg`, decodes via VideoToolbox `420f` at the live `max_dim`,
///   recycles the buffer, and publishes to `sink`.
#[allow(clippy::too_many_arguments)]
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
    let reader_udid = udid.clone();
    let reader_stop = stop.clone();
    let reader_notify = stop_notify.clone();
    let reader_active = push_active.clone();
    let reader_latest = latest_jpeg.clone();
    ios_usb::rt().spawn(async move {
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
                            sink.phone_id
                        );
                    }
                }
            }
        }
    });
}

fn record_mjpeg_error(slot: &Mutex<Option<String>>, msg: String) {
    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_info(id: &str, available: bool) -> PhoneInfo {
        PhoneInfo {
            id: id.to_string(),
            platform: PhonePlatform::IosUsb,
            route: agent_screen_model::phone::PhoneRoute::IosWda,
            name: "iPhone".to_string(),
            serial: "udid-1".to_string(),
            os_version: None,
            screen_size: (390, 844),
            available,
            status_note: None,
            is_physical: true,
        }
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
        // Same window ID with rotated/resized source_rect > 1 pt must reconfigure live.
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
        // Invalid lookup (ambiguous, failed peer check, or unverified simulator
        // UDID/window) MUST tear down an active SCStream immediately so the
        // supervisor falls back to UDID-based simctl capture.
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
        // 10s (20 x 500ms timeouts) must break regardless of push_active.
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
    fn latest_slot_rejects_stale_epoch_stores_after_clear() {
        let slot = LatestSlot::<u32>::new();
        let e0 = slot.epoch();
        assert!(slot.store(10, e0));
        assert_eq!(slot.get_copy(), Some(10));
        assert_eq!(slot.count(), 1);

        slot.clear();
        assert_eq!(slot.get_copy(), None);
        let e1 = slot.epoch();
        assert_ne!(e0, e1);

        // In-flight decode/capture holding the pre-clear epoch must be rejected.
        assert!(!slot.store(99, e0));
        assert_eq!(slot.get_copy(), None);
        assert_eq!(slot.count(), 1);

        let installed = AtomicBool::new(true);
        let broken = AtomicBool::new(false);
        assert!(!slot.store_if_active(88, &installed, &broken, e0));
        assert_eq!(slot.get_copy(), None);

        // Fresh epoch succeeds.
        assert!(slot.store_if_active(42, &installed, &broken, e1));
        assert_eq!(slot.get_copy(), Some(42));
        assert_eq!(slot.count(), 2);
    }

    #[test]
    fn retry_preserves_wants_while_bumping_generation_and_recovery_resets_backoff() {
        let mut streams = PhoneStreams::new();
        let id = "ios-usb:udid-1".to_string();
        let mut wants = HashMap::new();
        wants.insert("viewer", 90);
        wants.insert("peek", 1200);
        wants.insert("card", 250);
        streams.entries.insert(
            id.clone(),
            PhoneEntry {
                info: sample_info(&id, true),
                wants,
                latest: Arc::new(LatestPhoneFrame::new()),
                transport: None,
                notice: Some(PhoneStreamNotice::CameraPermissionDenied),
                running: true,
                generation: 1,
                recovery_seq: 0,
                refits: Arc::default(),
            },
        );
        streams.next_generation = 2;

        let new_gen = streams
            .prepare_retry(&id)
            .expect("active wants should schedule new supervisor");
        assert_eq!(new_gen, 2);
        let entry = streams.entries.get(&id).unwrap();
        assert_eq!(entry.generation, 2);
        assert_eq!(entry.recovery_seq, 1);
        assert!(entry.notice.is_none());
        assert!(entry.running);
        assert_eq!(entry.wants.get("viewer"), Some(&90));
        assert_eq!(entry.wants.get("peek"), Some(&1200));
        assert_eq!(entry.wants.get("card"), Some(&250));

        // Transition available: true -> false clears latest + bumps epoch + requests PhoneFrame emit.
        let epoch_before = entry.latest.epoch();
        assert!(streams.apply_info_update(&sample_info(&id, false)));
        let entry = streams.entries.get(&id).unwrap();
        assert!(entry.latest.epoch() > epoch_before);
        let seq_before_recovery = entry.recovery_seq;

        // Transition available: false -> true bumps recovery_seq so backoff resets.
        assert!(!streams.apply_info_update(&sample_info(&id, true)));
        let entry = streams.entries.get(&id).unwrap();
        assert_eq!(entry.recovery_seq, seq_before_recovery + 1);

        // Empty wants: prepare_retry bumps generation without starting a supervisor.
        streams.entries.get_mut(&id).unwrap().wants.clear();
        assert_eq!(streams.prepare_retry(&id), None);
        let entry = streams.entries.get(&id).unwrap();
        assert_eq!(entry.generation, 3);
        assert!(!entry.running);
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
        // Overwriting f1 immediately returns f1's buffer to the recycle pool.
        assert!(slot.publish(f2));

        let taken = slot.take().expect("should yield latest frame");
        assert_eq!(taken, b"\xFF\xD8frame2\xFF\xD9");
        slot.recycle_buf(taken);

        // Next buffer allocation reuses one of the recycled allocations (including f1).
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

        // Feed in small irregular slices to exercise split headers and split bodies.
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
    fn sync_surface_mode_updates_mjpeg_max_dim_in_place_without_restarting() {
        let max_dim = Arc::new(AtomicU32::new(mjpeg_max_dim(false)));
        let entry = PhoneEntry {
            info: sample_info("ios-usb:udid-1", true),
            wants: HashMap::from([("peek", 1200)]),
            latest: Arc::new(LatestPhoneFrame::new()),
            transport: Some(ActiveTransport {
                stop: Arc::new(AtomicBool::new(false)),
                push_active: Arc::new(AtomicBool::new(true)),
                window_capture: None,
                window_broken: None,
                ios_capture: None,
                ios_capture_halted: None,
                scrcpy: None,
                scrcpy_phone: None,
                mjpeg: Some(MjpegState {
                    max_dim: max_dim.clone(),
                    ended: Arc::new(AtomicBool::new(false)),
                    latest_jpeg: Arc::new(LatestJpeg::new()),
                    stop_notify: Arc::new(Notify::new()),
                    last_error: Arc::new(Mutex::new(None)),
                }),
            }),
            notice: None,
            running: true,
            generation: 1,
            recovery_seq: 0,
            refits: Arc::default(),
        };

        assert_eq!(max_dim.load(Ordering::Relaxed), 420);
        entry.sync_surface_mode(true);
        assert_eq!(max_dim.load(Ordering::Relaxed), 1440);
        assert!(
            !entry
                .transport
                .as_ref()
                .unwrap()
                .stop
                .load(Ordering::Acquire),
            "switching Peek -> Viewer must not stop or reconnect MJPEG"
        );
        entry.sync_surface_mode(false);
        assert_eq!(max_dim.load(Ordering::Relaxed), 420);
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

        // When MJPEG also fails (no Tier 3 HTTP `/screenshot` polling),
        // local USB with denied Camera keeps `needs_camera: true` so the user
        // gets a direct Camera Settings action, while authorized/remote iOS
        // surfaces the concrete MJPEG failure.
        let denied_unavail =
            ios_stream_unavailable_notice(true, CameraAuth::Denied, Some("port 9100 refused"));
        assert_eq!(
            denied_unavail,
            PhoneStreamNotice::StreamUnavailable {
                detail: "port 9100 refused".into(),
                needs_camera: true,
            }
        );
        assert!(denied_unavail.is_camera_permission());
        assert_eq!(denied_unavail.code(), "stream_unavailable");

        let remote_unavail =
            ios_stream_unavailable_notice(false, CameraAuth::Denied, Some("connection refused"));
        assert_eq!(
            remote_unavail,
            PhoneStreamNotice::StreamUnavailable {
                detail: "connection refused".into(),
                needs_camera: false,
            }
        );
        assert!(!remote_unavail.is_camera_permission());
    }
}
