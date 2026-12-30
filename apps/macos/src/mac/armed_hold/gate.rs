//! Lock-free gates and tap-enable serialization for `armed_hold`.
//!
//! Strict lock hierarchy (acyclic):
//! - `POST_GATE` -> `STATE` -> `{}`
//! - `POST_GATE` -> `glow_place::SHOWN` -> `{}`
//! - `MOUSE_GATE` -> `real_input::TURN` -> `{}`
//! - `TAP_CTRL` -> `{}`
//! - `WATCHDOG_MU` -> `{}`

use super::dispatch_mods_changed;
use super::tap::TAP;
use crate::mac::glow_place;
use agent_screen_model::glow::place::SCREENS_CHANGED;
use agent_screen_model::input_lock::Modifiers;
use objc2_core_foundation::CFMachPort;
use objc2_core_graphics::CGEvent;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Identifies one active hard input lock for scoped unlock and liveness checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LockId(pub(super) u64);

impl LockId {
    pub(super) const fn raw(self) -> u64 {
        self.0
    }

    #[cfg(test)]
    pub(crate) const fn for_test(id: u64) -> Self {
        Self(id)
    }
}

/// Why atomic sequence-checked lock acquisition refused to proceed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AcquireError {
    /// `EMERGENCY_SEQ` advanced before or during lock acquisition.
    EmergencyStopped,
    /// Watchdog, HID tap, `PointerTurn`, or another active lock prevented setup.
    Unavailable,
}

impl AcquireError {
    pub(crate) const fn reason(self) -> &'static str {
        match self {
            Self::EmergencyStopped => "the grant was stopped by emergency unlock",
            Self::Unavailable => "the input lock could not start, so nothing was sent",
        }
    }
}

/// Serializes `CGEvent::tap_enable` / `tap_is_enabled` IPC outside `STATE` so
/// concurrent unlock and relock calls can never leave the tap out of sync with
/// `LOCKED`. Leaf lock: never nests with `STATE`, `POST_GATE`, `MOUSE_GATE`,
/// or `real_input::TURN`.
pub(super) static TAP_CTRL: Mutex<()> = Mutex::new(());
static TAP_SYNC_PENDING: AtomicBool = AtomicBool::new(false);

/// Serializes final authorization verification + `CGEvent::post` for real
/// mouse/gesture/direct posts against lock invalidation (`POST_GATE` -> `STATE`)
/// and against the Red Glow leaving. Emergency unlock waits for it, so nothing
/// that may block runs under it but the post itself.
pub(super) static POST_GATE: Mutex<()> = Mutex::new(());

/// Serializes `detach_mouse_if` (`MOUSE_GATE` -> `TURN`) against emergency
/// `force_associate_mouse` (no `TURN`), independent of `STATE` and `TAP_CTRL`.
static MOUSE_GATE: Mutex<()> = Mutex::new(());

pub(super) static LOCKED: AtomicBool = AtomicBool::new(false);
pub(super) static ACTIVE_LOCK_ID: AtomicU64 = AtomicU64::new(0);
pub(super) static EMERGENCY_SEQ: AtomicU64 = AtomicU64::new(0);
/// See `stop_chords`.
static STOP_CHORDS: AtomicU64 = AtomicU64::new(0);
pub(super) static HELD_STOP_MODS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn locked() -> bool {
    LOCKED.load(Ordering::Acquire)
}

/// Lock-free check that `id` is still the active hard input lock generation.
pub(crate) fn is_lock_active(id: LockId) -> bool {
    LOCKED.load(Ordering::Acquire) && ACTIVE_LOCK_ID.load(Ordering::Acquire) == id.raw()
}

/// Monotonic counter incremented synchronously on every emergency unlock.
pub(crate) fn emergency_seq() -> u64 {
    EMERGENCY_SEQ.load(Ordering::Acquire)
}

/// How often the user pressed the Stop chord. A grant that began before a
/// press leaves the pointer and front app to them, however its return is
/// timed. A dead-man timeout is no press.
pub(crate) fn stop_chords() -> u64 {
    STOP_CHORDS.load(Ordering::SeqCst)
}

pub(crate) fn note_stop_chord() {
    STOP_CHORDS.fetch_add(1, Ordering::SeqCst);
}

/// Lock-free authorization handle tying a running Input Loan to its queue
/// cancellation flag, its exact hard input lock generation (`LockId`) and the
/// Red Glow it started under.
#[derive(Clone, Copy)]
pub(crate) struct LoanGate<'a> {
    pub(crate) ok: &'a AtomicBool,
    pub(crate) lock_id: LockId,
    pub(crate) cover: glow_place::Pass,
}

impl LoanGate<'_> {
    /// Whether the loan still holds the user's input, under the glow it
    /// started under.
    pub(in crate::mac) fn holds(self) -> bool {
        is_lock_active(self.lock_id) && self.cover.stands()
    }

    /// Whether the loan may still act, else why not. Reads atomics only, so it
    /// can be asked last, after everything that may block.
    pub(crate) fn live(self) -> Result<(), &'static str> {
        if !self.cover.stands() {
            Err(SCREENS_CHANGED)
        } else if !self.ok.load(Ordering::SeqCst) || !is_lock_active(self.lock_id) {
            Err("the loan was cancelled")
        } else {
            Ok(())
        }
    }

    pub(crate) fn valid(self) -> bool {
        self.live().is_ok()
    }

    /// Atomically verify authorization and the glow, and post under
    /// `POST_GATE`, so neither emergency unlock (`StopChord` / dead-man
    /// timeout) nor the glow leaving can come between the final check and
    /// `CGEvent::post`, nor allow any post afterward.
    pub(crate) fn post(self, send: impl FnOnce()) -> bool {
        self.post_while(|| self.ok.load(Ordering::SeqCst), send)
    }

    /// As `post`, for the move that takes a held button off what it would
    /// drop on: it may go out though the loan was cancelled.
    pub(in crate::mac) fn post_cancelled(self, send: impl FnOnce()) -> bool {
        self.post_while(|| true, send)
    }

    fn post_while(self, ok: impl FnOnce() -> bool, send: impl FnOnce()) -> bool {
        let _gate = POST_GATE.lock();
        if !ok() || !self.holds() {
            return false;
        }
        send();
        true
    }
}

/// Run `f` with no gated event on its way out. `f` must not block.
pub(in crate::mac) fn between_posts<R>(f: impl FnOnce() -> R) -> R {
    let _gate = POST_GATE.lock();
    f()
}

/// Serialize mouse detach and emergency mouse reassociation without touching
/// `STATE` or `TAP_CTRL`.
pub(in crate::mac) fn with_mouse_gate<R>(f: impl FnOnce() -> R) -> R {
    let _gate = MOUSE_GATE.lock();
    f()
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

pub(super) fn clear_held_stop_mods() {
    if HELD_STOP_MODS.swap(0, Ordering::AcqRel) != 0 {
        dispatch_mods_changed();
    }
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
pub(super) fn disable_tap_nonblocking(tap: &CFMachPort) {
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
