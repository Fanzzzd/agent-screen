use super::{CGAssociateMouseAndMouseCursorPosition, CGWarpMouseCursorPosition, watching};
use agent_screen_model::pointer_turn::{PointerTurn, Session};
use objc2_core_foundation::CGPoint;
use parking_lot::Mutex;
use std::sync::LazyLock;

pub(super) static TURN: LazyLock<Mutex<PointerTurn>> = LazyLock::new(Mutex::default);

pub(super) fn warp(home: (f64, f64)) -> bool {
    // SAFETY: the displaced holder supplied a global point. TURN excludes a new placement.
    unsafe { CGWarpMouseCursorPosition(CGPoint::new(home.0, home.1)) == 0 }
}

pub(crate) fn armed() -> bool {
    TURN.lock().armed()
}
pub(crate) fn touched() -> bool {
    TURN.lock().touched() || !watching()
}

/// A timeout disables the observer and marks the turn touched to revoke
/// the grant. Read both under the turn lock before attributing a touch.
pub(super) fn interruption() -> Option<&'static str> {
    let turn = TURN.lock();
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
    TURN.lock().touch()
}
pub(crate) fn holding(pid: i32) -> bool {
    TURN.lock().holding(pid)
}

pub(crate) fn start_hold(id: u64, borrow: bool) -> bool {
    TURN.lock().hold(id, borrow)
}
pub(crate) fn drained(id: u64) {
    TURN.lock().drained(id);
}

pub(crate) struct SessionTurn;
impl Drop for SessionTurn {
    fn drop(&mut self) {
        TURN.lock().finish();
    }
}

pub(crate) fn keyboard_borrow() -> Option<SessionTurn> {
    session(Session::KeyboardBorrow)
}

pub(super) fn session(kind: Session) -> Option<SessionTurn> {
    let mut turn = super::placement::for_loan();
    super::placement::preempt(&mut turn);
    turn.start(kind)?;
    Some(SessionTurn)
}

pub(crate) struct Detached;
impl Drop for Detached {
    fn drop(&mut self) {
        let mut turn = TURN.lock();
        if !associate() {
            turn.reconnecting();
            tracing::warn!("input queue: retrying mouse association in the background");
            std::thread::spawn(|| {
                recover_mouse(&TURN, associate, || {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                });
            });
        } else {
            turn.attached();
        }
    }
}

pub(super) fn associate() -> bool {
    // SAFETY: reconnect the session mouse under TURN, excluding other holders.
    unsafe { CGAssociateMouseAndMouseCursorPosition(true) == 0 }
}

// The cursor guard sleeps indefinitely on physical-only configurations.
// Only Detached can start recovery, and another detach waits for success.
fn recover_mouse(turn: &Mutex<PointerTurn>, mut connect: impl FnMut() -> bool, wait: impl Fn()) {
    loop {
        wait();
        let mut turn = turn.lock();
        if connect() {
            turn.attached();
            return;
        }
    }
}

pub(crate) fn detach_mouse() -> Result<Detached, &'static str> {
    TURN.lock().try_detach(|connected| {
        // SAFETY: detach only inside an armed grant, paired with Detached::drop.
        unsafe { CGAssociateMouseAndMouseCursorPosition(connected) == 0 }
    })?;
    Ok(Detached)
}

pub(crate) fn try_cursor_guard_turn<R>(at: (f64, f64), f: impl FnOnce() -> R) -> Option<R> {
    let turn = TURN.try_lock()?;
    turn.guards(at).then(f)
}

pub(crate) fn with_cursor_guard_turn<R>(
    f: impl FnOnce(&PointerTurn, (f64, f64)) -> Option<R>,
) -> Option<R> {
    let turn = TURN.lock();
    let at = super::cursor_location()?;
    if turn.guards(at) { f(&turn, at) } else { None }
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
        &turn,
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
