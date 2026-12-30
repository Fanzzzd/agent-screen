//! Coalescing queue of Viewer scroll events waiting for one phone's scroll
//! worker. `Live` wheels keep trackpad phases and merge deltas; `Swipe`
//! wheels (non-scrcpy Android) scale pixels into swipe units, debounce
//! the start of a burst, cap it, and drop macOS momentum after the fingers
//! lift.

use super::super::ScrollPhase;
use super::InputDone;
use agent_screen_model::phone::{PhoneInfo, ScrollDirection};
use agent_screen_model::phone_caps::WheelMode;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub(super) struct PendingScroll {
    pub(super) info: PhoneInfo,
    pub(super) route_gen: u64,
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) dx: f64,
    pub(super) dy: f64,
    pub(super) phase: ScrollPhase,
    pub(super) on_done: Option<InputDone>,
}

/// Pixel-to-swipe-unit divisor for `WheelMode::Swipe`.
pub(super) const SWIPE_WHEEL_PX_SCALE: f64 = 18.0;
/// Sub-threshold scaled delta dropped during `ScrollPhase::Changed` on
/// `WheelMode::Swipe` routes.
const SWIPE_WHEEL_MIN_DELTA: f64 = 0.15;
/// Debounce window at the start of a `WheelMode::Swipe` scroll burst so a tiny
/// initial trackpad tick coalesces with follow-up ticks before locking ADB.
pub(super) const SWIPE_SCROLL_DEBOUNCE: Duration = Duration::from_millis(40);
/// Cap accumulated swipe-wheel delta per flick burst so trackpad inertia cannot
/// saturate and queue multi-second overshoots.
pub(super) const SWIPE_SCROLL_MAX_DELTA: f64 = 6.0;
/// Ignore post-`Ended` macOS momentum ticks for this window until a fresh
/// `ScrollPhase::Began` starts a new trackpad gesture.
const SWIPE_MOMENTUM_COOLDOWN: Duration = Duration::from_millis(550);

/// The target a trackpad gesture resolved at `Began`, or its refusal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScrollGesture<T> {
    Active(T),
    Rejected,
}

pub(super) struct ScrollQueueState<T> {
    pub(super) items: VecDeque<PendingScroll>,
    pub(super) generation: u64,
    pub(super) active: Option<ScrollGesture<T>>,
    pub(super) swipe_debounce_until: Option<Instant>,
    swipe_ended_at: Option<Instant>,
    pub(super) swipe_mode: bool,
    pub(super) shutdown: bool,
}

impl<T> Default for ScrollQueueState<T> {
    fn default() -> Self {
        Self {
            items: VecDeque::new(),
            generation: 0,
            active: None,
            swipe_debounce_until: None,
            swipe_ended_at: None,
            swipe_mode: false,
            shutdown: false,
        }
    }
}

fn clamp_swipe_delta(delta: f64) -> f64 {
    delta.clamp(-SWIPE_SCROLL_MAX_DELTA, SWIPE_SCROLL_MAX_DELTA)
}

fn scroll_direction_reversed(prev: f64, next: f64) -> bool {
    prev.abs() >= 0.35 && next.abs() >= 0.35 && prev.signum() != next.signum()
}

/// Add `(dx, dy)` to a queued swipe burst, or replace it when the direction
/// reversed, so stale momentum never drags the new direction.
fn merge_swipe_delta(back: &mut PendingScroll, dx: f64, dy: f64) {
    let reversed = scroll_direction_reversed(back.dy, dy) || scroll_direction_reversed(back.dx, dx);
    if reversed {
        back.dx = clamp_swipe_delta(dx);
        back.dy = clamp_swipe_delta(dy);
    } else {
        back.dx = clamp_swipe_delta(back.dx + dx);
        back.dy = clamp_swipe_delta(back.dy + dy);
    }
}

/// Report a coalesced or dropped scroll as done.
fn finish(on_done: Option<InputDone>) {
    if let Some(cb) = on_done {
        cb(Ok(()));
    }
}

/// Map coalesced swipe-wheel deltas (already scaled from Viewer pixels) into a
/// scroll direction and capped magnitude (`1..=6`), dropping tiny noise ticks.
pub(super) fn coalesced_swipe_scroll(dx: f64, dy: f64) -> Option<(ScrollDirection, u32)> {
    if dx.abs() < 0.35 && dy.abs() < 0.35 {
        return None;
    }
    let (dir, mag) = if dy.abs() >= dx.abs() {
        let dir = if dy < 0.0 {
            ScrollDirection::Down
        } else {
            ScrollDirection::Up
        };
        (dir, dy.abs())
    } else {
        let dir = if dx < 0.0 {
            ScrollDirection::Right
        } else {
            ScrollDirection::Left
        };
        (dir, dx.abs())
    };
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "mag is a non-negative finite delta, clamped to 1..=6 right after"
    )]
    let amount = (mag.round() as u32).clamp(1, 6);
    Some((dir, amount))
}

impl<T> ScrollQueueState<T> {
    fn make_room(&mut self) {
        if self.items.len() < 4 {
            return;
        }
        // Drop an entire unstarted gesture (`Began` + its `Changed`/`Ended`)
        // atomically rather than evicting `Began` alone and leaving orphaned
        // `Changed`/`Ended` packets behind.
        if let Some(began_idx) = self
            .items
            .iter()
            .position(|i| i.phase == ScrollPhase::Began)
        {
            self.items.truncate(began_idx);
            return;
        }
        if self
            .items
            .front()
            .is_some_and(|i| i.phase == ScrollPhase::Ended)
        {
            self.items.remove(1);
        } else {
            self.items.pop_front();
        }
    }

    fn push_swipe_began(&mut self, mut item: PendingScroll, now: Instant) {
        self.swipe_ended_at = None;
        self.items.clear();
        self.swipe_debounce_until = None;
        if item.dx != 0.0 || item.dy != 0.0 {
            item.dx = clamp_swipe_delta(item.dx);
            item.dy = clamp_swipe_delta(item.dy);
            self.items.push_back(item);
            self.swipe_debounce_until = Some(now + SWIPE_SCROLL_DEBOUNCE);
        } else {
            finish(item.on_done);
        }
    }

    fn push_swipe_changed(&mut self, mut item: PendingScroll, now: Instant) {
        if item.phase == ScrollPhase::Changed
            && self
                .swipe_ended_at
                .is_some_and(|ended| now.saturating_duration_since(ended) < SWIPE_MOMENTUM_COOLDOWN)
        {
            finish(item.on_done);
            return;
        }
        self.swipe_ended_at = None;
        if let Some(back) = self.items.back_mut()
            && back.info.id == item.info.id
            && back.route_gen == item.route_gen
        {
            merge_swipe_delta(back, item.dx, item.dy);
            back.info = item.info;
            back.x = item.x;
            back.y = item.y;
            finish(back.on_done.take());
            back.on_done = item.on_done;
            return;
        }
        self.items.clear();
        item.dx = clamp_swipe_delta(item.dx);
        item.dy = clamp_swipe_delta(item.dy);
        self.items.push_back(item);
        self.swipe_debounce_until = Some(now + SWIPE_SCROLL_DEBOUNCE);
    }

    fn push_swipe_ended(&mut self, mut item: PendingScroll, now: Instant) {
        self.swipe_ended_at = Some(now);
        // Flush any accumulated debounce burst immediately when fingers lift.
        self.swipe_debounce_until = None;
        if let Some(back) = self.items.back_mut()
            && back.info.id == item.info.id
            && back.route_gen == item.route_gen
        {
            if item.dx != 0.0 || item.dy != 0.0 {
                merge_swipe_delta(back, item.dx, item.dy);
                back.x = item.x;
                back.y = item.y;
            }
            finish(back.on_done.take());
            back.on_done = item.on_done;
        } else if item.dx.abs() >= 0.35 || item.dy.abs() >= 0.35 {
            item.dx = clamp_swipe_delta(item.dx);
            item.dy = clamp_swipe_delta(item.dy);
            self.items.push_back(item);
        } else {
            finish(item.on_done);
        }
    }

    fn push_swipe(&mut self, mut item: PendingScroll, now: Instant) {
        self.swipe_mode = true;
        item.dx /= SWIPE_WHEEL_PX_SCALE;
        item.dy /= SWIPE_WHEEL_PX_SCALE;
        if item.phase == ScrollPhase::Changed
            && item.dx.abs() < SWIPE_WHEEL_MIN_DELTA
            && item.dy.abs() < SWIPE_WHEEL_MIN_DELTA
        {
            finish(item.on_done);
            return;
        }
        match item.phase {
            ScrollPhase::Began => self.push_swipe_began(item, now),
            ScrollPhase::Changed | ScrollPhase::None => self.push_swipe_changed(item, now),
            ScrollPhase::Ended => self.push_swipe_ended(item, now),
        }
    }

    pub(super) fn push_at(&mut self, item: PendingScroll, wheel: WheelMode, now: Instant) {
        if wheel == WheelMode::Swipe {
            self.push_swipe(item, now);
            return;
        }
        self.swipe_mode = false;
        match item.phase {
            ScrollPhase::Began => {
                // Keep a queued `Ended` that closes an already-started gesture
                // (any `Ended` before the first unstarted `Began`), while
                // dropping superseded unstarted gestures/deltas.
                let pending_end = self
                    .items
                    .iter()
                    .take_while(|i| i.phase != ScrollPhase::Began)
                    .position(|i| i.phase == ScrollPhase::Ended)
                    .and_then(|idx| self.items.remove(idx));
                self.items.clear();
                if let Some(end) = pending_end {
                    self.items.push_back(end);
                }
                self.items.push_back(item);
            }
            ScrollPhase::Changed | ScrollPhase::None => {
                if let Some(back) = self.items.back_mut()
                    && back.phase == item.phase
                    && back.info.id == item.info.id
                    && back.route_gen == item.route_gen
                {
                    back.info = item.info;
                    back.x = item.x;
                    back.y = item.y;
                    back.dx += item.dx;
                    back.dy += item.dy;
                    back.on_done = item.on_done;
                    return;
                }
                self.make_room();
                self.items.push_back(item);
            }
            ScrollPhase::Ended => {
                if let Some(back) = self.items.back_mut()
                    && back.phase == ScrollPhase::Ended
                {
                    *back = item;
                    return;
                }
                self.make_room();
                self.items.push_back(item);
            }
        }
    }

    pub(super) fn push(&mut self, item: PendingScroll, wheel: WheelMode) {
        self.push_at(item, wheel, Instant::now());
    }

    pub(super) fn clear_and_bump(&mut self) -> u64 {
        self.items.clear();
        self.active = None;
        self.swipe_debounce_until = None;
        self.swipe_ended_at = None;
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }
}
