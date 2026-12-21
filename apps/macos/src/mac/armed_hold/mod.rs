//! Hard input lock while Red Glow occupies the user's pointer or keyboard.
//!
//! Runs an active `HIDEventTap` on a dedicated thread paired with an
//! independent watchdog thread (`MAX_LOCK_MS`). No WindowServer IPC runs while
//! holding `STATE`, so main-thread stalls never time out the tap.

mod tap;

#[cfg(test)]
mod tests;

use self::tap::{TAP, install, seen};
use agent_screen_model::autonomy::Mode;
use agent_screen_model::input_lock::{InputLock, MAX_LOCK_MS, Modifiers};
use objc2_core_foundation::CFMachPort;
use objc2_core_graphics::{
    CGEvent, CGEventSource, CGEventSourceStateID, CGEventType, CGMouseButton,
};
use parking_lot::{Condvar, Mutex};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Identifies one active hard input lock for scoped unlock and liveness checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LockId(u64);

impl LockId {
    const fn raw(self) -> u64 {
        self.0
    }

    #[cfg(test)]
    pub(crate) const fn for_test(id: u64) -> Self {
        Self(id)
    }
}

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
/// Serializes `CGEvent::tap_enable` / `tap_is_enabled` IPC outside `STATE` so
/// concurrent unlock and relock calls can never leave the tap out of sync with
/// `LOCKED`. Leaf lock: never nests with `STATE`, `POST_GATE`, `MOUSE_GATE`,
/// or `real_input::TURN`.
static TAP_CTRL: Mutex<()> = Mutex::new(());
static TAP_SYNC_PENDING: AtomicBool = AtomicBool::new(false);
/// Serializes final authorization verification + `CGEvent::post` for real
/// mouse/gesture/direct posts against emergency unlock teardown. Leaf lock.
static POST_GATE: Mutex<()> = Mutex::new(());
/// Serializes `detach_mouse_if` (`MOUSE_GATE` -> `TURN`) against emergency
/// `force_associate_mouse` (no `TURN`), independent of `STATE` and `TAP_CTRL`.
static MOUSE_GATE: Mutex<()> = Mutex::new(());
static NEXT: AtomicU64 = AtomicU64::new(1);
static LOCKED: AtomicBool = AtomicBool::new(false);
static ACTIVE_LOCK_ID: AtomicU64 = AtomicU64::new(0);
static EMERGENCY_SEQ: AtomicU64 = AtomicU64::new(0);
static HELD_STOP_MODS: AtomicU64 = AtomicU64::new(0);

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

pub(crate) fn locked() -> bool {
    LOCKED.load(Ordering::Acquire)
}

/// Lock-free authorization handle tying a running Input Loan to both its
/// queue cancellation flag and its exact hard input lock generation (`LockId`).
#[derive(Clone, Copy)]
pub(crate) struct LoanGate<'a> {
    pub(crate) ok: &'a AtomicBool,
    pub(crate) lock_id: LockId,
}

impl LoanGate<'_> {
    pub(crate) fn valid(self) -> bool {
        self.ok.load(Ordering::SeqCst) && is_lock_active(self.lock_id)
    }

    /// Atomically verify authorization and post under `POST_GATE` so emergency
    /// unlock (`StopChord` / dead-man timeout) can never race between the
    /// final check and `CGEvent::post`.
    pub(crate) fn post(self, send: impl FnOnce()) -> bool {
        let _gate = POST_GATE.lock();
        if !self.valid() {
            return false;
        }
        send();
        true
    }
}

/// Serialize mouse detach and emergency mouse reassociation without touching
/// `STATE` or `TAP_CTRL`.
pub(in crate::mac) fn with_mouse_gate<R>(f: impl FnOnce() -> R) -> R {
    let _gate = MOUSE_GATE.lock();
    f()
}

/// Lock-free check that `id` is still the active hard input lock generation.
pub(crate) fn is_lock_active(id: LockId) -> bool {
    LOCKED.load(Ordering::Acquire) && ACTIVE_LOCK_ID.load(Ordering::Acquire) == id.raw()
}

/// Monotonic counter incremented synchronously on every emergency unlock.
pub(crate) fn emergency_seq() -> u64 {
    EMERGENCY_SEQ.load(Ordering::Acquire)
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

/// Modifier bits of `⌃⌥⌘.` currently held while locked, for Input Bar keycaps.
pub(crate) fn held_stop_mods() -> Modifiers {
    if !locked() {
        return Modifiers::empty();
    }
    Modifiers::from_bits_truncate(HELD_STOP_MODS.load(Ordering::Acquire))
}

pub(super) fn update_held_stop_mods(mods: Modifiers) {
    let bits = mods.intersection(Modifiers::STOP_CHORD).bits();
    if HELD_STOP_MODS.swap(bits, Ordering::AcqRel) != bits {
        dispatch_mods_changed();
    }
}

fn clear_held_stop_mods() {
    if HELD_STOP_MODS.swap(0, Ordering::AcqRel) != 0 {
        dispatch_mods_changed();
    }
}

fn wake_watchdog() {
    let _g = WATCHDOG_MU.lock();
    WATCHDOG_EPOCH.fetch_add(1, Ordering::Release);
    WATCHDOG_CV.notify_all();
}

/// Align the CoreGraphics tap's enabled state with `LOCKED` under `TAP_CTRL`.
/// Returns whether the tap is currently enabled.
pub(super) fn sync_tap_enabled(tap: &CFMachPort) -> bool {
    let _ctrl = TAP_CTRL.lock();
    let want = LOCKED.load(Ordering::Acquire);
    CGEvent::tap_enable(tap, want);
    if want {
        CGEvent::tap_is_enabled(tap)
    } else {
        false
    }
}

/// Best-effort non-blocking tap disable for emergency unlock: if another thread
/// is stalled inside `TAP_CTRL` (e.g., `enable_tap` WindowServer IPC), never
/// block emergency recovery; schedule at most one background sync instead.
fn disable_tap_nonblocking(tap: &CFMachPort) {
    if let Some(_ctrl) = TAP_CTRL.try_lock() {
        let want = LOCKED.load(Ordering::Acquire);
        CGEvent::tap_enable(tap, want);
        return;
    }
    if TAP_SYNC_PENDING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let spawned = std::thread::Builder::new()
            .name("armed-hold-tap-sync".into())
            .spawn(|| {
                TAP_SYNC_PENDING.store(false, Ordering::Release);
                if let Some(tap) = TAP.get() {
                    let _ = sync_tap_enabled(&tap.0);
                }
            });
        if spawned.is_err() {
            TAP_SYNC_PENDING.store(false, Ordering::Release);
        }
    }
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

pub(crate) fn start_grant(mode: Mode, saved_pointer: Option<(f64, f64)>) -> Option<LockId> {
    start_lock_inner(mode, false, MAX_LOCK_MS, saved_pointer)
}

pub(crate) fn start_loan_lock(saved_pointer: Option<(f64, f64)>) -> Option<LockId> {
    start_lock_inner(Mode::Ask, false, MAX_LOCK_MS, saved_pointer)
}

pub(crate) fn start_borrow(mode: Mode) -> Option<LockId> {
    start_lock_inner(mode, true, MAX_LOCK_MS, None)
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

fn dispatch_mods_changed() {
    dispatch2::DispatchQueue::main()
        .exec_async(|| super::native::send(super::native::Native::LockModsChanged));
}

fn start_lock_inner(
    mode: Mode,
    borrow: bool,
    max_lock_ms: u64,
    saved_pointer: Option<(f64, f64)>,
) -> Option<LockId> {
    if DEBUG_FAIL.load(Ordering::Relaxed) {
        return None;
    }
    if !ensure_watchdog() {
        return None;
    }
    let tap = TAP.get_or_try(install)?;
    let (prelock_buttons, prelock_mods) = snapshot_prelock();
    start_lock_with(
        mode,
        max_lock_ms,
        saved_pointer,
        prelock_buttons,
        prelock_mods,
        || true,
        |id| super::real_input::start_hold(id.raw(), borrow),
        || sync_tap_enabled(&tap.0),
        snapshot_prelock,
        || {
            let _ = sync_tap_enabled(&tap.0);
        },
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal seam separates watchdog check, PointerTurn registration, pre-tap refresh, and tap IPC for deterministic tests"
)]
fn start_lock_with(
    mode: Mode,
    max_lock_ms: u64,
    saved_pointer: Option<(f64, f64)>,
    prelock_buttons: u32,
    prelock_mods: Modifiers,
    watchdog_ready: impl FnOnce() -> bool,
    register_turn: impl FnOnce(LockId) -> bool,
    enable_tap: impl FnOnce() -> bool,
    post_enable_snapshot: impl FnOnce() -> (u32, Modifiers),
    sync_tap_after_rollback: impl FnOnce(),
) -> Option<LockId> {
    if !watchdog_ready() {
        return None;
    }
    let id = LockId(NEXT.fetch_add(1, Ordering::Relaxed));
    if !register_turn(id) {
        tracing::warn!(
            "input lock: PointerTurn refused hold {}; no grant",
            id.raw()
        );
        return None;
    }
    let cap_ms = max_lock_ms.min(MAX_LOCK_MS);
    {
        let mut s = state();
        if !matches!(*s, State::Idle) {
            drop(s);
            super::real_input::drained(id.raw());
            tracing::warn!("input lock: previous lock is still active; refusing new lock");
            return None;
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
    if !enabled || !is_lock_active(id) {
        let rolled_back = {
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
        };
        if rolled_back {
            wake_watchdog();
            sync_tap_after_rollback();
            super::real_input::drained(id.raw());
        } else if enabled {
            // Emergency unlock fired while `enable_tap` was in flight: make
            // sure the tap is synced back off now that `enable_tap` returned.
            sync_tap_after_rollback();
        }
        tracing::warn!("input lock: the tap didn't turn on or lock expired during setup; no grant");
        return None;
    }
    // Union hardware buttons/modifiers held right after tap activation so any
    // press landing between the initial snapshot and tap enable still releases.
    let (live_buttons, live_mods) = post_enable_snapshot();
    {
        let mut s = state();
        let State::Locked {
            id: current, lock, ..
        } = &mut *s
        else {
            drop(s);
            sync_tap_after_rollback();
            return None;
        };
        if *current != id {
            drop(s);
            sync_tap_after_rollback();
            return None;
        }
        lock.union_post_enable(live_buttons, live_mods);
        update_held_stop_mods(lock.held_mods());
    }
    tracing::info!("input lock: on ({}, max {cap_ms} ms)", mode.as_str());
    Some(id)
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
        // Barrier against in-flight real_input event posts: once this returns,
        // no worker can observe valid auth and post a new mouse/gesture event.
        {
            let _post = POST_GATE.lock();
        }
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
        || true,
        |_| true,
        || true,
        || (0, Modifiers::empty()),
        || {},
    )
    .expect("test lock starts")
}

#[cfg(test)]
pub(crate) fn test_emergency_unlock(id: LockId) -> bool {
    unlock_matching(Some(id), true)
}

pub(crate) fn unlock() {
    unlock_matching(None, false);
}

pub(crate) fn unlock_id(id: LockId) {
    unlock_matching(Some(id), false);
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
