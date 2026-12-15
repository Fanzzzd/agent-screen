//! Release Pointer (ADR 0029). Only the final warp and post share the
//! turn. Neither AppKit nor the return timer waits with a lock held.
use super::turn::{TURN, warp};
use crate::mac::{
    activity, cg,
    input::uptime_ns,
    viewer_input::{GESTURE, private_press},
};
use agent_screen_model::{
    pointer_turn::{Pause, PointerAction, PointerTurn, ReleasePointer},
    viewer_gesture::{PointerInput, Post, Token, global},
};
use dispatch2::{DispatchQueue, DispatchQueueGlobalPriority, DispatchTime, GlobalQueueIdentifier};
use objc2_core_foundation::CGPoint;
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

mod cursor;
type Point = (f64, f64);

// Until measured, placement only runs in an explicitly configured e2e instance.
// Zero is a real sample: return immediately after posting.
static CAP: AtomicU64 = AtomicU64::new(u64::MAX);

pub(crate) fn set_release_cap(ms: u64) -> serde_json::Value {
    CAP.store(ms, Ordering::Relaxed);
    super::release_log::take()
}

pub(crate) fn post_release(post: Post, point: CGPoint, send: impl FnOnce()) {
    let cap = CAP.load(Ordering::Relaxed);
    if cap == u64::MAX || !private_press() || activity::session_pause().is_some() {
        return send();
    }
    let Some(home) = cursor::show(post.token) else {
        return send();
    };
    let bounds = cg::display_bounds(post.display);
    let at = (point.x, point.y);
    let mut gesture = GESTURE.lock();
    let mut turn = TURN.lock();
    if gesture.release_pending(post.token)
        && global(post.at, bounds) == Some(at)
        && bounds.contains(at)
        && super::cursor_location() == Some(home)
    {
        let began = uptime_ns();
        if let Some(serial) = turn.place(bounds, home, began) {
            gesture.interrupt_release();
            if warp(at) {
                send();
                super::release_log::placed(post.token, serial, began);
                if cap == 0 || !schedule(serial, cap, false) {
                    restore(&mut turn, serial, (0., 0.));
                }
                return;
            }
            turn.released(serial, None);
        }
    }
    drop(turn);
    drop(gesture);
    cursor::hide();
    send();
}

fn schedule(serial: ReleasePointer, ms: u64, retry: bool) -> bool {
    let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
        DispatchQueueGlobalPriority::High,
    ));
    let when = DispatchTime::try_from(Duration::from_millis(ms)).unwrap_or(DispatchTime::NOW);
    queue
        .after(when, move || {
            let mut turn = TURN.lock();
            if !retry || turn.recovery(serial, false) {
                restore(&mut turn, serial, (0., 0.));
            }
        })
        .is_ok()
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
    } else if !schedule(serial, 16, true) {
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

pub(super) fn preempt(turn: &mut PointerTurn) -> Option<Point> {
    restore(turn, turn.placement()?, (0., 0.))
}

/// Invalidate even a queued up before the tap tests the next press.
pub(crate) fn interrupt_viewer(input: PointerInput, timestamp: u64, at: Point) -> Option<Point> {
    if CAP.load(Ordering::Relaxed) == u64::MAX {
        return None;
    }
    let mut gesture = GESTURE.lock();
    // Even a delayed down can overtake another up on the worker.
    if input.return_delta().is_some() {
        gesture.interrupt_release();
    }
    let mut turn = TURN.lock();
    match turn.pointer_input(input, timestamp, at)? {
        PointerAction::Remap(home) => Some(home),
        PointerAction::Interrupt(delta) => {
            let serial = turn.placement()?;
            restore(&mut turn, serial, delta)
        }
    }
}
