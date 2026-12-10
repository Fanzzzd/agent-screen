//! High-performance live frame engine for connected phones.
//!
//! Dispatches every phone strictly by [`PhoneRoute`] through a uniform
//! [`tiers::StreamTransport`] seam supervised by [`TierPolicy`]:
//! - `IosCoreDevice`: `cd-hevc` (wired to `ios_cd::video` in Phase 3a; never
//!   touches CoreMediaIO or Camera TCC).
//! - `IosWda`: `cmio` (60 FPS CoreMediaIO) -> `wda-mjpeg` (decoupled async
//!   WDA port 9100 MJPEG).
//! - `IosWdaEndpoint`: `wda-mjpeg`.
//! - `Adb | AdbEndpoint`: `scrcpy` (H.264 -> VideoToolbox) -> `poll`.
//! - `IphoneMirroring | IosSimulator`: `sc-window` (zero-copy `SCStream`) -> `poll`.
//! - `Synthetic`: `poll`.
//! - `IosUsbPending`: none.

pub(crate) mod tiers;

use super::frame::{self, WarnThrottle};
use agent_screen_model::phone::{PhoneId, PhoneInfo, PhoneRoute};
use agent_screen_model::stream_policy::{TierAction, TierEvent, TierPolicy, TierState};
use core_video::pixel_buffer::CVPixelBuffer;
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{Context, Entity, EventEmitter, WeakEntity};
use std::cell::RefCell;
use std::collections::HashMap;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tiers::{StreamCtx, StreamFault, StreamHealth, StreamTier, StreamTransport, SurfaceMode};

pub(crate) const STREAM_WARN_INTERVAL: Duration = Duration::from_secs(5);
const STARTING_POLL_INTERVAL: Duration = Duration::from_millis(40);
const LIVE_POLL_INTERVAL: Duration = Duration::from_millis(250);
const UNAVAILABLE_WAIT_INTERVAL: Duration = Duration::from_millis(500);

static WARN_WAKE_CLOSED: WarnThrottle = WarnThrottle::new();

/// Owning wrapper to transfer an unlocked `CVPixelBuffer` across threads.
pub struct SendPixelBuffer(pub CVPixelBuffer);

// SAFETY: `CVPixelBuffer` is reference-counted with atomic retain/release and
// is stored/transferred exclusively after writing completes.
unsafe impl Send for SendPixelBuffer {}
unsafe impl Sync for SendPixelBuffer {}

/// Emitted whenever a connected phone produces a new `CVPixelBuffer` frame or
/// its stream notice / availability frame state changes.
#[derive(Clone, Debug)]
pub struct PhoneFrame(pub PhoneId);

/// Latest-only frame slot shared between capture threads and GPUI's main thread.
///
/// `epoch` is bumped atomically under `buffer` on [`Self::bump_epoch`] and
/// [`Self::clear`] so any in-flight decode or capture started before
/// unsubscribe, retry, or disconnect cannot write a stale frame afterward.
pub(crate) struct LatestSlot<T> {
    buffer: Mutex<Option<T>>,
    frame_count: AtomicU64,
    epoch: AtomicU64,
    wake_pending: AtomicBool,
}

impl<T> LatestSlot<T> {
    pub(crate) fn new() -> Self {
        Self {
            buffer: Mutex::new(None),
            frame_count: AtomicU64::new(0),
            epoch: AtomicU64::new(0),
            wake_pending: AtomicBool::new(false),
        }
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Publish `value` only if `epoch` still matches `expected_epoch`.
    pub(crate) fn store(&self, value: T, expected_epoch: u64) -> bool {
        let mut guard = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
        if self.epoch.load(Ordering::Acquire) != expected_epoch {
            return false;
        }
        *guard = Some(value);
        self.frame_count.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Publish `value` only while `halted` is false, optional `extra_broken`
    /// is false, and `epoch` still matches `expected_epoch`, synchronized under
    /// `self.buffer` so [`Self::halt`], [`Self::bump_epoch`], and
    /// [`Self::clear`] establish a strict happens-before barrier.
    pub(crate) fn store_if_active(
        &self,
        value: T,
        halted: &AtomicBool,
        extra_broken: Option<&AtomicBool>,
        expected_epoch: u64,
    ) -> bool {
        let mut guard = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
        if halted.load(Ordering::Acquire)
            || extra_broken.is_some_and(|b| b.load(Ordering::Acquire))
            || self.epoch.load(Ordering::Acquire) != expected_epoch
        {
            return false;
        }
        *guard = Some(value);
        self.frame_count.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Atomically flip `flag` to true under `self.buffer`, guaranteeing no
    /// concurrent capture callback holding this flag can publish afterward.
    pub(crate) fn halt(&self, flag: &AtomicBool) {
        let _guard = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
        flag.store(true, Ordering::Release);
    }

    /// Bump `epoch` under `self.buffer` while preserving any cached frame
    /// (used on unsubscribe or retry so stale captures cannot publish).
    pub(crate) fn bump_epoch(&self) {
        let _guard = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
        self.epoch.fetch_add(1, Ordering::AcqRel);
    }

    /// Bump `epoch` and clear the cached frame under `self.buffer` (used when
    /// a phone transitions `available: true -> false`).
    pub(crate) fn clear(&self) {
        let mut guard = self.buffer.lock().unwrap_or_else(|e| e.into_inner());
        self.epoch.fetch_add(1, Ordering::AcqRel);
        *guard = None;
    }

    pub(crate) fn count(&self) -> u64 {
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

pub(crate) type LatestPhoneFrame = LatestSlot<SendPixelBuffer>;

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
        halted: &AtomicBool,
        extra_broken: Option<&AtomicBool>,
        expected_epoch: u64,
    ) -> bool {
        self.store_if_active(SendPixelBuffer(pb), halted, extra_broken, expected_epoch)
    }
}

/// Per-transport frame publishing handle enforcing epoch + halt barriers and
/// coalesced GPUI wake notifications.
#[derive(Clone)]
pub(crate) struct FrameSink {
    latest: Arc<LatestPhoneFrame>,
    expected_epoch: u64,
    halted: Arc<AtomicBool>,
    published: Arc<AtomicU64>,
    wake_tx: mpsc::UnboundedSender<PhoneId>,
    phone_id: PhoneId,
}

impl FrameSink {
    pub(crate) fn new(
        latest: Arc<LatestPhoneFrame>,
        expected_epoch: u64,
        wake_tx: mpsc::UnboundedSender<PhoneId>,
        phone_id: PhoneId,
    ) -> Self {
        Self {
            latest,
            expected_epoch,
            halted: Arc::new(AtomicBool::new(false)),
            published: Arc::new(AtomicU64::new(0)),
            wake_tx,
            phone_id,
        }
    }

    pub(crate) fn phone_id(&self) -> &PhoneId {
        &self.phone_id
    }

    pub(crate) fn published_count(&self) -> u64 {
        self.published.load(Ordering::Acquire)
    }

    pub(crate) fn is_halted(&self) -> bool {
        self.halted.load(Ordering::Acquire)
    }

    /// Halt this transport's sink under the `LatestSlot` mutex barrier. Once
    /// this returns, no clone of this sink can publish another frame.
    pub(crate) fn halt(&self) {
        self.latest.halt(&self.halted);
    }

    /// Halt an auxiliary per-capture flag (for example during in-place
    /// `WindowCapture` replacement) under the same `LatestSlot` mutex barrier.
    pub(crate) fn halt_flag(&self, flag: &AtomicBool) {
        self.latest.halt(flag);
    }

    pub(crate) fn publish(&self, pb: CVPixelBuffer) -> bool {
        self.publish_inner(pb, None)
    }

    pub(crate) fn publish_if_not_broken(&self, pb: CVPixelBuffer, broken: &AtomicBool) -> bool {
        self.publish_inner(pb, Some(broken))
    }

    fn publish_inner(&self, pb: CVPixelBuffer, broken: Option<&AtomicBool>) -> bool {
        if !self
            .latest
            .store_pb_if_active(pb, &self.halted, broken, self.expected_epoch)
        {
            return false;
        }
        self.published.fetch_add(1, Ordering::Release);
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

    /// Bilingual action button label `(English, Chinese)` for this notice.
    ///
    /// Camera-permission notices open System Settings; CoreMediaIO fallback
    /// notices offer `"Retry 60 FPS"` / `"重试 60 FPS"`; stream-unavailable
    /// notices without a Camera-TCC cause (including remote TCP iPhones that
    /// have no 60 FPS CoreMediaIO tier) offer `"Retry"` / `"重试"`.
    #[allow(dead_code)]
    pub fn retry_label_en_zh(&self) -> (&'static str, &'static str) {
        if self.is_camera_permission() {
            ("Open Camera Settings", "打开相机设置")
        } else {
            match self {
                Self::CmioInUseByOtherApp
                | Self::CmioAmbiguousDevice
                | Self::CmioNoFramesTimeout
                | Self::CmioUnavailable(_) => ("Retry 60 FPS", "重试 60 FPS"),
                Self::StreamUnavailable { .. } => ("Retry", "重试"),
                Self::CameraPermissionDenied
                | Self::CameraPermissionRestricted
                | Self::CameraPermissionPending => ("Open Camera Settings", "打开相机设置"),
            }
        }
    }

    /// Localized action button label for this notice via [`crate::i18n::t`].
    #[allow(dead_code)]
    pub fn retry_label(&self) -> &'static str {
        let (en, zh) = self.retry_label_en_zh();
        crate::i18n::t(en, zh)
    }
}

/// Combine a tier-0 degraded notice with the final tier's fault when every tier
/// fails, preserving `needs_camera: true` if tier 0 failed on Camera TCC.
fn combine_unavailable_notice(
    degraded_notice: Option<&PhoneStreamNotice>,
    last_fault: Option<&StreamFault>,
) -> Option<PhoneStreamNotice> {
    let needs_camera = degraded_notice.is_some_and(PhoneStreamNotice::is_camera_permission);
    match last_fault.and_then(|f| f.notice.clone()) {
        Some(PhoneStreamNotice::StreamUnavailable {
            detail,
            needs_camera: nc,
        }) => Some(PhoneStreamNotice::StreamUnavailable {
            detail,
            needs_camera: nc || needs_camera,
        }),
        Some(other) => Some(other),
        None => None,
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

struct TransportSlot {
    tier_idx: usize,
    tier_name: &'static str,
    generation: u64,
    transport: Option<Box<dyn StreamTransport>>,
    sink: FrameSink,
    live: bool,
}

impl TransportSlot {
    fn halt_and_take(&mut self) -> Option<Box<dyn StreamTransport>> {
        self.sink.halt();
        self.transport.take()
    }

    fn drop_background(mut self) {
        if let Some(transport) = self.halt_and_take() {
            std::thread::spawn(move || drop(transport));
        }
    }

    #[cfg(test)]
    fn drop_sync(mut self) {
        drop(self.halt_and_take());
    }
}

impl Drop for TransportSlot {
    fn drop(&mut self) {
        if let Some(transport) = self.halt_and_take() {
            std::thread::spawn(move || drop(transport));
        }
    }
}

fn drop_opt_background(slot: &mut Option<TransportSlot>) {
    if let Some(s) = slot.take() {
        s.drop_background();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SupervisorStatus {
    active_tier: Option<&'static str>,
    active_live: bool,
    unavailable: bool,
    notice: Option<PhoneStreamNotice>,
}

struct PhoneEntry {
    info: Option<PhoneInfo>,
    /// Subscribers (`"peek"`, `"viewer"`, `"card"`) mapped to desired interval ms.
    wants: HashMap<&'static str, u64>,
    latest: Arc<LatestPhoneFrame>,
    /// Name of the currently active [`StreamTier`], if any.
    active_tier: Option<&'static str>,
    /// True while a real-time push tier is actively delivering frames.
    active_live: bool,
    /// True while every tier has failed and the supervisor is in 15 s backoff.
    unavailable: bool,
    /// User-visible reason when capture is degraded or unavailable.
    notice: Option<PhoneStreamNotice>,
    running: bool,
    generation: u64,
    /// Bumped on `available: false -> true` or explicit `retry()`.
    recovery_seq: u64,
    /// Wake channel into the active supervisor task; dropping wakes it to exit.
    signal_tx: Option<mpsc::UnboundedSender<()>>,
}

impl PhoneEntry {
    fn new(info: Option<PhoneInfo>) -> Self {
        Self {
            info,
            wants: HashMap::new(),
            latest: Arc::new(LatestPhoneFrame::new()),
            active_tier: None,
            active_live: false,
            unavailable: false,
            notice: None,
            running: false,
            generation: 0,
            recovery_seq: 0,
            signal_tx: None,
        }
    }

    fn surface_mode(&self) -> SurfaceMode {
        if self.wants.contains_key("viewer") {
            SurfaceMode::Viewer
        } else {
            SurfaceMode::Peek
        }
    }

    fn wake_supervisor(&self) {
        if let Some(tx) = &self.signal_tx {
            let _ = tx.unbounded_send(());
        }
    }

    fn stop_state(&mut self, next_gen: &mut u64) {
        self.latest.bump_epoch();
        self.generation = PhoneStreams::alloc_generation(next_gen);
        self.running = false;
        self.active_tier = None;
        self.active_live = false;
        self.unavailable = false;
        self.notice = None;
        self.signal_tx = None;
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

    /// Active capture degradation or unavailability notice for `id`.
    pub fn stream_notice(&self, id: &str) -> Option<&PhoneStreamNotice> {
        self.entries.get(id).and_then(|e| e.notice.as_ref())
    }

    /// True while a real-time push stream (`cd-hevc`, `cmio`, `wda-mjpeg`,
    /// `scrcpy`, or `sc-window`) is actively delivering frames for `id`, so
    /// Viewer actions don't need to block on a synchronous PNG roundtrip.
    pub fn has_live_stream(&self, id: &str) -> bool {
        self.entries.get(id).is_some_and(|e| e.active_live)
    }

    /// Each phone stream for `debugPhones`: backward-compatible `transport`,
    /// canonical `tier`, liveness, frames received, subscribers, and notice.
    pub fn debug(&self) -> serde_json::Value {
        let map: serde_json::Map<String, serde_json::Value> = self
            .entries
            .iter()
            .map(|(id, e)| {
                let tier = e.active_tier;
                let transport = match tier {
                    Some(name) => tiers::transport_label(name),
                    None if !e.running => "none",
                    None if e.unavailable => "unavailable",
                    None => "none",
                };
                let value = serde_json::json!({
                    "transport": transport,
                    "tier": tier,
                    "live": e.active_live,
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
    /// synchronously on the main thread.
    pub fn push_pixel_buffer(&mut self, id: PhoneId, pb: SendPixelBuffer, cx: &mut Context<Self>) {
        let tx = self.ensure_wake_pump(cx);
        let latest = self
            .entries
            .entry(id.clone())
            .or_insert_with(|| PhoneEntry::new(None))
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
            .or_insert_with(|| PhoneEntry::new(None))
            .latest
            .clone();
        let sink = FrameSink::new(latest.clone(), latest.epoch(), tx, id);

        cx.background_executor()
            .spawn(async move {
                match frame::decode_to_pixel_buffer(&png, Some(1080)) {
                    Ok((pb, _, _)) => {
                        sink.publish(pb);
                    }
                    Err(err) => {
                        log::warn!(
                            "phone stream {}: failed to decode pushed PNG: {err}",
                            sink.phone_id()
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
        let next_gen = &mut self.next_generation;
        let entry = self
            .entries
            .entry(id.clone())
            .or_insert_with(|| PhoneEntry::new(Some(info.clone())));
        let prev_mode = entry.surface_mode();
        let prev_route = entry.info.as_ref().map(|i| i.route);
        let prev_avail = entry.info.as_ref().map(|i| i.available);
        entry.info = Some(info);
        if interval_ms > 0 {
            entry.wants.insert(who, interval_ms);
        } else {
            entry.wants.remove(who);
        }
        if entry.wants.is_empty() {
            entry.stop_state(next_gen);
            return;
        }
        let next_mode = entry.surface_mode();
        let next_route = entry.info.as_ref().map(|i| i.route);
        let next_avail = entry.info.as_ref().map(|i| i.available);
        if entry.running
            && (prev_mode != next_mode || prev_route != next_route || prev_avail != next_avail)
        {
            entry.wake_supervisor();
        }
        if !entry.running {
            entry.running = true;
            let generation = Self::alloc_generation(next_gen);
            entry.generation = generation;
            let (sig_tx, sig_rx) = mpsc::unbounded();
            entry.signal_tx = Some(sig_tx);
            self.start_stream_supervisor(id, generation, tx, sig_rx, cx);
        }
    }

    pub fn stop_subscriber(&mut self, who: &'static str) {
        self.keep_subscriber(who, &[]);
    }

    /// Unsubscribe `who` from every phone but `keep`, leaving kept streams
    /// running (for example Peek swapping which entry of one iPhone it shows).
    pub fn keep_subscriber(&mut self, who: &'static str, keep: &[PhoneId]) {
        let next_gen = &mut self.next_generation;
        for (id, entry) in self.entries.iter_mut() {
            if keep.contains(id) || !entry.wants.contains_key(who) {
                continue;
            }
            let prev_mode = entry.surface_mode();
            entry.wants.remove(who);
            if entry.wants.is_empty() {
                entry.stop_state(next_gen);
            } else if prev_mode != entry.surface_mode() {
                entry.wake_supervisor();
            }
        }
    }

    /// Apply a fresh discovery `PhoneInfo` to an existing stream entry.
    /// Returns `true` when the phone transitioned `available: true -> false`
    /// and its cached frame was cleared (so callers emit [`PhoneFrame`]).
    fn apply_info_update(&mut self, info: &PhoneInfo) -> bool {
        if let Some(entry) = self.entries.get_mut(&info.id) {
            let prev_avail = entry.info.as_ref().is_some_and(|i| i.available);
            let prev_route = entry.info.as_ref().map(|i| i.route);
            let became_unavailable = prev_avail && !info.available;
            let became_available = !prev_avail && info.available;
            let route_changed = prev_route.is_some_and(|r| r != info.route);
            entry.info = Some(info.clone());
            if became_available {
                entry.recovery_seq = entry.recovery_seq.wrapping_add(1);
                entry.wake_supervisor();
            } else if route_changed {
                entry.wake_supervisor();
            }
            if became_unavailable {
                entry.latest.clear();
                entry.active_tier = None;
                entry.active_live = false;
                entry.unavailable = false;
                entry.notice = None;
                entry.wake_supervisor();
                return true;
            }
        }
        false
    }

    /// Apply a fresh discovery view of `info` to an existing stream entry.
    pub fn update_info(&mut self, info: &PhoneInfo, cx: &mut Context<Self>) {
        if self.apply_info_update(info) {
            cx.emit(PhoneFrame(info.id.clone()));
            cx.notify();
        }
    }

    /// Tear down any active transport and bump generation + `recovery_seq` for
    /// `id` while preserving all existing subscribers (`wants`).
    fn prepare_retry(&mut self, id: &str) -> Option<(u64, mpsc::UnboundedReceiver<()>)> {
        let entry = self.entries.get_mut(id)?;
        entry.latest.bump_epoch();
        entry.active_tier = None;
        entry.active_live = false;
        entry.unavailable = false;
        entry.notice = None;
        entry.signal_tx = None;
        entry.recovery_seq = entry.recovery_seq.wrapping_add(1);
        let generation = Self::alloc_generation(&mut self.next_generation);
        entry.generation = generation;
        if entry.wants.is_empty() {
            entry.running = false;
            None
        } else {
            entry.running = true;
            let (sig_tx, sig_rx) = mpsc::unbounded();
            entry.signal_tx = Some(sig_tx);
            Some((generation, sig_rx))
        }
    }

    /// Restart streaming for `id` with cleared retry backoff without dropping
    /// active subscribers (`"viewer"`, `"peek"`, `"card"`).
    pub fn retry(&mut self, id: &PhoneId, cx: &mut Context<Self>) {
        if let Some((generation, sig_rx)) = self.prepare_retry(id) {
            let tx = self.ensure_wake_pump(cx);
            self.start_stream_supervisor(id.clone(), generation, tx, sig_rx, cx);
        }
    }

    pub fn drop_phone(&mut self, id: &str) {
        if let Some(mut entry) = self.entries.remove(id) {
            entry.latest.bump_epoch();
            entry.generation = entry.generation.wrapping_add(1);
            entry.signal_tx = None;
        }
    }

    fn start_stream_supervisor(
        &self,
        id: PhoneId,
        generation: u64,
        wake_tx: mpsc::UnboundedSender<PhoneId>,
        mut signal_rx: mpsc::UnboundedReceiver<()>,
        cx: &mut Context<Self>,
    ) {
        struct Snapshot {
            info: PhoneInfo,
            latest: Arc<LatestPhoneFrame>,
            expected_epoch: u64,
            recovery_seq: u64,
            mode: SurfaceMode,
        }

        cx.spawn(async move |this, cx| {
            let started_at = Instant::now();
            let mut current_route: Option<PhoneRoute> = None;
            let mut policy = TierPolicy::new(0);
            let mut active: Option<TransportSlot> = None;
            let mut probe: Option<TransportSlot> = None;
            let mut degraded_notice: Option<PhoneStreamNotice> = None;
            let mut last_fault: Option<StreamFault> = None;
            let mut notice: Option<PhoneStreamNotice> = None;
            let mut current_mode = SurfaceMode::Peek;
            let mut seen_recovery_seq: Option<u64> = None;
            let mut was_unavailable = false;

            loop {
                let snapshot = this
                    .read_with(cx, |streams, _| {
                        let entry = streams.entries.get(&id)?;
                        if entry.generation != generation || entry.wants.is_empty() {
                            return None;
                        }
                        let info = entry.info.clone()?;
                        Some(Snapshot {
                            info,
                            expected_epoch: entry.latest.epoch(),
                            latest: entry.latest.clone(),
                            recovery_seq: entry.recovery_seq,
                            mode: entry.surface_mode(),
                        })
                    })
                    .ok()
                    .flatten();

                let Some(Snapshot {
                    info,
                    latest,
                    expected_epoch,
                    recovery_seq,
                    mode: desired_mode,
                }) = snapshot
                else {
                    break;
                };

                if !info.available {
                    was_unavailable = true;
                    if active.is_some() || probe.is_some() || policy.state() != TierState::Idle {
                        drop_opt_background(&mut active);
                        drop_opt_background(&mut probe);
                        policy.step(TierEvent::Stop, started_at.elapsed());
                        degraded_notice = None;
                        last_fault = None;
                        notice = None;
                        sync_entry_status(
                            &this,
                            &id,
                            generation,
                            SupervisorStatus {
                                active_tier: None,
                                active_live: false,
                                unavailable: false,
                                notice: None,
                            },
                            cx,
                        );
                    }
                    wait_for_signal_or_timer(&mut signal_rx, UNAVAILABLE_WAIT_INTERVAL, cx).await;
                    continue;
                }

                let route = info.route;
                let route_tiers = tiers::tiers(route);
                let mut pending_action = TierAction::None;

                if current_route != Some(route) {
                    drop_opt_background(&mut active);
                    drop_opt_background(&mut probe);
                    current_route = Some(route);
                    policy = TierPolicy::new(route_tiers.len());
                    degraded_notice = None;
                    last_fault = None;
                    notice = None;
                    current_mode = desired_mode;
                    was_unavailable = false;
                    seen_recovery_seq = Some(recovery_seq);
                    pending_action = policy.step(TierEvent::Start, started_at.elapsed());
                } else if was_unavailable
                    || seen_recovery_seq.is_some_and(|prev| prev != recovery_seq)
                {
                    was_unavailable = false;
                    seen_recovery_seq = Some(recovery_seq);
                    current_mode = desired_mode;
                    drop_opt_background(&mut active);
                    drop_opt_background(&mut probe);
                    degraded_notice = None;
                    last_fault = None;
                    notice = None;
                    pending_action = policy.step(TierEvent::Retry, started_at.elapsed());
                } else {
                    seen_recovery_seq = Some(recovery_seq);

                    // 1) Apply Peek <-> Viewer mode transitions in place.
                    if desired_mode != current_mode {
                        let upgraded_to_viewer = current_mode == SurfaceMode::Peek
                            && desired_mode == SurfaceMode::Viewer;
                        current_mode = desired_mode;

                        if let Some(slot) = active.as_mut()
                            && !apply_set_mode(slot, current_mode, cx).await
                        {
                            // Transport asked to reopen for the new mode.
                            let tier_idx = slot.tier_idx;
                            let tier_gen = slot.generation;
                            drop_opt_background(&mut active);
                            if let Some(tier) = route_tiers.get(tier_idx) {
                                let open_res = open_tier_bg(
                                    *tier,
                                    &info,
                                    latest.clone(),
                                    expected_epoch,
                                    wake_tx.clone(),
                                    id.clone(),
                                    current_mode,
                                    cx,
                                )
                                .await;
                                match open_res {
                                    Ok((transport, sink)) => {
                                        match check_entry_valid(
                                            &this,
                                            &id,
                                            generation,
                                            expected_epoch,
                                            route,
                                            cx,
                                        ) {
                                            ValidCheck::Valid => {
                                                active = Some(TransportSlot {
                                                    tier_idx,
                                                    tier_name: tier.name,
                                                    generation: tier_gen,
                                                    transport: Some(transport),
                                                    sink,
                                                    live: false,
                                                });
                                            }
                                            ValidCheck::Changed => {
                                                sink.halt();
                                                std::thread::spawn(move || drop(transport));
                                                continue;
                                            }
                                            ValidCheck::Gone => {
                                                sink.halt();
                                                std::thread::spawn(move || drop(transport));
                                                break;
                                            }
                                        }
                                    }
                                    Err(fault) => {
                                        log::debug!(
                                            "phone stream {id}: tier {} reopen fault: {}",
                                            tier.name,
                                            fault.detail
                                        );
                                        if tier_idx == 0 {
                                            degraded_notice = fault.notice.clone();
                                        }
                                        last_fault = Some(fault);
                                        pending_action = policy.step(
                                            TierEvent::Fault {
                                                generation: tier_gen,
                                            },
                                            started_at.elapsed(),
                                        );
                                    }
                                }
                            }
                        }

                        if let Some(slot) = probe.as_mut()
                            && !apply_set_mode(slot, current_mode, cx).await
                        {
                            let probe_gen = slot.generation;
                            drop_opt_background(&mut probe);
                            if pending_action == TierAction::None {
                                pending_action = policy.step(
                                    TierEvent::Fault {
                                        generation: probe_gen,
                                    },
                                    started_at.elapsed(),
                                );
                            }
                        }

                        if pending_action == TierAction::None
                            && upgraded_to_viewer
                            && policy.is_degraded()
                            && degraded_notice == Some(PhoneStreamNotice::CameraPermissionPending)
                        {
                            pending_action =
                                policy.step(TierEvent::PromoteNow, started_at.elapsed());
                        }
                    }

                    // 2) Poll active transport health off the main thread.
                    if pending_action == TierAction::None
                        && let Some(slot) = active.as_mut()
                    {
                        match poll_health(slot, cx).await {
                            StreamHealth::Starting => {
                                slot.live = false;
                            }
                            StreamHealth::Live => {
                                let was_live = slot.live;
                                slot.live = true;
                                if !was_live {
                                    if slot.tier_idx == 0 {
                                        degraded_notice = None;
                                        notice = None;
                                    } else {
                                        notice = degraded_notice.clone();
                                    }
                                    pending_action = policy.step(
                                        TierEvent::Live {
                                            generation: slot.generation,
                                        },
                                        started_at.elapsed(),
                                    );
                                }
                            }
                            StreamHealth::Ended(fault) => {
                                let tier_idx = slot.tier_idx;
                                let tier_name = slot.tier_name;
                                let tier_gen = slot.generation;
                                log::debug!(
                                    "phone stream {id}: active tier {tier_name} ended: {}",
                                    fault.detail
                                );
                                drop_opt_background(&mut active);
                                if tier_idx == 0 {
                                    degraded_notice = fault.notice.clone();
                                }
                                last_fault = Some(fault);
                                pending_action = policy.step(
                                    TierEvent::Fault {
                                        generation: tier_gen,
                                    },
                                    started_at.elapsed(),
                                );
                            }
                        }
                    }

                    // 3) Poll promotion probe health if one is in flight.
                    if pending_action == TierAction::None
                        && let Some(slot) = probe.as_mut()
                    {
                        match poll_health(slot, cx).await {
                            StreamHealth::Starting => {}
                            StreamHealth::Live => {
                                slot.live = true;
                                pending_action = policy.step(
                                    TierEvent::Live {
                                        generation: slot.generation,
                                    },
                                    started_at.elapsed(),
                                );
                            }
                            StreamHealth::Ended(fault) => {
                                let probe_gen = slot.generation;
                                let tier_name = slot.tier_name;
                                log::debug!(
                                    "phone stream {id}: promotion probe {tier_name} ended: {}",
                                    fault.detail
                                );
                                drop_opt_background(&mut probe);
                                if fault.notice.is_some() {
                                    degraded_notice = fault.notice.clone();
                                    notice = degraded_notice.clone();
                                }
                                last_fault = Some(fault);
                                pending_action = policy.step(
                                    TierEvent::Fault {
                                        generation: probe_gen,
                                    },
                                    started_at.elapsed(),
                                );
                            }
                        }
                    }

                    // 4) Drive policy timers (15 s promotion / unavailable retry).
                    if pending_action == TierAction::None {
                        let ev = if policy.state() == TierState::Idle && !route_tiers.is_empty() {
                            TierEvent::Start
                        } else {
                            TierEvent::Tick
                        };
                        pending_action = policy.step(ev, started_at.elapsed());
                    }
                }

                // 5) Execute TierPolicy actions (bounded so multi-tier fallbacks
                //    open tier+1 immediately without sleeping between failures).
                let mut exit_supervisor = false;
                let mut restart_loop = false;
                let max_steps = route_tiers.len().saturating_add(3);
                for _ in 0..max_steps {
                    match pending_action {
                        TierAction::None => break,
                        TierAction::Open {
                            tier: tier_idx,
                            generation: tier_gen,
                        } => {
                            drop_opt_background(&mut active);
                            drop_opt_background(&mut probe);
                            let Some(tier) = route_tiers.get(tier_idx).copied() else {
                                break;
                            };
                            let open_res = open_tier_bg(
                                tier,
                                &info,
                                latest.clone(),
                                expected_epoch,
                                wake_tx.clone(),
                                id.clone(),
                                current_mode,
                                cx,
                            )
                            .await;

                            let valid = check_entry_valid(
                                &this,
                                &id,
                                generation,
                                expected_epoch,
                                route,
                                cx,
                            );

                            match valid {
                                ValidCheck::Gone => {
                                    if let Ok((transport, sink)) = open_res {
                                        sink.halt();
                                        std::thread::spawn(move || drop(transport));
                                    }
                                    exit_supervisor = true;
                                    break;
                                }
                                ValidCheck::Changed => {
                                    if let Ok((transport, sink)) = open_res {
                                        sink.halt();
                                        std::thread::spawn(move || drop(transport));
                                    }
                                    restart_loop = true;
                                    break;
                                }
                                ValidCheck::Valid => {}
                            }

                            match open_res {
                                Ok((transport, sink)) => {
                                    let mut slot = TransportSlot {
                                        tier_idx,
                                        tier_name: tier.name,
                                        generation: tier_gen,
                                        transport: Some(transport),
                                        sink,
                                        live: false,
                                    };
                                    match poll_health(&mut slot, cx).await {
                                        StreamHealth::Live => {
                                            slot.live = true;
                                            if tier_idx == 0 {
                                                degraded_notice = None;
                                                notice = None;
                                            } else {
                                                notice = degraded_notice.clone();
                                            }
                                            active = Some(slot);
                                            pending_action = policy.step(
                                                TierEvent::Live {
                                                    generation: tier_gen,
                                                },
                                                started_at.elapsed(),
                                            );
                                        }
                                        StreamHealth::Starting => {
                                            if tier_idx > 0 {
                                                notice = degraded_notice.clone();
                                            }
                                            active = Some(slot);
                                            pending_action = TierAction::None;
                                        }
                                        StreamHealth::Ended(fault) => {
                                            log::debug!(
                                                "phone stream {id}: tier {} ended immediately after open: {}",
                                                tier.name,
                                                fault.detail
                                            );
                                            slot.drop_background();
                                            if tier_idx == 0 {
                                                degraded_notice = fault.notice.clone();
                                            }
                                            last_fault = Some(fault);
                                            pending_action = policy.step(
                                                TierEvent::Fault {
                                                    generation: tier_gen,
                                                },
                                                started_at.elapsed(),
                                            );
                                        }
                                    }
                                }
                                Err(fault) => {
                                    log::debug!(
                                        "phone stream {id}: tier {} open fault: {}",
                                        tier.name,
                                        fault.detail
                                    );
                                    if tier_idx == 0 {
                                        degraded_notice = fault.notice.clone();
                                    }
                                    last_fault = Some(fault);
                                    pending_action = policy.step(
                                        TierEvent::Fault {
                                            generation: tier_gen,
                                        },
                                        started_at.elapsed(),
                                    );
                                }
                            }
                        }
                        TierAction::Promote {
                            tier: tier_idx,
                            generation: probe_gen,
                        } => {
                            drop_opt_background(&mut probe);
                            let Some(tier) = route_tiers.get(tier_idx).copied() else {
                                break;
                            };
                            let open_res = open_tier_bg(
                                tier,
                                &info,
                                latest.clone(),
                                expected_epoch,
                                wake_tx.clone(),
                                id.clone(),
                                current_mode,
                                cx,
                            )
                            .await;

                            let valid = check_entry_valid(
                                &this,
                                &id,
                                generation,
                                expected_epoch,
                                route,
                                cx,
                            );

                            match valid {
                                ValidCheck::Gone => {
                                    if let Ok((transport, sink)) = open_res {
                                        sink.halt();
                                        std::thread::spawn(move || drop(transport));
                                    }
                                    exit_supervisor = true;
                                    break;
                                }
                                ValidCheck::Changed => {
                                    if let Ok((transport, sink)) = open_res {
                                        sink.halt();
                                        std::thread::spawn(move || drop(transport));
                                    }
                                    restart_loop = true;
                                    break;
                                }
                                ValidCheck::Valid => {}
                            }

                            match open_res {
                                Ok((transport, sink)) => {
                                    let mut slot = TransportSlot {
                                        tier_idx,
                                        tier_name: tier.name,
                                        generation: probe_gen,
                                        transport: Some(transport),
                                        sink,
                                        live: false,
                                    };
                                    match poll_health(&mut slot, cx).await {
                                        StreamHealth::Live => {
                                            slot.live = true;
                                            probe = Some(slot);
                                            pending_action = policy.step(
                                                TierEvent::Live {
                                                    generation: probe_gen,
                                                },
                                                started_at.elapsed(),
                                            );
                                        }
                                        StreamHealth::Starting => {
                                            probe = Some(slot);
                                            pending_action = TierAction::None;
                                        }
                                        StreamHealth::Ended(fault) => {
                                            log::debug!(
                                                "phone stream {id}: promotion probe {} ended immediately: {}",
                                                tier.name,
                                                fault.detail
                                            );
                                            slot.drop_background();
                                            if fault.notice.is_some() {
                                                degraded_notice = fault.notice.clone();
                                                notice = degraded_notice.clone();
                                            }
                                            last_fault = Some(fault);
                                            pending_action = policy.step(
                                                TierEvent::Fault {
                                                    generation: probe_gen,
                                                },
                                                started_at.elapsed(),
                                            );
                                        }
                                    }
                                }
                                Err(fault) => {
                                    log::debug!(
                                        "phone stream {id}: promotion probe {} open fault: {}",
                                        tier.name,
                                        fault.detail
                                    );
                                    if fault.notice.is_some() {
                                        degraded_notice = fault.notice.clone();
                                        notice = degraded_notice.clone();
                                    }
                                    last_fault = Some(fault);
                                    pending_action = policy.step(
                                        TierEvent::Fault {
                                            generation: probe_gen,
                                        },
                                        started_at.elapsed(),
                                    );
                                }
                            }
                        }
                        TierAction::CommitPromotion { .. } => {
                            drop_opt_background(&mut active);
                            active = probe.take();
                            degraded_notice = None;
                            notice = None;
                            pending_action = TierAction::None;
                        }
                        TierAction::DropActiveKeepProbe { .. } => {
                            drop_opt_background(&mut active);
                            active = probe.take();
                            pending_action = TierAction::None;
                        }
                        TierAction::Unavailable { .. } => {
                            drop_opt_background(&mut active);
                            drop_opt_background(&mut probe);
                            notice = combine_unavailable_notice(
                                degraded_notice.as_ref(),
                                last_fault.as_ref(),
                            );
                            pending_action = TierAction::None;
                        }
                    }
                }

                if exit_supervisor {
                    break;
                }
                if restart_loop {
                    continue;
                }

                // 6) Publish latest supervisor snapshot to `PhoneEntry`.
                let status = SupervisorStatus {
                    active_tier: active.as_ref().map(|s| s.tier_name),
                    active_live: active
                        .as_ref()
                        .is_some_and(|s| s.live && tiers::is_push_tier(s.tier_name)),
                    unavailable: policy.is_unavailable(),
                    notice: notice.clone(),
                };
                if !sync_entry_status(&this, &id, generation, status, cx) {
                    break;
                }

                // 7) Sleep until the next poll interval or immediate wake signal.
                let any_starting = active.as_ref().is_some_and(|s| !s.live)
                    || probe.as_ref().is_some_and(|s| !s.live);
                let sleep_dur = if any_starting {
                    STARTING_POLL_INTERVAL
                } else {
                    LIVE_POLL_INTERVAL
                };
                wait_for_signal_or_timer(&mut signal_rx, sleep_dur, cx).await;
            }

            drop_opt_background(&mut active);
            drop_opt_background(&mut probe);
        })
        .detach();
    }
}

enum ValidCheck {
    Valid,
    Changed,
    Gone,
}

fn check_entry_valid(
    this: &WeakEntity<PhoneStreams>,
    id: &PhoneId,
    generation: u64,
    expected_epoch: u64,
    route: PhoneRoute,
    cx: &mut gpui::AsyncApp,
) -> ValidCheck {
    this.read_with(cx, |streams, _| {
        let Some(entry) = streams.entries.get(id) else {
            return ValidCheck::Gone;
        };
        if entry.generation != generation || entry.wants.is_empty() {
            return ValidCheck::Gone;
        }
        if !entry.info.as_ref().is_some_and(|i| i.available)
            || entry.latest.epoch() != expected_epoch
            || entry.info.as_ref().map(|i| i.route) != Some(route)
        {
            return ValidCheck::Changed;
        }
        ValidCheck::Valid
    })
    .unwrap_or(ValidCheck::Gone)
}

#[allow(clippy::too_many_arguments)]
async fn open_tier_bg(
    tier: StreamTier,
    info: &PhoneInfo,
    latest: Arc<LatestPhoneFrame>,
    expected_epoch: u64,
    wake_tx: mpsc::UnboundedSender<PhoneId>,
    phone_id: PhoneId,
    mode: SurfaceMode,
    cx: &mut gpui::AsyncApp,
) -> Result<(Box<dyn StreamTransport>, FrameSink), StreamFault> {
    let info_bg = info.clone();
    let sink = FrameSink::new(latest, expected_epoch, wake_tx, phone_id);
    let sink_handle = sink.clone();
    let open_fn = tier.open;
    let res = cx
        .background_executor()
        .spawn(async move { (open_fn)(&info_bg, StreamCtx { sink, mode }) })
        .await;
    match res {
        Ok(transport) => Ok((transport, sink_handle)),
        Err(fault) => {
            sink_handle.halt();
            Err(fault)
        }
    }
}

async fn poll_health(slot: &mut TransportSlot, cx: &mut gpui::AsyncApp) -> StreamHealth {
    let Some(mut transport) = slot.transport.take() else {
        return StreamHealth::Ended(StreamFault {
            notice: None,
            detail: "stream transport missing".into(),
        });
    };
    let (transport, health) = cx
        .background_executor()
        .spawn(async move {
            let health = transport.health();
            (transport, health)
        })
        .await;
    slot.transport = Some(transport);
    health
}

async fn apply_set_mode(
    slot: &mut TransportSlot,
    mode: SurfaceMode,
    cx: &mut gpui::AsyncApp,
) -> bool {
    let Some(mut transport) = slot.transport.take() else {
        return false;
    };
    let (transport, ok) = cx
        .background_executor()
        .spawn(async move {
            let ok = transport.set_mode(mode);
            (transport, ok)
        })
        .await;
    slot.transport = Some(transport);
    ok
}

async fn wait_for_signal_or_timer(
    signal_rx: &mut mpsc::UnboundedReceiver<()>,
    dur: Duration,
    cx: &mut gpui::AsyncApp,
) {
    let timer = pin!(cx.background_executor().timer(dur));
    let sig = pin!(signal_rx.next());
    let _ = futures::future::select(sig, timer).await;
    while signal_rx.try_recv().is_ok() {}
}

/// Synchronize active tier, liveness, unavailability, and notice onto
/// `PhoneEntry`. Returns `false` if this supervisor generation is no longer
/// active.
fn sync_entry_status(
    this: &WeakEntity<PhoneStreams>,
    id: &PhoneId,
    generation: u64,
    status: SupervisorStatus,
    cx: &mut gpui::AsyncApp,
) -> bool {
    this.update(cx, |streams, cx| {
        let Some(entry) = streams.entries.get_mut(id) else {
            return false;
        };
        if entry.generation != generation || entry.wants.is_empty() {
            return false;
        }
        entry.active_tier = status.active_tier;
        entry.active_live = status.active_live;
        entry.unavailable = status.unavailable;
        if entry.notice != status.notice {
            entry.notice = status.notice;
            cx.emit(PhoneFrame(id.clone()));
            cx.notify();
        }
        true
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_video::pixel_buffer::kCVPixelFormatType_420YpCbCr8BiPlanarFullRange;
    use std::sync::atomic::AtomicUsize;

    fn sample_info(id: &str, route: PhoneRoute, available: bool) -> PhoneInfo {
        let platform = route
            .platform()
            .unwrap_or_else(|| PhoneRoute::Adb.platform().unwrap());
        PhoneInfo {
            id: id.to_string(),
            platform,
            route,
            name: "iPhone".to_string(),
            serial: "udid-1".to_string(),
            os_version: None,
            screen_size: (390, 844),
            available,
            status_note: None,
            is_physical: true,
        }
    }

    fn tiny_pixel_buffer() -> CVPixelBuffer {
        CVPixelBuffer::new(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange, 2, 2, None)
            .expect("allocate 2x2 CVPixelBuffer")
    }

    /// Controlled `StreamTransport` for deterministic supervisor tests.
    struct FakeTransportHandle {
        health: Mutex<StreamHealth>,
        mode_accepts: AtomicBool,
        modes_seen: Mutex<Vec<SurfaceMode>>,
        dropped: AtomicBool,
        sink: FrameSink,
    }

    impl FakeTransportHandle {
        fn set_health(&self, h: StreamHealth) {
            *self.health.lock().unwrap() = h;
        }

        fn emit_frame(&self) -> bool {
            self.sink.publish(tiny_pixel_buffer())
        }

        fn is_dropped(&self) -> bool {
            self.dropped.load(Ordering::Acquire)
        }

        fn modes_seen(&self) -> Vec<SurfaceMode> {
            self.modes_seen.lock().unwrap().clone()
        }
    }

    struct FakeStreamTransport {
        handle: Arc<FakeTransportHandle>,
    }

    impl StreamTransport for FakeStreamTransport {
        fn health(&mut self) -> StreamHealth {
            self.handle.health.lock().unwrap().clone()
        }

        fn set_mode(&mut self, mode: SurfaceMode) -> bool {
            self.handle.modes_seen.lock().unwrap().push(mode);
            self.handle.mode_accepts.load(Ordering::Acquire)
        }
    }

    impl Drop for FakeStreamTransport {
        fn drop(&mut self) {
            self.handle.sink.halt();
            self.handle.dropped.store(true, Ordering::Release);
        }
    }

    type FakeOpener =
        Box<dyn FnMut(usize, StreamCtx) -> Result<Box<dyn StreamTransport>, StreamFault>>;

    /// Synchronous test harness mirroring `start_stream_supervisor`'s exact
    /// `TierPolicy` + `StreamTransport` state transitions.
    struct TestSupervisor {
        tier_names: Vec<&'static str>,
        policy: TierPolicy,
        active: Option<TransportSlot>,
        probe: Option<TransportSlot>,
        degraded_notice: Option<PhoneStreamNotice>,
        last_fault: Option<StreamFault>,
        notice: Option<PhoneStreamNotice>,
        latest: Arc<LatestPhoneFrame>,
        wake_tx: mpsc::UnboundedSender<PhoneId>,
        mode: SurfaceMode,
        opener: FakeOpener,
    }

    impl TestSupervisor {
        fn new(tier_names: Vec<&'static str>, opener: FakeOpener) -> Self {
            let (wake_tx, _rx) = mpsc::unbounded();
            let policy = TierPolicy::new(tier_names.len());
            Self {
                tier_names,
                policy,
                active: None,
                probe: None,
                degraded_notice: None,
                last_fault: None,
                notice: None,
                latest: Arc::new(LatestPhoneFrame::new()),
                wake_tx,
                mode: SurfaceMode::Viewer,
                opener,
            }
        }

        fn drop_active(&mut self) {
            if let Some(s) = self.active.take() {
                s.drop_sync();
            }
        }

        fn drop_probe(&mut self) {
            if let Some(s) = self.probe.take() {
                s.drop_sync();
            }
        }

        fn start(&mut self, now: Duration) {
            let act = self.policy.step(TierEvent::Start, now);
            self.run_actions(act, now);
        }

        fn retry(&mut self, now: Duration) {
            self.drop_active();
            self.drop_probe();
            self.degraded_notice = None;
            self.last_fault = None;
            self.notice = None;
            let act = self.policy.step(TierEvent::Retry, now);
            self.run_actions(act, now);
        }

        fn set_mode(&mut self, mode: SurfaceMode, now: Duration) {
            self.mode = mode;
            let mut act = TierAction::None;
            if let Some(slot) = self.active.as_mut()
                && !slot.transport.as_mut().unwrap().set_mode(mode)
            {
                let tier_idx = slot.tier_idx;
                let tier_gen = slot.generation;
                self.drop_active();
                let sink = FrameSink::new(
                    self.latest.clone(),
                    self.latest.epoch(),
                    self.wake_tx.clone(),
                    "test:phone".into(),
                );
                let sink_handle = sink.clone();
                match (self.opener)(tier_idx, StreamCtx { sink, mode }) {
                    Ok(transport) => {
                        self.active = Some(TransportSlot {
                            tier_idx,
                            tier_name: self.tier_names[tier_idx],
                            generation: tier_gen,
                            transport: Some(transport),
                            sink: sink_handle,
                            live: false,
                        });
                    }
                    Err(fault) => {
                        sink_handle.halt();
                        if tier_idx == 0 {
                            self.degraded_notice = fault.notice.clone();
                        }
                        self.last_fault = Some(fault);
                        act = self.policy.step(
                            TierEvent::Fault {
                                generation: tier_gen,
                            },
                            now,
                        );
                    }
                }
            }
            self.run_actions(act, now);
        }

        fn tick(&mut self, now: Duration) {
            let mut act = TierAction::None;
            if let Some(slot) = self.active.as_mut() {
                match slot.transport.as_mut().unwrap().health() {
                    StreamHealth::Starting => slot.live = false,
                    StreamHealth::Live => {
                        let was_live = slot.live;
                        slot.live = true;
                        if !was_live {
                            if slot.tier_idx == 0 {
                                self.degraded_notice = None;
                                self.notice = None;
                            } else {
                                self.notice = self.degraded_notice.clone();
                            }
                            act = self.policy.step(
                                TierEvent::Live {
                                    generation: slot.generation,
                                },
                                now,
                            );
                        }
                    }
                    StreamHealth::Ended(fault) => {
                        let tier_idx = slot.tier_idx;
                        let tier_gen = slot.generation;
                        self.drop_active();
                        if tier_idx == 0 {
                            self.degraded_notice = fault.notice.clone();
                        }
                        self.last_fault = Some(fault);
                        act = self.policy.step(
                            TierEvent::Fault {
                                generation: tier_gen,
                            },
                            now,
                        );
                    }
                }
            }
            if act == TierAction::None
                && let Some(slot) = self.probe.as_mut()
            {
                match slot.transport.as_mut().unwrap().health() {
                    StreamHealth::Starting => {}
                    StreamHealth::Live => {
                        slot.live = true;
                        act = self.policy.step(
                            TierEvent::Live {
                                generation: slot.generation,
                            },
                            now,
                        );
                    }
                    StreamHealth::Ended(fault) => {
                        let probe_gen = slot.generation;
                        self.drop_probe();
                        if fault.notice.is_some() {
                            self.degraded_notice = fault.notice.clone();
                            self.notice = self.degraded_notice.clone();
                        }
                        self.last_fault = Some(fault);
                        act = self.policy.step(
                            TierEvent::Fault {
                                generation: probe_gen,
                            },
                            now,
                        );
                    }
                }
            }
            if act == TierAction::None {
                act = self.policy.step(TierEvent::Tick, now);
            }
            self.run_actions(act, now);
        }

        fn run_actions(&mut self, mut act: TierAction, now: Duration) {
            for _ in 0..self.tier_names.len().saturating_add(3) {
                match act {
                    TierAction::None => break,
                    TierAction::Open {
                        tier: tier_idx,
                        generation: tier_gen,
                    } => {
                        self.drop_active();
                        self.drop_probe();
                        let sink = FrameSink::new(
                            self.latest.clone(),
                            self.latest.epoch(),
                            self.wake_tx.clone(),
                            "test:phone".into(),
                        );
                        let sink_handle = sink.clone();
                        match (self.opener)(
                            tier_idx,
                            StreamCtx {
                                sink,
                                mode: self.mode,
                            },
                        ) {
                            Ok(mut transport) => match transport.health() {
                                StreamHealth::Live => {
                                    if tier_idx == 0 {
                                        self.degraded_notice = None;
                                        self.notice = None;
                                    } else {
                                        self.notice = self.degraded_notice.clone();
                                    }
                                    self.active = Some(TransportSlot {
                                        tier_idx,
                                        tier_name: self.tier_names[tier_idx],
                                        generation: tier_gen,
                                        transport: Some(transport),
                                        sink: sink_handle,
                                        live: true,
                                    });
                                    act = self.policy.step(
                                        TierEvent::Live {
                                            generation: tier_gen,
                                        },
                                        now,
                                    );
                                }
                                StreamHealth::Starting => {
                                    if tier_idx > 0 {
                                        self.notice = self.degraded_notice.clone();
                                    }
                                    self.active = Some(TransportSlot {
                                        tier_idx,
                                        tier_name: self.tier_names[tier_idx],
                                        generation: tier_gen,
                                        transport: Some(transport),
                                        sink: sink_handle,
                                        live: false,
                                    });
                                    act = TierAction::None;
                                }
                                StreamHealth::Ended(fault) => {
                                    sink_handle.halt();
                                    drop(transport);
                                    if tier_idx == 0 {
                                        self.degraded_notice = fault.notice.clone();
                                    }
                                    self.last_fault = Some(fault);
                                    act = self.policy.step(
                                        TierEvent::Fault {
                                            generation: tier_gen,
                                        },
                                        now,
                                    );
                                }
                            },
                            Err(fault) => {
                                sink_handle.halt();
                                if tier_idx == 0 {
                                    self.degraded_notice = fault.notice.clone();
                                }
                                self.last_fault = Some(fault);
                                act = self.policy.step(
                                    TierEvent::Fault {
                                        generation: tier_gen,
                                    },
                                    now,
                                );
                            }
                        }
                    }
                    TierAction::Promote {
                        tier: tier_idx,
                        generation: probe_gen,
                    } => {
                        self.drop_probe();
                        let sink = FrameSink::new(
                            self.latest.clone(),
                            self.latest.epoch(),
                            self.wake_tx.clone(),
                            "test:phone".into(),
                        );
                        let sink_handle = sink.clone();
                        match (self.opener)(
                            tier_idx,
                            StreamCtx {
                                sink,
                                mode: self.mode,
                            },
                        ) {
                            Ok(mut transport) => match transport.health() {
                                StreamHealth::Live => {
                                    self.probe = Some(TransportSlot {
                                        tier_idx,
                                        tier_name: self.tier_names[tier_idx],
                                        generation: probe_gen,
                                        transport: Some(transport),
                                        sink: sink_handle,
                                        live: true,
                                    });
                                    act = self.policy.step(
                                        TierEvent::Live {
                                            generation: probe_gen,
                                        },
                                        now,
                                    );
                                }
                                StreamHealth::Starting => {
                                    self.probe = Some(TransportSlot {
                                        tier_idx,
                                        tier_name: self.tier_names[tier_idx],
                                        generation: probe_gen,
                                        transport: Some(transport),
                                        sink: sink_handle,
                                        live: false,
                                    });
                                    act = TierAction::None;
                                }
                                StreamHealth::Ended(fault) => {
                                    sink_handle.halt();
                                    drop(transport);
                                    if fault.notice.is_some() {
                                        self.degraded_notice = fault.notice.clone();
                                        self.notice = self.degraded_notice.clone();
                                    }
                                    self.last_fault = Some(fault);
                                    act = self.policy.step(
                                        TierEvent::Fault {
                                            generation: probe_gen,
                                        },
                                        now,
                                    );
                                }
                            },
                            Err(fault) => {
                                sink_handle.halt();
                                if fault.notice.is_some() {
                                    self.degraded_notice = fault.notice.clone();
                                    self.notice = self.degraded_notice.clone();
                                }
                                self.last_fault = Some(fault);
                                act = self.policy.step(
                                    TierEvent::Fault {
                                        generation: probe_gen,
                                    },
                                    now,
                                );
                            }
                        }
                    }
                    TierAction::CommitPromotion { .. } => {
                        self.drop_active();
                        self.active = self.probe.take();
                        self.degraded_notice = None;
                        self.notice = None;
                        act = TierAction::None;
                    }
                    TierAction::DropActiveKeepProbe { .. } => {
                        self.drop_active();
                        self.active = self.probe.take();
                        act = TierAction::None;
                    }
                    TierAction::Unavailable { .. } => {
                        self.drop_active();
                        self.drop_probe();
                        self.notice = combine_unavailable_notice(
                            self.degraded_notice.as_ref(),
                            self.last_fault.as_ref(),
                        );
                        act = TierAction::None;
                    }
                }
            }
        }
    }

    #[test]
    fn supervisor_fault_fallback_promotion_retry_and_drop_stops_publishing() {
        type TierHandles = Arc<Mutex<Vec<(usize, Arc<FakeTransportHandle>)>>>;
        let handles: TierHandles = Arc::default();
        let tier0_opens = Arc::new(AtomicUsize::new(0));
        let handles_in = handles.clone();
        let tier0_opens_in = tier0_opens.clone();

        let mut sup = TestSupervisor::new(
            vec!["cmio", "wda-mjpeg"],
            Box::new(move |tier, ctx| {
                if tier == 0 {
                    let n = tier0_opens_in.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        // First open: Camera permission denied.
                        return Err(StreamFault {
                            notice: Some(PhoneStreamNotice::CameraPermissionDenied),
                            detail: "denied".into(),
                        });
                    }
                    if n == 1 {
                        // First 15 s promotion probe: still denied.
                        return Err(StreamFault {
                            notice: Some(PhoneStreamNotice::CameraPermissionDenied),
                            detail: "still denied".into(),
                        });
                    }
                }
                let h = Arc::new(FakeTransportHandle {
                    health: Mutex::new(StreamHealth::Starting),
                    mode_accepts: AtomicBool::new(true),
                    modes_seen: Mutex::new(Vec::new()),
                    dropped: AtomicBool::new(false),
                    sink: ctx.sink,
                });
                handles_in.lock().unwrap().push((tier, h.clone()));
                Ok(Box::new(FakeStreamTransport { handle: h }))
            }),
        );

        // 1) Start at t=0s: tier 0 fails -> tier 1 opens immediately with degraded notice.
        sup.start(Duration::from_secs(0));
        assert_eq!(sup.active.as_ref().map(|s| s.tier_name), Some("wda-mjpeg"));
        assert_eq!(sup.notice, Some(PhoneStreamNotice::CameraPermissionDenied));
        let tier1_h = handles.lock().unwrap()[0].1.clone();
        assert!(tier1_h.emit_frame());
        tier1_h.set_health(StreamHealth::Live);
        sup.tick(Duration::from_secs(1));
        assert!(sup.active.as_ref().unwrap().live);
        assert_eq!(sup.latest.count(), 1);

        // 2) Mode change applies in place without restarting tier 1.
        sup.set_mode(SurfaceMode::Peek, Duration::from_secs(2));
        assert_eq!(tier1_h.modes_seen(), vec![SurfaceMode::Peek]);
        assert!(!tier1_h.is_dropped());

        // 3) At t=15s: promotion probe fails -> tier 1 keeps streaming seamlessly.
        sup.tick(Duration::from_secs(15));
        assert_eq!(tier0_opens.load(Ordering::SeqCst), 2);
        assert_eq!(sup.active.as_ref().map(|s| s.tier_name), Some("wda-mjpeg"));
        assert!(!tier1_h.is_dropped());
        assert!(tier1_h.emit_frame());
        assert_eq!(sup.latest.count(), 2);

        // 4) At t=30s: second promotion probe opens tier 0 (Starting) while tier 1 stays live.
        sup.tick(Duration::from_secs(30));
        assert_eq!(tier0_opens.load(Ordering::SeqCst), 3);
        assert!(sup.probe.is_some());
        assert!(!tier1_h.is_dropped());
        let tier0_h = handles.lock().unwrap()[1].1.clone();

        // Tier 0 delivers a frame and goes Live -> promotion commits, tier 1 drops, notice clears.
        assert!(tier0_h.emit_frame());
        tier0_h.set_health(StreamHealth::Live);
        sup.tick(Duration::from_secs(31));
        assert_eq!(sup.active.as_ref().map(|s| s.tier_name), Some("cmio"));
        assert!(sup.probe.is_none());
        assert_eq!(sup.notice, None);
        assert!(tier1_h.is_dropped());

        // Drop-stops-publishing invariant: dropped tier 1 cannot publish any further frames.
        let count_before = sup.latest.count();
        assert!(!tier1_h.emit_frame());
        assert_eq!(sup.latest.count(), count_before);

        // 5) Explicit retry drops current tier 0 and reopens tier 0 fresh.
        sup.retry(Duration::from_secs(32));
        assert!(tier0_h.is_dropped());
        assert!(!tier0_h.emit_frame());
        assert_eq!(tier0_opens.load(Ordering::SeqCst), 4);
        assert_eq!(sup.active.as_ref().map(|s| s.tier_name), Some("cmio"));
    }

    #[test]
    fn supervisor_set_mode_false_reopens_current_tier_and_all_tiers_failed_combines_notice() {
        let opens = Arc::new(AtomicUsize::new(0));
        let opens_in = opens.clone();
        let handles: Arc<Mutex<Vec<Arc<FakeTransportHandle>>>> = Arc::default();
        let handles_in = handles.clone();

        let mut sup = TestSupervisor::new(
            vec!["cmio", "wda-mjpeg"],
            Box::new(move |tier, ctx| {
                let n = opens_in.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    let h = Arc::new(FakeTransportHandle {
                        health: Mutex::new(StreamHealth::Live),
                        mode_accepts: AtomicBool::new(false),
                        modes_seen: Mutex::new(Vec::new()),
                        dropped: AtomicBool::new(false),
                        sink: ctx.sink,
                    });
                    handles_in.lock().unwrap().push(h.clone());
                    return Ok(Box::new(FakeStreamTransport { handle: h }));
                }
                if tier == 0 {
                    return Err(StreamFault {
                        notice: Some(PhoneStreamNotice::CameraPermissionDenied),
                        detail: "denied".into(),
                    });
                }
                Err(StreamFault {
                    notice: Some(PhoneStreamNotice::StreamUnavailable {
                        detail: "port 9100 refused".into(),
                        needs_camera: false,
                    }),
                    detail: "port 9100 refused".into(),
                })
            }),
        );

        sup.start(Duration::from_secs(0));
        assert_eq!(sup.active.as_ref().map(|s| s.tier_name), Some("cmio"));

        // set_mode returns false -> reopens tier 0 -> fails (CameraDenied) ->
        // falls back to tier 1 -> fails (port 9100 refused) -> Unavailable with needs_camera=true.
        sup.set_mode(SurfaceMode::Peek, Duration::from_secs(1));
        assert!(handles.lock().unwrap()[0].is_dropped());
        assert!(sup.policy.is_unavailable());
        assert_eq!(
            sup.notice,
            Some(PhoneStreamNotice::StreamUnavailable {
                detail: "port 9100 refused".into(),
                needs_camera: true,
            })
        );
    }

    #[test]
    fn drop_stops_publishing_under_concurrent_producer_thread() {
        let latest = Arc::new(LatestPhoneFrame::new());
        let (tx, _rx) = mpsc::unbounded();
        let sink = FrameSink::new(latest.clone(), latest.epoch(), tx, "test:concurrent".into());
        let stop_thread = Arc::new(AtomicBool::new(false));
        let sink_worker = sink.clone();
        let stop_worker = stop_thread.clone();

        struct ThreadedTransport {
            sink: FrameSink,
        }
        impl StreamTransport for ThreadedTransport {
            fn health(&mut self) -> StreamHealth {
                StreamHealth::Live
            }
        }
        impl Drop for ThreadedTransport {
            fn drop(&mut self) {
                self.sink.halt();
            }
        }

        let transport = Box::new(ThreadedTransport { sink });
        let worker = std::thread::spawn(move || {
            while !stop_worker.load(Ordering::Relaxed) {
                let _ = sink_worker.publish(tiny_pixel_buffer());
                std::thread::yield_now();
            }
        });

        // Wait until at least one frame has published.
        let deadline = Instant::now() + Duration::from_secs(2);
        while latest.count() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(latest.count() > 0);

        // Drop transport while producer thread keeps calling `sink.publish()`.
        drop(transport);
        let count_after_drop = latest.count();
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(
            latest.count(),
            count_after_drop,
            "zero frames may publish after StreamTransport::drop returns"
        );

        stop_thread.store(true, Ordering::Relaxed);
        worker.join().unwrap();
    }

    #[test]
    fn latest_slot_rejects_stale_epoch_stores_after_clear_and_bump() {
        let slot = LatestSlot::<u32>::new();
        let e0 = slot.epoch();
        assert!(slot.store(10, e0));
        assert_eq!(slot.get_copy(), Some(10));
        assert_eq!(slot.count(), 1);

        slot.bump_epoch();
        assert_eq!(slot.get_copy(), Some(10));
        let e1 = slot.epoch();
        assert_ne!(e0, e1);
        assert!(!slot.store(99, e0));

        slot.clear();
        assert_eq!(slot.get_copy(), None);
        let e2 = slot.epoch();
        assert_ne!(e1, e2);

        let halted = AtomicBool::new(false);
        assert!(!slot.store_if_active(88, &halted, None, e1));
        assert!(slot.store_if_active(42, &halted, None, e2));
        assert_eq!(slot.get_copy(), Some(42));
        assert_eq!(slot.count(), 2);

        slot.halt(&halted);
        assert!(!slot.store_if_active(77, &halted, None, e2));
        assert_eq!(slot.get_copy(), Some(42));
    }

    #[test]
    fn retry_preserves_wants_and_debug_exposes_both_transport_and_tier() {
        let mut streams = PhoneStreams::new();
        let id = "ios-usb:udid-1".to_string();
        let mut entry = PhoneEntry::new(Some(sample_info(&id, PhoneRoute::IosWda, true)));
        entry.wants.insert("viewer", 90);
        entry.wants.insert("peek", 1200);
        entry.wants.insert("card", 250);
        entry.active_tier = Some("wda-mjpeg");
        entry.active_live = true;
        entry.notice = Some(PhoneStreamNotice::CameraPermissionDenied);
        entry.running = true;
        entry.generation = 1;
        streams.entries.insert(id.clone(), entry);
        streams.next_generation = 2;

        let dbg = streams.debug();
        assert_eq!(dbg[&id]["transport"], "mjpeg");
        assert_eq!(dbg[&id]["tier"], "wda-mjpeg");
        assert_eq!(dbg[&id]["live"], true);
        assert_eq!(dbg[&id]["notice"], "camera_denied");
        assert!(streams.has_live_stream(&id));

        let (new_gen, _rx) = streams
            .prepare_retry(&id)
            .expect("active wants should schedule new supervisor");
        assert_eq!(new_gen, 2);
        let entry = streams.entries.get(&id).unwrap();
        assert_eq!(entry.generation, 2);
        assert_eq!(entry.recovery_seq, 1);
        assert!(entry.notice.is_none());
        assert!(entry.active_tier.is_none());
        assert!(!entry.active_live);
        assert!(entry.running);
        assert_eq!(entry.wants.get("viewer"), Some(&90));
        assert_eq!(entry.wants.get("peek"), Some(&1200));
        assert_eq!(entry.wants.get("card"), Some(&250));

        // Transition available: true -> false clears latest + bumps epoch.
        let epoch_before = entry.latest.epoch();
        assert!(streams.apply_info_update(&sample_info(&id, PhoneRoute::IosWda, false)));
        let entry = streams.entries.get(&id).unwrap();
        assert!(entry.latest.epoch() > epoch_before);
        let seq_before_recovery = entry.recovery_seq;

        // Transition available: false -> true bumps recovery_seq.
        assert!(!streams.apply_info_update(&sample_info(&id, PhoneRoute::IosWda, true)));
        let entry = streams.entries.get(&id).unwrap();
        assert_eq!(entry.recovery_seq, seq_before_recovery + 1);

        // Empty wants: prepare_retry bumps generation without starting a supervisor.
        streams.entries.get_mut(&id).unwrap().wants.clear();
        assert!(streams.prepare_retry(&id).is_none());
        let entry = streams.entries.get(&id).unwrap();
        assert_eq!(entry.generation, 3);
        assert!(!entry.running);
    }

    #[test]
    fn stream_notice_retry_labels_distinguish_camera_cmio_and_remote_unavailable() {
        assert_eq!(
            PhoneStreamNotice::CameraPermissionDenied.retry_label_en_zh(),
            ("Open Camera Settings", "打开相机设置")
        );
        assert_eq!(
            PhoneStreamNotice::CmioInUseByOtherApp.retry_label_en_zh(),
            ("Retry 60 FPS", "重试 60 FPS")
        );
        assert_eq!(
            PhoneStreamNotice::CmioNoFramesTimeout.retry_label_en_zh(),
            ("Retry 60 FPS", "重试 60 FPS")
        );
        assert_eq!(
            PhoneStreamNotice::StreamUnavailable {
                detail: "port 9100 refused".into(),
                needs_camera: true,
            }
            .retry_label_en_zh(),
            ("Open Camera Settings", "打开相机设置")
        );
        assert_eq!(
            PhoneStreamNotice::StreamUnavailable {
                detail: "connection refused".into(),
                needs_camera: false,
            }
            .retry_label_en_zh(),
            ("Retry", "重试")
        );
    }

    #[test]
    fn combine_unavailable_notice_preserves_camera_tcc_requirement_only_when_relevant() {
        let mjpeg_fault = StreamFault {
            notice: Some(PhoneStreamNotice::StreamUnavailable {
                detail: "port 9100 refused".into(),
                needs_camera: false,
            }),
            detail: "port 9100 refused".into(),
        };
        assert_eq!(
            combine_unavailable_notice(
                Some(&PhoneStreamNotice::CameraPermissionDenied),
                Some(&mjpeg_fault)
            ),
            Some(PhoneStreamNotice::StreamUnavailable {
                detail: "port 9100 refused".into(),
                needs_camera: true,
            })
        );
        assert_eq!(
            combine_unavailable_notice(None, Some(&mjpeg_fault)),
            Some(PhoneStreamNotice::StreamUnavailable {
                detail: "port 9100 refused".into(),
                needs_camera: false,
            })
        );
        let cd_fault = StreamFault {
            notice: None,
            detail: "CoreDevice stream not connected yet (Phase 3a)".into(),
        };
        assert_eq!(combine_unavailable_notice(None, Some(&cd_fault)), None);
    }
}
