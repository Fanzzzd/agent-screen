//! Release Pointer (ADR 0029). Only the final warp and post share the
//! turn. Neither AppKit nor the return timer waits with a lock held.
use super::turn::{TURN, warp};
use crate::mac::{
    activity, cg,
    clock::{Stamp, now},
    cursor_guard::{with_pointer_layout, with_user_displays},
    viewer_input::{GESTURE, private_press},
    windows,
};
use agent_screen_model::{
    model::{DisplayRole, Rect, WindowTarget},
    pointer_turn::{Pause, PointerAction, PointerTurn, ReleasePointer},
    viewer_gesture::{PointerInput, Post, STALE, TapPoint, Token, global},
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

fn still_owned(post: Post, target: WindowTarget) -> Result<(), &'static str> {
    if !private_press() {
        return Err("tap_disabled");
    }
    if activity::session_pause().is_some() {
        return Err("session_paused");
    }
    if cg::window_display_role(post.display) != DisplayRole::Agent {
        return Err("not_agent_display");
    }
    if !post.moved {
        return Ok(());
    }
    let Some((pid, layer, frame)) = cg::on_screen_window_frame(target.window_id) else {
        return Err("window_missing");
    };
    (pid == target.pid
        && layer != crate::mac::native::LEVEL_POP_UP_MENU as i64
        && windows::recorded_owner(target.window_id).is_none_or(|id| id == post.display)
        && agent_screen_model::arrangement::effective_agent_display(
            &frame,
            &windows::online_display_areas(),
            None,
        )
        .is_some_and(|(id, _)| id == post.display))
    .then_some(())
    .ok_or("drag_target_changed")
}

fn plain(post: Post, send: impl FnOnce(), reason: &'static str) -> bool {
    if post.phase == Phase::Up {
        super::release_log::refused(post.token, reason);
    } else if !GESTURE.lock().live(post.token) {
        return false;
    }
    send();
    true
}

/// App Turn and window lookups precede Pointer Turn. An overtaken step
/// still follows the synthetic route, without moving the real pointer.
pub(crate) fn post_viewer(
    post: Post,
    target: WindowTarget,
    point: CGPoint,
    send: impl FnOnce(),
) -> bool {
    let up = post.phase == Phase::Up;
    let change = cg::display_change_state();
    let bounds = cg::display_bounds(post.display);
    let check = {
        let mut gesture = GESTURE.lock();
        let check = gesture.check_placement(post, bounds, now());
        if check == Err("expired") {
            stop_locked(&mut gesture, post.token);
        }
        check
    };
    if let Err(reason) = check {
        return plain(post, send, reason);
    }
    let continuing = TURN.lock().held() == Some(post.token);
    let home = (!continuing).then(|| cursor::show(post));
    if let Err(reason) = still_owned(post, target) {
        stop_tracking(post.token);
        if matches!(home, Some(Ok(_))) {
            cursor::hide();
        }
        return plain(post, send, reason);
    }
    let at = (point.x, point.y);
    let mut gesture = GESTURE.lock();
    let mut turn = TURN.lock();
    let check = gesture.check_placement(post, bounds, now()).and_then(|()| {
        if !bounds.contains(at) || (up && global(post.at, bounds) != Some(at)) {
            return Err("target_mismatch");
        }
        Ok(())
    });
    let reservation = check.and_then(|()| {
        if let Some(home) = home {
            let saved = home?;
            let current = super::cursor_location().ok_or("cursor_unavailable")?;
            if saved != current {
                return Err("cursor_moved");
            }
            with_pointer_layout(|layout| {
                if change.reconfiguring || change.generation != layout.generation {
                    return Err("layout_changed");
                }
                turn.place(bounds, saved, now(), layout)
                    .ok_or("placement_unavailable")
            })
        } else {
            turn.placement()
                .filter(|_| turn.held() == Some(post.token))
                .ok_or("drag_ended")
        }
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
            if up {
                gesture.stop_tracking(post.token);
                super::release_log::placed(post.token, serial, stamp);
                let ms = CAP.load(Ordering::Relaxed);
                if ms == 0 || !schedule(serial, Duration::from_millis(ms), Timer::Release) {
                    restore(&mut turn, serial);
                }
            } else if !continuing && !schedule(serial, STALE, Timer::Drag) {
                gesture.stop_tracking(post.token);
                restore(&mut turn, serial);
            }
            return true;
        }
    };
    if let Ok(serial) = reservation {
        if continuing {
            restore(&mut turn, serial);
        } else {
            turn.released(serial, None);
        }
    } else if reason == "expired" && turn.held() == Some(post.token) {
        preempt(&mut turn);
    }
    if check.is_ok() || reason == "expired" {
        gesture.stop_tracking(post.token);
    }
    drop(turn);
    drop(gesture);
    if matches!(home, Some(Ok(_))) {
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
    Drag,
    Release,
    Retry,
}

fn schedule(serial: ReleasePointer, delay: Duration, timer: Timer) -> bool {
    let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
        DispatchQueueGlobalPriority::High,
    ));
    let when = DispatchTime::try_from(delay).unwrap_or(DispatchTime::NOW);
    queue
        .after(when, move || {
            let mut gesture = GESTURE.lock();
            let mut turn = TURN.lock();
            match timer {
                Timer::Drag => {
                    let Some(end) = turn.expiry(serial) else {
                        return;
                    };
                    let remaining = end.0.saturating_sub(now().0);
                    if !remaining.is_zero() && schedule(serial, remaining, Timer::Drag) {
                        return;
                    }
                    if let Some(token) = turn.held() {
                        gesture.stop_tracking(token);
                    }
                }
                Timer::Retry if !turn.recovery(serial, false) => return,
                Timer::Retry | Timer::Release => {}
            }
            restore(&mut turn, serial);
        })
        .is_ok()
}

pub(crate) fn stop_tracking(token: Token) {
    stop_locked(&mut GESTURE.lock(), token);
}

fn stop_locked(gesture: &mut agent_screen_model::viewer_gesture::ViewerGesture, token: Token) {
    gesture.stop_tracking(token);
    let mut turn = TURN.lock();
    if turn.held() == Some(token) {
        preempt(&mut turn);
    }
}

fn restore_position(
    users: &[Rect],
    current: Option<Point>,
    home: Point,
    move_to: impl FnOnce(Point) -> bool,
) -> Option<Point> {
    current
        .filter(|at| users.iter().any(|screen| screen.contains(*at)))
        .or_else(|| move_to(home).then_some(home))
}

#[test]
fn a_pointer_already_on_a_user_display_never_warps_back_to_the_viewer() {
    let users = [Rect::new(0., 0., 500., 500.)];
    let current = Some((450., 400.));
    let home = (10., 10.);
    assert_eq!(
        restore_position(&users, current, home, |_| panic!("unexpected warp")),
        current
    );
    assert_eq!(
        restore_position(&users, Some((520., 400.)), home, |point| point == home),
        Some(home)
    );
}

fn restore(turn: &mut PointerTurn, serial: ReleasePointer) -> Option<Point> {
    if !turn.recovery(serial, true) {
        return None;
    }
    // Display geometry may have changed since the last tap sample. Keep
    // the reservation and retry if no stable User Display is available.
    let before = cg::display_change_state();
    let restored = if before.reconfiguring {
        None
    } else {
        let users: Vec<_> = cg::physical_displays()
            .into_iter()
            .map(cg::display_bounds)
            .collect();
        let current = super::cursor_location();
        turn.return_point(serial, &users)
            .filter(|_| cg::display_change_state() == before)
            .and_then(|home| restore_position(&users, current, home, warp))
    };
    if let Some(point) = restored {
        let end = now();
        turn.released(serial, Some(end));
        super::release_log::returned(serial, end);
        cursor::hide();
        return Some(point);
    }
    if !schedule(serial, Duration::from_millis(16), Timer::Retry) {
        turn.recovery(serial, false);
        tracing::error!("viewer: could not schedule pointer recovery");
    }
    None
}

pub(crate) fn cancel_release() {
    preempt(&mut for_loan());
}

pub(crate) fn session_pause(reason: Pause, paused: bool) {
    let mut gesture = GESTURE.lock();
    let mut turn = TURN.lock();
    turn.pause(reason, paused);
    gesture.interrupt_release();
    preempt(&mut turn);
}

/// A loan that starts and ends while the worker is waiting still
/// invalidates the original press. Always lock gesture before turn.
pub(super) fn for_loan() -> parking_lot::MutexGuard<'static, PointerTurn> {
    let mut gesture = GESTURE.lock();
    let turn = TURN.lock();
    gesture.interrupt_release();
    turn
}

pub(super) fn preempt(turn: &mut PointerTurn) -> Option<Point> {
    restore(turn, turn.placement()?)
}

/// Invalidate even a queued up before the tap tests the next press.
pub(crate) fn interrupt_viewer(input: PointerInput, timestamp: Stamp, at: Point) -> TapPoint {
    let mut gesture = GESTURE.lock();
    let mut turn = TURN.lock();
    let action = with_pointer_layout(|layout| turn.pointer_input(input, timestamp, at, layout));
    let point = apply_action(action.as_ref(), at, || {
        if let Some(token) = turn.held() {
            gesture.stop_tracking(token);
        }
        preempt(&mut turn);
    });
    gesture.sample(input, timestamp, point);
    point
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
    turn.place(display, viewer, stamp(10), layout).unwrap();
    let at = display.mid();
    let action = turn.pointer_input(PointerInput::Down, stamp(12), at, layout);
    let mut cursor = None;
    let event = apply_action(action.as_ref(), at, || {
        cursor = restore_position(users, Some(live), viewer, |_| panic!("unexpected warp"));
    });
    assert_eq!(cursor, Some(live));
    assert_eq!(event.location(), viewer);
}
