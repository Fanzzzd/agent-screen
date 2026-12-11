//! Starts the ScreenCaptureKit capture of an Agent Display and routes its frames to the UI wake gate.

use super::wake_gate::{UiWakeGate, WakeAction};
use crate::mac::capture::{Capture, Latest};
use crate::model::DisplayId;
use futures::channel::mpsc::UnboundedSender;
use gpui::BackgroundExecutor;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

/// The channel a display's capture uses to wake the main thread for a new
/// frame, coalesced so at most one wake per display is pending.
#[derive(Clone)]
pub(super) struct Wake {
    pub id: DisplayId,
    pub sender: UnboundedSender<DisplayId>,
    pub pending: Arc<AtomicBool>,
    /// Minimum nanoseconds between UI wakeups (see `plan::ui_wake_interval_ns`).
    pub min_interval_ns: Arc<AtomicU64>,
}

impl Wake {
    fn min_ns(&self) -> u64 {
        self.min_interval_ns.load(Ordering::Relaxed)
    }

    fn send(&self) {
        if !self.pending.swap(true, Ordering::AcqRel) {
            let _ = self.sender.unbounded_send(self.id);
        }
    }
}

/// Start capturing `id` at `fps` and `pixels`. Blocks for 100 ms or more:
/// call it off the main thread. `broken` hears the serial of a capture that
/// shows another screen or that macOS stopped.
pub(super) fn start(
    id: DisplayId,
    pixels: (u32, u32),
    fps: i32,
    latest: Arc<Latest>,
    wake: Wake,
    broken: UnboundedSender<(DisplayId, u64)>,
    bg: BackgroundExecutor,
) -> anyhow::Result<Capture> {
    let started = Instant::now();
    let gate = Arc::new(UiWakeGate::new());
    let result = Capture::start(
        id,
        pixels,
        fps,
        latest,
        move || match gate.on_frame(wake.min_ns(), Instant::now()) {
            WakeAction::Suppress | WakeAction::AlreadyScheduled => {}
            WakeAction::WakeNow => wake.send(),
            WakeAction::ScheduleTrailing { delay, generation } => {
                let (gate, wake, timer) = (gate.clone(), wake.clone(), bg.clone());
                bg.spawn(async move {
                    timer.timer(delay).await;
                    if gate.finish_trailing(generation, wake.min_ns(), Instant::now()) {
                        wake.send();
                    }
                })
                .detach();
            }
        },
        move |serial| {
            let _ = broken.unbounded_send((id, serial));
        },
    );
    log::debug!(
        "capture of display {id} at {fps} fps, {pixels:?}: {:?}",
        started.elapsed()
    );
    result
}
