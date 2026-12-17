//! The armed hold of a grant the Autonomy Mode opened (ADR 0025; the rules
//! are `agent_screen_model::key_hold::Armed`). An active tap at the HID
//! level, enabled from the grant's start until the pointer, front app and
//! focused window are back. It holds nothing while nothing of the user's
//! arrives. Their first key, modifier change or press is held, and ends
//! the grant in Auto; once the user's window is confirmed key again, what
//! it held goes out in order, a press at the nearest visible point to
//! the pointer's saved position.
//! Where that window can't be confirmed key, the key downs are dropped:
//! losing what the user typed beats sending it to an agent's window.
//!
//! Agent Screen's own events carry `real_input::TAG`, `key_hold`'s tag or
//! this module's, and pass. Grants the user opened with Allow keep the
//! listen-only observer and no hold.

mod delivery;
mod replay;
mod tap;
pub(crate) use delivery::{finish, finish_id, finish_id_checked};

#[cfg(test)]
mod tests;

use self::delivery::{finish_matching_with_hooks, is_release};
use self::tap::{TAP, install, seen, tap_still_enabled};
use super::clock::Held;
use agent_screen_model::autonomy::Mode;
use agent_screen_model::key_hold::{Armed, Kind};
use objc2_core_graphics::{CGEvent, CGEventTapLocation, CGEventType};
use parking_lot::Mutex;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Marks the user's events this module sends on: "ASAH".
pub(crate) const TAG: i64 = 0x4153_4148;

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
pub(crate) struct TurnWait(());

impl Drop for TurnWait {
    fn drop(&mut self) {
        TURN_WAIT.store(false, Ordering::SeqCst);
    }
}

/// Mark a loan waiting for an App Turn until the guard drops.
pub(crate) fn turn_wait() -> TurnWait {
    TURN_WAIT.store(true, Ordering::SeqCst);
    TurnWait(())
}

/// What the last hold did, for `debugAutonomy`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stats {
    pub events: usize,
    pub key_downs: usize,
    /// From the first held event to the release.
    pub ms: u64,
    pub sent: bool,
    pub discarded: usize,
}

static LAST: Mutex<Option<Stats>> = Mutex::new(None);

pub(crate) fn last() -> Option<Stats> {
    *LAST.lock()
}

/// `debugAutonomy holdFails`, the e2e instance only: `start` fails as if
/// the tap couldn't be made.
static DEBUG_FAIL: AtomicBool = AtomicBool::new(false);

pub(crate) fn debug_fail(on: bool) {
    DEBUG_FAIL.store(on, Ordering::Relaxed);
}

pub(crate) fn debug_failing() -> bool {
    DEBUG_FAIL.load(Ordering::Relaxed)
}

/// `debugAutonomy injectKey`, the e2e instance only: hand the armed hold a
/// press and release of `keycode` as its tap would see the user's, with
/// nothing posted to the system. True when the hold kept the press; a key
/// it didn't keep goes nowhere.
pub(crate) fn debug_key(keycode: u16) -> bool {
    if !armed() {
        return false;
    }
    let mut kept = false;
    for (down, kind) in [(true, CGEventType::KeyDown), (false, CGEventType::KeyUp)] {
        let Some(event) = CGEvent::new_keyboard_event(None, keycode, down) else {
            return kept;
        };
        // SAFETY: `seen` reads the event and keeps a copy of what it holds; the proxy and context are unused.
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

/// Arm the hold for a grant `mode` opened. False when the tap can't be
/// installed: a mode then opens no grant, as nothing would hold the
/// user's keys.
pub(crate) fn start(mode: Mode) -> bool {
    start_id(mode).is_some()
}

/// Arm the hold and return its unique id, or None when the tap can't be
/// installed or enabled, or while a previous hold is still armed or draining.
pub(crate) fn start_id(mode: Mode) -> Option<u64> {
    start_id_inner(mode, false)
}

/// As `start_id`, for Keyboard Borrow (where the agent's window temporarily
/// takes keyboard focus so an expired unconfirmed hold must never pass
/// `KeyDown` straight through to the agent window).
pub(crate) fn start_borrow_id(mode: Mode) -> Option<u64> {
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
        |id| {
            if !super::real_input::start_hold(id, borrow) {
                return false;
            }
            CGEvent::tap_enable(&tap.0, true);
            CGEvent::tap_is_enabled(&tap.0)
        },
        || CGEvent::tap_enable(&tap.0, false),
    )
}

fn start_id_with(
    mode: Mode,
    borrow: bool,
    enable_and_check: impl FnOnce(u64) -> bool,
    disable: impl FnOnce(),
) -> Option<u64> {
    let mut s = state();
    if !matches!(*s, State::Idle) {
        drop(s);
        tracing::warn!("armed hold: previous hold is still armed or draining; refusing new grant");
        return None;
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    super::activation_hold::set_slot(super::activation_hold::Slot::ArmedHold, true);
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
    if !enable_and_check(id) {
        super::real_input::drained(id);
        *s = State::Idle;
        super::activation_hold::set_slot(super::activation_hold::Slot::ArmedHold, false);
        disable();
        drop(s);
        tracing::warn!("armed hold: the tap didn't turn on; no grant");
        return None;
    }
    drop(s);
    tracing::info!("armed hold: on ({})", mode.as_str());
    Some(id)
}

/// Lifecycle budget of hold `id`, distinguishing an active unheld hold from
/// a timed hold and from one that already expired, failed its tap, or returned
/// to `Idle` (where hand-back must NOT invent a fresh focus-restore budget).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HoldBudget {
    Unheld,
    Until(Instant),
    Ended,
}

/// Inspect hold `id`'s active hand-back budget under `STATE`.
pub(crate) fn hold_budget(id: u64) -> HoldBudget {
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
pub(crate) fn within_hold_budget(id: u64, fallback_deadline: Instant) -> bool {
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
/// failure, and its `CGEventTap` is still enabled. Returns false if the hard
/// timeout (`limit_later`) already released the hold or if the tap died.
pub(crate) fn hold_active(id: u64) -> bool {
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
pub(crate) fn with_state_lock<R>(f: impl FnOnce() -> R) -> R {
    let _s = state();
    f()
}

/// Atomically inspect `(hold_active, grace_over, holding)` for hold `id` under
/// ONE `STATE` lock so `hold_lost` and `grace_over` can never diverge across
/// watchdog expiry. Never fabricates `grace_over == true` when the tap fails
/// or the hold ends with zero user events (which would misreport `HoldLost` as
/// `UserTouched` in YOLO).
pub(crate) fn hold_status(id: u64) -> (bool, bool, bool) {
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
                .is_some_and(|deadline| crate::num::elapsed_ms(*started) >= deadline);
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
pub(crate) fn post_while_armed(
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
                .is_some_and(|deadline| crate::num::elapsed_ms(*started) >= deadline);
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
pub(crate) fn armed() -> bool {
    matches!(*state(), State::Armed { .. })
}

/// Whether it holds anything: no new loan starts then.
pub(crate) fn holding() -> bool {
    matches!(&*state(), State::Armed { armed, .. } if armed.first().is_some())
}

/// In YOLO, whether `HELD_GRACE_MS` passed since the first held event; in
/// Auto, whether anything is held.
pub(crate) fn grace_over() -> bool {
    match &*state() {
        State::Armed {
            armed,
            mode,
            started,
            ..
        } => armed
            .deadline(*mode)
            .is_some_and(|deadline| crate::num::elapsed_ms(*started) >= deadline),
        _ => false,
    }
}

/// How many events it holds.
pub(crate) fn held() -> usize {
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
pub(crate) fn disarm_if_empty() -> bool {
    let mut s = state();
    match &*s {
        State::Idle => {
            if let Some(tap) = TAP.get() {
                CGEvent::tap_enable(&tap.0, false);
            }
            true
        }
        State::Armed { id, held, .. } if held.is_empty() => {
            super::real_input::drained(*id);
            *s = State::Idle;
            super::activation_hold::set_slot(super::activation_hold::Slot::ArmedHold, false);
            if let Some(tap) = TAP.get() {
                CGEvent::tap_enable(&tap.0, false);
            }
            super::real_input::clear_held_user_buttons();
            tracing::info!("armed hold: off, nothing held");
            true
        }
        State::Armed { .. } | State::Draining { .. } => false,
    }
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
        replay::ReplayPointer::Fixed(None),
        false,
        None,
        |_| Instant::now(),
        tap_still_enabled,
        post,
        |_| {},
    );
    if outcome.took_armed {
        tracing::warn!("armed hold: held for the limit; letting go");
        return true;
    }
    if expire_draining_at_limit(id) {
        tracing::warn!("armed hold: drain reached the limit; disabled tap");
        return true;
    }
    false
}

/// However the restoration or drain goes, the hold lets go at `deadline`
/// (`MAX_HOLD_MS` after the first held event, never shifted by thread startup
/// latency), dropping key downs and disabling the tap even if draining.
fn limit_later(id: u64, deadline: Instant) {
    let spawned = std::thread::Builder::new()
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
    if let Err(why) = spawned {
        tracing::warn!("armed hold: could not start the limit timer for hold {id}: {why}");
    }
}

/// In YOLO, the operation ends `HELD_GRACE_MS` after the first held event.
fn grace_later(id: u64) {
    let spawned = std::thread::Builder::new()
        .name("armed-hold-grace".into())
        .spawn(move || {
            std::thread::sleep(Duration::from_millis(
                agent_screen_model::user_activity::HELD_GRACE_MS,
            ));
            let current = matches!(&*state(), State::Armed { id: now, .. } if *now == id);
            if current {
                tracing::info!("armed hold: the grace after the user's first held input is over");
                dispatch2::DispatchQueue::main()
                    .exec_async(|| super::native::send(super::native::Native::GraceOver));
            }
        });
    if let Err(why) = spawned {
        tracing::warn!("armed hold: could not start the grace timer for hold {id}: {why}");
    }
}
