use super::{CGAssociateMouseAndMouseCursorPosition, CGWarpMouseCursorPosition, watching};
use agent_screen_model::pointer_turn::{PointerTurn, Session};
use objc2_core_foundation::CGPoint;
use parking_lot::Mutex;
use std::sync::LazyLock;

pub(super) static TURN: LazyLock<Mutex<PointerTurn>> = LazyLock::new(Mutex::default);

pub(super) fn return_pointer(home: (f64, f64)) {
    // SAFETY: the displaced holder supplied a global point. TURN excludes a new placement.
    unsafe { CGWarpMouseCursorPosition(CGPoint::new(home.0, home.1)) };
}

pub(crate) fn armed() -> bool {
    TURN.lock().armed()
}
pub(crate) fn touched() -> bool {
    TURN.lock().touched() || !watching()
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
    let mut turn = TURN.lock();
    if let Some(home) = turn.start(kind)?.return_to {
        return_pointer(home);
    }
    Some(SessionTurn)
}

pub(crate) struct Detached;
impl Drop for Detached {
    fn drop(&mut self) {
        let mut turn = TURN.lock();
        if !reconnect(&mut turn) && !reconnect(&mut turn) {
            tracing::error!("input queue: mouse still detached, retaining pointer ownership");
        }
    }
}

fn reconnect(turn: &mut PointerTurn) -> bool {
    // SAFETY: reconnect the session mouse under TURN, excluding other holders.
    let ok = unsafe { CGAssociateMouseAndMouseCursorPosition(true) == 0 };
    if ok {
        turn.attached();
    }
    ok
}

pub(crate) fn detach_mouse() -> Option<Detached> {
    let mut turn = TURN.lock();
    if !turn.detach() {
        return None;
    }
    // SAFETY: detach only inside an armed grant, paired with Detached::drop.
    if unsafe { CGAssociateMouseAndMouseCursorPosition(false) } != 0 {
        turn.attached();
        tracing::warn!("autonomy: the mouse couldn't be detached for the loan");
        return None;
    }
    Some(Detached)
}

pub(crate) fn try_cursor_guard_turn<R>(at: (f64, f64), f: impl FnOnce() -> R) -> Option<R> {
    let turn = TURN.try_lock()?;
    turn.guards(at).then(f)
}

pub(crate) fn with_cursor_guard_turn<R>(f: impl FnOnce((f64, f64)) -> Option<R>) -> Option<R> {
    let mut turn = TURN.lock();
    if turn.needs_reconnect() {
        reconnect(&mut turn);
    }
    let at = super::cursor_location()?;
    if turn.guards(at) { f(at) } else { None }
}
