//! The armed hold of a grant the Autonomy Mode opened (ADR 0025; the rules
//! are `agent_screen_model::key_hold::Armed`). An active tap at the HID
//! level, enabled from the grant's start until the pointer, front app and
//! focused window are back. It holds nothing while nothing of the user's
//! arrives. Their first key, modifier change or press is held, and ends
//! the grant in Auto; once the user's window is confirmed key again, what
//! it held goes out in order, a press at the pointer's saved position.
//! Where that window can't be confirmed key, the key downs are dropped:
//! losing what the user typed beats sending it to an agent's window.
//!
//! Agent Screen's own events carry `real_input::TAG`, `key_hold`'s tag or
//! this module's, and pass. Grants the user opened with Allow keep the
//! listen-only observer and no hold.

use agent_screen_model::autonomy::{Mode, stop_chord};
use agent_screen_model::key_hold::{Armed, ArmedEvent, ArmedVerdict, Kind, sent_on_discard};
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, CGPoint, kCFRunLoopCommonModes};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};
use std::ptr::NonNull;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Marks the user's events this module sends on: "ASAH".
pub const TAG: i64 = 0x4153_4148;

struct Held(CFRetained<CGEvent>);
// A CGEvent is a CF object, used from one thread at a time here.
unsafe impl Send for Held {}

/// One event queued in `State::Armed` or `State::Draining`.
///
/// `post_expiry_live` is `true` ONLY for fresh live events arriving after
/// `MAX_HOLD_MS` expiry while an in-flight post or buffered release/modifier
/// is still draining: unlike stale pre-expiry presses (which are discarded on
/// expiry), these live events replay immediately after the buffered releases
/// in FIFO order with their original live coordinates so neither clicks nor
/// keystrokes disappear behind a draining release.
struct Queued {
    kind: Kind,
    event: Held,
    post_expiry_live: bool,
}

impl Queued {
    fn pre_expiry(kind: Kind, event: Held) -> Self {
        Self {
            kind,
            event,
            post_expiry_live: false,
        }
    }

    fn post_expiry(kind: Kind, event: Held) -> Self {
        Self {
            kind,
            event,
            post_expiry_live: true,
        }
    }
}

enum State {
    Idle,
    /// `finish` is sending on what was held: the user's new input queues
    /// behind it, so nothing overtakes a held event and no release passes
    /// before its press. Carries its own `id`, fixed absolute `deadline`
    /// (`MAX_HOLD_MS` from the first held event), and `expired` flag set by
    /// the watchdog when disabling the tap at the limit (without posting
    /// concurrently out of order).
    Draining {
        id: u64,
        /// True when armed for Keyboard Borrow (where the agent window took
        /// keyboard focus, so expired key downs must always be dropped rather
        /// than relying on cached focus confirmation).
        borrow: bool,
        deadline: Instant,
        expired: bool,
        /// Sticky flag set the moment macOS disables the tap during draining
        /// (even if re-enable succeeds): live releases may already have passed
        /// through while the tap was off, so no buffered press/drag (including
        /// `post_expiry_live` presses already in a local drain batch) may
        /// replay after a tap disable.
        tap_broken: bool,
        /// Number of buffered releases/modifiers (`MouseUp`, `KeyUp`,
        /// `Modifiers`) AND post-expiry live events still waiting to be posted
        /// (in either the drain thread's local batch or `held`); keeps the tap
        /// enabled and preserves FIFO order until every tail item posts.
        pending_tail: usize,
        held: Vec<Queued>,
    },
    Armed {
        id: u64,
        mode: Mode,
        borrow: bool,
        armed: Armed,
        started: Instant,
        /// Fixed absolute `MAX_HOLD_MS` deadline captured when the first event
        /// is held, so thread-spawn delay never extends the 3 s hold limit.
        deadline: Option<Instant>,
        held: Vec<Queued>,
        /// Set immediately if macOS disables the tap and re-enabling fails.
        tap_failed: bool,
        /// Sticky flag set the moment macOS disables the tap while `Armed`
        /// (even if re-enable succeeds): live releases may already have passed
        /// through during the outage, so the eventual drain must start with
        /// `tap_broken = true` and discard held presses/drags.
        tap_broken: bool,
    },
}

static STATE: Mutex<State> = Mutex::new(State::Idle);
static NEXT: AtomicU64 = AtomicU64::new(1);
static TURN_WAIT: AtomicBool = AtomicBool::new(false);

/// While it lives, a loan waits for an App Turn (ADR 0030) with the
/// user's mouse attached: in YOLO their moves and scrolls pass, so they
/// count as a touch, instead of being dropped.
pub struct TurnWait(());

impl Drop for TurnWait {
    fn drop(&mut self) {
        TURN_WAIT.store(false, Ordering::SeqCst);
    }
}

/// Mark a loan waiting for an App Turn until the guard drops.
pub fn turn_wait() -> TurnWait {
    TURN_WAIT.store(true, Ordering::SeqCst);
    TurnWait(())
}

/// What the last hold did, for `debugAutonomy`.
#[derive(Clone, Copy, Debug)]
pub struct Stats {
    pub events: usize,
    pub key_downs: usize,
    /// From the first held event to the release.
    pub ms: u64,
    pub sent: bool,
    pub discarded: usize,
}

static LAST: Mutex<Option<Stats>> = Mutex::new(None);

pub fn last() -> Option<Stats> {
    *LAST.lock().unwrap_or_else(|e| e.into_inner())
}

struct Tap(CFRetained<CFMachPort>);
// A mach port is a kernel object; enabling a tap works from any thread.
unsafe impl Send for Tap {}
unsafe impl Sync for Tap {}
/// Made at the first hold that can make it: a refused tap is tried again
/// at the next hold (#342).
static TAP: crate::try_once::TryOnce<Tap> = crate::try_once::TryOnce::new();

/// `debugAutonomy holdFails`, the e2e instance only: `start` fails as if
/// the tap couldn't be made.
static DEBUG_FAIL: AtomicBool = AtomicBool::new(false);

pub fn debug_fail(on: bool) {
    DEBUG_FAIL.store(on, Ordering::Relaxed);
}

pub fn debug_failing() -> bool {
    DEBUG_FAIL.load(Ordering::Relaxed)
}

/// `debugAutonomy injectKey`, the e2e instance only: hand the armed hold a
/// press and release of `keycode` as its tap would see the user's, with
/// nothing posted to the system. True when the hold kept the press; a key
/// it didn't keep goes nowhere.
pub fn debug_key(keycode: u16) -> bool {
    if !armed() {
        return false;
    }
    let mut kept = false;
    for (down, kind) in [(true, CGEventType::KeyDown), (false, CGEventType::KeyUp)] {
        let Some(event) = CGEvent::new_keyboard_event(None, keycode, down) else {
            return kept;
        };
        // SAFETY: `seen` reads the event and keeps a copy of what it holds;
        // the proxy and context are unused.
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

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Arm the hold for a grant `mode` opened. False when the tap can't be
/// installed: a mode then opens no grant, as nothing would hold the
/// user's keys.
pub fn start(mode: Mode) -> bool {
    start_id(mode).is_some()
}

/// Arm the hold and return its unique id, or None when the tap can't be
/// installed or enabled, or while a previous hold is still armed or draining.
pub fn start_id(mode: Mode) -> Option<u64> {
    start_id_inner(mode, false)
}

/// As `start_id`, for Keyboard Borrow (where the agent's window temporarily
/// takes keyboard focus so an expired unconfirmed hold must never pass
/// `KeyDown` straight through to the agent window).
pub fn start_borrow_id(mode: Mode) -> Option<u64> {
    start_id_inner(mode, true)
}

fn start_id_inner(mode: Mode, borrow: bool) -> Option<u64> {
    if DEBUG_FAIL.load(Ordering::Relaxed) {
        return None;
    }
    let tap = TAP.get_or_try(install)?;
    start_id_with(
        mode,
        borrow,
        || {
            CGEvent::tap_enable(&tap.0, true);
            CGEvent::tap_is_enabled(&tap.0)
        },
        || CGEvent::tap_enable(&tap.0, false),
    )
}

fn start_id_with(
    mode: Mode,
    borrow: bool,
    enable_and_check: impl FnOnce() -> bool,
    disable: impl FnOnce(),
) -> Option<u64> {
    let mut s = state();
    if !matches!(*s, State::Idle) {
        drop(s);
        log::warn!("armed hold: previous hold is still armed or draining; refusing new grant");
        return None;
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    *s = State::Armed {
        id,
        mode,
        borrow,
        armed: Armed::new(),
        started: Instant::now(),
        deadline: None,
        held: Vec::new(),
        tap_failed: false,
        tap_broken: false,
    };
    // A tap macOS disabled, as after a timeout, may not come back on: then
    // nothing holds the user's keys, and the mode opens no grant (#342).
    // Checking under `STATE` keeps `hold_active` and `seen` from observing a
    // half-armed hold or racing with tap enable/disable.
    if !enable_and_check() {
        *s = State::Idle;
        disable();
        drop(s);
        log::warn!("armed hold: the tap didn't turn on; no grant");
        return None;
    }
    drop(s);
    log::info!("armed hold: on ({})", mode.as_str());
    Some(id)
}

/// Lifecycle budget of hold `id`, distinguishing an active unheld hold from
/// a timed hold and from one that already expired, failed its tap, or returned
/// to `Idle` (where hand-back must NOT invent a fresh focus-restore budget).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldBudget {
    Unheld,
    Until(Instant),
    Ended,
}

/// Inspect hold `id`'s active hand-back budget under `STATE`.
pub fn hold_budget(id: u64) -> HoldBudget {
    match &*state() {
        State::Armed {
            id: current,
            deadline: None,
            tap_failed: false,
            ..
        } if *current == id => HoldBudget::Unheld,
        State::Armed {
            id: current,
            deadline: Some(dl),
            tap_failed: false,
            ..
        } if *current == id => {
            if Instant::now() < *dl {
                HoldBudget::Until(*dl)
            } else {
                HoldBudget::Ended
            }
        }
        State::Draining {
            id: current,
            deadline,
            expired: false,
            ..
        } if *current == id => {
            if Instant::now() < *deadline {
                HoldBudget::Until(*deadline)
            } else {
                HoldBudget::Ended
            }
        }
        _ => HoldBudget::Ended,
    }
}

/// Whether hold `id` is still allowed to execute focus-restoration writes
/// before `fallback_deadline`. Samples `Instant::now()` INSIDE the `STATE`
/// lock so lock contention can never let an expired hold pass on a stale clock
/// sample. Returns `false` immediately once the hold expires, suffers a tap
/// failure, or returns to `Idle`.
pub fn within_hold_budget(id: u64, fallback_deadline: Instant) -> bool {
    let s = state();
    let now = Instant::now();
    if now >= fallback_deadline {
        return false;
    }
    match &*s {
        State::Armed {
            id: current,
            deadline: None,
            tap_failed: false,
            ..
        } if *current == id => true,
        State::Armed {
            id: current,
            deadline: Some(dl),
            tap_failed: false,
            ..
        }
        | State::Draining {
            id: current,
            deadline: dl,
            expired: false,
            ..
        } if *current == id => now < *dl,
        _ => false,
    }
}

/// Whether hold `id` is still armed, has not suffered a tap-reenable
/// failure, and its CGEventTap is still enabled. Returns false if the hard
/// timeout (`limit_later`) already released the hold or if the tap died.
pub fn hold_active(id: u64) -> bool {
    hold_active_with(id, || {
        TAP.get().is_some_and(|tap| CGEvent::tap_is_enabled(&tap.0))
    })
}

fn hold_active_with(id: u64, tap_enabled: impl FnOnce() -> bool) -> bool {
    // Keep `STATE` locked across the tap health check so `finish_id` cannot
    // transition the hold into `State::Draining` (where the tap stays enabled)
    // between checking `State::Armed` and reading `tap_enabled()`.
    let s = state();
    matches!(
        &*s,
        State::Armed {
            id: current,
            tap_failed: false,
            tap_broken: false,
            ..
        } if *current == id
    ) && tap_enabled()
}

/// Run `f` while holding `armed_hold::STATE` so `ime::STOP` writers serialize
/// atomically against `post_while_armed` / `Mac::try_post_key_down` key-down
/// authorization and `CGEvent::post`.
pub fn with_state_lock<R>(f: impl FnOnce() -> R) -> R {
    let _s = state();
    f()
}

/// Atomically inspect `(hold_active, grace_over, holding)` for hold `id` under
/// ONE `STATE` lock so `hold_lost` and `grace_over` can never diverge across
/// watchdog expiry. Never fabricates `grace_over == true` when the tap fails
/// or the hold ends with zero user events (which would misreport `HoldLost` as
/// `UserTouched` in YOLO).
pub fn hold_status(id: u64) -> (bool, bool, bool) {
    hold_status_with(id, || {
        TAP.get().is_some_and(|tap| CGEvent::tap_is_enabled(&tap.0))
    })
}

fn hold_status_with(id: u64, tap_enabled: impl FnOnce() -> bool) -> (bool, bool, bool) {
    let s = state();
    match &*s {
        State::Armed {
            id: current,
            mode,
            armed,
            started,
            tap_failed,
            tap_broken,
            ..
        } if *current == id => {
            let active = !*tap_failed && !*tap_broken && tap_enabled();
            let grace = armed
                .deadline(*mode)
                .is_some_and(|deadline| millis(*started) >= deadline);
            let is_holding = armed.first().is_some();
            (active, grace, is_holding)
        }
        _ => (false, false, false),
    }
}

/// Atomically inspect `(hold_active, grace_over, holding)` for hold `id` under
/// `STATE`, invoke `allow`, and run `post` while STILL holding `STATE` so hold
/// teardown (`finish_id`, watchdog expiry, or tap failure) cannot win the gap
/// between hold authorization and posting a Keyboard Borrow key-down event.
pub fn post_while_armed(
    id: u64,
    allow: impl FnOnce(bool, bool, bool) -> bool,
    post: impl FnOnce(),
) -> Result<(), (bool, bool, bool)> {
    post_while_armed_with(
        id,
        || TAP.get().is_some_and(|tap| CGEvent::tap_is_enabled(&tap.0)),
        allow,
        post,
    )
}

fn post_while_armed_with(
    id: u64,
    tap_enabled: impl FnOnce() -> bool,
    allow: impl FnOnce(bool, bool, bool) -> bool,
    post: impl FnOnce(),
) -> Result<(), (bool, bool, bool)> {
    let s = state();
    let status = match &*s {
        State::Armed {
            id: current,
            mode,
            armed,
            started,
            tap_failed,
            tap_broken,
            ..
        } if *current == id => {
            let active = !*tap_failed && !*tap_broken && tap_enabled();
            let grace = armed
                .deadline(*mode)
                .is_some_and(|deadline| millis(*started) >= deadline);
            let is_holding = armed.first().is_some();
            (active, grace, is_holding)
        }
        _ => (false, false, false),
    };
    if !allow(status.0, status.1, status.2) {
        return Err(status);
    }
    post();
    Ok(())
}

/// Whether a hold is armed.
pub fn armed() -> bool {
    matches!(*state(), State::Armed { .. })
}

/// Whether it holds anything: no new loan starts then.
pub fn holding() -> bool {
    matches!(&*state(), State::Armed { armed, .. } if armed.first().is_some())
}

/// In YOLO, whether `HELD_GRACE_MS` passed since the first held event; in
/// Auto, whether anything is held.
pub fn grace_over() -> bool {
    match &*state() {
        State::Armed {
            armed,
            mode,
            started,
            ..
        } => armed
            .deadline(*mode)
            .is_some_and(|deadline| millis(*started) >= deadline),
        _ => false,
    }
}

/// How many events it holds.
pub fn held() -> usize {
    match &*state() {
        State::Armed { held, .. } => held.len(),
        _ => 0,
    }
}

/// Atomically disarm the tap if no user events have been held yet.
/// Returns `true` when the tap is now idle with zero held events, or `false`
/// when at least one user event is held (leaving the tap armed so later
/// events queue behind it until `finish` replays them after focus is
/// restored).
pub fn disarm_if_empty() -> bool {
    let mut s = state();
    match &*s {
        State::Idle => {
            if let Some(tap) = TAP.get() {
                CGEvent::tap_enable(&tap.0, false);
            }
            true
        }
        State::Armed { held, .. } if held.is_empty() => {
            *s = State::Idle;
            if let Some(tap) = TAP.get() {
                CGEvent::tap_enable(&tap.0, false);
            }
            super::real_input::clear_held_user_buttons();
            log::info!("armed hold: off, nothing held");
            true
        }
        State::Armed { .. } | State::Draining { .. } => false,
    }
}

fn tap_still_enabled() -> bool {
    TAP.get().is_none_or(|tap| CGEvent::tap_is_enabled(&tap.0))
}

fn post_to_session(event: &CGEvent) {
    CGEvent::post(CGEventTapLocation::SessionEventTap, Some(event));
}

/// The pointer, front app and focused window are back: send what the hold
/// kept, in order, and let go. `pointer` is where a held press goes out;
/// `confirmed`, whether the user's window is key again, without which the
/// key downs are dropped. Blocks only to post.
pub fn finish(pointer: Option<(f64, f64)>, confirmed: bool) {
    finish_matching_with_hooks(
        None,
        pointer,
        confirmed,
        None,
        |_| Instant::now(),
        tap_still_enabled,
        post_to_session,
        |_| {},
    );
}

/// As `finish`, but only ends hold `id` (a no-op if `id` was already
/// released by its hard timeout or tap failure).
pub fn finish_id(id: u64, pointer: Option<(f64, f64)>, confirmed: bool) {
    finish_matching_with_hooks(
        Some(id),
        pointer,
        confirmed,
        None,
        |_| Instant::now(),
        tap_still_enabled,
        post_to_session,
        |_| {},
    );
}

/// As `finish_id` for Keyboard Borrow hand-back: re-runs `allow_key_down`
/// right before every replayed `KeyDown` (including events queued while
/// draining), passing the absolute `Instant` deadline at `MAX_HOLD_MS` so
/// worker setup + AX query cannot keep the input tap draining past the 3 s
/// hold limit. Also drops any `KeyDown` after a replayed `MouseDown` (whose
/// async click routing could change focus before the key lands). Ordinary
/// Input Grants call `finish` and retain full in-order replay.
pub fn finish_id_checked(
    id: u64,
    pointer: Option<(f64, f64)>,
    confirmed: bool,
    mut allow_key_down: impl FnMut(Instant) -> bool,
) -> bool {
    finish_matching_with_hooks(
        Some(id),
        pointer,
        confirmed,
        Some(&mut allow_key_down),
        |_| Instant::now(),
        tap_still_enabled,
        post_to_session,
        |_| {},
    )
    .confirmed
}

#[cfg(test)]
fn finish_with(pointer: Option<(f64, f64)>, confirmed: bool, post: impl FnMut(&CGEvent)) {
    finish_matching(None, pointer, confirmed, None, post);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FinishOutcome {
    took_armed: bool,
    confirmed: bool,
}

#[cfg(test)]
fn finish_matching(
    only_id: Option<u64>,
    pointer: Option<(f64, f64)>,
    confirmed: bool,
    allow_key_down: Option<&mut dyn FnMut(Instant) -> bool>,
    post: impl FnMut(&CGEvent),
) -> bool {
    finish_matching_with_clock(
        only_id,
        pointer,
        confirmed,
        allow_key_down,
        |_| Instant::now(),
        post,
    )
    .confirmed
}

#[cfg(test)]
fn finish_matching_with_clock(
    only_id: Option<u64>,
    pointer: Option<(f64, f64)>,
    confirmed: bool,
    allow_key_down: Option<&mut dyn FnMut(Instant) -> bool>,
    now_instant: impl FnMut(Instant) -> Instant,
    post: impl FnMut(&CGEvent),
) -> FinishOutcome {
    finish_matching_with_hooks(
        only_id,
        pointer,
        confirmed,
        allow_key_down,
        now_instant,
        || true,
        |_| {
            // Prove production's `post_to_session` always runs with `STATE` held.
            assert!(
                STATE.try_lock().is_err(),
                "post_locked must run while STATE is locked"
            );
        },
        post,
    )
}

#[allow(clippy::too_many_arguments)]
fn finish_matching_with_hooks(
    only_id: Option<u64>,
    pointer: Option<(f64, f64)>,
    confirmed: bool,
    mut allow_key_down: Option<&mut dyn FnMut(Instant) -> bool>,
    mut now_instant: impl FnMut(Instant) -> Instant,
    mut tap_enabled: impl FnMut() -> bool,
    mut post_locked: impl FnMut(&CGEvent),
    mut after_post: impl FnMut(&CGEvent),
) -> FinishOutcome {
    let (taken, now_ms, drain_deadline) = {
        let mut s = state();
        match &*s {
            State::Armed {
                id,
                borrow,
                armed,
                started,
                deadline,
                tap_failed,
                tap_broken: armed_tap_broken,
                held,
                ..
            } if only_id.is_none_or(|want| *id == want) => {
                let drain_id = *id;
                let borrow = *borrow;
                let now_inst = now_instant(*started);
                let now_ms = now_inst.saturating_duration_since(*started).as_millis() as u64;
                let deadline_ms = armed
                    .first()
                    .unwrap_or(now_ms)
                    .saturating_add(agent_screen_model::key_hold::MAX_HOLD_MS);
                let drain_deadline =
                    deadline.unwrap_or_else(|| *started + Duration::from_millis(deadline_ms));
                let pending_tail = held
                    .iter()
                    .filter(|q| is_release(q.kind) || q.post_expiry_live)
                    .count();
                let tap_broken = *tap_failed || *armed_tap_broken;
                let already_expired = tap_broken || now_inst >= drain_deadline;
                if already_expired
                    && pending_tail == 0
                    && let Some(tap) = TAP.get()
                {
                    CGEvent::tap_enable(&tap.0, false);
                }
                let taken = std::mem::replace(
                    &mut *s,
                    State::Draining {
                        id: drain_id,
                        borrow,
                        deadline: drain_deadline,
                        expired: already_expired,
                        tap_broken,
                        pending_tail,
                        held: Vec::new(),
                    },
                );
                (taken, now_ms, drain_deadline)
            }
            State::Armed { .. } => {
                return FinishOutcome {
                    took_armed: false,
                    confirmed,
                };
            }
            // Another finish is draining: it lets go.
            State::Draining { .. } => {
                return FinishOutcome {
                    took_armed: false,
                    confirmed,
                };
            }
            State::Idle => {
                if only_id.is_none()
                    && let Some(tap) = TAP.get()
                {
                    CGEvent::tap_enable(&tap.0, false);
                }
                return FinishOutcome {
                    took_armed: false,
                    confirmed,
                };
            }
        }
    };
    let State::Armed {
        id: drain_id,
        armed,
        started,
        held,
        ..
    } = taken
    else {
        return FinishOutcome {
            took_armed: false,
            confirmed,
        };
    };
    let mut key_downs = held.iter().filter(|q| q.kind == Kind::KeyDown).count();
    let mut events = held.len();
    let mut still_confirmed = confirmed;
    let mut saw_mouse_down = false;
    let mut clock = || now_instant(started);
    let mut discarded = send_with(
        drain_id,
        &held,
        pointer,
        &mut still_confirmed,
        &mut saw_mouse_down,
        drain_deadline,
        &mut clock,
        &mut allow_key_down,
        &mut tap_enabled,
        &mut post_locked,
        &mut after_post,
    );
    // What the user did meanwhile goes out after, in order. The tap goes
    // off under the same lock that finds OUR drain's queue empty; never clear
    // or disable a different hold's state.
    loop {
        let more = {
            let mut s = state();
            match &mut *s {
                State::Draining {
                    id, expired, held, ..
                } if *id == drain_id && !held.is_empty() => {
                    if *expired {
                        still_confirmed = false;
                    }
                    std::mem::take(held)
                }
                State::Draining { id, .. } if *id == drain_id => {
                    *s = State::Idle;
                    if let Some(tap) = TAP.get() {
                        CGEvent::tap_enable(&tap.0, false);
                    }
                    super::real_input::clear_held_user_buttons();
                    break;
                }
                _ => break,
            }
        };
        events += more.len();
        key_downs += more.iter().filter(|q| q.kind == Kind::KeyDown).count();
        discarded += send_with(
            drain_id,
            &more,
            pointer,
            &mut still_confirmed,
            &mut saw_mouse_down,
            drain_deadline,
            &mut clock,
            &mut allow_key_down,
            &mut tap_enabled,
            &mut post_locked,
            &mut after_post,
        );
    }
    let stats = Stats {
        events,
        key_downs,
        ms: armed
            .first()
            .map_or(0, |first| now_ms.saturating_sub(first)),
        sent: still_confirmed,
        discarded,
    };
    if events == 0 {
        log::info!("armed hold: off, nothing held");
    } else if still_confirmed {
        log::info!("armed hold: off, sent on {stats:?}");
    } else {
        log::warn!(
            "armed hold: off; the user's window couldn't be confirmed key, so the held key downs were dropped rather than sent to the agent's window: {stats:?}"
        );
    }
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some(stats);
    FinishOutcome {
        took_armed: true,
        confirmed: still_confirmed,
    }
}

fn draining_expired(drain_id: u64) -> bool {
    matches!(
        &*state(),
        State::Draining {
            id,
            expired: true,
            ..
        } if *id == drain_id
    )
}

fn is_release(kind: Kind) -> bool {
    matches!(kind, Kind::MouseUp | Kind::KeyUp | Kind::Modifiers)
}

/// Remove all non-release entries (both pre-expiry presses/drags and
/// `post_expiry_live` presses/drags) from `queued`, decrementing
/// `pending_tail` for every dropped `post_expiry_live` non-release entry so
/// stale counts never keep swallowing fresh user input after the last release
/// drains.
fn prune_non_releases(queued: &mut Vec<Queued>, pending_tail: &mut usize) {
    let mut dropped_tail = 0usize;
    queued.retain(|q| {
        if is_release(q.kind) {
            true
        } else {
            if q.post_expiry_live {
                dropped_tail += 1;
            }
            false
        }
    });
    *pending_tail = pending_tail.saturating_sub(dropped_tail);
}

/// Send on `held` in order, tagged so the tap lets it pass.
///
/// Uses the single fixed `drain_deadline` clock for both Keyboard Borrow
/// (`allow_key_down.is_some()`) and ordinary Auto/YOLO Input Grants (`None`):
/// every pre-expiry `KeyDown`, `MouseDown`, and `MouseDragged` atomically
/// acquires `STATE`, samples `now()` and `tap_enabled()` INSIDE the lock,
/// verifies `!expired && now() < drain_deadline && tap_enabled()`, and calls
/// `post_locked(event)` while STILL holding `STATE` so tap disable, watchdog
/// expiry, or live input can never interleave between authorization and
/// posting to `SessionEventTap`. Buffered releases/modifiers (`MouseUp`,
/// `KeyUp`, `Modifiers`) and post-expiry live events keep `pending_tail > 0`
/// until posted so live events preserve FIFO order without disappearing or
/// overtaking a queued release.
#[allow(clippy::too_many_arguments)]
fn send_with(
    drain_id: u64,
    held: &[Queued],
    pointer: Option<(f64, f64)>,
    still_confirmed: &mut bool,
    saw_mouse_down: &mut bool,
    drain_deadline: Instant,
    now: &mut impl FnMut() -> Instant,
    allow_key_down: &mut Option<&mut dyn FnMut(Instant) -> bool>,
    tap_enabled: &mut impl FnMut() -> bool,
    post_locked: &mut impl FnMut(&CGEvent),
    after_post: &mut impl FnMut(&CGEvent),
) -> usize {
    let mut discarded = 0;
    for Queued {
        kind,
        event: Held(event),
        post_expiry_live,
    } in held
    {
        // Only relocate pre-expiry mouse events to the saved pointer; fresh
        // post-expiry live mouse events keep their real live cursor coordinates.
        if !*post_expiry_live
            && matches!(kind, Kind::MouseDown | Kind::MouseUp | Kind::MouseDragged)
            && let Some((x, y)) = pointer
        {
            CGEvent::set_location(Some(event), CGPoint::new(x, y));
        }
        CGEvent::set_integer_value_field(Some(event), CGEventField::EventSourceUserData, TAG);

        let posted = if *post_expiry_live {
            let mut s = state();
            if let State::Draining {
                id,
                borrow,
                expired,
                tap_broken,
                pending_tail,
                held: queued,
                ..
            } = &mut *s
                && *id == drain_id
            {
                // Once a Keyboard Borrow hold expires, we cannot run per-key
                // AX focus verification past `MAX_HOLD_MS`; drop post-expiry
                // `KeyDown` unconditionally instead of trusting stale cached
                // focus confirmation. Non-borrow Input Grants keep full FIFO
                // replay for both keys and clicks ONLY while the tap has never
                // been disabled during this drain (if the tap disabled even
                // transiently, live releases may already have passed through
                // macOS, so discard non-release presses/drags).
                let tap_ok = is_release(*kind) || (!*tap_broken && tap_enabled());
                if (*borrow && *kind == Kind::KeyDown) || !tap_ok {
                    if !tap_ok {
                        *tap_broken = true;
                        *expired = true;
                        prune_non_releases(queued, pending_tail);
                    }
                    *pending_tail = pending_tail.saturating_sub(1);
                    if *expired
                        && *pending_tail == 0
                        && let Some(tap) = TAP.get()
                    {
                        CGEvent::tap_enable(&tap.0, false);
                    }
                    discarded += 1;
                    false
                } else {
                    if *kind == Kind::MouseDown {
                        *saw_mouse_down = true;
                    }
                    if matches!(kind, Kind::MouseDown | Kind::MouseUp) {
                        super::real_input::replayed_user_buttons(CGEvent::r#type(Some(event)));
                    }
                    post_locked(event);
                    *pending_tail = pending_tail.saturating_sub(1);
                    if *expired
                        && *pending_tail == 0
                        && let Some(tap) = TAP.get()
                    {
                        CGEvent::tap_enable(&tap.0, false);
                    }
                    true
                }
            } else {
                false
            }
        } else if !sent_on_discard(*kind) {
            let pre_ok = if !*still_confirmed
                || now() >= drain_deadline
                || draining_expired(drain_id)
                || !tap_enabled()
            {
                false
            } else if let Some(check) = allow_key_down.as_deref_mut() {
                !*saw_mouse_down && check(drain_deadline)
            } else {
                true
            };
            let mut s = state();
            if let State::Draining {
                id,
                deadline,
                expired,
                tap_broken,
                pending_tail,
                held: queued,
                ..
            } = &mut *s
                && *id == drain_id
            {
                if !pre_ok {
                    *still_confirmed = false;
                    discarded += 1;
                    false
                } else {
                    let tap_live = !*tap_broken && tap_enabled();
                    if *expired || now() >= *deadline || !tap_live || now() >= *deadline {
                        if !tap_live {
                            *tap_broken = true;
                        }
                        *expired = true;
                        *still_confirmed = false;
                        // If the tap was disabled (even transiently), live
                        // releases may already have passed through macOS: keep
                        // ONLY buffered releases so a queued press never
                        // replays after its live release.
                        if tap_live {
                            queued.retain(|q| is_release(q.kind) || q.post_expiry_live);
                        } else {
                            prune_non_releases(queued, pending_tail);
                        }
                        if *pending_tail == 0
                            && let Some(tap) = TAP.get()
                        {
                            CGEvent::tap_enable(&tap.0, false);
                        }
                        discarded += 1;
                        false
                    } else {
                        post_locked(event);
                        true
                    }
                }
            } else {
                *still_confirmed = false;
                discarded += 1;
                false
            }
        } else if matches!(kind, Kind::MouseDown | Kind::MouseDragged) {
            let mut s = state();
            if let State::Draining {
                id,
                deadline,
                expired,
                tap_broken,
                pending_tail,
                held: queued,
                ..
            } = &mut *s
                && *id == drain_id
            {
                let tap_live = !*tap_broken && tap_enabled();
                if *expired || now() >= *deadline || !tap_live || now() >= *deadline {
                    if !tap_live {
                        *tap_broken = true;
                    }
                    *expired = true;
                    *still_confirmed = false;
                    if tap_live {
                        queued.retain(|q| is_release(q.kind) || q.post_expiry_live);
                    } else {
                        prune_non_releases(queued, pending_tail);
                    }
                    if *pending_tail == 0
                        && let Some(tap) = TAP.get()
                    {
                        CGEvent::tap_enable(&tap.0, false);
                    }
                    discarded += 1;
                    false
                } else {
                    if *kind == Kind::MouseDown {
                        *saw_mouse_down = true;
                        super::real_input::replayed_user_buttons(CGEvent::r#type(Some(event)));
                    }
                    post_locked(event);
                    true
                }
            } else {
                *still_confirmed = false;
                discarded += 1;
                false
            }
        } else if is_release(*kind) {
            let mut s = state();
            if let State::Draining {
                id,
                expired,
                pending_tail,
                ..
            } = &mut *s
                && *id == drain_id
            {
                if *kind == Kind::MouseUp {
                    super::real_input::replayed_user_buttons(CGEvent::r#type(Some(event)));
                }
                post_locked(event);
                *pending_tail = pending_tail.saturating_sub(1);
                if *expired
                    && *pending_tail == 0
                    && let Some(tap) = TAP.get()
                {
                    CGEvent::tap_enable(&tap.0, false);
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        if posted {
            after_post(event);
        }
    }
    discarded
}

fn millis(since: Instant) -> u64 {
    since.elapsed().as_millis() as u64
}

/// Mark a `State::Draining` hold expired at its 3 s hard limit and disable
/// the tap immediately unless a buffered tail item still needs to drain (in
/// which case `send_with` disables the tap as soon as the last tail item
/// posts), without posting concurrently out of order.
fn expire_draining_at_limit(id: u64) -> bool {
    let mut s = state();
    let State::Draining {
        id: now,
        expired,
        pending_tail,
        held,
        ..
    } = &mut *s
    else {
        return false;
    };
    if *now != id {
        return false;
    }
    *expired = true;
    held.retain(|q| is_release(q.kind) || q.post_expiry_live);
    if *pending_tail == 0
        && let Some(tap) = TAP.get()
    {
        CGEvent::tap_enable(&tap.0, false);
    }
    true
}

/// End or expire hold `id` at its `MAX_HOLD_MS` limit without a race window
/// between `Armed` and `Draining`: if another thread transitions `Armed` to
/// `Draining` before `finish_matching_with_hooks` takes the lock, it falls
/// straight through to `expire_draining_at_limit(id)`.
fn expire_at_limit_with(id: u64, post: impl FnMut(&CGEvent)) -> bool {
    let outcome = finish_matching_with_hooks(
        Some(id),
        None,
        false,
        None,
        |_| Instant::now(),
        tap_still_enabled,
        post,
        |_| {},
    );
    if outcome.took_armed {
        log::warn!("armed hold: held for the limit; letting go");
        return true;
    }
    if expire_draining_at_limit(id) {
        log::warn!("armed hold: drain reached the limit; disabled tap");
        return true;
    }
    false
}

/// However the restoration or drain goes, the hold lets go at `deadline`
/// (`MAX_HOLD_MS` after the first held event, never shifted by thread startup
/// latency), dropping key downs and disabling the tap even if draining.
fn limit_later(id: u64, deadline: Instant) {
    let _ = std::thread::Builder::new()
        .name("armed-hold-limit".into())
        .spawn(move || {
            let wait = deadline.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
            expire_at_limit_with(id, |event| {
                CGEvent::post(CGEventTapLocation::SessionEventTap, Some(event));
            });
        });
}

/// In YOLO, the operation ends `HELD_GRACE_MS` after the first held event.
fn grace_later(id: u64) {
    let _ = std::thread::Builder::new()
        .name("armed-hold-grace".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_millis(
                agent_screen_model::user_activity::HELD_GRACE_MS,
            ));
            let current = matches!(&*state(), State::Armed { id: now, .. } if *now == id);
            if current {
                log::info!("armed hold: the grace after the user's first held input is over");
                dispatch2::DispatchQueue::main()
                    .exec_async(|| super::native::send(super::native::Native::GraceOver));
            }
        });
}

/// The tap, on a thread of its own, disabled until a hold starts.
fn install() -> Option<Tap> {
    let mask = [
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
        CGEventType::MouseMoved,
        CGEventType::ScrollWheel,
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::LeftMouseDragged,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::RightMouseDragged,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::OtherMouseDragged,
    ]
    .iter()
    .fold(0_u64, |mask, kind| mask | (1_u64 << kind.0));
    // One install at a time: one that answers after its caller gave up
    // keeps its thread and run loop, and serves the next hold instead of a
    // second tap thread starting beside it (#342).
    static INSTALLING: crate::try_once::InFlight<Tap> = crate::try_once::InFlight::new();
    let start = move |ready: crate::try_once::Report<Tap>| {
        std::thread::Builder::new()
            .name("armed-hold".into())
            .spawn(move || {
                let tap = unsafe {
                    CGEvent::tap_create(
                        CGEventTapLocation::HIDEventTap,
                        CGEventTapPlacement::HeadInsertEventTap,
                        CGEventTapOptions::Default,
                        mask,
                        Some(seen),
                        std::ptr::null_mut(),
                    )
                };
                let Some(tap) = tap else {
                    ready.made(None);
                    return;
                };
                let (Some(source), Some(run_loop)) = (
                    CFMachPort::new_run_loop_source(None, Some(&tap), 0),
                    CFRunLoop::current(),
                ) else {
                    ready.made(None);
                    return;
                };
                run_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
                CGEvent::tap_enable(&tap, false);
                ready.made(Some(Tap(tap)));
                CFRunLoop::run();
            })
            .is_ok()
    };
    let tap = INSTALLING.get(Duration::from_secs(1), start);
    // Tried again at each hold: said once until one is made.
    static SAID: AtomicBool = AtomicBool::new(false);
    if tap.is_none() && !SAID.swap(true, Ordering::Relaxed) {
        log::warn!("armed hold: no tap; no mode opens a grant until one can be made");
    }
    tap
}

fn kind_of(kind: CGEventType) -> Option<ArmedEvent> {
    Some(match kind {
        CGEventType::MouseMoved | CGEventType::ScrollWheel => ArmedEvent::Moved,
        CGEventType::KeyDown => ArmedEvent::Input(Kind::KeyDown),
        CGEventType::KeyUp => ArmedEvent::Input(Kind::KeyUp),
        CGEventType::FlagsChanged => ArmedEvent::Input(Kind::Modifiers),
        CGEventType::LeftMouseDown | CGEventType::RightMouseDown | CGEventType::OtherMouseDown => {
            ArmedEvent::Input(Kind::MouseDown)
        }
        CGEventType::LeftMouseUp | CGEventType::RightMouseUp | CGEventType::OtherMouseUp => {
            ArmedEvent::Input(Kind::MouseUp)
        }
        CGEventType::LeftMouseDragged
        | CGEventType::RightMouseDragged
        | CGEventType::OtherMouseDragged => ArmedEvent::Input(Kind::MouseDragged),
        _ => return None,
    })
}

/// Handle a `TapDisabledByTimeout` or `TapDisabledByUserInput` event while
/// armed or draining: under `STATE`, attempt to re-enable the tap. In `Armed`,
/// if re-enabling fails, mark `tap_failed = true` and return its id so the
/// caller releases held events off the tap thread. In `Draining`, re-enable
/// whenever pre-expiry or tail items are still draining so live presses cannot
/// overtake buffered releases.
fn handle_tap_disabled_with(reenable_and_check: impl FnOnce() -> bool) -> Option<u64> {
    let mut s = state();
    match &mut *s {
        State::Armed {
            id,
            tap_failed,
            tap_broken,
            ..
        } => {
            // Even if re-enable succeeds, live releases may already have passed
            // through while the tap was disabled: mark sticky `tap_broken` so
            // the eventual drain drops held presses instead of replaying them.
            *tap_broken = true;
            if *tap_failed {
                return None;
            }
            if reenable_and_check() {
                return None;
            }
            *tap_failed = true;
            Some(*id)
        }
        State::Draining {
            expired,
            tap_broken,
            pending_tail,
            held,
            ..
        } => {
            if !*expired || *pending_tail > 0 || !held.is_empty() {
                // Tap was disabled by macOS while draining: even if re-enabling
                // succeeds now, live releases may already have passed through
                // while it was off. Set sticky `tap_broken = true` and keep
                // ONLY buffered releases (updating `pending_tail` for pruned
                // `post_expiry_live` presses) so neither `held` nor an already-
                // dequeued local batch can replay a press after its live
                // release; re-enable only if tail releases still remain.
                *tap_broken = true;
                *expired = true;
                prune_non_releases(held, pending_tail);
                if *pending_tail > 0 {
                    let _ = reenable_and_check();
                } else if let Some(tap) = TAP.get() {
                    CGEvent::tap_enable(&tap.0, false);
                }
            }
            None
        }
        State::Idle => None,
    }
}

/// Runs on the tap's thread.
unsafe extern "C-unwind" fn seen(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _context: *mut std::ffi::c_void,
) -> *mut CGEvent {
    if matches!(
        kind,
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
    ) {
        let failed_id = handle_tap_disabled_with(|| {
            let Some(tap) = TAP.get() else {
                return false;
            };
            CGEvent::tap_enable(&tap.0, true);
            CGEvent::tap_is_enabled(&tap.0)
        });
        if let Some(id) = failed_id {
            log::warn!("armed hold: tap stayed disabled after timeout; dropping hold {id}");
            let _ = std::thread::Builder::new()
                .name("armed-hold-failed".into())
                .spawn(move || finish_id(id, None, false));
        }
        return event.as_ptr();
    }
    let cg = unsafe { event.as_ref() };
    if handle_seen_with(kind, cg, super::real_input::held_user_buttons) {
        std::ptr::null_mut()
    } else {
        event.as_ptr()
    }
}

/// Process one tap event; returns `true` when swallowed, `false` to pass on.
/// `account_held` records a swallowed button change (in production
/// `real_input::held_user_buttons`) and MUST run while `STATE` is still locked
/// alongside `held.push`. An event of the user's swallowed here never reaches
/// the observer, so it is noted here (`real_input::note_user_input`,
/// lock-free), before `account_held` and inside the same critical section.
fn handle_seen_with(
    kind: CGEventType,
    cg: &CGEvent,
    mut account_held: impl FnMut(CGEventType),
) -> bool {
    let mark = CGEvent::integer_value_field(Some(cg), CGEventField::EventSourceUserData);
    let ours = super::real_input::is_agent_screen_tag(mark);
    let chord = kind == CGEventType::KeyDown
        && stop_chord(
            CGEvent::integer_value_field(Some(cg), CGEventField::KeyboardEventKeycode) as u16,
            CGEvent::flags(Some(cg)).0,
        );
    let Some(seen) = (if ours {
        Some(ArmedEvent::Ours)
    } else if chord {
        Some(ArmedEvent::StopChord)
    } else {
        kind_of(kind)
    }) else {
        return false;
    };
    let mut guard = state();
    if let State::Draining {
        borrow,
        deadline,
        expired,
        pending_tail,
        held,
        ..
    } = &mut *guard
    {
        if *expired || Instant::now() >= *deadline {
            *expired = true;
            // Prune stale pre-expiry presses before checking `MAX_EVENTS` so
            // they can never crowd out a fresh post-expiry live click/press
            // behind a pending release.
            held.retain(|q| is_release(q.kind) || q.post_expiry_live);
            if *borrow && seen == ArmedEvent::Input(Kind::KeyDown) {
                super::real_input::note_user_input();
                drop(guard);
                return true;
            }
            if *pending_tail == 0 {
                return false;
            }
            // While a buffered release/tail item is still draining, queue
            // fresh live events behind it as `post_expiry_live` so neither
            // clicks nor keystrokes disappear or overtake a buffered release.
            if let ArmedEvent::Input(input) = seen {
                if (held.len() < agent_screen_model::key_hold::MAX_EVENTS || is_release(input))
                    && let Some(copy) = CGEvent::new_copy(Some(cg))
                {
                    held.push(Queued::post_expiry(input, Held(copy)));
                    *pending_tail += 1;
                    super::real_input::note_user_input();
                    account_held(kind);
                    drop(guard);
                    return true;
                }
                super::real_input::note_user_input();
                drop(guard);
                return true;
            }
            return false;
        }
        // Behind what `finish` is sending on.
        // A release or modifier change always queues, so it can't pass a
        // held press; when the queue is full while buffered releases remain
        // ahead, drop fresh presses/drags rather than letting them pass out
        // of order.
        if let ArmedEvent::Input(input) = seen {
            if (held.len() < agent_screen_model::key_hold::MAX_EVENTS || is_release(input))
                && let Some(copy) = CGEvent::new_copy(Some(cg))
            {
                held.push(Queued::pre_expiry(input, Held(copy)));
                if is_release(input) {
                    *pending_tail += 1;
                }
                super::real_input::note_user_input();
                account_held(kind);
                drop(guard);
                return true;
            }
            if *pending_tail > 0 || !held.is_empty() {
                super::real_input::note_user_input();
                drop(guard);
                return true;
            }
        }
        return false;
    }
    let State::Armed {
        id,
        mode,
        borrow,
        armed,
        started,
        deadline,
        tap_failed,
        held,
        ..
    } = &mut *guard
    else {
        return false;
    };
    let now_instant = Instant::now();
    if seen != ArmedEvent::StopChord
        && (*tap_failed || deadline.is_some_and(|dl| now_instant >= dl))
    {
        // Never pass `KeyDown` straight through while Keyboard Borrow is still
        // in `State::Armed` (focus hand-back has not yet confirmed the user's
        // window): dropping beats routing keystrokes to the agent window.
        if *borrow && seen == ArmedEvent::Input(Kind::KeyDown) {
            super::real_input::note_user_input();
            drop(guard);
            return true;
        }
        // Prune stale pre-expiry presses before checking `MAX_EVENTS` so they
        // can never crowd out fresh post-expiry live input behind a release.
        held.retain(|q| is_release(q.kind) || q.post_expiry_live);
        // Hard 3 s limit reached while Armed (e.g. watchdog scheduling jitter):
        // if no buffered release/tail item is waiting in `held`, pass input
        // straight through immediately. Otherwise queue fresh live events as
        // `post_expiry_live` behind the buffered releases so they replay in
        // exact FIFO order instead of overtaking or disappearing.
        if held.is_empty() {
            return false;
        }
        if let ArmedEvent::Input(input) = seen {
            if (held.len() < agent_screen_model::key_hold::MAX_EVENTS || is_release(input))
                && let Some(copy) = CGEvent::new_copy(Some(cg))
            {
                held.push(Queued::post_expiry(input, Held(copy)));
                super::real_input::note_user_input();
                account_held(kind);
                drop(guard);
                return true;
            }
            super::real_input::note_user_input();
            drop(guard);
            return true;
        }
        return false;
    }
    let was_holding = armed.first().is_some();
    let mode = *mode;
    match armed.see(seen, mode, millis(*started)) {
        ArmedVerdict::Stop => {
            drop(guard);
            dispatch2::DispatchQueue::main()
                .exec_async(|| super::native::send(super::native::Native::StopChord));
            true
        }
        // In YOLO the mouse is detached for the loan and a move or a
        // scroll bends nothing: it is dropped, so it neither reaches the
        // agent's window under the cursor nor counts as a touch. While a
        // loan waits for an App Turn the mouse is still the user's: it
        // passes, and the touch ends the wait.
        ArmedVerdict::Pass
            if mode == Mode::Yolo
                && seen == ArmedEvent::Moved
                && !TURN_WAIT.load(Ordering::SeqCst) =>
        {
            true
        }
        ArmedVerdict::Pass | ArmedVerdict::Touched => false,
        ArmedVerdict::Drop => {
            // Not kept, and the user's all the same.
            super::real_input::note_user_input();
            true
        }
        verdict @ (ArmedVerdict::Hold | ArmedVerdict::HoldAndEnd) => {
            let Some(copy) = CGEvent::new_copy(Some(cg)) else {
                return false;
            };
            let ArmedEvent::Input(input) = seen else {
                return false;
            };
            let hold_deadline = *deadline.get_or_insert_with(|| {
                now_instant + Duration::from_millis(agent_screen_model::key_hold::MAX_HOLD_MS)
            });
            held.push(Queued::pre_expiry(input, Held(copy)));
            super::real_input::note_user_input();
            account_held(kind);
            let id = *id;
            drop(guard);
            if !was_holding {
                limit_later(id, hold_deadline);
            }
            // The observer never sees a held event: buttons were recorded under
            // STATE above so `finish()` can never clear them before they are
            // noted. In Auto the touch ends the grant; in YOLO the operation
            // runs on for `HELD_GRACE_MS`.
            if mode == Mode::Yolo {
                if !was_holding {
                    grace_later(id);
                }
            } else {
                super::real_input::note_user_touch(kind);
            }
            if verdict == ArmedVerdict::HoldAndEnd {
                log::warn!("armed hold: full; the operation ends now");
                dispatch2::DispatchQueue::main()
                    .exec_async(|| super::native::send(super::native::Native::GraceOver));
            }
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::TryLockError;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn reset_test_state() {
        *state() = State::Idle;
        super::super::real_input::clear_held_user_buttons();
        for up in [
            CGEventType::LeftMouseUp,
            CGEventType::RightMouseUp,
            CGEventType::OtherMouseUp,
        ] {
            super::super::real_input::user_buttons(up);
        }
    }

    fn synthetic_event(kind: CGEventType) -> CFRetained<CGEvent> {
        let ev = CGEvent::new(None).expect("CGEvent::new");
        CGEvent::set_type(Some(&ev), kind);
        ev
    }

    #[test]
    fn armed_held_button_accounting_runs_under_state_lock() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_test_state();

        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        *state() = State::Armed {
            id,
            mode: Mode::Auto,
            borrow: false,
            armed: Armed::new(),
            started: Instant::now(),
            deadline: None,
            held: Vec::new(),
            tap_failed: false,
            tap_broken: false,
        };

        let ev = synthetic_event(CGEventType::LeftMouseDown);
        let mut called_under_lock = false;
        let seq = super::super::real_input::user_input_seq();
        let noted = super::super::real_input::noted_here();
        let mut noted_under_lock = 0;
        let swallowed = handle_seen_with(CGEventType::LeftMouseDown, &ev, |k| {
            // `STATE` is non-reentrant: `WouldBlock` proves `account_held`
            // ran strictly inside the `STATE` critical section.
            called_under_lock = matches!(STATE.try_lock(), Err(TryLockError::WouldBlock));
            noted_under_lock = super::super::real_input::noted_here();
            super::super::real_input::held_user_buttons(k);
        });
        assert!(swallowed);
        assert!(
            called_under_lock,
            "held_user_buttons must run while STATE is still locked in State::Armed"
        );
        assert_eq!(
            noted_under_lock,
            noted + 1,
            "a held event must be noted as the user's before STATE unlocks"
        );
        assert_eq!(super::super::real_input::noted_here(), noted + 1);
        assert!(super::super::real_input::user_input_seq() > seq);
        assert!(super::super::real_input::user_button_down());

        let mut replayed = Vec::new();
        finish_with(None, true, |ev| replayed.push(CGEvent::r#type(Some(ev))));
        super::super::real_input::user_buttons(CGEventType::LeftMouseUp);
        assert_eq!(replayed, vec![CGEventType::LeftMouseDown]);
        assert!(
            !super::super::real_input::user_button_down(),
            "held mouse-down from State::Armed must not survive finish() + physical mouse-up"
        );
    }

    #[test]
    fn draining_held_button_accounting_runs_under_state_lock() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_test_state();

        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let mut armed = Armed::new();
        assert_eq!(
            armed.see(ArmedEvent::Input(Kind::KeyDown), Mode::Auto, 0),
            ArmedVerdict::Hold
        );
        *state() = State::Armed {
            id,
            mode: Mode::Auto,
            borrow: false,
            armed,
            started: Instant::now(),
            deadline: None,
            held: vec![Queued::pre_expiry(
                Kind::KeyDown,
                Held(synthetic_event(CGEventType::KeyDown)),
            )],
            tap_failed: false,
            tap_broken: false,
        };

        let mut replayed = Vec::new();
        let mut triggered = false;
        let mut swallowed = false;
        let mut called_under_lock = false;
        let seq = super::super::real_input::user_input_seq();
        let noted = super::super::real_input::noted_here();
        let mut noted_under_lock = 0;
        finish_with(None, true, |ev| {
            let kind = CGEvent::r#type(Some(ev));
            replayed.push(kind);
            if !triggered && kind == CGEventType::KeyDown {
                triggered = true;
                // STATE is now State::Draining; queue a user LeftMouseDown into it.
                let mouse_ev = synthetic_event(CGEventType::LeftMouseDown);
                swallowed = handle_seen_with(CGEventType::LeftMouseDown, &mouse_ev, |k| {
                    called_under_lock = matches!(STATE.try_lock(), Err(TryLockError::WouldBlock));
                    noted_under_lock = super::super::real_input::noted_here();
                    super::super::real_input::held_user_buttons(k);
                });
            }
        });
        super::super::real_input::user_buttons(CGEventType::LeftMouseUp);

        assert!(swallowed);
        assert_eq!(
            noted_under_lock,
            noted + 1,
            "an event queued while draining must be noted as the user's before STATE unlocks"
        );
        assert_eq!(super::super::real_input::noted_here(), noted + 1);
        assert!(super::super::real_input::user_input_seq() > seq);
        assert!(
            called_under_lock,
            "held_user_buttons must run while STATE is still locked in State::Draining"
        );
        assert_eq!(
            replayed,
            vec![CGEventType::KeyDown, CGEventType::LeftMouseDown]
        );
        assert!(
            !super::super::real_input::user_button_down(),
            "held mouse-down from State::Draining must not survive finish() + physical mouse-up"
        );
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

    #[test]
    fn a_held_key_counts_as_the_users_input() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_test_state();
        // The observer never sees a key the hold swallows: a Keyboard
        // Borrow reads the count to know the user came back.
        for mode in [Mode::Auto, Mode::Yolo] {
            arm(mode, Armed::new(), Vec::new());
            let seq = super::super::real_input::user_input_seq();
            let noted = super::super::real_input::noted_here();
            let ev = synthetic_event(CGEventType::KeyDown);
            assert!(handle_seen_with(CGEventType::KeyDown, &ev, |_| {}));
            assert_eq!(super::super::real_input::noted_here(), noted + 1);
            assert!(super::super::real_input::user_input_seq() > seq);
            assert!(holding());
            reset_test_state();
        }
    }

    #[test]
    fn a_key_dropped_from_a_full_hold_counts_as_the_users_input() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_test_state();
        let mut armed = Armed::new();
        let mut at = 0;
        while armed.see(ArmedEvent::Input(Kind::KeyDown), Mode::Yolo, at) != ArmedVerdict::Drop {
            at += 1;
            assert!(at < 10_000, "the hold never filled");
        }
        arm(Mode::Yolo, armed, Vec::new());
        let noted = super::super::real_input::noted_here();
        let ev = synthetic_event(CGEventType::KeyDown);
        assert!(handle_seen_with(CGEventType::KeyDown, &ev, |_| {}));
        assert_eq!(super::super::real_input::noted_here(), noted + 1);
        assert_eq!(held(), 0);
        reset_test_state();
    }

    #[test]
    fn agent_screens_own_event_is_not_the_users_input() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_test_state();
        arm(Mode::Auto, Armed::new(), Vec::new());
        let noted = super::super::real_input::noted_here();
        // A Keyboard Borrow's own key, tagged as `ime::type_keys` tags it.
        let ev = synthetic_event(CGEventType::KeyDown);
        CGEvent::set_integer_value_field(
            Some(&ev),
            CGEventField::EventSourceUserData,
            super::super::real_input::TAG,
        );
        assert!(!handle_seen_with(CGEventType::KeyDown, &ev, |_| {}));
        assert_eq!(super::super::real_input::noted_here(), noted);
        assert!(!holding());
        // With no hold armed nothing is swallowed, and the observer notes it.
        reset_test_state();
        let ev = synthetic_event(CGEventType::KeyDown);
        assert!(!handle_seen_with(CGEventType::KeyDown, &ev, |_| {}));
        assert_eq!(super::super::real_input::noted_here(), noted);
    }

    #[test]
    fn tap_reenable_failure_immediately_marks_hold_inactive() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_test_state();
        let id = arm(Mode::Yolo, Armed::new(), Vec::new());
        let mut active_checked_under_lock = false;
        assert!(hold_active_with(id, || {
            active_checked_under_lock = matches!(STATE.try_lock(), Err(TryLockError::WouldBlock));
            true
        }));
        assert!(
            active_checked_under_lock,
            "hold_active_with must hold STATE across tap_enabled() so draining cannot interleave"
        );

        // Successful re-enable runs under STATE lock, keeps the tap armed for
        // teardown without returning a failed id, and marks sticky `tap_broken`
        // so `hold_active_with` immediately stops authorizing further typing
        // after the observation gap.
        let mut reenable_under_lock = false;
        assert_eq!(
            handle_tap_disabled_with(|| {
                reenable_under_lock = matches!(STATE.try_lock(), Err(TryLockError::WouldBlock));
                true
            }),
            None
        );
        assert!(
            reenable_under_lock,
            "handle_tap_disabled_with must hold STATE across re-enable so a replacement hold cannot be marked failed"
        );
        assert!(
            !hold_active_with(id, || true),
            "even a recovered tap outage leaves an observation gap and must stop authorizing typing"
        );

        // Failed re-enable marks `tap_failed` immediately and returns the hold id;
        // a duplicate disable callback for the same already-failed hold is ignored.
        assert_eq!(handle_tap_disabled_with(|| false), Some(id));
        assert!(!hold_active_with(id, || true));
        let mut duplicate_called = false;
        assert_eq!(
            handle_tap_disabled_with(|| {
                duplicate_called = true;
                false
            }),
            None
        );
        assert!(!duplicate_called);
        reset_test_state();
    }

    #[test]
    fn hold_active_and_tap_disabled_reject_draining_hold() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_test_state();
        let id = arm(
            Mode::Yolo,
            Armed::new(),
            vec![(Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown)))],
        );

        let mut active_while_draining = true;
        let mut tap_polled_while_draining = false;
        let mut disable_while_draining = Some(999);
        let mut callback_ran = false;
        finish_matching(Some(id), None, true, None, |_| {
            callback_ran = true;
            // Inside `finish_matching`'s post callback, `STATE` is `State::Draining`
            // and the tap would still report enabled.
            active_while_draining = hold_active_with(id, || {
                tap_polled_while_draining = true;
                true
            });
            disable_while_draining = handle_tap_disabled_with(|| false);
        });
        assert!(callback_ran);
        assert!(!active_while_draining);
        assert!(!tap_polled_while_draining);
        assert_eq!(disable_while_draining, None);
        reset_test_state();
    }

    #[test]
    fn start_refuses_while_draining_and_drain_never_clobbers_replacement_hold() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_test_state();
        let id1 = arm(
            Mode::Yolo,
            Armed::new(),
            vec![(Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown)))],
        );

        // Starting a new hold while `id1` is still draining must be refused
        // instead of overwriting `State::Draining`.
        let mut start_during_drain = Some(999);
        let mut enable_called = false;
        finish_matching(Some(id1), None, true, None, |_| {
            start_during_drain = start_id_with(
                Mode::Auto,
                false,
                || {
                    enable_called = true;
                    true
                },
                || {},
            );
        });
        assert_eq!(start_during_drain, None);
        assert!(!enable_called);

        // Once draining finished and returned to `Idle`, a new hold starts cleanly.
        let id2 = start_id_with(Mode::Auto, false, || true, || {}).expect("idle accepts new hold");
        assert!(hold_active_with(id2, || true));

        // Defensive check: even if state is replaced mid-drain, the old drain
        // loop only transitions its own `drain_id` and never clears `id3`.
        let id_old = arm(
            Mode::Yolo,
            Armed::new(),
            vec![(Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown)))],
        );
        let mut replacement_id = 0;
        finish_matching(Some(id_old), None, true, None, |_| {
            replacement_id = arm(Mode::Auto, Armed::new(), Vec::new());
        });
        assert!(
            hold_active_with(replacement_id, || true),
            "old drain must never clear a replacement hold"
        );
        reset_test_state();
    }

    #[test]
    fn timeout_finish_marks_hold_inactive_and_finish_id_ignores_newer_holds() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_test_state();
        let id1 = arm(Mode::Yolo, Armed::new(), Vec::new());
        assert!(hold_active_with(id1, || true));

        // Simulate `limit_later` releasing hold id1 after MAX_HOLD_MS.
        finish_matching(Some(id1), None, false, None, |_| {});
        assert!(!hold_active_with(id1, || true));
        assert!(!grace_over());

        // Starting a new hold id2: id1 stays inactive, and `finish_matching(Some(id1))`
        // must not disturb id2.
        let id2 = arm(Mode::Yolo, Armed::new(), Vec::new());
        assert!(!hold_active_with(id1, || true));
        assert!(hold_active_with(id2, || true));
        finish_matching(Some(id1), None, false, None, |_| {});
        assert!(hold_active_with(id2, || true));
        reset_test_state();
    }

    #[test]
    fn replayed_click_drops_subsequent_key_downs_only_for_checked_borrow_not_ordinary_grants() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_test_state();
        let id = arm(
            Mode::Auto,
            Armed::new(),
            vec![
                (
                    Kind::MouseDown,
                    Held(synthetic_event(CGEventType::LeftMouseDown)),
                ),
                (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
                (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
            ],
        );

        // Checked borrow hand-back (`Some(&mut check)`): even though `check`
        // still returns `true` synchronously, any KeyDown after a replayed
        // MouseDown — in the initial batch or queued while draining — is dropped.
        let queued_late = std::cell::Cell::new(false);
        let mut posted = Vec::new();
        let mut always_ok = |_: Instant| true;
        let stayed_confirmed = finish_matching(Some(id), None, true, Some(&mut always_ok), |ev| {
            let kind = CGEvent::r#type(Some(ev));
            posted.push(kind);
            if kind == CGEventType::LeftMouseDown && !queued_late.replace(true) {
                let late = synthetic_event(CGEventType::KeyDown);
                assert!(handle_seen_with(CGEventType::KeyDown, &late, |_| {}));
            }
        });
        assert!(!stayed_confirmed);
        assert_eq!(posted, vec![CGEventType::LeftMouseDown, CGEventType::KeyUp]);
        let stats = last().expect("stats recorded");
        assert!(!stats.sent);
        assert_eq!(stats.discarded, 2);

        // Ordinary Auto/YOLO Input Grant (`None`): preserves ADR 0025 in-order
        // replay of click followed by typing when `confirmed` is true.
        let id2 = arm(
            Mode::Auto,
            Armed::new(),
            vec![
                (
                    Kind::MouseDown,
                    Held(synthetic_event(CGEventType::LeftMouseDown)),
                ),
                (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
                (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
            ],
        );
        let mut grant_posted = Vec::new();
        let grant_ok = finish_matching(Some(id2), None, true, None, |ev| {
            grant_posted.push(CGEvent::r#type(Some(ev)));
        });
        assert!(grant_ok);
        assert_eq!(
            grant_posted,
            vec![
                CGEventType::LeftMouseDown,
                CGEventType::KeyDown,
                CGEventType::KeyUp
            ]
        );
        reset_test_state();
    }

    #[test]
    fn checked_drain_never_posts_a_key_whose_ax_check_crosses_max_hold_ms() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_test_state();
        let mut armed = Armed::new();
        assert_eq!(
            armed.see(ArmedEvent::Input(Kind::KeyDown), Mode::Auto, 100),
            ArmedVerdict::Hold
        );
        let id = arm(
            Mode::Auto,
            armed,
            vec![
                (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
                (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
                (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
            ],
        );

        // Deadline is `100 + 3000 = 3100 ms`. Key 1 starts at 2950 ms (passes
        // remaining budget 150 ms to `check`), and its check crosses to 3150 ms:
        // post-check rejects key 1 AND skips key 2 without calling `check` again.
        let now_ms = std::cell::Cell::new(2950u64);
        let ax_calls = std::cell::Cell::new(0usize);
        let seen_deadline = std::cell::Cell::new(None::<Instant>);
        let mut posted = Vec::new();
        let mut slow_check = |deadline: Instant| {
            ax_calls.set(ax_calls.get() + 1);
            seen_deadline.set(Some(deadline));
            now_ms.set(3150);
            true
        };
        let stayed_confirmed = finish_matching_with_clock(
            Some(id),
            None,
            true,
            Some(&mut slow_check),
            |started| started + Duration::from_millis(now_ms.get()),
            |ev| posted.push(CGEvent::r#type(Some(ev))),
        )
        .confirmed;
        assert!(!stayed_confirmed);
        assert_eq!(ax_calls.get(), 1);
        assert!(seen_deadline.get().is_some());
        assert_eq!(posted, vec![CGEventType::KeyUp]);
        let stats = last().expect("stats recorded");
        assert_eq!(stats.discarded, 2);

        // Starting at/past the deadline skips `check` completely and drops key 1.
        let mut armed2 = Armed::new();
        assert_eq!(
            armed2.see(ArmedEvent::Input(Kind::KeyDown), Mode::Auto, 100),
            ArmedVerdict::Hold
        );
        let id2 = arm(
            Mode::Auto,
            armed2,
            vec![
                (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
                (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
            ],
        );
        let ax_calls2 = std::cell::Cell::new(0usize);
        let mut posted2 = Vec::new();
        let mut check2 = |_: Instant| {
            ax_calls2.set(ax_calls2.get() + 1);
            true
        };
        let ok2 = finish_matching_with_clock(
            Some(id2),
            None,
            true,
            Some(&mut check2),
            |started| started + Duration::from_millis(3100), // 0 ms left
            |ev| posted2.push(CGEvent::r#type(Some(ev))),
        )
        .confirmed;
        assert!(!ok2);
        assert_eq!(ax_calls2.get(), 0);
        assert_eq!(posted2, vec![CGEventType::KeyUp]);

        // Ordinary Auto/YOLO Input Grant (`None`) ALSO drops buffered KeyDowns
        // once the drain deadline expires while live input resumes.
        let mut armed3 = Armed::new();
        assert_eq!(
            armed3.see(ArmedEvent::Input(Kind::KeyDown), Mode::Auto, 100),
            ArmedVerdict::Hold
        );
        let id3 = arm(
            Mode::Auto,
            armed3,
            vec![
                (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
                (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
                (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
            ],
        );
        let grant_ms = std::cell::Cell::new(2950u64);
        let mut grant_posted = Vec::new();
        let grant_ok = finish_matching_with_clock(
            Some(id3),
            None,
            true,
            None,
            |started| started + Duration::from_millis(grant_ms.get()),
            |ev| {
                grant_posted.push(CGEvent::r#type(Some(ev)));
                // Expire after the first KeyDown posts.
                grant_ms.set(3150);
            },
        )
        .confirmed;
        assert!(!grant_ok);
        assert_eq!(grant_posted, vec![CGEventType::KeyDown, CGEventType::KeyUp]);
        reset_test_state();
    }

    #[test]
    fn draining_and_armed_holds_stop_buffering_past_deadline_in_fifo_order() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset_test_state();
        // 1. Armed hold past its deadline stops swallowing immediately.
        let armed_id = arm(Mode::Auto, Armed::new(), Vec::new());
        if let State::Armed { deadline, .. } = &mut *state() {
            *deadline = Some(Instant::now() - Duration::from_millis(1));
        }
        let late_armed = synthetic_event(CGEventType::KeyDown);
        assert!(!handle_seen_with(CGEventType::KeyDown, &late_armed, |_| {}));
        assert!(!expire_draining_at_limit(armed_id));
        // `expire_at_limit_with` ends Armed holds cleanly.
        assert!(expire_at_limit_with(armed_id, |_| {}));
        assert!(matches!(*state(), State::Idle));

        // 2. While draining: local batch has KeyDown + MouseDown; during the
        // KeyDown check, the watchdog expires draining (`expire_at_limit_with`
        // handles Draining directly without missing Armed->Draining). Once
        // expired, live MouseUp passes through and the stale buffered MouseDown
        // is DROPPED instead of replaying after a live MouseUp (preventing a
        // stuck delivered button bit), while any queued MouseUp still drains.
        let mut armed = Armed::new();
        assert_eq!(
            armed.see(ArmedEvent::Input(Kind::KeyDown), Mode::Auto, 100),
            ArmedVerdict::Hold
        );
        let id = arm(
            Mode::Auto,
            armed,
            vec![
                (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))),
                (
                    Kind::MouseDown,
                    Held(synthetic_event(CGEventType::LeftMouseDown)),
                ),
            ],
        );
        let mut posted = Vec::new();
        let mut check_ran = false;
        let mut check = |_: Instant| {
            check_ran = true;
            // Queue MouseUp before expiry, then fire watchdog via `expire_at_limit_with`.
            // Because a buffered MouseUp is still pending, a live second MouseDown
            // cannot overtake it until the MouseUp finishes posting.
            let up = synthetic_event(CGEventType::LeftMouseUp);
            assert!(handle_seen_with(CGEventType::LeftMouseUp, &up, |_| {}));
            assert!(expire_at_limit_with(id, |_| {}));
            let second_down = synthetic_event(CGEventType::LeftMouseDown);
            assert!(
                handle_seen_with(CGEventType::LeftMouseDown, &second_down, |_| {}),
                "live second MouseDown must not overtake queued MouseUp"
            );
            false
        };
        let stayed_confirmed = finish_matching(Some(id), None, true, Some(&mut check), |ev| {
            posted.push(CGEvent::r#type(Some(ev)));
        });
        assert!(check_ran);
        assert!(!stayed_confirmed);
        assert_eq!(
            posted,
            vec![CGEventType::LeftMouseUp, CGEventType::LeftMouseDown],
            "expired drain must drop stale buffered MouseDown, emit buffered release first, and replay fresh post-expiry MouseDown in order"
        );
        assert!(matches!(*state(), State::Idle));

        // 3. When expiry happens with NO pending MouseUp and NO post in flight,
        // live input passes straight through immediately.
        let mut armed_free = Armed::new();
        assert_eq!(
            armed_free.see(ArmedEvent::Input(Kind::KeyDown), Mode::Auto, 100),
            ArmedVerdict::Hold
        );
        let id_free = arm(
            Mode::Auto,
            armed_free,
            vec![(Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown)))],
        );
        let mut check_free = |_: Instant| {
            assert!(expire_at_limit_with(id_free, |_| {}));
            let live_key = synthetic_event(CGEventType::KeyDown);
            assert!(!handle_seen_with(CGEventType::KeyDown, &live_key, |_| {}));
            let live_up = synthetic_event(CGEventType::LeftMouseUp);
            assert!(!handle_seen_with(
                CGEventType::LeftMouseUp,
                &live_up,
                |_| {}
            ));
            false
        };
        let mut free_posted = Vec::new();
        finish_matching(Some(id_free), None, true, Some(&mut check_free), |ev| {
            free_posted.push(CGEvent::r#type(Some(ev)));
        });
        assert!(free_posted.is_empty());

        // 4. When expiry happens while a buffered tail release remains,
        // concurrent live MouseUp and MouseDown queue behind that tail item in
        // exact FIFO order.
        let mut armed_mid = Armed::new();
        assert_eq!(
            armed_mid.see(ArmedEvent::Input(Kind::MouseDown), Mode::Auto, 100),
            ArmedVerdict::Hold
        );
        let id_mid = arm(
            Mode::Auto,
            armed_mid,
            vec![
                (
                    Kind::MouseDown,
                    Held(synthetic_event(CGEventType::LeftMouseDown)),
                ),
                (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
            ],
        );
        let mut mid_posted = Vec::new();
        let mut fired_mid = false;
        finish_matching(Some(id_mid), None, true, None, |ev| {
            let kind = CGEvent::r#type(Some(ev));
            mid_posted.push(kind);
            if kind == CGEventType::LeftMouseDown && !fired_mid {
                fired_mid = true;
                assert!(expire_at_limit_with(id_mid, |_| {}));
                let up = synthetic_event(CGEventType::LeftMouseUp);
                assert!(
                    handle_seen_with(CGEventType::LeftMouseUp, &up, |_| {}),
                    "MouseUp while a tail release remains must queue behind it"
                );
                let second_down = synthetic_event(CGEventType::LeftMouseDown);
                assert!(
                    handle_seen_with(CGEventType::LeftMouseDown, &second_down, |_| {}),
                    "second MouseDown must not overtake queued MouseUp"
                );
            }
        });
        assert_eq!(
            mid_posted,
            vec![
                CGEventType::LeftMouseDown,
                CGEventType::KeyUp,
                CGEventType::LeftMouseUp,
                CGEventType::LeftMouseDown
            ]
        );
        assert!(matches!(*state(), State::Idle));

        // 5. Keyboard Borrow `State::Armed` past deadline drops fresh `KeyDown`
        // even with no pending releases so keystrokes never reach an unconfirmed
        // agent window while AX hand-back is still in flight.
        let borrow_id = arm_borrow(
            Mode::Auto,
            Armed::new(),
            vec![(Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown)))],
        );
        if let State::Armed { deadline, .. } = &mut *state() {
            *deadline = Some(Instant::now() - Duration::from_millis(1));
        }
        let fresh_key = synthetic_event(CGEventType::KeyDown);
        assert!(
            handle_seen_with(CGEventType::KeyDown, &fresh_key, |_| {}),
            "expired Keyboard Borrow must drop fresh KeyDown instead of passing it to the agent window"
        );
        assert!(expire_at_limit_with(borrow_id, |_| {}));
        assert!(matches!(*state(), State::Idle));

        // 6. Tap disable during `State::Draining` re-enables the tap while
        // buffered releases remain (`pending_tail > 0`) so live presses cannot
        // overtake them, and leaves the tap off once the last release has
        // already been posted (`pending_tail == 0`).
        let drain_id = arm(
            Mode::Auto,
            Armed::new(),
            vec![
                (
                    Kind::MouseUp,
                    Held(synthetic_event(CGEventType::LeftMouseUp)),
                ),
                (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
            ],
        );
        let mut drain_posts = 0usize;
        let mut reenabled_while_releases_remain = false;
        let mut reenabled_after_last_release = false;
        finish_matching(Some(drain_id), None, true, None, |_| {
            drain_posts += 1;
            if drain_posts == 1 {
                assert_eq!(
                    handle_tap_disabled_with(|| {
                        reenabled_while_releases_remain = true;
                        true
                    }),
                    None
                );
            } else {
                assert_eq!(
                    handle_tap_disabled_with(|| {
                        reenabled_after_last_release = true;
                        true
                    }),
                    None
                );
            }
        });
        assert_eq!(drain_posts, 2);
        assert!(
            reenabled_while_releases_remain,
            "tap disable while buffered releases remain in Draining must immediately re-enable the tap"
        );
        assert!(
            !reenabled_after_last_release,
            "tap disable after the last buffered release posted must not re-enable the tap"
        );

        // 7. Full pre-expiry drain queue with `pending_tail > 0` must NOT let a
        // fresh MouseDown pass ahead of buffered releases.
        let full_id = arm(
            Mode::Auto,
            Armed::new(),
            vec![
                (
                    Kind::MouseUp,
                    Held(synthetic_event(CGEventType::LeftMouseUp)),
                ),
                (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
            ],
        );
        let mut full_checked = false;
        let mut full_swallowed = false;
        finish_matching(Some(full_id), None, true, None, |_| {
            if !full_checked {
                full_checked = true;
                if let State::Draining { held, .. } = &mut *state() {
                    while held.len() < agent_screen_model::key_hold::MAX_EVENTS {
                        held.push(Queued::pre_expiry(
                            Kind::KeyDown,
                            Held(synthetic_event(CGEventType::KeyDown)),
                        ));
                    }
                }
                let live_down = synthetic_event(CGEventType::LeftMouseDown);
                full_swallowed = handle_seen_with(CGEventType::LeftMouseDown, &live_down, |_| {});
                if let State::Draining { held, .. } = &mut *state() {
                    held.clear();
                }
            }
        });
        assert!(full_checked);
        assert!(
            full_swallowed,
            "full pre-expiry drain queue must swallow fresh MouseDown rather than letting it overtake buffered releases"
        );

        // 8. Post-expiry fresh MouseDown arriving in Armed behind a buffered
        // MouseUp queues as `post_expiry_live` and replays after MouseUp at its
        // own live coordinates (never relocated to the old saved `pointer`).
        let armed_tail_id = arm(
            Mode::Auto,
            Armed::new(),
            vec![(
                Kind::MouseUp,
                Held(synthetic_event(CGEventType::LeftMouseUp)),
            )],
        );
        if let State::Armed { deadline, .. } = &mut *state() {
            *deadline = Some(Instant::now() - Duration::from_millis(1));
        }
        let live_click = synthetic_event(CGEventType::LeftMouseDown);
        CGEvent::set_location(Some(&live_click), CGPoint::new(420.0, 310.0));
        assert!(handle_seen_with(
            CGEventType::LeftMouseDown,
            &live_click,
            |_| {}
        ));
        let mut tail_events = Vec::new();
        finish_matching(Some(armed_tail_id), Some((10.0, 20.0)), false, None, |ev| {
            tail_events.push((CGEvent::r#type(Some(ev)), CGEvent::location(Some(ev))));
        });
        assert_eq!(tail_events.len(), 2);
        assert_eq!(tail_events[0].0, CGEventType::LeftMouseUp);
        assert_eq!(tail_events[0].1, CGPoint::new(10.0, 20.0));
        assert_eq!(tail_events[1].0, CGEventType::LeftMouseDown);
        assert_eq!(tail_events[1].1, CGPoint::new(420.0, 310.0));

        // 9. Replayed MouseDown during Keyboard Borrow drain invalidates
        // `focus_safe`, so a subsequent expired fresh `KeyDown` is dropped
        // instead of bypassing the focus guard.
        let inv_id = arm(
            Mode::Auto,
            Armed::new(),
            vec![
                (
                    Kind::MouseDown,
                    Held(synthetic_event(CGEventType::LeftMouseDown)),
                ),
                (
                    Kind::MouseUp,
                    Held(synthetic_event(CGEventType::LeftMouseUp)),
                ),
            ],
        );
        if let State::Armed { borrow, .. } = &mut *state() {
            *borrow = true;
        }
        let mut inv_posted = Vec::new();
        let mut injected_key = false;
        finish_matching(Some(inv_id), None, true, None, |ev| {
            let kind = CGEvent::r#type(Some(ev));
            inv_posted.push(kind);
            if kind == CGEventType::LeftMouseDown && !injected_key {
                injected_key = true;
                expire_draining_at_limit(inv_id);
                let live_key = synthetic_event(CGEventType::KeyDown);
                assert!(
                    handle_seen_with(CGEventType::KeyDown, &live_key, |_| {}),
                    "fresh post-expiry KeyDown after MouseDown invalidated borrow focus must be dropped"
                );
            }
        });
        assert_eq!(
            inv_posted,
            vec![CGEventType::LeftMouseDown, CGEventType::LeftMouseUp]
        );

        // 10. A full stale pre-expiry queue with a pending release prunes stale
        // presses on expiry so a fresh post-expiry click is NOT crowded out.
        let mut stale_full: Vec<(Kind, Held)> = (0..agent_screen_model::key_hold::MAX_EVENTS)
            .map(|_| (Kind::KeyDown, Held(synthetic_event(CGEventType::KeyDown))))
            .collect();
        stale_full.push((
            Kind::MouseUp,
            Held(synthetic_event(CGEventType::LeftMouseUp)),
        ));
        let crowd_id = arm(Mode::Auto, Armed::new(), stale_full);
        if let State::Armed { deadline, .. } = &mut *state() {
            *deadline = Some(Instant::now() - Duration::from_millis(1));
        }
        let fresh_click = synthetic_event(CGEventType::LeftMouseDown);
        CGEvent::set_location(Some(&fresh_click), CGPoint::new(500.0, 260.0));
        assert!(handle_seen_with(
            CGEventType::LeftMouseDown,
            &fresh_click,
            |_| {}
        ));
        let mut crowd_events = Vec::new();
        finish_matching(Some(crowd_id), None, false, None, |ev| {
            crowd_events.push((CGEvent::r#type(Some(ev)), CGEvent::location(Some(ev))));
        });
        assert_eq!(crowd_events.len(), 2);
        assert_eq!(crowd_events[0].0, CGEventType::LeftMouseUp);
        assert_eq!(crowd_events[1].0, CGEventType::LeftMouseDown);
        assert_eq!(crowd_events[1].1, CGPoint::new(500.0, 260.0));

        // 11. Failed tap re-enable during pre-expiry Draining marks the drain
        // expired so an older buffered MouseDown cannot replay after live input.
        let fail_reenable_id = arm(
            Mode::Auto,
            Armed::new(),
            vec![
                (
                    Kind::MouseUp,
                    Held(synthetic_event(CGEventType::LeftMouseUp)),
                ),
                (
                    Kind::MouseDown,
                    Held(synthetic_event(CGEventType::LeftMouseDown)),
                ),
            ],
        );
        let mut after_fail_posted = Vec::new();
        finish_matching(Some(fail_reenable_id), None, true, None, |ev| {
            let kind = CGEvent::r#type(Some(ev));
            after_fail_posted.push(kind);
            if kind == CGEventType::LeftMouseUp {
                let _ = handle_tap_disabled_with(|| false);
            }
        });
        assert_eq!(
            after_fail_posted,
            vec![CGEventType::LeftMouseUp],
            "buffered MouseDown must not replay after tap re-enable failed during drain"
        );

        // 12. Queued `post_expiry_live` MouseDown in a Keyboard Borrow drain
        // invalidates `focus_safe` so a following queued `post_expiry_live`
        // KeyDown is dropped instead of posting while the click's focus change
        // is pending.
        let live_click_id = arm(
            Mode::Auto,
            Armed::new(),
            vec![(
                Kind::MouseUp,
                Held(synthetic_event(CGEventType::LeftMouseUp)),
            )],
        );
        if let State::Armed { borrow, .. } = &mut *state() {
            *borrow = true;
        }
        let mut live_click_posted = Vec::new();
        let mut injected_pair = false;
        finish_matching(Some(live_click_id), None, true, None, |ev| {
            let kind = CGEvent::r#type(Some(ev));
            live_click_posted.push(kind);
            if kind == CGEventType::LeftMouseUp && !injected_pair {
                injected_pair = true;
                // Keep a second tail release queued so the drain stays expired
                // with `pending_tail > 0` while both post-expiry live events
                // enter the queue in order.
                if let State::Draining {
                    expired,
                    pending_tail,
                    held,
                    ..
                } = &mut *state()
                {
                    *expired = true;
                    held.push(Queued::post_expiry(
                        Kind::MouseDown,
                        Held(synthetic_event(CGEventType::LeftMouseDown)),
                    ));
                    held.push(Queued::post_expiry(
                        Kind::KeyDown,
                        Held(synthetic_event(CGEventType::KeyDown)),
                    ));
                    *pending_tail += 2;
                }
            }
        });
        assert_eq!(
            live_click_posted,
            vec![CGEventType::LeftMouseUp, CGEventType::LeftMouseDown],
            "post_expiry_live MouseDown must invalidate focus_safe before a following queued KeyDown"
        );

        // 13. Failed tap re-enable during `State::Armed` marks the `Armed ->
        // Draining` transition expired even before the clock reaches
        // `MAX_HOLD_MS`, so stale pre-expiry presses never replay after live
        // input could pass through the disabled tap.
        let armed_fail_id = arm(
            Mode::Auto,
            Armed::new(),
            vec![
                (
                    Kind::MouseDown,
                    Held(synthetic_event(CGEventType::LeftMouseDown)),
                ),
                (
                    Kind::MouseUp,
                    Held(synthetic_event(CGEventType::LeftMouseUp)),
                ),
            ],
        );
        assert_eq!(handle_tap_disabled_with(|| false), Some(armed_fail_id));
        let mut armed_fail_posted = Vec::new();
        finish_matching(Some(armed_fail_id), None, true, None, |ev| {
            armed_fail_posted.push(CGEvent::r#type(Some(ev)));
        });
        assert_eq!(
            armed_fail_posted,
            vec![CGEventType::LeftMouseUp],
            "Armed tap failure must prevent stale MouseDown from replaying while still releasing MouseUp"
        );

        // 14. During `State::Draining`, `post_locked` executes under `STATE`
        // and re-checks `tap_enabled` atomically right before posting, so a
        // tap that died just before posting aborts the pre-expiry press.
        let disabled_mid_id = arm(
            Mode::Auto,
            Armed::new(),
            vec![
                (
                    Kind::MouseDown,
                    Held(synthetic_event(CGEventType::LeftMouseDown)),
                ),
                (
                    Kind::MouseUp,
                    Held(synthetic_event(CGEventType::LeftMouseUp)),
                ),
            ],
        );
        let mut disabled_mid_posted = Vec::new();
        finish_matching_with_hooks(
            Some(disabled_mid_id),
            None,
            true,
            None,
            |_| Instant::now(),
            || false,
            |ev| {
                assert!(STATE.try_lock().is_err());
                disabled_mid_posted.push(CGEvent::r#type(Some(ev)));
            },
            |_| {},
        );
        assert_eq!(
            disabled_mid_posted,
            vec![CGEventType::LeftMouseUp],
            "dead tap detected under STATE right before post must abort pre-expiry MouseDown"
        );

        // 15. Expired Keyboard Borrow drops `post_expiry_live` `KeyDown`
        // unconditionally (even with NO preceding `MouseDown` and initial
        // `confirmed == true`), so stale cached focus can never route keys to
        // an agent window after a shortcut or system panel moved focus.
        let borrow_exp_id = arm_borrow(
            Mode::Auto,
            Armed::new(),
            vec![(
                Kind::MouseUp,
                Held(synthetic_event(CGEventType::LeftMouseUp)),
            )],
        );
        let mut borrow_exp_posted = Vec::new();
        let mut injected_key_only = false;
        finish_matching(Some(borrow_exp_id), None, true, None, |ev| {
            let kind = CGEvent::r#type(Some(ev));
            borrow_exp_posted.push(kind);
            if kind == CGEventType::LeftMouseUp && !injected_key_only {
                injected_key_only = true;
                if let State::Draining {
                    expired,
                    pending_tail,
                    held,
                    ..
                } = &mut *state()
                {
                    *expired = true;
                    held.push(Queued::post_expiry(
                        Kind::KeyDown,
                        Held(synthetic_event(CGEventType::KeyDown)),
                    ));
                    *pending_tail += 1;
                }
            }
        });
        assert_eq!(
            borrow_exp_posted,
            vec![CGEventType::LeftMouseUp],
            "expired Keyboard Borrow must drop post_expiry_live KeyDown unconditionally"
        );

        // 16. In an ordinary (non-borrow) Input Grant, a later arriving live
        // `MouseDown` behind a buffered release must NEVER discard an earlier
        // queued `post_expiry_live` `KeyDown`: all three replay in FIFO order.
        let fifo_id = arm(
            Mode::Auto,
            Armed::new(),
            vec![
                (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
                (
                    Kind::MouseUp,
                    Held(synthetic_event(CGEventType::LeftMouseUp)),
                ),
            ],
        );
        let mut fifo_posted = Vec::new();
        let mut injected_key_then_click = false;
        finish_matching(Some(fifo_id), None, true, None, |ev| {
            let kind = CGEvent::r#type(Some(ev));
            fifo_posted.push(kind);
            if kind == CGEventType::KeyUp && !injected_key_then_click {
                injected_key_then_click = true;
                assert!(expire_draining_at_limit(fifo_id));
                let live_key = synthetic_event(CGEventType::KeyDown);
                assert!(handle_seen_with(CGEventType::KeyDown, &live_key, |_| {}));
                let live_click = synthetic_event(CGEventType::LeftMouseDown);
                assert!(handle_seen_with(
                    CGEventType::LeftMouseDown,
                    &live_click,
                    |_| {}
                ));
            }
        });
        assert_eq!(
            fifo_posted,
            vec![
                CGEventType::KeyUp,
                CGEventType::LeftMouseUp,
                CGEventType::KeyDown,
                CGEventType::LeftMouseDown,
            ],
            "later live MouseDown must not discard an earlier queued post_expiry_live KeyDown"
        );

        // 17. A `tap_enabled()` IPC that returns `true` AFTER advancing past
        // `deadline` must still abort the pre-expiry press on the post-IPC
        // clock recheck, and `hold_budget(id)` returns `Ended` once `Idle`.
        let clock_cross_id = arm(
            Mode::Auto,
            Armed::new(),
            vec![
                (
                    Kind::MouseDown,
                    Held(synthetic_event(CGEventType::LeftMouseDown)),
                ),
                (
                    Kind::MouseUp,
                    Held(synthetic_event(CGEventType::LeftMouseUp)),
                ),
            ],
        );
        assert_eq!(hold_budget(clock_cross_id), HoldBudget::Unheld);
        let crossed = std::cell::Cell::new(false);
        let mut clock_cross_posted = Vec::new();
        finish_matching_with_hooks(
            Some(clock_cross_id),
            None,
            true,
            None,
            |started| {
                if crossed.get() {
                    started + Duration::from_millis(agent_screen_model::key_hold::MAX_HOLD_MS + 10)
                } else {
                    started
                }
            },
            || {
                // Simulate tap-health IPC crossing `MAX_HOLD_MS` while returning true.
                crossed.set(true);
                true
            },
            |ev| clock_cross_posted.push(CGEvent::r#type(Some(ev))),
            |_| {},
        );
        assert_eq!(
            clock_cross_posted,
            vec![CGEventType::LeftMouseUp],
            "pre-expiry MouseDown must abort when tap_enabled() crosses drain_deadline"
        );
        assert_eq!(
            hold_budget(clock_cross_id),
            HoldBudget::Ended,
            "hold_budget must report Ended once the hold returns to Idle"
        );

        // 18. Even when `handle_tap_disabled_with` succeeds in re-enabling the
        // tap during `State::Draining`, sticky `tap_broken` prevents a
        // `post_expiry_live` MouseDown ALREADY dequeued into the local drain
        // batch from replaying after a live release may have slipped past the
        // disabled tap. Trigger recovery on the SECOND `LeftMouseUp` (`live_up`),
        // when `[live_up, live_down]` is already in the local batch.
        let recover_id = arm(
            Mode::Auto,
            Armed::new(),
            vec![
                (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
                (
                    Kind::MouseUp,
                    Held(synthetic_event(CGEventType::LeftMouseUp)),
                ),
            ],
        );
        let mut recover_posted = Vec::new();
        let mut injected_live_press = false;
        let mut mouse_ups_seen = 0usize;
        let mut recovered_tap = false;
        finish_matching(Some(recover_id), None, true, None, |ev| {
            let kind = CGEvent::r#type(Some(ev));
            recover_posted.push(kind);
            if kind == CGEventType::KeyUp && !injected_live_press {
                injected_live_press = true;
                assert!(expire_draining_at_limit(recover_id));
                let live_up = synthetic_event(CGEventType::LeftMouseUp);
                assert!(handle_seen_with(CGEventType::LeftMouseUp, &live_up, |_| {}));
                let live_down = synthetic_event(CGEventType::LeftMouseDown);
                assert!(handle_seen_with(
                    CGEventType::LeftMouseDown,
                    &live_down,
                    |_| {}
                ));
            } else if kind == CGEventType::LeftMouseUp {
                mouse_ups_seen += 1;
                if mouse_ups_seen == 2 && !recovered_tap {
                    // Local batch now holds `[live_up, live_down]`; tap disables
                    // and recovers BEFORE `live_down` posts: `live_down` MUST drop!
                    recovered_tap = true;
                    assert_eq!(handle_tap_disabled_with(|| true), None);
                }
            }
        });
        assert!(recovered_tap);
        assert_eq!(
            recover_posted,
            vec![
                CGEventType::KeyUp,
                CGEventType::LeftMouseUp,
                CGEventType::LeftMouseUp,
            ],
            "recovered tap during drain must still drop buffered post_expiry_live MouseDown in local batch"
        );

        // 19. Pruning `post_expiry_live` presses on tap disable decrements
        // `pending_tail` so after the last actual release drains, fresh presses
        // pass straight through instead of being swallowed by a stale count.
        let prune_id = arm(
            Mode::Auto,
            Armed::new(),
            vec![
                (
                    Kind::MouseUp,
                    Held(synthetic_event(CGEventType::LeftMouseUp)),
                ),
                (Kind::KeyUp, Held(synthetic_event(CGEventType::KeyUp))),
            ],
        );
        let mut prune_posts = 0usize;
        finish_matching(Some(prune_id), None, true, None, |_| {
            prune_posts += 1;
            if prune_posts == 1 {
                // `KeyUp` is still pending (`pending_tail == 1`). Expire the
                // drain, buffer a `post_expiry_live` `LeftMouseDown` (`pending_tail == 2`),
                // then fire tap-disable: pruning `live_down` must drop
                // `pending_tail` back to `1` (just the remaining `KeyUp`), not leave `2`.
                assert!(expire_draining_at_limit(prune_id));
                let live_down = synthetic_event(CGEventType::LeftMouseDown);
                assert!(handle_seen_with(
                    CGEventType::LeftMouseDown,
                    &live_down,
                    |_| {}
                ));
                assert_eq!(handle_tap_disabled_with(|| true), None);
                let tail_now = match &*state() {
                    State::Draining {
                        pending_tail, held, ..
                    } => {
                        assert!(held.is_empty());
                        *pending_tail
                    }
                    _ => panic!("expected Draining"),
                };
                assert_eq!(tail_now, 1, "pruning live_down must decrement pending_tail");
            } else {
                // After `KeyUp` finishes (`pending_tail == 0`), a fresh press
                // must pass straight through instead of being swallowed by a stale count.
                let live_after = synthetic_event(CGEventType::LeftMouseDown);
                assert!(
                    !handle_seen_with(CGEventType::LeftMouseDown, &live_after, |_| {}),
                    "once last release drains after prune, fresh press must pass through even before Draining transitions to Idle"
                );
            }
        });
        assert_eq!(prune_posts, 2);

        // 20. A tap outage that recovers while `Armed` sets sticky `tap_broken`
        // so `hold_active_with`, `hold_status_with`, and `post_while_armed_with`
        // immediately reject further key authorization AND the subsequent drain
        // drops held presses and only drains releases.
        let armed_recover_id = arm(
            Mode::Auto,
            Armed::new(),
            vec![
                (
                    Kind::MouseDown,
                    Held(synthetic_event(CGEventType::LeftMouseDown)),
                ),
                (
                    Kind::MouseUp,
                    Held(synthetic_event(CGEventType::LeftMouseUp)),
                ),
            ],
        );
        assert_eq!(handle_tap_disabled_with(|| true), None);
        assert!(
            !hold_active_with(armed_recover_id, || true),
            "recovered tap outage while Armed must mark hold inactive"
        );
        assert!(
            !hold_status_with(armed_recover_id, || true).0,
            "recovered tap outage while Armed must report active == false"
        );
        let mut posted_after_recover = false;
        assert!(
            post_while_armed_with(
                armed_recover_id,
                || true,
                |active, _, _| active,
                || posted_after_recover = true,
            )
            .is_err(),
            "recovered tap outage while Armed must reject key authorization"
        );
        assert!(!posted_after_recover);
        let mut armed_recover_posted = Vec::new();
        finish_matching(Some(armed_recover_id), None, true, None, |ev| {
            armed_recover_posted.push(CGEvent::r#type(Some(ev)));
        });
        assert_eq!(
            armed_recover_posted,
            vec![CGEventType::LeftMouseUp],
            "recovered tap outage while Armed must still prevent held MouseDown replay"
        );

        // 21. `hold_status_with` returns `(false, false, false)` (never
        // fabricating `grace_over == true`) when a tap fails with zero user
        // events or after the hold ends, AND `post_while_armed_with` holds
        // `STATE` across authorization + post.
        let status_id = arm_borrow(Mode::Yolo, Armed::new(), Vec::new());
        let mut posted_under_lock = false;
        assert_eq!(
            post_while_armed_with(
                status_id,
                || true,
                |active, grace, holding| active && !grace && !holding,
                || {
                    posted_under_lock = matches!(STATE.try_lock(), Err(TryLockError::WouldBlock));
                }
            ),
            Ok(())
        );
        assert!(
            posted_under_lock,
            "post_while_armed_with must hold STATE across post"
        );
        assert_eq!(handle_tap_disabled_with(|| false), Some(status_id));
        assert_eq!(
            hold_status_with(status_id, || false),
            (false, false, false),
            "failed tap with zero user events must not fabricate grace_over == true"
        );
        let mut posted_after_fail = false;
        assert_eq!(
            post_while_armed_with(
                status_id,
                || false,
                |active, _, _| active,
                || posted_after_fail = true,
            ),
            Err((false, false, false))
        );
        assert!(!posted_after_fail);
        finish_matching(Some(status_id), None, false, None, |_| {});
        assert_eq!(
            hold_status_with(status_id, || true),
            (false, false, false),
            "ended hold with zero user events must not fabricate grace_over == true"
        );
        reset_test_state();
    }
}
