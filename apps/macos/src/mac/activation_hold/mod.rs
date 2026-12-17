//! A leaf lock shared by the annotated tap and its workers. Only atomic
//! observations and memory-local transitions are allowed under STATE.
mod replay;
mod tap;

use super::{
    clock::Held,
    ime, input,
    real_input::{self, observer},
};
use agent_screen_model::activation_hold::{ArmGen, Context, Phase, TopState, Watch};
use objc2_core_graphics::{CGEvent, CGEventField};
use parking_lot::{Condvar, Mutex};
use std::sync::{
    Arc, LazyLock,
    atomic::{AtomicU8, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
pub(crate) use tap::{arm, on_cancel_shortcut_hid, preinstall};

const PREFIX: i64 = 0x4153_4156_i64 << 32;
static START: LazyLock<Instant> = LazyLock::new(Instant::now);
static SUBSYSTEM_SLOTS: AtomicU8 = AtomicU8::new(0);
static USER_ACTED_SEQ: AtomicU64 = AtomicU64::new(0);
static ACK_CV: Condvar = Condvar::new();

#[derive(Default)]
struct Runtime {
    model: TopState<Held>,
    tap_epoch: u64,
    enabled: bool,
    self_disable_pending: u64,
    last_arm_us: u64,
}
static STATE: LazyLock<Mutex<Runtime>> = LazyLock::new(Mutex::default);

pub(crate) enum Slot {
    Turn = 1,
    ArmedHold = 2,
    KeyHold = 4,
    Ime = 8,
}

pub(crate) fn set_slot(slot: Slot, busy: bool) {
    let bit = slot as u8;
    if !busy {
        SUBSYSTEM_SLOTS.fetch_and(!bit, Ordering::SeqCst);
    } else if SUBSYSTEM_SLOTS.fetch_or(bit, Ordering::SeqCst) & bit == 0 {
        STATE.lock().model.abort("preempted");
        ACK_CV.notify_all();
    }
}

pub(crate) fn note_activation() {
    // Serialize the notification with the final snapshot before the drain sleeps.
    let _state = STATE.lock();
    ACK_CV.notify_all();
}

fn context() -> Context {
    let (front, previous, activations) = input::activation_snapshot();
    let epoch = observer::atomic_token()
        .filter(|_| SUBSYSTEM_SLOTS.load(Ordering::SeqCst) == 0)
        .map(real_input::ObserverToken::epoch);
    Context {
        now: START.elapsed(),
        epoch,
        front,
        previous,
        activations,
        user_acted: USER_ACTED_SEQ.load(Ordering::Acquire),
    }
}

pub(crate) fn is_replay(mark: i64) -> bool {
    mark >> 32 == PREFIX >> 32
}
pub(crate) fn is_replay_event(event: &objc2_app_kit::NSEvent) -> bool {
    event.CGEvent().is_some_and(|e| {
        is_replay(CGEvent::integer_value_field(
            Some(&e),
            CGEventField::EventSourceUserData,
        ))
    })
}

pub(crate) fn user_acted() {
    USER_ACTED_SEQ.fetch_add(1, Ordering::Release);
}
pub(crate) fn on_observer_disabled() {
    STATE.lock().model.abort("observer disabled");
    ACK_CV.notify_all();
}

pub(crate) fn register_worker(pid: i32, generation: ArmGen) {
    STATE.lock().model.register_worker((pid, generation));
}
pub(crate) fn give_back_ended(pid: i32, generation: ArmGen) {
    STATE.lock().model.give_back_ended((pid, generation));
    ACK_CV.notify_all();
}
pub(crate) fn user_switched(pid: i32, generation: ArmGen) -> bool {
    STATE.lock().model.user_switched((pid, generation))
}

pub(crate) fn snapshot(pid: i32, generation: ArmGen, existed: Vec<u32>) -> Option<Watch> {
    if !tap::ready() || !real_input::watching() || SUBSYSTEM_SLOTS.load(Ordering::SeqCst) != 0 {
        return None;
    }
    let ctx = context();
    let user = ctx
        .front
        .filter(|&p| p != pid && p != crate::num::own_pid())?;
    let epoch = ctx.epoch?;
    let reuse = {
        let state = STATE.lock();
        state.enabled && state.model.reusable(pid, &existed, ctx)
    };
    if reuse && tap::healthy() {
        return None;
    }
    let (window, source, role) = replay::snapshot(user)?;
    Some(Watch {
        id: (pid, generation),
        existed: Arc::new(existed),
        armed_at: ctx.now,
        user_acted: ctx.user_acted,
        epoch,
        user,
        window,
        activations: ctx.activations,
        source,
        role,
    })
}

pub(crate) fn on_activated(pid: i32, generation: ArmGen, previous: i32) {
    let epoch = context().epoch;
    let ok = real_input::observer_token().is_some() && !ime::secure_input();
    let mut state = STATE.lock();
    let mut ctx = context();
    if !ok || ctx.epoch != epoch {
        ctx.epoch = None;
    }
    state.model.activated((pid, generation), previous, ctx);
    ACK_CV.notify_all();
}

pub(crate) fn stats() -> serde_json::Value {
    let state = STATE.lock();
    let s = &state.model.stats;
    let [keys, mods, buttons, accepted, accepted_mods, quarantine] = state.model.tail_counts();
    serde_json::json!({
        "phase": format!("{:?}", state.model.phase()),
        "slot_mask": SUBSYSTEM_SLOTS.load(Ordering::SeqCst),
        "armed": s.armed,
        "held": s.held,
        "replayed": s.replayed,
        "rejected": s.rejected,
        "quarantined": s.quarantined,
        "discarded_keys": s.discarded_keys,
        "suppressed_clicks": s.suppressed_clicks,
        "suppressed_scrolls": s.suppressed_scrolls,
        "cancelled": s.cancelled,
        "tap_broken": s.tap_broken,
        "last_end_reason": s.last_end_reason,
        "last_arm_us": state.last_arm_us,
        "tail_counts": {
            "suppressed_keys": keys,
            "suppressed_mods": mods,
            "suppressed_buttons": buttons,
            "accepted_keys": accepted,
            "accepted_mods": accepted_mods,
            "quarantined": quarantine
        }
    })
}
