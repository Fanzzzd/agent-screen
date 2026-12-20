//! macOS runtime adapter for the Single-Entry Viewer Pointer Portal.
//!
//! Strictly enforces the global lock order:
//! `STATE (main RefCell) -> PORTAL -> TURN -> SHARED (cursor_guard) -> activation_hold::STATE`
//! and `PORTAL -> DESIRED (portal_cursor leaf lock)`.
//! Never holds `PORTAL` or `TURN` across `CGWindowList` (`cg::above`),
//! `AppKit`, or `portal_focus` IPC calls.

mod desktop;
mod events;
mod hid;
mod motion;

pub(super) use desktop::sample_hit;
pub(super) use hid::{handle_hid_event, on_hid_key_down};

use super::portal_cursor;
use crate::mac::{
    cg,
    clock::now,
    cursor_guard::with_pointer_layout,
    native,
    real_input::{self, TurnGuard},
};
use agent_screen_model::{
    model::Rect,
    pointer_turn::{PointerTurn, PortalToken, visible},
    viewer_portal::{MotionMode, Point, PortalEventKind, PortalGeometry, ViewerPortal},
};
use dispatch2::{DispatchQueue, DispatchQueueGlobalPriority, DispatchTime, GlobalQueueIdentifier};
use parking_lot::Mutex;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const DELIVER_EXIT_DELAY: Duration = Duration::from_millis(16);
const RETURN_RETRY_DELAY: Duration = Duration::from_millis(50);
const MAX_RETURN_RETRIES: u8 = 20;

#[derive(Clone, Copy)]
pub(super) struct RetryExit {
    pub(super) serial: Option<PortalToken>,
    pub(super) target: Point,
    pub(super) attempt: u8,
}

pub(super) struct PortalRuntime {
    pub(super) model: ViewerPortal,
    deltas: events::MotionDeltas,
    pub(super) visit: u64,
    pub(super) serial: Option<PortalToken>,
    pub(super) pending_exit: Option<(PortalToken, Point)>,
    pub(super) retry_exit: Option<RetryExit>,
    pub(super) last_occluder_refresh: Option<Instant>,
    held_display: Option<u32>,
    hit: Option<desktop::HitSample>,
    press: Option<desktop::Press>,
    pub(super) last_motion_report: Option<Instant>,
}

impl PortalRuntime {
    const fn new() -> Self {
        Self {
            model: ViewerPortal::new(),
            deltas: events::MotionDeltas::new((0., 0.)),
            visit: 0,
            serial: None,
            pending_exit: None,
            retry_exit: None,
            last_occluder_refresh: None,
            held_display: None,
            hit: None,
            press: None,
            last_motion_report: None,
        }
    }

    fn report(&mut self, display: u32, takes_over: bool, held: bool, press: Option<Point>) {
        self.last_motion_report = Some(Instant::now());
        self.held_display = held.then_some(display);
        events::notify_main_input(display, takes_over, held, press);
    }

    fn has_pointer(&self) -> bool {
        self.serial.is_some()
            || self.pending_exit.is_some()
            || self.retry_exit.is_some()
            || self.model.is_active()
    }

    fn pending_for(&self, visit: u64) -> Option<Point> {
        self.pending_exit
            .filter(|_| self.visit == visit)
            .map(|(_, to)| to)
    }
}

static INVALIDATED: AtomicBool = AtomicBool::new(false);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

pub(super) static PORTAL: LazyLock<Mutex<PortalRuntime>> =
    LazyLock::new(|| Mutex::new(PortalRuntime::new()));

/// Lock-free flags for hot-path checks (`monitors.rs`, `viewer.rs`, panic hook).
pub(super) static ACTIVE: AtomicBool = AtomicBool::new(false);
pub(super) static ACTIVE_DISPLAY: AtomicU32 = AtomicU32::new(0);
pub(super) static NEXT_VISIT: AtomicU64 = AtomicU64::new(0);
pub(super) static ACTIVE_VISIT: AtomicU64 = AtomicU64::new(0);

/// Lock-free panic recovery & last exit return coordinates on a User Display.
static PANIC_ACTIVE: AtomicBool = AtomicBool::new(false);
static PANIC_X: AtomicU64 = AtomicU64::new(0);
static PANIC_Y: AtomicU64 = AtomicU64::new(0);
static LAST_EXIT_X: AtomicU64 = AtomicU64::new(0);
static LAST_EXIT_Y: AtomicU64 = AtomicU64::new(0);

pub(super) fn held(display: u32) -> bool {
    PORTAL.lock().held_display == Some(display)
}

/// Lock-free check whether the Viewer Pointer Portal currently owns the pointer.
pub(crate) fn is_active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Lock-free active Agent Display ID while the Portal owns the pointer.
pub(crate) fn active_display() -> Option<u32> {
    let id = ACTIVE_DISPLAY.load(Ordering::Acquire);
    (id != 0).then_some(id)
}

/// Read-only snapshot for `debugViewer`.
pub(crate) fn debug_state() -> (bool, Option<u32>, Option<&'static str>, Option<[f64; 2]>) {
    let rt = PORTAL.lock();
    let active = rt.model.is_active();
    let display = rt.model.active_display();
    let mode = rt.model.motion_mode().map(|m| match m {
        MotionMode::Unknown => "unknown",
        MotionMode::Relative => "relative",
        MotionMode::Absolute => "absolute",
    });
    let surrogate = rt.model.surrogate().map(|(x, y)| [x, y]);
    (active, display, mode, surrogate)
}

pub(super) fn publish_panic_home(active: bool, home: Point) {
    if active && home.0.is_finite() && home.1.is_finite() {
        PANIC_X.store(home.0.to_bits(), Ordering::Relaxed);
        PANIC_Y.store(home.1.to_bits(), Ordering::Relaxed);
        PANIC_ACTIVE.store(true, Ordering::Release);
    } else {
        PANIC_ACTIVE.store(false, Ordering::Release);
    }
}

fn record_last_exit(to: Point) {
    if to.0.is_finite() && to.1.is_finite() {
        LAST_EXIT_X.store(to.0.to_bits(), Ordering::Relaxed);
        LAST_EXIT_Y.store(to.1.to_bits(), Ordering::Relaxed);
    }
}

pub(super) fn last_exit_point() -> Point {
    (
        f64::from_bits(LAST_EXIT_X.load(Ordering::Relaxed)),
        f64::from_bits(LAST_EXIT_Y.load(Ordering::Relaxed)),
    )
}

/// Best-effort lock-free cursor return from the panic hook.
pub(crate) fn restore_after_panic() {
    if !PANIC_ACTIVE.swap(false, Ordering::AcqRel) {
        return;
    }
    let x = f64::from_bits(PANIC_X.load(Ordering::Relaxed));
    let y = f64::from_bits(PANIC_Y.load(Ordering::Relaxed));
    record_last_exit((x, y));
    ACTIVE_VISIT.store(0, Ordering::Release);
    INVALIDATED.store(true, Ordering::Release);
    if x.is_finite() && y.is_finite() {
        let _ = real_input::warp_cursor_raw((x, y));
    }
}

pub(super) fn current_user_displays() -> Vec<Rect> {
    let cached = with_pointer_layout(|layout| layout.users.to_vec());
    if !cached.is_empty() {
        return cached;
    }
    cg::physical_displays()
        .into_iter()
        .map(cg::display_bounds)
        .filter(|r| r.width >= 1.0 && r.height >= 1.0)
        .collect()
}

pub(super) fn finish_exit_after_locks(exit_to: Point, needs_retry: bool) {
    if needs_retry && !SHUTTING_DOWN.load(Ordering::Acquire) {
        schedule_exit_retry();
    }
    native::main_async(move || {
        super::ensure_viewer_mouse_at(exit_to);
    });
}

pub(super) fn complete_exit_locked(
    rt: &mut PortalRuntime,
    turn: &mut PointerTurn,
    exit_to: Point,
    warp_now: bool,
    preempted: bool,
    reason: &str,
) -> (Point, bool) {
    let users = current_user_displays();
    let target = visible(exit_to, &users).unwrap_or(exit_to);
    // Publish return coordinates BEFORE releasing `ACTIVE_VISIT` so any
    // concurrent `reconcile_preempted_event` observing `ACTIVE_VISIT == 0`
    // via `Acquire` is guaranteed to read the fresh `target`.
    record_last_exit(target);
    publish_panic_home(warp_now, target);

    if let Some(display) = rt.held_display.take() {
        events::notify_main_input(display, false, false, None);
    }
    rt.hit = None;
    rt.end_window_tracking(preempted);
    let visit = std::mem::take(&mut rt.visit);
    ACTIVE_VISIT.store(0, Ordering::Release);
    ACTIVE.store(false, Ordering::Release);
    ACTIVE_DISPLAY.store(0, Ordering::Release);
    native::set_portal_mouse_window(None);

    let serial = rt
        .serial
        .take()
        .or_else(|| rt.pending_exit.take().map(|(s, _)| s))
        .or_else(|| rt.retry_exit.take().and_then(|r| r.serial));
    rt.pending_exit = None;
    rt.retry_exit = None;
    rt.last_occluder_refresh = None;

    let mut needs_retry = false;
    if warp_now {
        if real_input::warp_cursor_raw(target) {
            publish_panic_home(false, (0.0, 0.0));
            if let Some(serial) = serial {
                turn.update_portal_return(serial, target);
                turn.released(serial, Some(now()));
            }
        } else if preempted {
            publish_panic_home(false, (0.0, 0.0));
            if let Some(serial) = serial {
                turn.released(serial, None);
            }
            tracing::warn!("viewer portal: return warp failed on preemption ({reason})");
        } else {
            if let Some(serial) = serial {
                turn.update_portal_return(serial, target);
            }
            rt.retry_exit = Some(RetryExit {
                serial,
                target,
                attempt: 1,
            });
            needs_retry = true;
            tracing::warn!("viewer portal: return warp failed ({reason}); retrying");
        }
    } else if let Some(serial) = serial {
        turn.update_portal_return(serial, target);
        turn.released(serial, Some(now()));
    }
    portal_cursor::end_visit(visit);
    tracing::debug!(
        "viewer portal: exit ({reason}) -> ({:.1}, {:.1})",
        target.0,
        target.1
    );
    (target, needs_retry)
}

fn drain_any_exit_locked(
    rt: &mut PortalRuntime,
    turn: &mut PointerTurn,
    preempted: bool,
    reason: &str,
) -> Option<(Point, bool)> {
    if !preempted && rt.retry_exit.is_some() {
        return None;
    }
    let exit_to = rt
        .model
        .force_exit(&current_user_displays())
        .or_else(|| rt.pending_exit.map(|(_, to)| to))
        .or_else(|| rt.retry_exit.map(|r| r.target))
        .or_else(|| rt.serial.map(|_| last_exit_point()))?;
    Some(complete_exit_locked(
        rt, turn, exit_to, true, preempted, reason,
    ))
}

/// Update live Viewer screen-space geometry. Must be called outside `STATE`.
pub(crate) fn publish_geometry(next: Option<PortalGeometry>) {
    let prepare;
    let exited = {
        let mut rt = PORTAL.lock();
        if rt.model.geometry() == next {
            return;
        }
        prepare = next.filter(PortalGeometry::can_enter);
        let users = current_user_displays();
        if let Some(exit_to) = rt.model.set_geometry(next, &users) {
            let mut turn = real_input::lock_turn_for_portal();
            Some(complete_exit_locked(
                &mut rt,
                &mut turn,
                exit_to,
                true,
                false,
                "geometry_changed",
            ))
        } else {
            if let Some(surrogate) = rt.model.surrogate() {
                publish_panic_home(true, surrogate);
            }
            None
        }
    };
    if let Some((to, retry)) = exited {
        finish_exit_after_locks(to, retry);
    }
    if let Some(g) = prepare {
        portal_cursor::prepare(g.entry.mid());
    }
}

/// Force-exit any active Portal visit and warp the real cursor back to the
/// matching User Display point. Respects `PORTAL -> TURN` lock order.
pub(crate) fn force_exit(reason: &'static str) -> Option<Point> {
    exit_if(reason, || true)
}

/// A background panic can unwind without terminating the app. Whichever
/// of the HID tap and main queue arrives first retires the invalid visit.
pub(crate) fn reconcile_after_panic() -> bool {
    INVALIDATED.load(Ordering::Acquire)
        && exit_if("panic", || INVALIDATED.swap(false, Ordering::AcqRel)).is_some()
}

fn exit_if(reason: &'static str, requested: impl FnOnce() -> bool) -> Option<Point> {
    let exited = {
        let mut rt = PORTAL.lock();
        if !requested() || !rt.has_pointer() {
            return None;
        }
        let mut turn = real_input::lock_turn_for_portal();
        drain_any_exit_locked(&mut rt, &mut turn, false, reason)
    };
    if let Some((to, retry)) = exited {
        finish_exit_after_locks(to, retry);
        Some(to)
    } else {
        None
    }
}

/// Exit under PORTAL then TURN and give the caller the locked turn and return point.
pub(in crate::mac) fn preempt_and_lock_turn(
    lock_turn: impl FnOnce() -> TurnGuard,
    for_loan: bool,
) -> (TurnGuard, Option<Point>) {
    let (exited, turn) = {
        let mut rt = PORTAL.lock();
        let mut turn = lock_turn();
        let exited = if rt.has_pointer() {
            drain_any_exit_locked(&mut rt, &mut turn, for_loan, "preempted")
        } else {
            None
        };
        (exited, turn)
    };
    if let Some((to, retry)) = exited {
        finish_exit_after_locks(to, retry);
        (turn, Some(to))
    } else {
        (turn, None)
    }
}

/// Called from `cg::display_changed` on `kCGDisplayBeginConfigurationFlag`.
pub(crate) fn on_display_reconfiguring() {
    if is_active() {
        let _ = force_exit("display_reconfiguring");
    }
}

/// Stop accepting entries before the displays disappear. AppKit can quit
/// before a queued retry runs, so finish a refused return here.
pub(crate) fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::Release);
    force_exit("quit");
    for _ in 0..MAX_RETURN_RETRIES {
        if PORTAL.lock().retry_exit.is_none() {
            return;
        }
        std::thread::sleep(RETURN_RETRY_DELAY);
        retry_pending_exit();
    }
}

pub(super) fn schedule_deferred_exit(visit: u64) {
    let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
        DispatchQueueGlobalPriority::High,
    ));
    let when = DispatchTime::try_from(DELIVER_EXIT_DELAY).unwrap_or(DispatchTime::NOW);
    if queue
        .after(when, move || {
            let _ = flush_pending_exit(visit);
        })
        .is_err()
    {
        let _ = flush_pending_exit(visit);
    }
}

pub(super) fn flush_pending_exit(visit: u64) -> Option<Point> {
    let (exited, retry) = {
        let mut rt = PORTAL.lock();
        let exit_to = rt.pending_for(visit)?;
        let mut turn = real_input::lock_turn_for_portal();
        complete_exit_locked(&mut rt, &mut turn, exit_to, true, false, "post_up_exit")
    };
    finish_exit_after_locks(exited, retry);
    // Only report the return point when the warp succeeded; on failure keep
    // raw HID coordinates intact so `recover_retry_on_hid_locked` sees the real
    // pointer display instead of treating `exit_to` as already returned.
    (!retry).then_some(exited)
}

fn schedule_exit_retry() {
    let queue = DispatchQueue::global_queue(GlobalQueueIdentifier::Priority(
        DispatchQueueGlobalPriority::High,
    ));
    let when = DispatchTime::try_from(RETURN_RETRY_DELAY).unwrap_or(DispatchTime::NOW);
    if queue.after(when, retry_pending_exit).is_err() {
        retry_pending_exit();
    }
}

fn retry_pending_exit() {
    let next = {
        let mut rt = PORTAL.lock();
        let Some(retry) = rt.retry_exit.take() else {
            return;
        };
        let mut turn = real_input::lock_turn_for_portal();
        let users = current_user_displays();
        let target = visible(retry.target, &users).unwrap_or(retry.target);
        publish_panic_home(true, target);
        if real_input::warp_cursor_raw(target) {
            publish_panic_home(false, (0.0, 0.0));
            if let Some(serial) = retry.serial {
                turn.update_portal_return(serial, target);
                turn.released(serial, Some(now()));
            }
            Some((target, false))
        } else if retry.attempt < MAX_RETURN_RETRIES {
            rt.retry_exit = Some(RetryExit {
                serial: retry.serial,
                target,
                attempt: retry.attempt + 1,
            });
            Some((target, true))
        } else {
            publish_panic_home(false, (0.0, 0.0));
            if let Some(serial) = retry.serial {
                turn.released(serial, None);
            }
            tracing::error!(
                "viewer portal: could not return pointer after {} retries",
                retry.attempt
            );
            None
        }
    };
    if let Some((to, retry)) = next {
        finish_exit_after_locks(to, retry);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::pointer_turn::PointerLayout;

    #[test]
    fn cleanup_preserves_retry_and_late_release_cannot_consume_another_visit() {
        let mut rt = PortalRuntime::new();
        let mut turn = PointerTurn::default();
        let home = (25., 35.);
        let user = Rect::new(0., 0., 500., 500.);
        let layout = PointerLayout {
            generation: 1,
            users: &[user],
        };
        let serial = turn
            .enter_portal(user.offset(500., 0.), home, now(), layout)
            .unwrap();
        rt.visit = 2;
        rt.pending_exit = Some((serial, home));
        assert_eq!(rt.pending_for(1), None);
        assert_eq!(rt.pending_for(2), Some(home));
        rt.pending_exit = None;
        rt.retry_exit = Some(RetryExit {
            serial: Some(serial),
            target: home,
            attempt: 4,
        });
        assert_eq!(
            drain_any_exit_locked(&mut rt, &mut turn, false, "cancel"),
            None
        );
        assert!(rt.has_pointer());
        assert_eq!(rt.retry_exit.unwrap().attempt, 4);
        assert_eq!(turn.portal_serial(), Some(serial));
    }
}
