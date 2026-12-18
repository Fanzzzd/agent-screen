//! Release Pointer (ADR 0029). Only the final warp and post share the
//! turn. Neither AppKit nor the return timer waits with a lock held.
use super::returning;
use super::turn::{lock_turn, warp};
use crate::mac::click_diagnostics::{self, Event};
use crate::mac::{
    activity, cg,
    clock::{Stamp, now},
    cursor_guard::{with_pointer_layout, with_user_displays},
    viewer_input::{GESTURE, private_press},
};
#[cfg(test)]
use agent_screen_model::model::Rect;
use agent_screen_model::{
    model::DisplayRole,
    pointer_turn::{
        Pause, PointerAction, PointerReturn, PointerTurn, ReleasePointer, ReturnResult,
    },
    viewer_gesture::{PointerInput, Post, TapPoint, Token, global},
    viewer_press::Phase,
};
use dispatch2::{DispatchQueue, DispatchQueueGlobalPriority, DispatchTime, GlobalQueueIdentifier};
use objc2_core_foundation::CGPoint;
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

mod cursor;
type Point = (f64, f64);

// Best effort, measured by viewerchatlist (ADR 0029). Only the isolated
// e2e debug method can override this, including an immediate return.
const HOLD_MS: u64 = 120;
static CAP: AtomicU64 = AtomicU64::new(HOLD_MS);

pub(crate) fn set_release_cap(ms: u64) -> serde_json::Value {
    CAP.store(ms, Ordering::Relaxed);
    super::release_log::take()
}

fn still_owned(post: Post) -> Result<(), &'static str> {
    if !private_press() {
        return Err("tap_disabled");
    }
    if activity::session_pause().is_some() {
        return Err("session_paused");
    }
    if cg::window_display_role(post.display) != DisplayRole::Agent {
        return Err("not_agent_display");
    }
    Ok(())
}

fn plain(post: Post, send: impl FnOnce(), reason: &'static str) -> bool {
    if post.phase == Phase::Up {
        super::release_log::refused(post.token, reason);
        click_diagnostics::emit(|| Event::Placement {
            refusal: Some(reason),
        });
    } else if !GESTURE.lock().live(post.token) {
        return false;
    }
    send();
    true
}

/// App Turn and window lookups precede Pointer Turn. An overtaken step
/// still follows the synthetic route, without moving the real pointer.
pub(crate) fn post_viewer(post: Post, point: CGPoint, send: impl FnOnce()) -> bool {
    let change = cg::display_change_state();
    let bounds = cg::display_bounds(post.display);
    let check = {
        let mut gesture = GESTURE.lock();
        let check = gesture.check_placement(post, bounds, now());
        if check == Err("expired") {
            gesture.stop_tracking(post.token);
        }
        check
    };
    if let Err(reason) = check {
        return plain(post, send, reason);
    }
    if let Err(reason) = still_owned(post) {
        stop_tracking(post.token);
        return plain(post, send, reason);
    }
    let home = cursor::show(post);
    let at = (point.x, point.y);
    let mut gesture = GESTURE.lock();
    let mut turn = lock_turn();
    let check = gesture.check_placement(post, bounds, now()).and_then(|()| {
        if !bounds.contains(at) || global(post.at, bounds) != Some(at) {
            return Err("target_mismatch");
        }
        Ok(())
    });
    let reservation = check.and_then(|()| {
        let saved = home?;
        let current = super::cursor_location().ok_or("cursor_unavailable")?;
        gesture.check_return_point(post.token, saved, current)?;
        with_pointer_layout(|layout| {
            if change.reconfiguring || change.generation != layout.generation {
                return Err("layout_changed");
            }
            if !layout
                .users
                .iter()
                .any(|r| r.contains(saved) && r.contains(current))
            {
                return Err("screen_changed");
            }
            turn.place(bounds, current, now(), layout)
                .inspect(|_| turn.sync_busy())
                .ok_or("placement_unavailable")
        })
    });
    let result = reservation.and_then(|serial| {
        let stamp = target_time(&turn, serial, post.display, at, change)?;
        gesture.track_post(&mut turn, serial, post, bounds, stamp)?;
        warp(at).then_some((serial, stamp)).ok_or("warp_failed")
    });
    let reason = match result {
        Err(reason) => reason,
        Ok((serial, stamp)) => {
            send();
            if home.ok() != with_user_displays(|users| turn.return_point(serial, users)) {
                cursor::follow();
            }
            gesture.stop_tracking(post.token);
            super::release_log::placed(post.token, serial, stamp);
            click_diagnostics::emit(|| Event::Placement { refusal: None });
            let ms = CAP.load(Ordering::Relaxed);
            if ms == 0 || !schedule(serial, Duration::from_millis(ms), Timer::Release) {
                restore(&mut turn, serial);
            }
            return true;
        }
    };
    if let Ok(serial) = reservation {
        turn.released(serial, None);
    }
    if check.is_ok() || reason == "expired" {
        gesture.stop_tracking(post.token);
    }
    drop(turn);
    drop(gesture);
    if home.is_ok() {
        cursor::hide();
    }
    plain(post, send, reason)
}

/// Re-read the original display under both locks. Check the change counter
/// last so a rearrangement during either lookup also cancels this warp.
fn target_time(
    turn: &PointerTurn,
    serial: ReleasePointer,
    display: u32,
    at: Point,
    change: cg::DisplayChangeState,
) -> Result<Stamp, &'static str> {
    let bounds = cg::display_bounds(display);
    let role = cg::window_display_role(display);
    (with_pointer_layout(|layout| turn.can_warp(serial, bounds, role, at, layout))
        && !change.reconfiguring
        && cg::display_change_state() == change)
        .then(now)
        .ok_or("layout_changed")
}

enum Timer {
    Release,
    Retry(PointerReturn),
}

fn schedule(serial: ReleasePointer, delay: Duration, timer: Timer) -> bool {
    let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
        DispatchQueueGlobalPriority::High,
    ));
    let when = DispatchTime::try_from(delay).unwrap_or(DispatchTime::NOW);
    queue
        .after(when, move || {
            let mut turn = lock_turn();
            match timer {
                Timer::Retry(retry) => {
                    if turn.recovery(serial, false) {
                        return_attempt(&mut turn, serial, retry);
                    }
                    return;
                }
                Timer::Release => {}
            }
            restore(&mut turn, serial);
        })
        .is_ok()
}

pub(crate) fn stop_tracking(token: Token) {
    GESTURE.lock().stop_tracking(token);
}

fn restore(turn: &mut PointerTurn, serial: ReleasePointer) -> Option<Point> {
    if !turn.recovery(serial, true) {
        return None;
    }
    return_attempt(turn, serial, PointerReturn::viewer(serial))
}

fn return_attempt(
    turn: &mut PointerTurn,
    serial: ReleasePointer,
    attempt: PointerReturn,
) -> Option<Point> {
    match returning::viewer(turn, attempt) {
        ReturnResult::Returned(point) => {
            let end = now();
            turn.released(serial, Some(end));
            super::release_log::returned(serial, end);
            cursor::hide();
            return Some(point);
        }
        ReturnResult::Retry(retry) => {
            if schedule(serial, returning::RETRY_DELAY, Timer::Retry(retry)) {
                return None;
            }
        }
        ReturnResult::Failed => {}
    }
    turn.released(serial, None);
    cursor::hide();
    tracing::error!("viewer: could not return pointer");
    None
}

pub(crate) fn cancel_release() {
    cancel_placement(None);
}

pub(crate) fn session_pause(reason: Pause, paused: bool) {
    cancel_placement(Some((reason, paused)));
}

fn cancel_placement(pause: Option<(Pause, bool)>) {
    let mut gesture = GESTURE.lock();
    let (mut turn, _) = crate::mac::viewer_input::portal::preempt_and_lock_turn(lock_turn, false);
    if let Some((reason, paused)) = pause {
        turn.pause(reason, paused);
    }
    gesture.interrupt_release();
    if !turn.is_portal() {
        preempt(&mut turn);
    }
}

/// A loan that starts and ends while the worker is waiting still
/// invalidates the original press. Always lock gesture -> portal -> turn.
/// Returns the locked turn guard and any Portal return home point so callers
/// avoid reading a stale `cursor_location()` right after a Portal exit warp.
pub(super) fn for_loan() -> (super::turn::TurnGuard, Option<Point>) {
    let mut gesture = GESTURE.lock();
    let (turn, portal_home) =
        crate::mac::viewer_input::portal::preempt_and_lock_turn(lock_turn, true);
    gesture.interrupt_release();
    (turn, portal_home)
}

pub(super) fn preempt(turn: &mut PointerTurn) -> Option<Point> {
    restore(turn, turn.placement()?)
}

/// Invalidate even a queued up before the tap tests the next press.
pub(crate) fn interrupt_viewer(
    input: PointerInput,
    timestamp: Stamp,
    at: Point,
) -> Option<TapPoint> {
    let mut gesture = GESTURE.lock();
    let mut turn = lock_turn();
    let action = with_pointer_layout(|layout| turn.pointer_input(input, timestamp, at, layout));
    // Quartz applies the next physical delta to the warp origin, even
    // after delivering a queued move at its rewritten event location.
    if let Some(PointerAction::Remap(to)) = &action
        && let Some(from) =
            with_pointer_layout(|layout| turn.queued_portal_origin(input, at, now(), layout))
        && let Some(live) = super::cursor_location()
        && (live.0 - from.0).abs() < 1.
        && (live.1 - from.1).abs() < 1.
    {
        super::warp_cursor_raw(*to);
    }
    let point = apply_action(action.as_ref(), at, || {
        preempt(&mut turn);
    });
    gesture.sample(input, timestamp, point);
    if matches!(
        (input, action),
        (PointerInput::Hover(_), Some(PointerAction::Follow(_)))
    ) {
        return None;
    }
    Some(point)
}

fn apply_action(action: Option<&PointerAction>, at: Point, interrupt: impl FnOnce()) -> TapPoint {
    match action {
        None => TapPoint::Raw(at),
        Some(PointerAction::Follow(home)) => {
            cursor::follow();
            TapPoint::Remapped(*home)
        }
        Some(PointerAction::Remap(home)) => TapPoint::Remapped(*home),
        Some(PointerAction::Interrupt(mapped)) => {
            // The live cursor may have moved since this event was captured.
            interrupt();
            mapped.map_or(TapPoint::Raw(at), TapPoint::Remapped)
        }
    }
}

#[test]
fn queued_down_keeps_its_viewer_point_when_the_live_cursor_has_moved() {
    use agent_screen_model::pointer_turn::PointerLayout;
    let users = &[Rect::new(0., 0., 500., 500.)];
    let layout = PointerLayout {
        generation: 1,
        users,
    };
    let display = Rect::new(500., 0., 500., 500.);
    let viewer = (75., 80.);
    let live = (450., 400.);
    let mut turn = PointerTurn::default();
    let stamp = |ms| Stamp(Duration::from_millis(ms));
    let serial = turn.place(display, viewer, stamp(10), layout).unwrap();
    let at = display.mid();
    let action = turn.pointer_input(PointerInput::Down, stamp(12), at, layout);
    let mut cursor = None;
    let event = apply_action(action.as_ref(), at, || {
        if let ReturnResult::Returned(point) = PointerReturn::viewer(serial).execute(
            &turn,
            layout,
            Some(live),
            |_| panic!("unexpected warp"),
            || unreachable!(),
        ) {
            cursor = Some(point);
        }
    });
    assert_eq!(cursor, Some(live));
    assert_eq!(event.location(), viewer);
}
