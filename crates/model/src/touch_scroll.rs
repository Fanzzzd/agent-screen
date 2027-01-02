//! Pure state machine translating Viewer scroll-wheel gestures into synthetic
//! single-finger touch down/move/up commands for `CoreDevice` HID.
//! Nothing here touches the OS.
//!
//! Invariants enforced across every input sequence:
//! 1. Every [`TouchCmd::Down`] is matched by exactly one [`TouchCmd::Up`].
//! 2. No [`TouchCmd::Move`] or [`TouchCmd::Up`] is ever emitted without an active contact.
//! 3. A contact that reaches a screen edge lifts there and the next wheel event presses
//!    again, so long continuous scrolling never crosses into iOS edge gestures.
//! 4. Wheel events are ignored while a pointer press is active; starting a pointer
//!    press immediately lifts any active scroll contact.
//! 5. macOS momentum ticks are dropped so iOS runs its own native scroll inertia.

#[cfg(not(test))]
use crate::prelude::*;
use core::time::Duration;

/// Default idle timeout for lifting a discrete-wheel contact when no `Ended` phase arrives.
pub const DEFAULT_IDLE_LIFT_TIMEOUT: Duration = Duration::from_millis(120);

/// Minimum movement magnitude (in phone screen pixels) needed to begin a scroll contact.
const MIN_DELTA_EPSILON: f64 = 1e-4;

/// Travel (in phone screen pixels) a scroll that lifted at an edge gathers before
/// its next contact goes down. iOS takes a contact that lifts within about 10
/// points for a tap.
const MIN_REPRESS_TRAVEL: f64 = 30.0;

/// Phase of a Viewer scroll-wheel event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelPhase {
    /// Discrete mouse wheel (no trackpad gesture phases); lifted by [`TouchScroll::on_tick`].
    None,
    /// Trackpad scroll gesture started.
    Began,
    /// Trackpad scroll gesture moved.
    Changed,
    /// Trackpad scroll gesture ended or cancelled; lift immediately so iOS runs inertia.
    Ended,
}

/// One scroll-wheel event in phone screen pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WheelEvent {
    /// Pointer anchor `(x, y)` in phone screen pixels.
    pub x: f64,
    pub y: f64,
    /// Scroll delta `(dx, dy)` in phone screen pixels.
    pub dx: f64,
    pub dy: f64,
    /// Trackpad gesture phase.
    pub phase: WheelPhase,
    /// True for macOS post-lift momentum coasting events (always dropped).
    pub is_momentum: bool,
    /// Phone screen dimensions `(width, height)` in pixels.
    pub screen_size: (u32, u32),
}

/// Synthesized touch command emitted for `UniversalHidServiceClient::send_touchscreen`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TouchCmd {
    Down(f64, f64),
    Move(f64, f64),
    Up(f64, f64),
}

#[derive(Clone, Copy, Debug)]
struct ActiveContact {
    pos: (f64, f64),
    last_event_at: Duration,
}

/// Safe interior bounds `[min_x..=max_x, min_y..=max_y]` keeping synthetic scroll contacts
/// away from iOS edge-gesture zones (Home bar, Control Center, Left-edge Back).
fn safe_bounds(screen_size: (u32, u32)) -> (f64, f64, f64, f64) {
    let w = f64::from(screen_size.0.max(1));
    let h = f64::from(screen_size.1.max(1));
    let min_side = w.min(h);
    let base_margin = (min_side * 0.06).clamp(16.0, 64.0);
    let mx = base_margin.min(w * 0.25);
    let my = base_margin.min(h * 0.25);
    (mx, (w - mx).max(mx), my, (h - my).max(my))
}

fn clamp_point(x: f64, y: f64, bounds: (f64, f64, f64, f64)) -> (f64, f64) {
    let cx = if x.is_finite() {
        x.clamp(bounds.0, bounds.1)
    } else {
        f64::midpoint(bounds.0, bounds.1)
    };
    let cy = if y.is_finite() {
        y.clamp(bounds.2, bounds.3)
    } else {
        f64::midpoint(bounds.2, bounds.3)
    };
    (cx, cy)
}

/// Where a contact goes down for a step of `(dx, dy)`: the safe point nearest
/// `(x, y)` with room to travel in any direction. iOS takes a contact that
/// lifts before it has travelled about 10 points for a tap.
fn press_point(x: f64, y: f64, dx: f64, dy: f64, bounds: (f64, f64, f64, f64)) -> (f64, f64) {
    let with_room = |at: f64, step: f64, min: f64, max: f64| {
        let base = (min * 2.0).min((max - min) * 0.5);
        let travel = step.abs().max(base).min((max - min - base).max(base));
        let (low, high) = if step < 0.0 {
            (min + travel, max - base)
        } else if step > 0.0 {
            (min + base, max - travel)
        } else {
            (min + base, max - base)
        };
        if low > high {
            f64::midpoint(low, high)
        } else {
            at.clamp(low, high)
        }
    };
    let (x, y) = clamp_point(x, y, bounds);
    (
        with_room(x, dx, bounds.0, bounds.1),
        with_room(y, dy, bounds.2, bounds.3),
    )
}

/// Pure state machine mapping Viewer wheel events into single-finger touch commands.
#[derive(Clone, Debug)]
pub struct TouchScroll {
    active: Option<ActiveContact>,
    /// Travel since the edge lift of the scroll in progress, too short to press for yet.
    since_edge: Option<ActiveContact>,
    pointer_active: bool,
    idle_timeout: Duration,
}

impl Default for TouchScroll {
    fn default() -> Self {
        Self::new()
    }
}

impl TouchScroll {
    pub fn new() -> Self {
        Self::with_idle_timeout(DEFAULT_IDLE_LIFT_TIMEOUT)
    }

    pub fn with_idle_timeout(idle_timeout: Duration) -> Self {
        Self {
            active: None,
            since_edge: None,
            pointer_active: false,
            idle_timeout,
        }
    }

    /// Whether a synthetic scroll finger is currently touching the screen.
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Notify whether a direct pointer press is currently active.
    ///
    /// Entering pointer-active state immediately lifts any active scroll finger so
    /// the real touch never collides with the synthetic scroll contact.
    pub fn on_pointer_active(&mut self, active: bool) -> Vec<TouchCmd> {
        self.pointer_active = active;
        self.since_edge = None;
        if active {
            self.lift_active()
        } else {
            Vec::new()
        }
    }

    /// Lift any active synthetic scroll finger (e.g. Viewer closed or session released).
    pub fn cancel(&mut self) -> Vec<TouchCmd> {
        self.since_edge = None;
        self.lift_active()
    }

    /// Periodic tick at monotonic time `now` to lift discrete-wheel contacts once idle.
    pub fn on_tick(&mut self, now: Duration) -> Vec<TouchCmd> {
        let Some(contact) = self.active else {
            return Vec::new();
        };
        if now.saturating_sub(contact.last_event_at) >= self.idle_timeout {
            self.lift_active()
        } else {
            Vec::new()
        }
    }

    /// Process one Viewer wheel event at monotonic time `now`.
    pub fn on_wheel(&mut self, event: WheelEvent, now: Duration) -> Vec<TouchCmd> {
        if event.is_momentum || self.pointer_active {
            return Vec::new();
        }

        let dx = if event.dx.is_finite() { event.dx } else { 0.0 };
        let dy = if event.dy.is_finite() { event.dy } else { 0.0 };
        let has_delta = dx.abs() > MIN_DELTA_EPSILON || dy.abs() > MIN_DELTA_EPSILON;
        let bounds = safe_bounds(event.screen_size);
        let mut cmds = Vec::new();

        let idle = |c: &ActiveContact| now.saturating_sub(c.last_event_at) >= self.idle_timeout;
        if matches!(event.phase, WheelPhase::Began | WheelPhase::Ended)
            || self.since_edge.as_ref().is_some_and(idle)
        {
            self.since_edge = None;
        }

        if event.phase == WheelPhase::Ended {
            if let Some(contact) = self.active {
                if has_delta {
                    let pos = clamp_point(contact.pos.0 + dx, contact.pos.1 + dy, bounds);
                    cmds.push(TouchCmd::Move(pos.0, pos.1));
                    self.active = Some(ActiveContact {
                        pos,
                        last_event_at: now,
                    });
                }
                cmds.extend(self.lift_active());
            }
            return cmds;
        }

        // A fresh trackpad Began while a previous contact is still open closes the old one cleanly.
        if event.phase == WheelPhase::Began && self.active.is_some() {
            cmds.extend(self.lift_active());
        }

        if !has_delta {
            if let Some(contact) = &mut self.active {
                contact.last_event_at = now;
            }
            return cmds;
        }

        let (mut dx, mut dy) = (dx, dy);
        let contact = if let Some(c) = self.active {
            c
        } else {
            if let Some(gathered) = self.since_edge.take() {
                dx += gathered.pos.0;
                dy += gathered.pos.1;
                if dx.hypot(dy) <= MIN_REPRESS_TRAVEL {
                    self.since_edge = Some(ActiveContact {
                        pos: (dx, dy),
                        last_event_at: now,
                    });
                    return cmds;
                }
            }
            let pos = press_point(event.x, event.y, dx, dy, bounds);
            cmds.push(TouchCmd::Down(pos.0, pos.1));
            ActiveContact {
                pos,
                last_event_at: now,
            }
        };

        let next = (contact.pos.0 + dx, contact.pos.1 + dy);
        let pos = clamp_point(next.0, next.1, bounds);
        cmds.push(TouchCmd::Move(pos.0, pos.1));
        self.active = Some(ActiveContact {
            pos,
            last_event_at: now,
        });
        // Drift across the scroll stops at the edge; only the scroll itself lifts there.
        let scroll_left_bounds = if dx.abs() > dy.abs() {
            next.0 < bounds.0 || next.0 > bounds.1
        } else {
            next.1 < bounds.2 || next.1 > bounds.3
        };
        if scroll_left_bounds {
            cmds.extend(self.lift_active());
            self.since_edge = Some(ActiveContact {
                pos: (0.0, 0.0),
                last_event_at: now,
            });
        }

        cmds
    }

    fn lift_active(&mut self) -> Vec<TouchCmd> {
        match self.active.take() {
            Some(c) => vec![TouchCmd::Up(c.pos.0, c.pos.1)],
            None => Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: (u32, u32) = (1290, 2796);

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn ev(x: f64, y: f64, dx: f64, dy: f64, phase: WheelPhase) -> WheelEvent {
        WheelEvent {
            x,
            y,
            dx,
            dy,
            phase,
            is_momentum: false,
            screen_size: SCREEN,
        }
    }

    /// Asserts the strict single-contact Down -> Move* -> Up protocol across `cmds`.
    fn assert_contact_protocol(cmds: &[TouchCmd]) -> (usize, usize) {
        let mut down = false;
        let mut downs = 0usize;
        let mut ups = 0usize;
        for &cmd in cmds {
            match cmd {
                TouchCmd::Down(..) => {
                    assert!(!down, "nested Down without matching Up in {cmds:?}");
                    down = true;
                    downs += 1;
                }
                TouchCmd::Move(..) => {
                    assert!(down, "Move emitted while no contact is down in {cmds:?}");
                }
                TouchCmd::Up(..) => {
                    assert!(
                        down,
                        "orphan Up emitted while no contact is down in {cmds:?}"
                    );
                    down = false;
                    ups += 1;
                }
            }
        }
        assert!(!down, "sequence ended with contact still down: {cmds:?}");
        assert_eq!(downs, ups);
        (downs, ups)
    }

    #[test]
    fn twenty_trackpad_wheel_events_produce_one_down_and_one_up() {
        let mut ts = TouchScroll::new();
        let mut all = Vec::new();

        // Zero-delta Began should not press down yet.
        all.extend(ts.on_wheel(ev(645.0, 1400.0, 0.0, 0.0, WheelPhase::Began), ms(0)));
        assert!(!ts.is_active());

        for i in 1..=20 {
            all.extend(ts.on_wheel(
                ev(645.0, 1400.0, 0.0, -25.0, WheelPhase::Changed),
                ms(i * 16),
            ));
        }
        assert!(ts.is_active());
        all.extend(ts.on_wheel(ev(645.0, 1400.0, 0.0, 0.0, WheelPhase::Ended), ms(350)));
        assert!(!ts.is_active());

        let (downs, ups) = assert_contact_protocol(&all);
        assert_eq!(downs, 1);
        assert_eq!(ups, 1);
        let moves = all
            .iter()
            .filter(|c| matches!(c, TouchCmd::Move(..)))
            .count();
        assert_eq!(moves, 20);
    }

    #[test]
    fn drops_macos_momentum_events() {
        let mut ts = TouchScroll::new();
        let mut all = Vec::new();
        all.extend(ts.on_wheel(ev(500.0, 1400.0, 0.0, -30.0, WheelPhase::Began), ms(0)));
        all.extend(ts.on_wheel(ev(500.0, 1400.0, 0.0, 0.0, WheelPhase::Ended), ms(20)));
        // Post-lift macOS momentum coasting ticks must produce nothing.
        for i in 1..=10 {
            let mut m = ev(500.0, 1400.0, 0.0, -15.0, WheelPhase::Changed);
            m.is_momentum = true;
            assert!(ts.on_wheel(m, ms(20 + i * 16)).is_empty());
        }
        let (downs, ups) = assert_contact_protocol(&all);
        assert_eq!((downs, ups), (1, 1));
    }

    #[test]
    fn edge_approach_lifts_and_represses_at_origin() {
        let mut ts = TouchScroll::new();
        let mut all = Vec::new();
        // Start at center y = 1400 and scroll upward aggressively past top edge margin (64px).
        for i in 0..40 {
            all.extend(ts.on_wheel(
                ev(645.0, 1400.0, 0.0, -80.0, WheelPhase::Changed),
                ms(i * 16),
            ));
        }
        all.extend(ts.on_wheel(ev(645.0, 1400.0, 0.0, 0.0, WheelPhase::Ended), ms(700)));

        let (downs, ups) = assert_contact_protocol(&all);
        assert!(downs >= 2, "expected edge re-anchor lifts, got {downs}");
        assert_eq!(downs, ups);

        // Every emitted coordinate stays inside the safe interior box.
        let (min_x, max_x, min_y, max_y) = safe_bounds(SCREEN);
        for cmd in &all {
            let (x, y) = match *cmd {
                TouchCmd::Down(x, y) | TouchCmd::Move(x, y) | TouchCmd::Up(x, y) => (x, y),
            };
            assert!(x >= min_x && x <= max_x, "x={x} outside [{min_x}, {max_x}]");
            assert!(y >= min_y && y <= max_y, "y={y} outside [{min_y}, {max_y}]");
        }
    }

    #[test]
    fn the_short_end_of_a_scroll_that_lifted_at_an_edge_never_taps() {
        let mut ts = TouchScroll::new();
        let scroll = |ts: &mut TouchScroll, dy, at| {
            ts.on_wheel(ev(645.0, 1400.0, 0.0, dy, WheelPhase::Changed), ms(at))
        };
        scroll(&mut ts, -1000.0, 0);
        assert_contact_protocol(
            &[vec![TouchCmd::Down(0.0, 0.0)], scroll(&mut ts, -400.0, 16)].concat(),
        );
        assert!(scroll(&mut ts, -1.0, 32).is_empty());
        assert!(scroll(&mut ts, -20.0, 48).is_empty());
        let pressed = scroll(&mut ts, -15.0, 64);
        assert_eq!(
            pressed,
            [TouchCmd::Down(645.0, 1400.0), TouchCmd::Move(645.0, 1364.0)]
        );

        scroll(&mut ts, -1400.0, 80);
        assert!(!ts.is_active());
        // A wheel without phases sends no end; the next notch is a new scroll.
        assert_eq!(scroll(&mut ts, -10.0, 1000).len(), 2);
    }

    #[test]
    fn a_scroll_near_an_edge_never_taps() {
        let (min_x, max_x, min_y, max_y) = safe_bounds(SCREEN);
        let assert_no_tap = |all: &[TouchCmd], label: &str| {
            assert_contact_protocol(all);
            let mut travel = 0.0;
            let mut last = (0.0, 0.0);
            for &cmd in all {
                match cmd {
                    TouchCmd::Down(x, y) => (travel, last) = (0.0, (x, y)),
                    TouchCmd::Move(x, y) => {
                        travel += (x - last.0).hypot(y - last.1);
                        last = (x, y);
                    }
                    TouchCmd::Up(..) => {
                        assert!(travel > 30.0, "{label} taps: {all:?}");
                    }
                }
            }
        };

        for (x, y, dx, dy) in [
            (645.0, min_y + 6.0, 0.0, -25.0),
            (645.0, max_y - 6.0, 0.0, 25.0),
            (min_x + 6.0, 1400.0, -25.0, 0.0),
            (max_x - 6.0, 1400.0, 25.0, 0.0),
            (645.0, 1400.0, 0.0, 9000.0),
            (645.0, min_y, 0.0, -25.0),
            (645.0, max_y + 40.0, 0.0, 25.0),
            (min_x, 1400.0, -0.4, -25.0),
        ] {
            let mut ts = TouchScroll::new();
            let mut all = Vec::new();
            for i in 0..3 {
                all.extend(ts.on_wheel(ev(x, y, dx, dy, WheelPhase::Changed), ms(i * 16)));
            }
            all.extend(ts.on_wheel(ev(x, y, 0.0, 0.0, WheelPhase::Ended), ms(60)));
            assert_no_tap(&all, &format!("({x}, {y}) by ({dx}, {dy})"));
        }

        // Reversing direction or switching axes after a tiny first step near an
        // edge must still have room so the contact never lifts as a tap.
        for (x, y, steps) in [
            (
                645.0,
                min_y,
                [(0.0, 1.0), (0.0, -25.0), (0.0, -25.0)].as_slice(),
            ),
            (
                645.0,
                max_y,
                [(0.0, -1.0), (0.0, 25.0), (0.0, 25.0)].as_slice(),
            ),
            (
                min_x,
                1400.0,
                [(0.0, -1.0), (-25.0, 0.0), (-25.0, 0.0)].as_slice(),
            ),
            (
                max_x,
                1400.0,
                [(0.0, 1.0), (25.0, 0.0), (25.0, 0.0)].as_slice(),
            ),
            (645.0, min_y, [(0.0, 1.0), (0.0, -200.0)].as_slice()),
            (min_x, 1400.0, [(0.0, -1.0), (-200.0, 0.0)].as_slice()),
        ] {
            let mut ts = TouchScroll::new();
            let mut all = Vec::new();
            for (i, &(dx, dy)) in (0u64..).zip(steps) {
                all.extend(ts.on_wheel(ev(x, y, dx, dy, WheelPhase::Changed), ms(i * 16)));
            }
            all.extend(ts.on_wheel(ev(x, y, 0.0, 0.0, WheelPhase::Ended), ms(60)));
            assert_no_tap(&all, &format!("({x}, {y}) steps {steps:?}"));
        }

        // A final nonzero Ended step that crosses a bound must clamp and move
        // before lifting instead of dropping the move and lifting as a tap.
        for (x, y, first, final_step) in [
            (645.0, min_y, (0.0, 1.0), (0.0, -200.0)),
            (645.0, max_y, (0.0, -1.0), (0.0, 200.0)),
            (min_x, 1400.0, (0.0, -1.0), (-200.0, 0.0)),
            (max_x, 1400.0, (0.0, 1.0), (200.0, 0.0)),
        ] {
            let mut ts = TouchScroll::new();
            let mut all = Vec::new();
            all.extend(ts.on_wheel(ev(x, y, first.0, first.1, WheelPhase::Changed), ms(0)));
            all.extend(ts.on_wheel(
                ev(x, y, final_step.0, final_step.1, WheelPhase::Ended),
                ms(16),
            ));
            assert_no_tap(
                &all,
                &format!("({x}, {y}) changed {first:?} ended {final_step:?}"),
            );
        }
    }

    #[test]
    fn pointer_active_ignores_wheel_and_lifts_existing_scroll() {
        let mut ts = TouchScroll::new();
        let mut all = Vec::new();

        // Start scrolling, then user presses real mouse button.
        all.extend(ts.on_wheel(ev(600.0, 1200.0, 0.0, -40.0, WheelPhase::None), ms(0)));
        assert!(ts.is_active());
        all.extend(ts.on_pointer_active(true));
        assert!(!ts.is_active());

        // Wheel events while pointer is held are completely ignored.
        assert!(
            ts.on_wheel(ev(600.0, 1200.0, 0.0, -40.0, WheelPhase::Changed), ms(20))
                .is_empty()
        );
        assert!(!ts.is_active());

        // Releasing pointer allows scrolling again.
        assert!(ts.on_pointer_active(false).is_empty());
        all.extend(ts.on_wheel(ev(600.0, 1200.0, 0.0, -40.0, WheelPhase::None), ms(40)));
        all.extend(ts.on_tick(ms(40) + DEFAULT_IDLE_LIFT_TIMEOUT));

        let (downs, ups) = assert_contact_protocol(&all);
        assert_eq!((downs, ups), (2, 2));
    }

    #[test]
    fn discrete_wheel_lifts_on_idle_tick() {
        let mut ts = TouchScroll::new();
        let mut all = Vec::new();
        all.extend(ts.on_wheel(ev(600.0, 1400.0, 0.0, -30.0, WheelPhase::None), ms(100)));
        all.extend(ts.on_wheel(ev(600.0, 1400.0, 0.0, -30.0, WheelPhase::None), ms(150)));
        assert!(ts.on_tick(ms(269)).is_empty());
        assert!(ts.is_active());

        all.extend(ts.on_tick(ms(270)));
        assert!(!ts.is_active());
        // Extra ticks emit nothing.
        assert!(ts.on_tick(ms(500)).is_empty());

        let (downs, ups) = assert_contact_protocol(&all);
        assert_eq!((downs, ups), (1, 1));
    }

    #[test]
    fn zero_delta_began_ended_never_emits_bogus_tap() {
        let mut ts = TouchScroll::new();
        assert!(
            ts.on_wheel(ev(500.0, 500.0, 0.0, 0.0, WheelPhase::Began), ms(0))
                .is_empty()
        );
        assert!(
            ts.on_wheel(ev(500.0, 500.0, 0.0, 0.0, WheelPhase::Ended), ms(16))
                .is_empty()
        );
    }

    #[test]
    fn mixed_adversarial_sequence_preserves_down_up_invariant() {
        let mut ts = TouchScroll::new();
        let mut all = Vec::new();
        let phases = [
            WheelPhase::Began,
            WheelPhase::Changed,
            WheelPhase::None,
            WheelPhase::Ended,
        ];
        let mut t = 0u64;
        for step in 0..200u64 {
            t += 15 + (step % 5) * 35;
            if step % 17 == 0 {
                all.extend(ts.on_pointer_active(true));
            } else if step % 17 == 3 {
                all.extend(ts.on_pointer_active(false));
            } else if step % 11 == 0 {
                all.extend(ts.on_tick(ms(t)));
            } else {
                let phase = phases[(step % 4) as usize];
                let dy = if step % 7 == 0 {
                    0.0
                } else if step % 2 == 0 {
                    -180.0
                } else {
                    180.0
                };
                let mut e = ev(645.0, 1400.0, 10.0, dy, phase);
                e.is_momentum = step % 13 == 0;
                all.extend(ts.on_wheel(e, ms(t)));
            }
        }
        all.extend(ts.cancel());
        let (downs, ups) = assert_contact_protocol(&all);
        assert!(downs > 0);
        assert_eq!(downs, ups);
    }
}
