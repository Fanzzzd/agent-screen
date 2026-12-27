//! Per-Agent-Display stream state and the pure plans for what `Streams::want` should do.

use crate::mac::capture::{Capture, Latest};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Subscribers that read frames off the main thread (`Latest`) and do not need
/// GPUI `NewFrame` main-thread wakeups.
pub(super) fn is_ui_subscriber(who: &str) -> bool {
    !matches!(who, "agent" | "agent-warm" | "web")
}

/// Minimum interval (in nanoseconds) between main-thread UI wakeups when
/// capture runs faster than any UI view asked for (for example, 30 fps for
/// `"agent"` while only `"peek"` at 12 fps wants UI frames).
/// Returns `0` when every frame should wake UI, or `u64::MAX` when no UI
/// subscriber is present.
pub(super) fn ui_wake_interval_ns(running_fps: i32, ui_fps: i32) -> u64 {
    if ui_fps <= 0 {
        u64::MAX
    } else if ui_fps >= running_fps {
        0
    } else {
        1_000_000_000 / u64::from(ui_fps.unsigned_abs())
    }
}

pub(super) struct Stream {
    pub(super) capture: Option<Arc<Capture>>,
    /// A capture is starting on a background thread.
    pub(super) starting: bool,
    /// Failed starts in a row.
    pub(super) failures: u32,
    /// Earliest instant a failed start's backoff expires.
    pub(super) retry_at: Option<Instant>,
    /// What `running` says, for reconfigurations on other threads.
    pub(super) target: Arc<Mutex<(i32, (u32, u32))>>,
    pub(super) latest: Arc<Latest>,
    /// Coalesces `wake` notifications so at most one pending wake per display
    /// sits in the channel.
    pub(super) wake_pending: Arc<AtomicBool>,
    /// Minimum nanoseconds between main-thread UI wakeups (`0` = every frame,
    /// `u64::MAX` = no UI subscribers).
    pub(super) ui_min_interval_ns: Arc<AtomicU64>,
    /// Frame rate and pixel size the capture runs at.
    pub(super) running: (i32, (u32, u32)),
    /// Frame rate and pixel size wanted, by subscriber.
    pub(super) wants: HashMap<&'static str, (i32, (u32, u32))>,
    /// Restarts in a row of a stream that showed another screen or that
    /// macOS stopped, since its last frame that showed the display.
    pub(super) breaks: u32,
    /// Restarts of broken streams so far, for `debugStreams`.
    pub(super) repairs: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WantPlan {
    NoOp,
    Start,
    Stop,
    RestartFresh { start_now: bool },
    Reconfigure,
}

impl Stream {
    pub(super) fn new() -> Self {
        Self {
            capture: None,
            starting: false,
            failures: 0,
            retry_at: None,
            target: Arc::default(),
            latest: Arc::new(Latest::default()),
            wake_pending: Arc::new(AtomicBool::new(false)),
            ui_min_interval_ns: Arc::new(AtomicU64::new(u64::MAX)),
            running: (0, (0, 0)),
            wants: HashMap::new(),
            breaks: 0,
            repairs: 0,
        }
    }

    /// Cancel demand, including reconfigurations waiting off the UI thread.
    fn stop_sharing(&mut self) {
        self.wants.clear();
        self.running = (0, (0, 0));
        *self.target.lock() = self.running;
        self.retry_at = None;
        self.latest.count_changes(false);
        self.ui_min_interval_ns.store(u64::MAX, Ordering::Relaxed);
    }

    pub(super) fn suspend(&mut self) -> Option<Arc<Capture>> {
        if self.latest.stop() {
            self.latest = Arc::default();
            self.latest.count_changes(self.wants.contains_key("agent"));
        } else {
            self.stop_sharing();
        }
        self.starting = false;
        self.capture.take()
    }

    /// The stream should run, yet no capture runs or is starting.
    pub(super) fn idle(&self) -> bool {
        !self.latest.user_stopped()
            && self.running.0 > 0
            && self.capture.is_none()
            && !self.starting
    }

    /// Update subscriber desires and return the platform capture transition
    /// needed now (M7).
    pub(super) fn apply_want(
        &mut self,
        who: &'static str,
        fps: i32,
        pixels: (u32, u32),
        has_capture: bool,
        has_frame: bool,
        now: Instant,
    ) -> WantPlan {
        if self.latest.user_stopped() {
            return WantPlan::NoOp;
        }
        let newly_wanted = fps > 0 && !self.wants.contains_key(who);
        if fps > 0 {
            self.wants.insert(who, (fps, pixels));
        } else {
            self.wants.remove(who);
        }
        let should_count = self.wants.contains_key("agent");
        if should_count != self.latest.counting() {
            self.latest.count_changes(should_count);
        }
        let wanted = self
            .wants
            .values()
            .fold((0, (0, 0)), |(f, (w, h)), &(fps, (pw, ph))| {
                (f.max(fps), (w.max(pw), h.max(ph)))
            });
        let ui_fps = self
            .wants
            .iter()
            .filter(|(k, _)| is_ui_subscriber(k))
            .map(|(_, &(fps, _))| fps)
            .max()
            .unwrap_or(0);
        self.ui_min_interval_ns
            .store(ui_wake_interval_ns(wanted.0, ui_fps), Ordering::Relaxed);
        if wanted == self.running {
            let is_idle = self.running.0 > 0 && !has_capture && !self.starting;
            if is_idle && should_wake_idle_stream(newly_wanted, self.retry_at, now) {
                self.breaks = 0;
                return WantPlan::Start;
            }
            return WantPlan::NoOp;
        }
        let before = self.running;
        if before.0 == 0 && wanted.0 > 0 {
            self.latest.clear();
        }
        self.running = wanted;
        *self.target.lock() = wanted;
        if wanted.0 == 0 {
            if has_capture {
                WantPlan::Stop
            } else {
                WantPlan::NoOp
            }
        } else if needs_fresh_stream(before, wanted, has_frame) && has_capture {
            self.breaks = 0;
            WantPlan::RestartFresh {
                start_now: !self.starting,
            }
        } else if has_capture {
            WantPlan::Reconfigure
        } else if !self.starting && should_wake_idle_stream(true, self.retry_at, now) {
            self.breaks = 0;
            WantPlan::Start
        } else {
            WantPlan::NoOp
        }
    }
    /// Update `breaks`/`repairs` for a broken capture of `serial` and return
    /// `(drop_cached_frame, wait)` for its restart. Resets `breaks` when
    /// `serial` delivered at least one verified frame, even if UI wakes were
    /// suppressed because no Viewer/Peek/card was open.
    pub(super) fn plan_repair(&mut self, serial: u64) -> (bool, Duration) {
        if self.latest.good_serial.load(Ordering::Relaxed) >= serial {
            self.breaks = 0;
        }
        let drop_cached_frame = self.breaks > 0;
        let wait = match self.breaks {
            0 => Duration::ZERO,
            n => backoff(n - 1),
        };
        self.breaks += 1;
        self.repairs += 1;
        (drop_cached_frame, wait)
    }
}

/// The wait before the `n`th start in a row after the first: 500 ms,
/// doubling up to 30 s.
pub(super) fn backoff(n: u32) -> Duration {
    Duration::from_millis(500)
        .saturating_mul(1 << n.min(6))
        .min(Duration::from_secs(30))
}

/// Whether `to` needs more pixels than `from` in either direction.
pub(super) fn grows(from: (u32, u32), to: (u32, u32)) -> bool {
    to.0 > from.0 || to.1 > from.1
}

/// Whether changing a running capture from `before` to `wanted` should start
/// a fresh `SCStream` rather than reconfiguring in place: only when a view
/// asks for more pixels, or when no frame is cached yet. Raising 1 fps to
/// Peek's 12 fps with a cached frame reconfigures in place without rebuilding
/// every display's stream on hover.
pub(super) fn needs_fresh_stream(
    before: (i32, (u32, u32)),
    wanted: (i32, (u32, u32)),
    has_frame: bool,
) -> bool {
    wanted.0 > 0 && (grows(before.1, wanted.1) || !has_frame)
}

/// Whether `want` may start an idle stream immediately: only for a newly added
/// subscriber, and never before a failed start's exponential backoff (`retry_at`)
/// has elapsed.
pub(super) fn should_wake_idle_stream(
    newly_wanted: bool,
    retry_at: Option<Instant>,
    now: Instant,
) -> bool {
    newly_wanted && retry_at.is_none_or(|deadline| now >= deadline)
}
