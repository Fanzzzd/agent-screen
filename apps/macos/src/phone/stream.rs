//! High-performance live frame engine for connected phones.
//!
//! Uses the fastest zero-copy / streaming transport available per platform:
//! - **iPhone Mirroring & iOS Simulator**: native window-level `SCStream`
//!   delivering GPU-backed 420f `CVPixelBuffer`s directly at up to 60 FPS
//!   (zero PNG encode/decode, zero CPU YUV conversion, dark background so
//!   rounded bezels never show white corner artifacts).
//! - **iPhone USB (WebDriverAgent)**: built-in WDA MJPEG stream on port 9100
//!   (`multipart/x-mixed-replace`) at 15–30 FPS, falling back seamlessly to
//!   HTTP `/screenshot` polling when MJPEG is unavailable.
//! - **Android (ADB)**: scrcpy-server v5.0.1 streaming H.264 that VideoToolbox
//!   decodes into GPU-backed 420f `CVPixelBuffer`s at up to 60 FPS, falling
//!   back to `screencap -p` polling (retrying scrcpy every 15 s) when the
//!   server can't start.

use super::{android, frame, ios_mirroring, ios_sim, ios_usb, scrcpy};
use agent_screen_model::phone::{
    MjpegAction, PhoneId, PhoneInfo, PhonePlatform, mjpeg_action, mjpeg_max_dim,
};
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{Context, Entity, EventEmitter, WeakEntity};
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;
use screencapturekit::cm::{CMTime, SCFrameStatus};
use screencapturekit::prelude::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Owning wrapper to transfer an unlocked `CVPixelBuffer` across threads.
pub struct SendPixelBuffer(pub CFRetained<CVPixelBuffer>);

// SAFETY: `CVPixelBuffer` is reference-counted with atomic retain/release and
// is stored/transferred exclusively after writing completes.
unsafe impl Send for SendPixelBuffer {}
unsafe impl Sync for SendPixelBuffer {}

/// Latest-only GPU frame slot shared between a capture thread (`SCStream`,
/// MJPEG reader, or ADB worker) and GPUI's main thread.
struct LatestPhoneFrame {
    buffer: Mutex<Option<SendPixelBuffer>>,
    frame_count: AtomicU64,
    wake_pending: AtomicBool,
}

impl LatestPhoneFrame {
    fn new() -> Self {
        Self {
            buffer: Mutex::new(None),
            frame_count: AtomicU64::new(0),
            wake_pending: AtomicBool::new(false),
        }
    }

    fn store(&self, pb: CFRetained<CVPixelBuffer>) {
        *self.buffer.lock().unwrap_or_else(|e| e.into_inner()) = Some(SendPixelBuffer(pb));
        self.frame_count.fetch_add(1, Ordering::Relaxed);
    }

    /// Publish `pb` only while `installed` is true and `broken` is false,
    /// synchronized under `self.buffer` so an un-installed replacement never
    /// publishes before registration and [`LatestPhoneFrame::halt`] establishes
    /// a strict barrier once stopped.
    fn store_if_active(
        &self,
        pb: CFRetained<CVPixelBuffer>,
        installed: &AtomicBool,
        broken: &AtomicBool,
    ) -> bool {
        let mut guard = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
        if !installed.load(Ordering::Acquire) || broken.load(Ordering::Acquire) {
            return false;
        }
        *guard = Some(SendPixelBuffer(pb));
        self.frame_count.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Atomically flip `broken` to true under `self.buffer`, guaranteeing no
    /// already-running capture callback can publish a frame afterward.
    fn halt(&self, broken: &AtomicBool) {
        let _guard = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
        broken.store(true, Ordering::Release);
    }

    fn get(&self) -> Option<CFRetained<CVPixelBuffer>> {
        self.buffer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map(|b| b.0.clone())
    }

    fn count(&self) -> u64 {
        self.frame_count.load(Ordering::Relaxed)
    }
}

/// Live window-level `SCStream` capturing a macOS phone window (`iPhone Mirroring`
/// or `Simulator.app`) straight to GPU-backed 420f `CVPixelBuffer`s.
struct WindowCapture {
    stream: SCStream,
    window_id: u32,
    pixels: (u32, u32),
    fps: i32,
    /// Set to `true` only after the main thread verifies generation/wants and
    /// stops any previous transport, so a replacement capture never publishes
    /// frames before registration or after unsubscribe.
    installed: Arc<AtomicBool>,
    broken: Arc<AtomicBool>,
    latest: Arc<LatestPhoneFrame>,
}

impl WindowCapture {
    fn start(
        window_id: u32,
        pixels: (u32, u32),
        source_rect: (f64, f64, f64, f64),
        fps: i32,
        latest: Arc<LatestPhoneFrame>,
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
                log::debug!(
                    "phone window stream {window_id} stopped: {}",
                    err.unwrap_or_default()
                );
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
                    let raw = sample.image_buffer_ptr_borrowed().cast::<CVPixelBuffer>();
                    if let Some(ptr) = std::ptr::NonNull::new(raw) {
                        // SAFETY: `ptr` is the live sample's CVImageBuffer for this callback.
                        let buffer = unsafe { CFRetained::retain(ptr) };
                        if latest_out.store_if_active(buffer, &installed_out, &broken_out) {
                            on_frame();
                        }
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
            fps,
            installed,
            broken,
            latest,
        })
    }

    fn is_broken(&self) -> bool {
        self.broken.load(Ordering::Acquire)
    }

    fn stop(&mut self) {
        self.latest.halt(&self.broken);
        let _ = self.stream.stop_capture();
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
        self.fps = fps;
        Ok(())
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        let _ = self.stream.stop_capture();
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
    let _ = config.set_ignores_shadows_single_window(true);
    let _ = config.set_capture_resolution_type(
        screencapturekit::stream::configuration::SCCaptureResolutionType::Best,
    );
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
    Invalid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowCapAction {
    Healthy,
    Start,
    StopAndPoll,
}

fn window_cap_action(broken: bool, current_wid: u32, lookup: &StreamWindow) -> WindowCapAction {
    match lookup {
        StreamWindow::Unique(wid, _) if !broken && *wid == current_wid => WindowCapAction::Healthy,
        StreamWindow::Unique(_, _) => WindowCapAction::Start,
        StreamWindow::Invalid => WindowCapAction::StopAndPoll,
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
                Err(_) => StreamWindow::Invalid,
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
            if let Ok(mut guard) = cap.lock()
                && seq.load(Ordering::SeqCst) == mine
                && !guard.is_broken()
            {
                if guard.window_id == wid {
                    let _ = guard.reconfigure(target_px, source_rect, fps);
                } else {
                    guard.stop();
                }
            }
        }
        StreamWindow::Invalid => {
            // Stop the live SCStream immediately only if this refit is still
            // the latest one (a superseded check must not stop a newer refit).
            if let Ok(mut guard) = cap.lock()
                && seq.load(Ordering::SeqCst) == mine
            {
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

/// Emitted whenever a connected phone produces a new `CVPixelBuffer` frame.
#[derive(Clone, Debug)]
pub struct PhoneFrame(pub PhoneId);

struct ActiveTransport {
    /// Stop signal shared with any background thread (MJPEG or SCStream owner).
    stop: Arc<AtomicBool>,
    /// True once a real-time push stream (`SCStream` or `MJPEG`) is delivering frames.
    push_active: Arc<AtomicBool>,
    /// Live `SCStream` handle when streaming a macOS window directly.
    window_capture: Option<Arc<Mutex<WindowCapture>>>,
    /// Shared broken/stopped flag and frame slot of `window_capture`, halted
    /// synchronously under `latest.buffer` on `stop_now()` so no already-running
    /// callback can publish a frame after `stop_now()` returns.
    window_broken: Option<(Arc<AtomicBool>, Arc<LatestPhoneFrame>)>,
    /// Live scrcpy session when streaming an Android phone.
    scrcpy: Option<scrcpy::Session>,
    /// Phone id owning `scrcpy`, so teardown drains queued Viewer lifts first.
    scrcpy_phone: Option<PhoneId>,
    /// Live MJPEG stream when streaming a physical iPhone over USB.
    mjpeg: Option<MjpegState>,
}

/// The size and liveness of an iPhone USB MJPEG thread.
struct MjpegState {
    max_dim: u32,
    /// Set by the thread's drop guard on any exit, panics included.
    ended: Arc<AtomicBool>,
}

/// Marks an MJPEG thread as ended and no longer pushing, however it exits.
struct MjpegEndGuard {
    ended: Arc<AtomicBool>,
    push_active: Arc<AtomicBool>,
}

impl Drop for MjpegEndGuard {
    fn drop(&mut self) {
        self.push_active.store(false, Ordering::Relaxed);
        self.ended.store(true, Ordering::Relaxed);
    }
}

impl ActiveTransport {
    fn stop_now(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.push_active.store(false, Ordering::Relaxed);
        if let Some((broken, latest)) = self.window_broken.take() {
            latest.halt(&broken);
        }
        if let Some(cap) = self.window_capture.take() {
            // Stop and drop `SCStream` off the main thread so `stop_capture`
            // never blocks UI and halts immediately even if an in-flight refit
            // still holds a clone of `cap`.
            std::thread::spawn(move || {
                if let Ok(mut guard) = cap.lock() {
                    guard.stop();
                }
                drop(cap);
            });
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
    running: bool,
    generation: u64,
    /// Live refits asked for ([`reconfigure_for`]).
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
                let _ = this.update(cx, |streams, cx| {
                    if let Some(entry) = streams.entries.get(&id) {
                        entry.latest.wake_pending.store(false, Ordering::Release);
                    }
                    cx.emit(PhoneFrame(id));
                    cx.notify();
                });
            }
        })
        .detach();
        tx
    }

    /// Whether Peek, the Viewer or the Help Card shows phone `id`.
    pub fn wanted(&self, id: &str) -> bool {
        self.entries.get(id).is_some_and(|e| !e.wants.is_empty())
    }

    pub fn frame(&self, id: &str) -> Option<CFRetained<CVPixelBuffer>> {
        self.entries.get(id).and_then(|e| e.latest.get())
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
                    } else {
                        "mjpeg"
                    }
                });
                let live = e
                    .transport
                    .as_ref()
                    .is_some_and(|t| t.push_active.load(Ordering::Relaxed));
                let value = serde_json::json!({
                    "transport": transport.unwrap_or(if e.running { "poll" } else { "none" }),
                    "live": live,
                    "frames": e.latest.count(),
                    "wants": e.wants.keys().copied().collect::<Vec<_>>(),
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
                running: false,
                generation: 0,
                refits: Arc::default(),
            })
            .latest
            .clone();
        latest.store(pb.0);
        if latest
            .wake_pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            let _ = tx.unbounded_send(id);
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
                running: false,
                generation: 0,
                refits: Arc::default(),
            })
            .latest
            .clone();

        cx.background_executor()
            .spawn(async move {
                if let Ok((pb, _, _)) = frame::decode_to_pixel_buffer(&png, Some(1080)) {
                    latest.store(pb);
                    if latest
                        .wake_pending
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                        .is_ok()
                    {
                        let _ = tx.unbounded_send(id);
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
                running: false,
                generation: 0,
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
            if let Some(mut t) = entry.transport.take() {
                t.stop_now();
            }
            return;
        }
        let is_viewer = entry.wants.contains_key("viewer");
        // If a window SCStream is already running and viewer state changed
        // (e.g. Peek 10fps <-> Viewer 60fps), reconfigure it live without flicker.
        // The window lookup (CGWindowList) and the capture's lock both run
        // off the main thread.
        if entry.running
            && was_viewer != is_viewer
            && let Some(cap) = entry
                .transport
                .as_ref()
                .and_then(|t| t.window_capture.clone())
        {
            entry.refit(cap, is_viewer);
            return;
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
                if let Some(mut t) = entry.transport.take() {
                    t.stop_now();
                }
            } else if was_viewer
                && !entry.wants.contains_key("viewer")
                && let Some(cap) = entry
                    .transport
                    .as_ref()
                    .and_then(|t| t.window_capture.clone())
            {
                entry.refit(cap, false);
            }
        }
    }

    /// A fresh discovery's view of `info`'s phone, for a stream already
    /// running: a phone that was in Setup needed starts its picture once
    /// it answers, while the Viewer stays open on it.
    pub fn update_info(&mut self, info: &PhoneInfo) {
        if let Some(entry) = self.entries.get_mut(&info.id) {
            entry.info = info.clone();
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
        cx.spawn(async move |this, cx| {
            let mut mjpeg_failed_at: Option<Instant> = None;
            let mut scrcpy_failed_at: Option<Instant> = None;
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
                            .map(|m| (m.max_dim, m.ended.load(Ordering::Relaxed)));
                        Some((
                            entry.info.clone(),
                            entry.latest.clone(),
                            is_viewer,
                            min_ms,
                            has_transport,
                            window_cap,
                            push_active,
                            scrcpy_ended,
                            mjpeg,
                        ))
                    })
                    .ok()
                    .flatten();

                let Some((
                    info,
                    latest,
                    is_viewer,
                    min_ms,
                    mut has_transport,
                    window_cap,
                    mut push_active,
                    scrcpy_ended,
                    mjpeg,
                )) = snapshot
                else {
                    break;
                };

                if !info.available {
                    cx.background_executor()
                        .timer(Duration::from_millis(500))
                        .await;
                    continue;
                }

                // 1) Native zero-copy 60 FPS SCStream for iPhone Mirroring & iOS Simulator.
                if matches!(
                    info.platform,
                    PhonePlatform::IphoneMirroring | PhonePlatform::IosSimulator
                ) {
                    // The capture's lock and the window lookup wait on
                    // ScreenCaptureKit and WindowServer: never on the main
                    // thread, where they stalled the UI every 800 ms.
                    let action = match window_cap {
                        None => WindowCapAction::Start,
                        Some(cap) => {
                            let info_bg = info.clone();
                            cx.background_executor()
                                .spawn(async move {
                                    let (broken, current_wid) = cap
                                        .lock()
                                        .map(|c| (c.is_broken(), c.window_id))
                                        .unwrap_or((true, 0));
                                    let lookup = lookup_stream_window(&info_bg);
                                    window_cap_action(broken, current_wid, &lookup)
                                })
                                .await
                        }
                    };

                    match action {
                        WindowCapAction::StopAndPoll => {
                            // Lookup became ambiguous (or the stream broke and
                            // the window vanished): tear down the SCStream and
                            // fall through to UDID-based polling immediately.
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
                                        StreamWindow::Invalid => {
                                            return Err(
                                                "phone window lookup unavailable or ambiguous"
                                                    .to_string(),
                                            );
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
                                            {
                                                let _ = tx_bg.unbounded_send(id_bg.clone());
                                            }
                                        },
                                    )
                                })
                                .await;

                            if let Ok(cap) = started {
                                // A rejected capture must not drop on the main
                                // thread: `SCStream::stop_capture` blocks. It
                                // stays in `slot` until installed, and any
                                // leftover (also when the update never ran) is
                                // dropped on a background thread.
                                let slot = Arc::new(Mutex::new(Some(cap)));
                                let slot_in = slot.clone();
                                let still_valid = this
                                    .update(cx, |streams, _| {
                                        let Some(entry) = streams.entries.get_mut(&id) else {
                                            return false;
                                        };
                                        if entry.generation != generation || entry.wants.is_empty()
                                        {
                                            return false;
                                        }
                                        let Some(cap) =
                                            slot_in.lock().ok().and_then(|mut g| g.take())
                                        else {
                                            return false;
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
                                            scrcpy: None,
                                            scrcpy_phone: None,
                                            mjpeg: None,
                                        });
                                        installed.store(true, Ordering::Release);
                                        true
                                    })
                                    .unwrap_or(false);
                                let leftover = slot.lock().ok().and_then(|mut g| g.take());
                                if let Some(cap) = leftover {
                                    std::thread::spawn(move || drop(cap));
                                }
                                if !still_valid {
                                    break;
                                }
                                cx.background_executor()
                                    .timer(Duration::from_millis(800))
                                    .await;
                                continue;
                            } else if has_transport {
                                // Replacing a broken or retargeted SCStream
                                // failed (e.g. window became ambiguous): drop
                                // the stale transport and fall back to polling.
                                teardown_transport(&this, &id, generation, cx);
                                has_transport = false;
                                push_active = false;
                            }
                        }
                        WindowCapAction::Healthy => {
                            // SCStream is healthy and pushing frames at 60 FPS!
                            // Just sleep and periodically verify the window hasn't closed/recreated.
                            cx.background_executor()
                                .timer(Duration::from_millis(800))
                                .await;
                            continue;
                        }
                    }
                }

                // 2) WDA MJPEG stream (port 9100) for physical iOS USB devices.
                //    While it pushes, this loop wakes every 600 ms, which
                //    bounds how long a Peek <-> Viewer switch waits to refit.
                if info.platform == PhonePlatform::IosUsb {
                    let desired_dim = mjpeg_max_dim(is_viewer);
                    let backoff_elapsed =
                        mjpeg_failed_at.is_none_or(|t| t.elapsed() > Duration::from_secs(15));
                    let action = mjpeg_action(
                        mjpeg.map(|m| m.0),
                        mjpeg.is_some_and(|m| m.1),
                        desired_dim,
                        backoff_elapsed,
                    );
                    let max_dim = match action {
                        MjpegAction::Keep => None,
                        MjpegAction::CleanupAndBackoff => {
                            mjpeg_failed_at = Some(Instant::now());
                            teardown_transport(&this, &id, generation, cx);
                            has_transport = false;
                            push_active = false;
                            None
                        }
                        MjpegAction::Restart { max_dim } => {
                            teardown_transport(&this, &id, generation, cx);
                            has_transport = false;
                            push_active = false;
                            Some(max_dim)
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
                        let stop_bg = stop.clone();
                        let active_bg = push_arc.clone();
                        let guard = MjpegEndGuard {
                            ended: ended.clone(),
                            push_active: push_arc.clone(),
                        };
                        let latest_bg = latest.clone();
                        let tx_bg = wake_tx.clone();
                        let id_bg = id.clone();

                        let installed = this
                            .update(cx, |streams, _| {
                                let Some(entry) = streams.entries.get_mut(&id) else {
                                    return false;
                                };
                                if entry.generation != generation || entry.wants.is_empty() {
                                    return false;
                                }
                                entry.transport = Some(ActiveTransport {
                                    stop,
                                    push_active: push_arc,
                                    window_capture: None,
                                    window_broken: None,
                                    scrcpy: None,
                                    scrcpy_phone: None,
                                    mjpeg: Some(MjpegState { max_dim, ended }),
                                });
                                true
                            })
                            .unwrap_or(false);
                        if !installed {
                            break;
                        }

                        std::thread::spawn(move || {
                            let _guard = guard;
                            run_wda_mjpeg_loop(
                                &udid,
                                max_dim as usize,
                                &stop_bg,
                                &active_bg,
                                &latest_bg,
                                &tx_bg,
                                &id_bg,
                            );
                        });

                        // Give MJPEG up to 0.6s to deliver its first frame before
                        // falling back to polling if WDA MJPEG port 9100 isn't open.
                        let before = latest.count();
                        cx.background_executor()
                            .timer(Duration::from_millis(600))
                            .await;
                        let active_now = this
                            .read_with(cx, |streams, _| {
                                streams.entries.get(&id).is_some_and(|e| {
                                    e.generation == generation
                                        && e.transport
                                            .as_ref()
                                            .is_some_and(|t| t.push_active.load(Ordering::Relaxed))
                                })
                            })
                            .unwrap_or(false);
                        if active_now || latest.count() > before {
                            continue;
                        }
                        // Port 9100 didn't stream; mark failed and fall through to polling.
                        mjpeg_failed_at = Some(Instant::now());
                        teardown_transport(&this, &id, generation, cx);
                        push_active = false;
                    }
                }

                // 3) scrcpy-server H.264 stream for Android, decoded by VideoToolbox.
                if info.platform == PhonePlatform::Android && !super::is_test_phone(&info.id) {
                    if scrcpy_ended {
                        // The phone went away or the server died: poll, and
                        // try again after the back-off.
                        scrcpy_failed_at = Some(Instant::now());
                        let _ = this.update(cx, |streams, _| {
                            if let Some(entry) = streams.entries.get_mut(&id)
                                && entry.generation == generation
                                && let Some(mut t) = entry.transport.take()
                            {
                                t.stop_now();
                            }
                        });
                        has_transport = false;
                        push_active = false;
                    }
                    if !has_transport
                        && scrcpy_failed_at.is_none_or(|t| t.elapsed() > Duration::from_secs(15))
                    {
                        match start_scrcpy(&this, &id, generation, &info, &latest, &wake_tx, cx)
                            .await
                        {
                            ScrcpyStart::Streaming => continue,
                            ScrcpyStart::Gone => break,
                            ScrcpyStart::Failed => scrcpy_failed_at = Some(Instant::now()),
                        }
                    }
                }

                if push_active {
                    cx.background_executor()
                        .timer(Duration::from_millis(600))
                        .await;
                    continue;
                }

                // 4) Fast polling path:
                //    - Android uses `screencap -p` -> 420f
                //    - Fallback for other platforms uses `super::capture`
                let max_dim = if is_viewer { 1080 } else { 420 };
                let info_bg = info.clone();
                let latest_bg = latest.clone();
                let tx_bg = wake_tx.clone();
                let id_bg = id.clone();
                let _ = cx
                    .background_executor()
                    .spawn(async move {
                        let decoded = match info_bg.platform {
                            PhonePlatform::Android => {
                                android::capture_pixel_buffer(&info_bg.serial, Some(max_dim))
                            }
                            _ => super::capture(&info_bg).and_then(|shot| {
                                frame::decode_to_pixel_buffer(&shot.png, Some(max_dim))
                            }),
                        };
                        if let Ok((pb, _, _)) = decoded {
                            latest_bg.store(pb);
                            if latest_bg
                                .wake_pending
                                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                                .is_ok()
                            {
                                let _ = tx_bg.unbounded_send(id_bg);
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
    /// The server didn't start or stream; poll instead.
    Failed,
}

/// Start a scrcpy session for an Android phone off the main thread and
/// install it as the phone's transport once it delivers a frame.
async fn start_scrcpy(
    this: &WeakEntity<PhoneStreams>,
    id: &PhoneId,
    generation: u64,
    info: &PhoneInfo,
    latest: &Arc<LatestPhoneFrame>,
    wake_tx: &mpsc::UnboundedSender<PhoneId>,
    cx: &mut gpui::AsyncApp,
) -> ScrcpyStart {
    let push_active = Arc::new(AtomicBool::new(false));
    let serial = info.serial.clone();
    let started = {
        let (latest, tx, id, active) = (
            latest.clone(),
            wake_tx.clone(),
            id.clone(),
            push_active.clone(),
        );
        cx.background_executor()
            .spawn(async move {
                scrcpy::Session::start(&serial, move |pb| {
                    latest.store(pb);
                    active.store(true, Ordering::Relaxed);
                    if latest
                        .wake_pending
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                        .is_ok()
                    {
                        let _ = tx.unbounded_send(id.clone());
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
    let installed = this
        .update(cx, |streams, _| {
            let Some(entry) = streams.entries.get_mut(id) else {
                return false;
            };
            if entry.generation != generation || entry.wants.is_empty() {
                return false;
            }
            if let Some(mut old) = entry.transport.take() {
                old.stop_now();
            }
            entry.transport = Some(ActiveTransport {
                stop: Arc::new(AtomicBool::new(false)),
                push_active: push_active.clone(),
                window_capture: None,
                window_broken: None,
                scrcpy: session_slot.take(),
                scrcpy_phone: Some(id.to_string()),
                mjpeg: None,
            });
            true
        })
        .unwrap_or(false);
    if let Some(session) = session_slot.take() {
        std::thread::spawn(move || drop(session));
    }
    if !installed {
        return ScrcpyStart::Gone;
    }
    // The encoder sends its first frame right away; give it 3 s.
    #[derive(Clone, Copy)]
    enum WaitState {
        Waiting,
        Ended,
        Gone,
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while !push_active.load(Ordering::Relaxed) && Instant::now() < deadline {
        let state = this
            .read_with(cx, |streams, _| {
                let Some(entry) = streams.entries.get(id) else {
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
        if let Some(entry) = streams.entries.get_mut(id)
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

/// Connect to WDA's built-in MJPEG server (port 9100) and push decoded frames
/// continuously until `stop` is set or the stream disconnects. If a USB
/// topology change invalidates a shared port (e.g. a second iPhone connects),
/// reconnect immediately over a dedicated per-UDID tunnel.
fn run_wda_mjpeg_loop(
    udid: &str,
    max_dim: usize,
    stop: &AtomicBool,
    push_active: &AtomicBool,
    latest: &LatestPhoneFrame,
    wake_tx: &mpsc::UnboundedSender<PhoneId>,
    phone_id: &PhoneId,
) {
    let mut empty_route_changes = 0u32;
    while !stop.load(Ordering::Relaxed) {
        let Some(port) = ios_usb::resolve_mjpeg_port(udid) else {
            return;
        };
        if !ios_usb::mjpeg_port_is_valid(udid, port) {
            empty_route_changes += 1;
            if empty_route_changes >= 3 {
                return;
            }
            continue;
        }
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(800)) else {
            return;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
        let req =
            format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: keep-alive\r\n\r\n");
        if stream.write_all(req.as_bytes()).is_err() {
            return;
        }

        let mut acc = Vec::with_capacity(256 * 1024);
        let mut chunk = [0u8; 32 * 1024];
        let mut consecutive_timeouts = 0u32;
        let mut route_changed = false;
        let mut published_any = false;

        while !stop.load(Ordering::Relaxed) {
            if !ios_usb::mjpeg_port_is_valid(udid, port) {
                route_changed = true;
                break;
            }
            match stream.read(&mut chunk) {
                Ok(0) => {
                    if !ios_usb::mjpeg_port_is_valid(udid, port) {
                        route_changed = true;
                    }
                    break;
                }
                Ok(n) => {
                    consecutive_timeouts = 0;
                    acc.extend_from_slice(&chunk[..n]);
                    // Keep buffer bounded if stream sends corrupt non-JPEG bytes.
                    if acc.len() > 8 * 1024 * 1024 {
                        acc.clear();
                        continue;
                    }
                    // Drain to the newest complete JPEG frame so latency stays low.
                    let mut newest = None;
                    while let Some(jpg) = ios_usb::extract_mjpeg_frame(&mut acc) {
                        newest = Some(jpg);
                    }
                    if !ios_usb::mjpeg_port_is_valid(udid, port) {
                        route_changed = true;
                        break;
                    }
                    if let Some(jpg) = newest
                        && let Ok((pb, _, _)) = frame::decode_to_pixel_buffer(&jpg, Some(max_dim))
                    {
                        // Re-check after decoding so a topology change during
                        // decode never publishes a frame from a shared port.
                        if !ios_usb::mjpeg_port_is_valid(udid, port) {
                            route_changed = true;
                            break;
                        }
                        published_any = true;
                        empty_route_changes = 0;
                        push_active.store(true, Ordering::Relaxed);
                        latest.store(pb);
                        if latest
                            .wake_pending
                            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                            .is_ok()
                        {
                            let _ = wake_tx.unbounded_send(phone_id.clone());
                        }
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    if !ios_usb::mjpeg_port_is_valid(udid, port) {
                        route_changed = true;
                        break;
                    }
                    consecutive_timeouts += 1;
                    if consecutive_timeouts > 10 && !push_active.load(Ordering::Relaxed) {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    if !ios_usb::mjpeg_port_is_valid(udid, port) {
                        route_changed = true;
                    }
                    break;
                }
            }
        }
        push_active.store(false, Ordering::Relaxed);
        if !route_changed {
            return;
        }
        if !published_any {
            empty_route_changes += 1;
            if empty_route_changes >= 3 {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_cap_action_tears_down_on_ambiguity_and_restarts_on_window_change() {
        let rect = (0.0, 28.0, 390.0, 816.0);
        assert_eq!(
            window_cap_action(false, 42, &StreamWindow::Unique(42, rect)),
            WindowCapAction::Healthy
        );
        assert_eq!(
            window_cap_action(false, 42, &StreamWindow::Unique(99, rect)),
            WindowCapAction::Start
        );
        assert_eq!(
            window_cap_action(true, 42, &StreamWindow::Unique(42, rect)),
            WindowCapAction::Start
        );
        // Invalid lookup (ambiguous, failed peer check, or unverified simulator
        // UDID/window) MUST tear down an active SCStream immediately so the
        // supervisor falls back to UDID-based simctl capture.
        assert_eq!(
            window_cap_action(false, 42, &StreamWindow::Invalid),
            WindowCapAction::StopAndPoll
        );
        assert_eq!(
            window_cap_action(true, 42, &StreamWindow::Invalid),
            WindowCapAction::StopAndPoll
        );
        assert_eq!(
            window_cap_action(true, 42, &StreamWindow::NotFound),
            WindowCapAction::StopAndPoll
        );
        assert_eq!(
            window_cap_action(false, 42, &StreamWindow::NotFound),
            WindowCapAction::Healthy
        );
    }
}
