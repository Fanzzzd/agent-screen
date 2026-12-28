//! Settles the display after input and counts changes while it is active.

use super::super::user_display::is_user_display;
use super::super::windows::opened::{adopt_opened, last_look, latest_action, same_action};
use crate::core::Core;
use crate::mac::windows;
use crate::model::{DEFAULT_SIZE, DisplayId};
use gpui::{AsyncApp, Entity};
use std::time::{Duration, Instant};

/// What the wait after an action is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::control::agent) enum SettleFor {
    /// The agent is about to see or read the result.
    Result,
    /// The agent asked for no picture: the app only has to have taken the
    /// input before the next one arrives.
    NextInput,
}

impl SettleFor {
    /// Whether the wait is over: `changed` says the display changed since
    /// the action, `still` how long ago it last did, `acted` how long ago
    /// the action was.
    ///
    /// An app may draw what an action did a moment after its first change,
    /// as a page that turns red 400 ms after a click whose counter updates
    /// at once (issue #16), so a result waits half a second whatever changed.
    pub(in crate::control::agent) fn is_over(
        self,
        changed: bool,
        still: Duration,
        acted: Duration,
    ) -> bool {
        let least = match self {
            Self::Result => 500,
            Self::NextInput if changed => 0,
            Self::NextInput => 250,
        };
        still >= Duration::from_millis(120) && acted >= Duration::from_millis(least)
    }
}

/// Wait for the display to stop changing after an action, then bring back
/// any window the action grew past the display's edges.
pub(in crate::control::agent) async fn settle_display(
    core: &Entity<Core>,
    id: DisplayId,
    size: (f64, f64),
    purpose: SettleFor,
    cx: &mut AsyncApp,
) {
    if is_user_display(core, id, cx) {
        // Never adopt or move windows on the user's physical display.
        cx.background_executor()
            .timer(Duration::from_millis(120))
            .await;
        return;
    }
    wait_until_still(id, size, purpose, cx).await;
    adopt_opened(core, id, cx).await;
    let moved = cx
        .background_executor()
        .spawn(async move { windows::keep_inside(id) })
        .await;
    if moved {
        wait_until_still(id, size, purpose, cx).await;
    }
    // Some apps resize after the display looked still: Calculator takes
    // over 300 ms to switch to Scientific. Look again a little later.
    let core = core.clone();
    // The action this settle follows: its last look below is its own.
    let action = latest_action(id);
    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut looked = Instant::now();
        for wait in [400, 800] {
            cx.background_executor()
                .timer(Duration::from_millis(wait))
                .await;
            looked = Instant::now();
            adopt_opened(&core, id, cx).await;
            cx.background_executor()
                .spawn(async move { windows::keep_inside(id) })
                .await;
        }
        // A window the action opens up to ADR 0007's 3 s after it is the
        // agent's too, as an image viewer that loads first (#342): look
        // once more a moment after that time ends, once the window has
        // had time to finish showing.
        // Only a window seen by that time may go. The action's readings
        // say which were (`read_windows`): they run off the main thread
        // from the action on, so neither this settle's waits nor a display
        // change that keeps this thread busy, and makes the app show its
        // window late, loses one. Each look takes them in.
        let Some(at) = action else { return };
        let Some(last) = last_look(id, at, looked) else {
            return;
        };
        cx.background_executor()
            .timer(last.saturating_duration_since(Instant::now()))
            .await;
        // A later action has its own settle and its own last look.
        if same_action(id, at) {
            adopt_opened(&core, id, cx).await;
        }
    })
    .detach();
}

/// The small stream that counts a display's changes, at the size it runs.
fn change_pixels(size: (f64, f64)) -> (u32, u32) {
    (416, crate::num::round_u32(416.0 * size.1 / size.0))
}

/// Before an action: have the display's changes counted, so the stream is
/// running by the time the screenshot after it waits for the display to
/// settle. A stream started only then misses changes while it starts.
/// Keeps `"agent-warm"` subscribed for 30 s so the capture stream stays warm
/// without leaving CPU luma counting (`"agent"`) on between settles.
pub(in crate::control::agent) fn watch_for_changes(
    core: &Entity<Core>,
    id: DisplayId,
    cx: &mut AsyncApp,
) {
    if !crate::control::ui_bridge::stream_available() {
        return;
    }
    let size = core
        .read_with(cx, |c, _| c.displays.get(id).map(|d| (d.width, d.height)))
        .unwrap_or(DEFAULT_SIZE);
    let px = change_pixels(size);
    crate::control::ui_bridge::stream_want(id, "agent-warm", 30, px, cx);
    crate::control::ui_bridge::stream_want(id, "agent", 30, px, cx);
    let at = Instant::now();
    let counted = crate::control::ui_bridge::stream_latest(id, cx).and_then(|l| l.counted());
    ACTION_BASE.lock().insert(id, (at, counted));
    AGENT_COUNT_AT.lock().insert(id, at);
    // Safety valve if an action is sent without a follow-up `wait_until_still`
    // (for example, direct control-socket `click`): stop CPU luma scanning
    // after 2 s once no settle wait or in-flight press check holds counting,
    // while keeping `"agent-warm"` alive for 30 s.
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let still_same = AGENT_COUNT_AT.lock().get(&id).copied() == Some(at);
            match safety_timer_step(still_same, count_holds(id)) {
                SafetyTimerStep::Superseded => break,
                SafetyTimerStep::KeepWaiting => {}
                SafetyTimerStep::StopCounting => {
                    AGENT_COUNT_AT.lock().remove(&id);
                    crate::control::ui_bridge::stream_want(id, "agent", 0, (0, 0), cx);
                    break;
                }
            }
        }
    })
    .detach();
    keep_counting(id, cx);
}

/// Process-wide RAII hold that keeps `"agent"` luma change counting active on
/// `id` while a settle wait or an in-flight `shared_app::Watcher` press check
/// runs, so `watch_for_changes`'s 2 s safety timer does not drop the display
/// signal if `AXPress` blocks for more than 2 s. Safe to create and drop on
/// different threads.
pub(in crate::control) struct ChangeCountHold {
    id: DisplayId,
}

impl Drop for ChangeCountHold {
    fn drop(&mut self) {
        let mut map = AGENT_COUNT_HOLDS.lock();
        let next = map.get(&self.id).copied().unwrap_or(1).saturating_sub(1);
        if next == 0 {
            map.remove(&self.id);
        } else {
            map.insert(self.id, next);
        }
    }
}

pub(in crate::control) fn hold_change_counting(id: DisplayId) -> ChangeCountHold {
    let mut map = AGENT_COUNT_HOLDS.lock();
    *map.entry(id).or_default() += 1;
    ChangeCountHold { id }
}

pub(in crate::control::agent) fn count_holds(id: DisplayId) -> usize {
    AGENT_COUNT_HOLDS.lock().get(&id).copied().unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::control::agent) enum SafetyTimerStep {
    Superseded,
    KeepWaiting,
    StopCounting,
}

pub(in crate::control::agent) fn safety_timer_step(
    still_same: bool,
    holds: usize,
) -> SafetyTimerStep {
    if !still_same {
        SafetyTimerStep::Superseded
    } else if holds > 0 {
        SafetyTimerStep::KeepWaiting
    } else {
        SafetyTimerStep::StopCounting
    }
}

/// Keep the display's capture stream warm for 30 s without holding `"agent"`
/// CPU luma counting active between settles.
fn keep_counting(id: DisplayId, cx: &mut AsyncApp) {
    if !crate::control::ui_bridge::stream_available() {
        return;
    }
    let wanted = Instant::now();
    AGENT_ACTIVE.lock().insert(id, wanted);
    cx.spawn(async move |cx: &mut AsyncApp| {
        cx.background_executor()
            .timer(Duration::from_secs(30))
            .await;
        let mut active = AGENT_ACTIVE.lock();
        if active.get(&id).copied() == Some(wanted) {
            active.remove(&id);
            drop(active);
            crate::control::ui_bridge::stream_want(id, "agent-warm", 0, (0, 0), cx);
        }
    })
    .detach();
}

/// Wait until the display stops changing after an action, as `purpose` asks;
/// at most 1.5 s.
/// While agents act, the display streams at 30 fps at thumbnail size, and
/// ScreenCaptureKit only delivers a frame when something changed.
pub(in crate::control::agent) async fn wait_until_still(
    id: DisplayId,
    size: (f64, f64),
    purpose: SettleFor,
    cx: &mut AsyncApp,
) {
    if !crate::control::ui_bridge::stream_available() {
        cx.background_executor()
            .timer(Duration::from_millis(350))
            .await;
        return;
    }
    let px = change_pixels(size);
    crate::control::ui_bridge::stream_want(id, "agent-warm", 30, px, cx);
    crate::control::ui_bridge::stream_want(id, "agent", 30, px, cx);
    let latest = crate::control::ui_bridge::stream_latest(id, cx);
    let hold = hold_change_counting(id);
    let start = Instant::now();
    // The stream has been counting since the action, so no change after it
    // is lost to a stream still starting.
    let (since, base) = ACTION_BASE
        .lock()
        .remove(&id)
        .filter(|(at, _)| at.elapsed() < Duration::from_secs(5))
        .unwrap_or((start, None));
    // Watch `Latest::changes` off the main thread instead of hopping onto the
    // UI thread every 30 ms. Uses the executor's timer so no worker thread blocks.
    let bg = cx.background_executor().clone();
    cx.background_executor()
        .spawn(async move {
            let read_changes = || {
                latest
                    .as_ref()
                    .map(|l| l.changes.load(std::sync::atomic::Ordering::Relaxed))
            };
            let mut last = read_changes();
            let mut quiet_since = start;
            while start.elapsed() < Duration::from_millis(1500) {
                let now = read_changes();
                if now != last {
                    last = now;
                    quiet_since = Instant::now();
                }
                let changed = base.is_some() && now != base;
                if purpose.is_over(changed, quiet_since.elapsed(), since.elapsed()) {
                    break;
                }
                bg.timer(Duration::from_millis(10)).await;
            }
        })
        .await;
    drop(hold);
    if count_holds(id) == 0 {
        AGENT_COUNT_AT.lock().remove(&id);
        crate::control::ui_bridge::stream_want(id, "agent", 0, (0, 0), cx);
    }
    keep_counting(id, cx);
}

/// Process-wide change-counting state per display (not `thread_local!`, so
/// holds created or dropped on background threads stay visible to main-thread
/// timers without count drift).
static AGENT_ACTIVE: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<DisplayId, Instant>>,
> = std::sync::LazyLock::new(Default::default);
/// When an action began, and the changes counted by then.
type ActionBase = (Instant, Option<u64>);
static ACTION_BASE: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<DisplayId, ActionBase>>,
> = std::sync::LazyLock::new(Default::default);
static AGENT_COUNT_AT: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<DisplayId, Instant>>,
> = std::sync::LazyLock::new(Default::default);
static AGENT_COUNT_HOLDS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<DisplayId, usize>>,
> = std::sync::LazyLock::new(Default::default);
