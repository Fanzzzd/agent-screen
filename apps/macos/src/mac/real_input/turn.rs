use super::watching;
use agent_screen_model::pointer_turn::{PointerTurn, Session};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{
    CGAssociateMouseAndMouseCursorPosition, CGError, CGEventSource, CGEventSourceStateID,
    CGWarpMouseCursorPosition,
};
use parking_lot::Mutex;
use std::sync::LazyLock;

static TURN: LazyLock<Mutex<PointerTurn>> = LazyLock::new(Mutex::default);

pub(in crate::mac) struct TurnGuard(parking_lot::MutexGuard<'static, PointerTurn>);
impl std::ops::Deref for TurnGuard {
    type Target = PointerTurn;
    fn deref(&self) -> &PointerTurn {
        &self.0
    }
}
impl std::ops::DerefMut for TurnGuard {
    fn deref_mut(&mut self) -> &mut PointerTurn {
        &mut self.0
    }
}
impl TurnGuard {
    pub(in crate::mac) fn sync_busy(&self) {
        use crate::mac::activation_hold::{Slot, set_slot};
        set_slot(Slot::Turn, self.is_busy());
    }
}
impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.sync_busy();
    }
}
pub(super) fn lock_turn() -> TurnGuard {
    TurnGuard(TURN.lock())
}
fn try_lock_turn() -> Option<TurnGuard> {
    TURN.try_lock().map(TurnGuard)
}

pub(in crate::mac) fn lock_turn_for_portal() -> TurnGuard {
    lock_turn()
}

pub(in crate::mac) fn warp_cursor_raw(to: (f64, f64)) -> bool {
    // Quartz snapshots the session source's suppression interval at warp
    // time. Re-association alone leaves up to 250 ms of motion frozen.
    let source = CGEventSource::new(CGEventSourceStateID::CombinedSessionState);
    let saved = source.as_deref().map(|s| {
        let interval = CGEventSource::local_events_suppression_interval(Some(s));
        CGEventSource::set_local_events_suppression_interval(Some(s), 0.);
        interval
    });
    let ok = warp(to);
    if let Some(interval) = saved {
        CGEventSource::set_local_events_suppression_interval(source.as_deref(), interval);
    } else if ok {
        let _ = associate();
    }
    ok
}

pub(super) fn warp(home: (f64, f64)) -> bool {
    CGWarpMouseCursorPosition(CGPoint::new(home.0, home.1)) == CGError::Success
}

pub(crate) fn armed() -> bool {
    lock_turn().armed()
}
pub(crate) fn touched() -> bool {
    lock_turn().touched() || !watching()
}

/// A timeout disables the observer and marks the turn touched to revoke
/// the grant. Read both under the turn lock before attributing a touch.
pub(super) fn interruption() -> Option<&'static str> {
    let turn = lock_turn();
    interruption_for(&turn, watching())
}

pub(super) fn interruption_for(turn: &PointerTurn, observing: bool) -> Option<&'static str> {
    if !observing {
        Some("the input observer stopped watching")
    } else if turn.touched() {
        Some("the user moved the mouse or pressed a key")
    } else {
        None
    }
}

pub(super) fn touch() -> bool {
    lock_turn().touch()
}
pub(crate) fn holding(pid: i32) -> bool {
    lock_turn().holding(pid)
}

pub(crate) fn start_hold(id: u64, borrow: bool) -> bool {
    lock_turn().hold(id, borrow)
}
pub(crate) fn drained(id: u64) {
    lock_turn().drained(id);
}

pub(crate) struct SessionTurn;
impl Drop for SessionTurn {
    fn drop(&mut self) {
        lock_turn().finish();
    }
}

pub(crate) fn keyboard_borrow() -> Option<SessionTurn> {
    session(Session::KeyboardBorrow)
}

pub(super) fn session(kind: Session) -> Option<SessionTurn> {
    let (mut turn, _) = super::portal_return::for_loan();
    turn.start(kind)?;
    Some(SessionTurn)
}

pub(crate) struct Detached;
impl Drop for Detached {
    fn drop(&mut self) {
        let mut turn = lock_turn();
        if !associate() {
            turn.reconnecting();
            tracing::warn!("input queue: retrying mouse association in the background");
            std::thread::spawn(|| {
                recover_mouse(lock_turn, associate, || {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                });
            });
        } else {
            turn.attached();
        }
    }
}

pub(super) fn associate() -> bool {
    CGAssociateMouseAndMouseCursorPosition(true) == CGError::Success
}

/// Immediately re-associate the hardware mouse with the cursor without
/// waiting on `TURN`. Used by `armed_hold`'s emergency escape paths
/// (`StopChord` and dead-man timeout) so the user's pointer recovers in
/// under 1 ms even if another thread is mid-loan.
pub(crate) fn force_associate_mouse() {
    let _ = CGAssociateMouseAndMouseCursorPosition(true);
}

// The cursor guard sleeps indefinitely on physical-only configurations.
// Only Detached can start recovery, and another detach waits for success.
fn recover_mouse<G: std::ops::DerefMut<Target = PointerTurn>>(
    lock: impl Fn() -> G,
    mut connect: impl FnMut() -> bool,
    wait: impl Fn(),
) {
    loop {
        wait();
        let mut turn = lock();
        if connect() {
            turn.attached();
            return;
        }
    }
}

/// Detach the hardware mouse from the cursor only while `valid()` holds,
/// serialized against emergency mouse reassociation under `armed_hold::MOUSE_GATE`.
pub(crate) fn detach_mouse_if(valid: impl FnOnce() -> bool) -> Result<Detached, &'static str> {
    crate::mac::armed_hold::with_mouse_gate(|| {
        if !valid() {
            return Err("the loan was cancelled");
        }
        lock_turn().try_detach(|connected| {
            CGAssociateMouseAndMouseCursorPosition(connected) == CGError::Success
        })?;
        Ok(Detached)
    })
}

pub(crate) fn try_cursor_guard_turn<R>(f: impl FnOnce() -> R) -> Option<R> {
    let turn = try_lock_turn()?;
    turn.guards().then(f)
}

pub(crate) fn with_cursor_guard_turn<R>(
    f: impl FnOnce(&PointerTurn, (f64, f64)) -> Option<R>,
) -> Option<R> {
    let turn = lock_turn();
    if !turn.guards() {
        return None;
    }
    f(&turn, super::cursor_location()?)
}

#[test]
fn physical_only_recovery_retries_without_a_cursor_guard_or_another_grant() {
    let turn = Mutex::new(PointerTurn::default());
    let grant = turn.lock().save((5., 6.)).unwrap();
    turn.lock().arm(grant);
    turn.lock().try_detach(|_| true).unwrap();
    turn.lock().reconnecting();
    turn.lock().end(grant);
    let mut attempts = 0;
    recover_mouse(
        || turn.lock(),
        || {
            attempts += 1;
            attempts == 4
        },
        || {
            assert!(
                turn.try_lock()
                    .unwrap()
                    .start(Session::KeyboardBorrow)
                    .is_none()
            );
        },
    );
    assert_eq!(attempts, 4);
    assert!(turn.lock().start(Session::KeyboardBorrow).is_some());
    turn.lock().finish();
    assert!(turn.lock().save((5., 6.)).is_some());
}
