mod delivery;
mod expiry;
mod tap;

use super::{Held, NEXT, Queued, State, state};
use agent_screen_model::autonomy::Mode;
use agent_screen_model::key_hold::{Armed, Kind};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{CGEvent, CGEventType};
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::Instant;

use std::sync::TryLockError;

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn reset_test_state() {
    *state() = State::Idle;
    crate::mac::real_input::clear_held_user_buttons();
    for up in [
        CGEventType::LeftMouseUp,
        CGEventType::RightMouseUp,
        CGEventType::OtherMouseUp,
    ] {
        crate::mac::real_input::user_buttons(up);
    }
}

fn synthetic_event(kind: CGEventType) -> CFRetained<CGEvent> {
    let ev = CGEvent::new(None).expect("CGEvent::new");
    CGEvent::set_type(Some(&ev), kind);
    ev
}

fn arm(mode: Mode, armed: Armed, held: Vec<(Kind, Held)>) -> u64 {
    arm_kind(mode, false, armed, held)
}

fn arm_borrow(mode: Mode, armed: Armed, held: Vec<(Kind, Held)>) -> u64 {
    arm_kind(mode, true, armed, held)
}

fn arm_kind(mode: Mode, borrow: bool, armed: Armed, held: Vec<(Kind, Held)>) -> u64 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    *state() = State::Armed {
        id,
        mode,
        borrow,
        armed,
        started: Instant::now(),
        deadline: None,
        held: held
            .into_iter()
            .map(|(k, e)| Queued::pre_expiry(k, e))
            .collect(),
        tap_failed: false,
        tap_broken: false,
    };
    id
}
