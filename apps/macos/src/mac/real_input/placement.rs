//! Release Pointer (ADR 0029). Only the final warp and post share the
//! turn. Neither AppKit nor the return timer waits with a lock held.
use super::turn::{TURN, warp};
use crate::mac::{
    activity, cg,
    input::uptime_ns,
    viewer_input::{GESTURE, private_press},
    windows,
};
use agent_screen_model::{
    model::{DisplayRole, WindowTarget},
    pointer_turn::{Pause, PointerAction, PointerTurn, ReleasePointer},
    viewer_gesture::{PointerInput, Post, STALE_NS, Token, global},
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

fn still_owned(post: Post, target: WindowTarget) -> bool {
    if !private_press()
        || activity::session_pause().is_some()
        || cg::window_display_role(post.display) != DisplayRole::Agent
    {
        return false;
    }
    if !post.moved {
        return true;
    }
    let Some((pid, layer, frame)) = cg::on_screen_window_frame(target.window_id) else {
        return false;
    };
    pid == target.pid
        && layer != crate::mac::native::LEVEL_POP_UP_MENU as i64
        && windows::recorded_owner(target.window_id).is_none_or(|id| id == post.display)
        && agent_screen_model::arrangement::effective_agent_display(
            &frame,
            &windows::online_display_areas(),
            None,
        )
        .is_some_and(|(id, _)| id == post.display)
}

fn plain(post: Post, send: impl FnOnce()) -> bool {
    if post.phase != Phase::Up && !GESTURE.lock().live(post.token) {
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
    let bounds = cg::display_bounds(post.display);
    if !GESTURE.lock().can_place(post, bounds, uptime_ns()) {
        return plain(post, send);
    }
    let continuing = TURN.lock().held() == Some(post.token);
    let home = if continuing { None } else { cursor::show(post) };
    if !still_owned(post, target) {
        stop_tracking(post.token);
        if home.is_some() {
            cursor::hide();
        }
        return plain(post, send);
    }
    let bounds = cg::display_bounds(post.display);
    let at = (point.x, point.y);
    let mut gesture = GESTURE.lock();
    let mut turn = TURN.lock();
    let now = uptime_ns();
    let ready = gesture.can_place(post, bounds, now)
        && bounds.contains(at)
        && (!up || global(post.at, bounds) == Some(at));
    let serial = if !ready {
        None
    } else if continuing && turn.held() == Some(post.token) {
        turn.placement()
    } else {
        home.filter(|h| super::cursor_location() == Some(*h))
            .and_then(|h| turn.place(bounds, h, now))
    };
    if let Some(serial) = serial {
        if turn.track(serial, post.token, now, up) && warp(at) {
            send();
            if up {
                gesture.stop_tracking(post.token);
                super::release_log::placed(post.token, serial, now);
                let ms = CAP.load(Ordering::Relaxed);
                if ms == 0 || !schedule(serial, Duration::from_millis(ms), Timer::Release) {
                    restore(&mut turn, serial, (0., 0.));
                }
            } else if !continuing && !schedule(serial, Duration::from_nanos(STALE_NS), Timer::Drag)
            {
                gesture.stop_tracking(post.token);
                restore(&mut turn, serial, (0., 0.));
            }
            return true;
        }
        if continuing {
            restore(&mut turn, serial, (0., 0.));
        } else {
            turn.released(serial, None);
        }
    }
    if ready {
        gesture.stop_tracking(post.token);
    }
    drop(turn);
    drop(gesture);
    if home.is_some() {
        cursor::hide();
    }
    plain(post, send)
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
                    let remaining = end.saturating_sub(uptime_ns());
                    if remaining > 0
                        && schedule(serial, Duration::from_nanos(remaining), Timer::Drag)
                    {
                        return;
                    }
                    if let Some(token) = turn.held() {
                        gesture.stop_tracking(token);
                    }
                }
                Timer::Retry if !turn.recovery(serial, false) => return,
                Timer::Retry | Timer::Release => {}
            }
            restore(&mut turn, serial, (0., 0.));
        })
        .is_ok()
}

pub(crate) fn stop_tracking(token: Token) {
    let mut gesture = GESTURE.lock();
    gesture.stop_tracking(token);
    let mut turn = TURN.lock();
    if turn.held() == Some(token) {
        preempt(&mut turn);
    }
}

fn restore(turn: &mut PointerTurn, serial: ReleasePointer, delta: Point) -> Option<Point> {
    let home = turn.return_point(serial, delta)?;
    if !turn.recovery(serial, true) {
        return Some(home);
    }
    if warp(home) {
        let end = uptime_ns();
        turn.released(serial, Some(end));
        super::release_log::returned(serial, end);
        cursor::hide();
    } else if !schedule(serial, Duration::from_millis(16), Timer::Retry) {
        turn.recovery(serial, false);
        tracing::error!("viewer: could not schedule pointer recovery");
    }
    Some(home)
}

pub(crate) fn cancel_release() {
    GESTURE.lock().interrupt_release();
    preempt(&mut TURN.lock());
}

pub(crate) fn session_pause(reason: Pause, paused: bool) {
    TURN.lock().pause(reason, paused);
    cancel_release();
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
    restore(turn, turn.placement()?, (0., 0.))
}

/// Invalidate even a queued up before the tap tests the next press.
pub(crate) fn interrupt_viewer(input: PointerInput, timestamp: u64, at: Point) -> Option<Point> {
    let mut gesture = GESTURE.lock();
    gesture.sample(input, timestamp);
    let mut turn = TURN.lock();
    match turn.pointer_input(input, timestamp, at)? {
        PointerAction::Follow(home) => {
            cursor::follow();
            Some(home)
        }
        PointerAction::Remap(home) => Some(home),
        PointerAction::Interrupt(delta) => {
            if let Some(token) = turn.held() {
                gesture.stop_tracking(token);
            }
            let serial = turn.placement()?;
            restore(&mut turn, serial, delta)
        }
    }
}
