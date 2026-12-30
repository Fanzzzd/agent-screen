//! Hard input lock while Red Glow occupies the user's pointer or keyboard.
//!
//! Runs an active `HIDEventTap` on a dedicated thread paired with an
//! independent watchdog thread (`MAX_LOCK_MS`). No WindowServer IPC runs while
//! holding `STATE`, so main-thread stalls never time out the tap.

mod gate;
mod tap;

#[cfg(test)]
mod tests;

pub(crate) use self::gate::{
    AcquireError, LoanGate, LockId, emergency_seq, held_stop_mods, is_lock_active, locked,
    note_stop_chord, stop_chords,
};
pub(in crate::mac) use self::gate::{between_posts, with_mouse_gate};

use self::gate::{
    ACTIVE_LOCK_ID, EMERGENCY_SEQ, HELD_STOP_MODS, LOCKED, POST_GATE, clear_held_stop_mods,
    disable_tap_nonblocking, sync_tap_enabled, update_held_stop_mods,
};
use self::tap::{TAP, install, seen};
use agent_screen_model::autonomy::Mode;
use agent_screen_model::input_lock::{InputLock, MAX_LOCK_MS, MODIFIER_KEYCODES, Modifiers};
use objc2_core_graphics::{
    CGEvent, CGEventSource, CGEventSourceStateID, CGEventType, CGMouseButton,
};
use parking_lot::{Condvar, Mutex};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

enum State {
    Idle,
    Locked {
        id: LockId,
        lock: InputLock,
        started: Instant,
        deadline: Instant,
        saved_pointer: Option<(f64, f64)>,
        loan_ok: Option<Arc<AtomicBool>>,
    },
}

static STATE: Mutex<State> = Mutex::new(State::Idle);
static NEXT: AtomicU64 = AtomicU64::new(1);

static WATCHDOG_MU: Mutex<()> = Mutex::new(());
static WATCHDOG_CV: Condvar = Condvar::new();
static WATCHDOG_EPOCH: AtomicU64 = AtomicU64::new(0);
static WATCHDOG_INIT: Mutex<()> = Mutex::new(());
static WATCHDOG_RUNNING: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug)]
pub(crate) struct Stats {
    pub events: usize,
    pub key_downs: usize,
    pub ms: u64,
}

static LAST: Mutex<Option<Stats>> = Mutex::new(None);

pub(crate) fn last() -> Option<Stats> {
    *LAST.lock()
}

static DEBUG_FAIL: AtomicBool = AtomicBool::new(false);

pub(crate) fn debug_fail(on: bool) {
    DEBUG_FAIL.store(on, Ordering::Relaxed);
}

pub(crate) fn debug_failing() -> bool {
    DEBUG_FAIL.load(Ordering::Relaxed)
}

/// `debugAutonomy injectKey`, e2e instance only: feed a synthetic press and
/// release of `keycode` into the tap handler without posting to macOS.
pub(crate) fn debug_key(keycode: u16) -> bool {
    if !locked() {
        return false;
    }
    let mut kept = false;
    for (down, kind) in [(true, CGEventType::KeyDown), (false, CGEventType::KeyUp)] {
        let Some(event) = CGEvent::new_keyboard_event(None, keycode, down) else {
            return kept;
        };
        // SAFETY: `seen` only reads/rewrites the live `CGEvent`; proxy and context are unused.
        let passed = unsafe {
            seen(
                std::ptr::null_mut(),
                kind,
                NonNull::from(&*event),
                std::ptr::null_mut(),
            )
        };
        if down {
            kept = passed.is_null();
        }
    }
    kept
}

fn state() -> parking_lot::MutexGuard<'static, State> {
    STATE.lock()
}

/// Bind a running loan's cancellation flag to `id` so any emergency unlock
/// clears `loan_ok` synchronously before releasing the HID lock. If `id` is
/// already inactive, clears `loan_ok` immediately and returns `false`.
pub(crate) fn bind_loan(id: LockId, loan_ok: &Arc<AtomicBool>) -> bool {
    let mut s = state();
    if let State::Locked {
        id: current,
        loan_ok: slot,
        ..
    } = &mut *s
        && *current == id
    {
        *slot = Some(Arc::clone(loan_ok));
        return true;
    }
    loan_ok.store(false, Ordering::SeqCst);
    false
}

/// Detach a finished loan's cancellation flag from `id`.
pub(crate) fn unbind_loan(id: LockId) {
    let mut s = state();
    if let State::Locked {
        id: current,
        loan_ok,
        ..
    } = &mut *s
        && *current == id
    {
        *loan_ok = None;
    }
}

/// Verify the watchdog and HID tap are available without activating a lock.
/// Used by Auto mode before opening an Armed grant so `Blocker::ArmedHold`
/// still reports early while preserving the 400 ms advance-warning lead.
pub(crate) fn prepare() -> bool {
    if DEBUG_FAIL.load(Ordering::Relaxed) {
        return false;
    }
    ensure_watchdog() && TAP.get_or_try(install).is_some()
}

pub(crate) fn held() -> usize {
    match &*state() {
        State::Locked { lock, .. } => lock.swallowed_events(),
        State::Idle => 0,
    }
}

fn wake_watchdog() {
    let _g = WATCHDOG_MU.lock();
    WATCHDOG_EPOCH.fetch_add(1, Ordering::Release);
    WATCHDOG_CV.notify_all();
}

fn snapshot_prelock() -> (u32, Modifiers) {
    let mut buttons = super::real_input::delivered_buttons_mask();
    for slot in 0..3u32 {
        if CGEventSource::button_state(
            CGEventSourceStateID::CombinedSessionState,
            CGMouseButton(slot),
        ) {
            buttons |= 1_u32 << slot;
        }
    }
    let mods = Modifiers::from_bits_truncate(
        CGEventSource::flags_state(CGEventSourceStateID::CombinedSessionState).0,
    );
    (buttons, mods)
}

fn snapshot_post_enable() -> (u32, Modifiers, Vec<u16>) {
    let (buttons, mods) = snapshot_prelock();
    let mut mod_keycodes = Vec::with_capacity(MODIFIER_KEYCODES.len());
    for kc in MODIFIER_KEYCODES {
        if CGEventSource::key_state(CGEventSourceStateID::CombinedSessionState, kc) {
            mod_keycodes.push(kc);
        }
    }
    (buttons, mods, mod_keycodes)
}

/// Start a hard input lock for a newly opened mode grant, atomically bound to
/// `expected_emergency_seq`.
pub(crate) fn start_grant_for_seq(
    mode: Mode,
    saved_pointer: Option<(f64, f64)>,
    expected_emergency_seq: u64,
) -> Result<LockId, AcquireError> {
    start_lock_inner(
        mode,
        false,
        MAX_LOCK_MS,
        saved_pointer,
        Some(expected_emergency_seq),
    )
}

/// Atomically reuse `existing` if still active under `expected_emergency_seq`,
/// or acquire a fresh lock bound to `expected_emergency_seq`. Never starts a
/// new lock if an emergency unlock advanced `EMERGENCY_SEQ`.
pub(crate) fn ensure_grant_lock(
    existing: Option<LockId>,
    mode: Mode,
    saved_pointer: Option<(f64, f64)>,
    expected_emergency_seq: u64,
) -> Result<LockId, AcquireError> {
    if let Some(id) = reuse_active_lock(existing, expected_emergency_seq)? {
        return Ok(id);
    }
    start_lock_inner(
        mode,
        false,
        MAX_LOCK_MS,
        saved_pointer,
        Some(expected_emergency_seq),
    )
}

pub(crate) fn start_borrow(mode: Mode) -> Option<LockId> {
    start_lock_inner(mode, true, MAX_LOCK_MS, None, None).ok()
}

fn reuse_active_lock(
    existing: Option<LockId>,
    expected_emergency_seq: u64,
) -> Result<Option<LockId>, AcquireError> {
    let s = state();
    if emergency_seq() != expected_emergency_seq {
        return Err(AcquireError::EmergencyStopped);
    }
    if let Some(id) = existing
        && matches!(&*s, State::Locked { id: current, .. } if *current == id)
        && is_lock_active(id)
    {
        return Ok(Some(id));
    }
    Ok(None)
}

fn ensure_watchdog() -> bool {
    ensure_watchdog_with(&WATCHDOG_RUNNING, &WATCHDOG_INIT, || {
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let spawned = std::thread::Builder::new()
            .name("armed-hold-watchdog".into())
            .spawn(move || {
                ready_tx.send(()).ok();
                watchdog_loop();
            });
        match spawned {
            Ok(_) => ready_rx.recv_timeout(Duration::from_secs(1)).is_ok(),
            Err(why) => {
                tracing::warn!("input lock: could not start watchdog thread: {why}");
                false
            }
        }
    })
}

fn ensure_watchdog_with(
    running: &AtomicBool,
    init_lock: &Mutex<()>,
    spawn_and_verify: impl FnOnce() -> bool,
) -> bool {
    if running.load(Ordering::Acquire) {
        return true;
    }
    let _guard = init_lock.lock();
    if running.load(Ordering::Acquire) {
        return true;
    }
    if spawn_and_verify() {
        running.store(true, Ordering::Release);
        true
    } else {
        tracing::warn!("input lock: dead-man watchdog is unavailable; refusing lock");
        false
    }
}

fn watchdog_loop() {
    loop {
        let epoch = WATCHDOG_EPOCH.load(Ordering::Acquire);
        let next_deadline = match &*state() {
            State::Locked { id, deadline, .. } => Some((*id, *deadline)),
            State::Idle => None,
        };
        let Some((id, deadline)) = next_deadline else {
            let mut g = WATCHDOG_MU.lock();
            if WATCHDOG_EPOCH.load(Ordering::Acquire) == epoch {
                WATCHDOG_CV.wait(&mut g);
            }
            continue;
        };
        if Instant::now() >= deadline {
            if unlock_matching(Some(id), true) {
                tracing::warn!(
                    "input lock: dead-man timeout ({MAX_LOCK_MS} ms) reached for lock {}; unlocking",
                    id.raw()
                );
                dispatch_timeout();
            }
            continue;
        }
        let mut g = WATCHDOG_MU.lock();
        if WATCHDOG_EPOCH.load(Ordering::Acquire) == epoch {
            WATCHDOG_CV.wait_until(&mut g, deadline);
        }
    }
}

pub(super) fn dispatch_timeout() {
    dispatch2::DispatchQueue::main()
        .exec_async(|| super::native::send(super::native::Native::LockTimedOut));
}

pub(super) fn dispatch_stop_chord() {
    dispatch2::DispatchQueue::main()
        .exec_async(|| super::native::send(super::native::Native::StopChord));
}

pub(super) fn dispatch_mods_changed() {
    dispatch2::DispatchQueue::main()
        .exec_async(|| super::native::send(super::native::Native::LockModsChanged));
}

fn start_lock_inner(
    mode: Mode,
    borrow: bool,
    max_lock_ms: u64,
    saved_pointer: Option<(f64, f64)>,
    expected_emergency_seq: Option<u64>,
) -> Result<LockId, AcquireError> {
    if expected_emergency_seq.is_some_and(|want| emergency_seq() != want) {
        return Err(AcquireError::EmergencyStopped);
    }
    if DEBUG_FAIL.load(Ordering::Relaxed) {
        return Err(AcquireError::Unavailable);
    }
    if !ensure_watchdog() {
        return Err(AcquireError::Unavailable);
    }
    let Some(tap) = TAP.get_or_try(install) else {
        return Err(AcquireError::Unavailable);
    };
    let (prelock_buttons, prelock_mods) = snapshot_prelock();
    start_lock_with(
        mode,
        max_lock_ms,
        saved_pointer,
        prelock_buttons,
        prelock_mods,
        expected_emergency_seq,
        || true,
        |id| super::real_input::start_hold(id.raw(), borrow),
        || sync_tap_enabled(&tap.0),
        snapshot_post_enable,
        || {
            let _ = sync_tap_enabled(&tap.0);
        },
    )
}

fn rollback_locked_id(id: LockId) -> bool {
    let mut s = state();
    if matches!(&*s, State::Locked { id: current, .. } if *current == id) {
        *s = State::Idle;
        ACTIVE_LOCK_ID.store(0, Ordering::SeqCst);
        LOCKED.store(false, Ordering::SeqCst);
        clear_held_stop_mods();
        super::activation_hold::set_slot(super::activation_hold::Slot::ArmedHold, false);
        true
    } else {
        false
    }
}

fn finish_post_enable(
    id: LockId,
    expected_emergency_seq: Option<u64>,
    live_buttons: u32,
    live_mods: Modifiers,
    live_mod_keycodes: &[u16],
    sync_tap_after_rollback: impl FnOnce(),
) -> Result<(), AcquireError> {
    let mut s = state();
    let seq_changed = expected_emergency_seq.is_some_and(|want| emergency_seq() != want);
    let active = matches!(&*s, State::Locked { id: current, .. } if *current == id);
    if !active || seq_changed {
        let rolled_back = if active {
            *s = State::Idle;
            ACTIVE_LOCK_ID.store(0, Ordering::SeqCst);
            LOCKED.store(false, Ordering::SeqCst);
            clear_held_stop_mods();
            super::activation_hold::set_slot(super::activation_hold::Slot::ArmedHold, false);
            true
        } else {
            false
        };
        drop(s);
        if rolled_back {
            wake_watchdog();
            super::real_input::drained(id.raw());
        }
        sync_tap_after_rollback();
        return Err(if seq_changed {
            AcquireError::EmergencyStopped
        } else {
            AcquireError::Unavailable
        });
    }
    if let State::Locked { lock, .. } = &mut *s {
        lock.union_post_enable(live_buttons, live_mods, live_mod_keycodes);
        update_held_stop_mods(lock.held_mods());
    }
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal seam separates watchdog check, seq binding, PointerTurn registration, pre-tap refresh, and tap IPC for deterministic tests"
)]
fn start_lock_with(
    mode: Mode,
    max_lock_ms: u64,
    saved_pointer: Option<(f64, f64)>,
    prelock_buttons: u32,
    prelock_mods: Modifiers,
    expected_emergency_seq: Option<u64>,
    watchdog_ready: impl FnOnce() -> bool,
    register_turn: impl FnOnce(LockId) -> bool,
    enable_tap: impl FnOnce() -> bool,
    post_enable_snapshot: impl FnOnce() -> (u32, Modifiers, Vec<u16>),
    sync_tap_after_rollback: impl FnOnce(),
) -> Result<LockId, AcquireError> {
    if expected_emergency_seq.is_some_and(|want| emergency_seq() != want) {
        return Err(AcquireError::EmergencyStopped);
    }
    if !watchdog_ready() {
        return Err(AcquireError::Unavailable);
    }
    let id = LockId(NEXT.fetch_add(1, Ordering::Relaxed));
    if !register_turn(id) {
        tracing::warn!(
            "input lock: PointerTurn refused hold {}; no grant",
            id.raw()
        );
        return Err(AcquireError::Unavailable);
    }
    let cap_ms = max_lock_ms.min(MAX_LOCK_MS);
    {
        let mut s = state();
        if expected_emergency_seq.is_some_and(|want| emergency_seq() != want) {
            drop(s);
            super::real_input::drained(id.raw());
            tracing::warn!("input lock: emergency unlock fired before acquire; refusing lock");
            return Err(AcquireError::EmergencyStopped);
        }
        if !matches!(*s, State::Idle) {
            drop(s);
            super::real_input::drained(id.raw());
            tracing::warn!("input lock: previous lock is still active; refusing new lock");
            return Err(AcquireError::Unavailable);
        }
        let started = Instant::now();
        let deadline = started + Duration::from_millis(cap_ms);
        super::activation_hold::set_slot(super::activation_hold::Slot::ArmedHold, true);
        HELD_STOP_MODS.store(
            prelock_mods.intersection(Modifiers::STOP_CHORD).bits(),
            Ordering::Release,
        );
        ACTIVE_LOCK_ID.store(id.raw(), Ordering::Release);
        LOCKED.store(true, Ordering::Release);
        *s = State::Locked {
            id,
            lock: InputLock::new(0, cap_ms, prelock_buttons, prelock_mods),
            started,
            deadline,
            saved_pointer,
            loan_ok: None,
        };
    }
    // Arm the dead-man watchdog BEFORE calling `enable_tap()` so even a slow
    // or stalled WindowServer IPC is bounded by `deadline`.
    wake_watchdog();
    // Enable and verify the tap outside `STATE` so WindowServer IPC never
    // blocks the tap callback thread.
    let enabled = enable_tap();
    let seq_changed = expected_emergency_seq.is_some_and(|want| emergency_seq() != want);
    if !enabled || !is_lock_active(id) || seq_changed {
        let rolled_back = rollback_locked_id(id);
        if rolled_back {
            wake_watchdog();
            sync_tap_after_rollback();
            super::real_input::drained(id.raw());
        } else if enabled {
            // Emergency unlock fired while `enable_tap` was in flight: make
            // sure the tap is synced back off now that `enable_tap` returned.
            sync_tap_after_rollback();
        }
        let err = if expected_emergency_seq.is_some_and(|want| emergency_seq() != want) {
            AcquireError::EmergencyStopped
        } else {
            AcquireError::Unavailable
        };
        tracing::warn!("input lock: the tap didn't turn on or lock expired during setup; no grant");
        return Err(err);
    }
    // Union hardware buttons/modifiers/keycodes held right after tap activation
    // so any press landing between the initial snapshot and tap enable still releases.
    let (live_buttons, live_mods, live_mod_keycodes) = post_enable_snapshot();
    finish_post_enable(
        id,
        expected_emergency_seq,
        live_buttons,
        live_mods,
        &live_mod_keycodes,
        sync_tap_after_rollback,
    )?;
    tracing::info!("input lock: on ({}, max {cap_ms} ms)", mode.as_str());
    Ok(id)
}

pub(super) fn unlock_matching(only_id: Option<LockId>, emergency: bool) -> bool {
    unlock_matching_with(
        only_id,
        emergency,
        super::real_input::force_associate_mouse,
        |emerg| {
            if let Some(tap) = TAP.get() {
                if emerg {
                    disable_tap_nonblocking(&tap.0);
                } else {
                    let _ = sync_tap_enabled(&tap.0);
                }
            }
        },
    )
}

fn unlock_matching_with(
    only_id: Option<LockId>,
    emergency: bool,
    reassociate_mouse: impl FnOnce(),
    sync_tap: impl FnOnce(bool),
) -> bool {
    let taken = {
        // Hold `POST_GATE` around lock invalidation (`POST_GATE` -> `STATE`)
        // so any worker inside `LoanGate::post` finishes strictly BEFORE
        // invalidation, and no worker can pass `valid()` or post afterward.
        let _post_gate = POST_GATE.lock();
        let mut s = state();
        match &*s {
            State::Locked { id, .. } if only_id.is_none_or(|want| *id == want) => {
                let prev = std::mem::replace(&mut *s, State::Idle);
                ACTIVE_LOCK_ID.store(0, Ordering::SeqCst);
                LOCKED.store(false, Ordering::SeqCst);
                if emergency {
                    EMERGENCY_SEQ.fetch_add(1, Ordering::SeqCst);
                    if let State::Locked {
                        loan_ok: Some(ref ok),
                        ..
                    } = prev
                    {
                        ok.store(false, Ordering::SeqCst);
                    }
                    super::ime::mark_emergency_stop();
                }
                clear_held_stop_mods();
                super::activation_hold::set_slot(super::activation_hold::Slot::ArmedHold, false);
                Some(prev)
            }
            _ => None,
        }
    };
    let Some(State::Locked {
        id, lock, started, ..
    }) = taken
    else {
        if only_id.is_none() {
            sync_tap(emergency);
        }
        return false;
    };
    if emergency {
        // Reassociate hardware mouse BEFORE touching TAP_CTRL so a stalled
        // enable_tap IPC can never delay pointer recovery.
        with_mouse_gate(reassociate_mouse);
    }
    wake_watchdog();
    super::real_input::drained(id.raw());
    super::real_input::clear_held_user_buttons();
    sync_tap(emergency);
    let events = lock.swallowed_events();
    let stats = Stats {
        events,
        key_downs: lock.swallowed_key_downs(),
        ms: crate::num::elapsed_ms(started),
    };
    if events == 0 {
        tracing::info!("input lock: off, nothing swallowed ({} ms)", stats.ms);
    } else {
        tracing::info!("input lock: off, discarded {stats:?}");
    }
    *LAST.lock() = Some(stats);
    true
}

#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(crate) fn test_start_lock(mode: Mode) -> LockId {
    let _ = unlock_matching(None, false);
    *state() = State::Idle;
    ACTIVE_LOCK_ID.store(0, Ordering::SeqCst);
    LOCKED.store(false, Ordering::SeqCst);
    start_lock_with(
        mode,
        MAX_LOCK_MS,
        None,
        0,
        Modifiers::empty(),
        None,
        || true,
        |_| true,
        || true,
        || (0, Modifiers::empty(), Vec::new()),
        || {},
    )
    .expect("test lock starts")
}

/// The user presses the Stop chord while the lock is on.
#[cfg(test)]
pub(crate) fn test_press_stop_chord() {
    use objc2_core_graphics::CGEventFlags;
    let chord = CGEvent::new_keyboard_event(None, 47, true).expect("a key event");
    CGEvent::set_flags(
        Some(&chord),
        CGEventFlags::MaskControl | CGEventFlags::MaskAlternate | CGEventFlags::MaskCommand,
    );
    assert!(tap::handle_seen(CGEventType::KeyDown, &chord));
    assert!(!locked());
}

#[cfg(test)]
pub(crate) fn test_emergency_unlock(id: LockId) -> bool {
    unlock_matching(Some(id), true)
}

#[cfg(test)]
pub(crate) fn test_ensure_lock_with(
    existing: Option<LockId>,
    expected_emergency_seq: u64,
    before_state: impl FnOnce(),
) -> Result<LockId, AcquireError> {
    if let Some(id) = reuse_active_lock(existing, expected_emergency_seq)? {
        return Ok(id);
    }
    start_lock_with(
        Mode::Auto,
        MAX_LOCK_MS,
        None,
        0,
        Modifiers::empty(),
        Some(expected_emergency_seq),
        || true,
        |_| {
            before_state();
            true
        },
        || true,
        || (0, Modifiers::empty(), Vec::new()),
        || {},
    )
}

pub(crate) fn unlock() {
    unlock_matching(None, false);
}

pub(crate) fn unlock_id(id: LockId) {
    unlock_matching(Some(id), false);
}

/// Unlock `id` and give the user their mouse back at once, though a loan or
/// a return may still run.
pub(crate) fn let_go(id: LockId) {
    unlock_id(id);
    with_mouse_gate(super::real_input::force_associate_mouse);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HoldBudget {
    Until(Instant),
    Ended,
}

pub(crate) fn hold_budget(id: LockId) -> HoldBudget {
    match &*state() {
        State::Locked {
            id: current,
            deadline,
            ..
        } if *current == id && Instant::now() < *deadline => HoldBudget::Until(*deadline),
        _ => HoldBudget::Ended,
    }
}

pub(crate) fn within_hold_budget(id: LockId, fallback_deadline: Instant) -> bool {
    let now = Instant::now();
    if now >= fallback_deadline {
        return false;
    }
    matches!(
        &*state(),
        State::Locked {
            id: current,
            deadline,
            ..
        } if *current == id && now < *deadline
    )
}

pub(crate) fn hold_active(id: LockId) -> bool {
    hold_active_with(id, || {
        TAP.get().is_some_and(|tap| CGEvent::tap_is_enabled(&tap.0))
    })
}

fn hold_active_with(id: LockId, tap_enabled: impl FnOnce() -> bool) -> bool {
    let active = matches!(
        &*state(),
        State::Locked {
            id: current,
            deadline,
            ..
        } if *current == id && Instant::now() < *deadline
    );
    active && tap_enabled()
}

/// Serialize `ime::STOP` writers against `post_while_armed`.
pub(crate) fn with_state_lock<R>(f: impl FnOnce() -> R) -> R {
    let _s = state();
    f()
}

pub(crate) fn post_while_armed(
    id: LockId,
    allow: impl FnOnce(bool) -> bool,
    post: impl FnOnce(),
) -> Result<(), bool> {
    post_while_armed_with(
        id,
        || TAP.get().is_some_and(|tap| CGEvent::tap_is_enabled(&tap.0)),
        allow,
        post,
    )
}

fn post_while_armed_with(
    id: LockId,
    tap_enabled: impl FnOnce() -> bool,
    allow: impl FnOnce(bool) -> bool,
    post: impl FnOnce(),
) -> Result<(), bool> {
    let tap_live = tap_enabled();
    let s = state();
    let active = tap_live
        && matches!(
            &*s,
            State::Locked {
                id: current,
                deadline,
                ..
            } if *current == id && Instant::now() < *deadline
        );
    if !allow(active) {
        return Err(active);
    }
    post();
    Ok(())
}
