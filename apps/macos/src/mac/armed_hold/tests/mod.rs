mod delivery;
mod expiry;
mod tap;

use super::{Held, NEXT, Queued, State, state};
use agent_screen_model::autonomy::Mode;
use agent_screen_model::key_hold::{Armed, ArmedEvent, ArmedVerdict, Kind};
use agent_screen_model::sync::LockExt as _;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{CGEvent, CGEventType};
use std::sync::atomic::Ordering;
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

static TEST_LOCK: Mutex<()> = Mutex::new(());

struct TestGuard {
    _lock: MutexGuard<'static, ()>,
}

impl Drop for TestGuard {
    fn drop(&mut self) {
        reset_test_state();
    }
}

fn serial() -> TestGuard {
    let lock = TEST_LOCK.locked();
    reset_test_state();
    TestGuard { _lock: lock }
}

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

const KEY_DOWN: CGEventType = CGEventType::KeyDown;
const KEY_UP: CGEventType = CGEventType::KeyUp;
const MOUSE_DOWN: CGEventType = CGEventType::LeftMouseDown;
const MOUSE_UP: CGEventType = CGEventType::LeftMouseUp;

fn held_ev(kind: Kind, cg: CGEventType) -> (Kind, Held) {
    (kind, Held(synthetic_event(cg)))
}

fn held_key() -> (Kind, Held) {
    held_ev(Kind::KeyDown, KEY_DOWN)
}

fn held_key_up() -> (Kind, Held) {
    held_ev(Kind::KeyUp, KEY_UP)
}

fn held_mouse_down() -> (Kind, Held) {
    held_ev(Kind::MouseDown, MOUSE_DOWN)
}

fn held_mouse_up() -> (Kind, Held) {
    held_ev(Kind::MouseUp, MOUSE_UP)
}

fn arm(mode: Mode, armed: Armed, held: Vec<(Kind, Held)>) -> u64 {
    arm_kind(mode, false, armed, held)
}

fn arm_borrow(mode: Mode, armed: Armed, held: Vec<(Kind, Held)>) -> u64 {
    arm_kind(mode, true, armed, held)
}

fn arm_auto(held: Vec<(Kind, Held)>) -> u64 {
    arm(Mode::Auto, Armed::new(), held)
}

fn arm_auto_borrow(held: Vec<(Kind, Held)>) -> u64 {
    arm_borrow(Mode::Auto, Armed::new(), held)
}

fn arm_auto_seen(kind: Kind, held: Vec<(Kind, Held)>) -> u64 {
    let mut armed = Armed::new();
    assert_eq!(
        armed.see(ArmedEvent::Input(kind), Mode::Auto, 100),
        ArmedVerdict::Hold
    );
    arm(Mode::Auto, armed, held)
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

fn expire_armed_deadline() {
    if let State::Armed { deadline, .. } = &mut *state() {
        *deadline = Instant::now().checked_sub(Duration::from_millis(1));
    }
}

fn see_event(kind: CGEventType) -> bool {
    let ev = synthetic_event(kind);
    super::tap::handle_seen_with(kind, &ev, |_| {})
}

fn see_click_at(x: f64, y: f64) -> bool {
    let ev = synthetic_event(CGEventType::LeftMouseDown);
    CGEvent::set_location(Some(&ev), CGPoint::new(x, y));
    super::tap::handle_seen_with(CGEventType::LeftMouseDown, &ev, |_| {})
}

fn push_expired_post_expiry(events: Vec<(Kind, Held)>) {
    if let State::Draining {
        expired,
        pending_tail,
        held,
        ..
    } = &mut *state()
    {
        *expired = true;
        *pending_tail += events.len();
        for (kind, ev) in events {
            held.push(Queued::post_expiry(kind, ev));
        }
    }
}

fn drain_types(id: u64, confirmed: bool) -> (bool, Vec<CGEventType>) {
    let mut posted = Vec::new();
    let ok = super::delivery::finish_matching(Some(id), None, confirmed, None, |ev| {
        posted.push(CGEvent::r#type(Some(ev)));
    });
    (ok, posted)
}

fn drain_with(id: u64, mut on_post: impl FnMut(CGEventType)) -> Vec<CGEventType> {
    let mut posted = Vec::new();
    super::delivery::finish_matching(Some(id), None, true, None, |ev| {
        let kind = CGEvent::r#type(Some(ev));
        posted.push(kind);
        on_post(kind);
    });
    posted
}

fn drain_once_on(id: u64, trigger: CGEventType, mut on_trigger: impl FnMut()) -> Vec<CGEventType> {
    let mut fired = false;
    drain_with(id, |kind| {
        if kind == trigger && !fired {
            fired = true;
            on_trigger();
        }
    })
}

fn drain_located(id: u64, pointer: Option<(f64, f64)>) -> Vec<(CGEventType, CGPoint)> {
    let mut events = Vec::new();
    super::delivery::finish_matching(Some(id), pointer, false, None, |ev| {
        events.push((CGEvent::r#type(Some(ev)), CGEvent::location(Some(ev))));
    });
    events
}
