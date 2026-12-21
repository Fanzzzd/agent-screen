//! Input lock rules while Red Glow occupies the user's pointer or keyboard.
//!
//! Discards user mouse and keyboard events except Agent Screen's own tagged
//! events, `⌃⌥⌘.` (`UnlockStopChord`), safe releases of pre-lock keys, buttons,
//! and modifiers, and automatic unlock at `MAX_LOCK_MS`.

use crate::autonomy::{FLAG_COMMAND, FLAG_CONTROL, FLAG_OPTION, FLAG_SHIFT, Mode, stop_chord};
use alloc::collections::BTreeSet;

/// Dead-man switch upper bound for a single locked input span, in ms.
pub const MAX_LOCK_MS: u64 = 8_000;

/// Bounded wait for a pre-lock held button or modifier to clear, in ms.
pub const BUSY_WAIT_MS: u64 = 300;

/// Poll interval during `BUSY_WAIT_MS`, in ms.
pub const BUSY_POLL_MS: u64 = 15;

/// Whether a mode-opened grant acquires the hard input lock immediately on
/// grant open (YOLO) or defers locking until Auto's 400 ms Armed lead ends.
#[must_use]
pub const fn lock_at_grant_open(mode: Mode) -> bool {
    matches!(mode, Mode::Yolo)
}

bitflags::bitflags! {
    /// Device-independent keyboard modifiers tracked across an input lock.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Modifiers: u64 {
        const SHIFT = FLAG_SHIFT;
        const CONTROL = FLAG_CONTROL;
        const OPTION = FLAG_OPTION;
        const COMMAND = FLAG_COMMAND;
        const STOP_CHORD = FLAG_CONTROL | FLAG_OPTION | FLAG_COMMAND;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockEvent {
    Ours,
    KeyDown {
        keycode: u16,
        mods: Modifiers,
        is_repeat: bool,
    },
    KeyUp {
        keycode: u16,
    },
    Modifiers {
        mods: Modifiers,
        /// The physical modifier bit that transitioned (from macOS virtual
        /// keycode), or `Modifiers::empty()` when unknown / non-tracked.
        changed: Modifiers,
    },
    MouseDown {
        slot: u8,
    },
    MouseUp {
        slot: u8,
    },
    PointerOrScroll,
    Other,
}

/// How the boundary event that triggered `LockAction::UnlockExpired` is handled
/// once the lock releases: pre-lock releases pass through so keys, buttons, and
/// modifiers never stick, while other boundary events are swallowed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpiryEvent {
    Swallow,
    Pass,
    PassMouseUpAtSaved,
    PassModifiers(Modifiers),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockAction {
    Pass,
    /// Pre-lock mouse button release: relocate to the saved user pointer before
    /// passing so it clears button state without hitting an Agent Display.
    PassMouseUpAtSaved,
    /// Pre-lock modifier release: replace `Modifiers::all()` bits with this mask
    /// (preserving non-modifier flags) so in-lock modifiers never leak.
    PassModifiers(Modifiers),
    Swallow,
    UnlockStopChord,
    UnlockExpired(ExpiryEvent),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputLock {
    started_ms: u64,
    max_lock_ms: u64,
    prelock_buttons: u32,
    prelock_mods: Modifiers,
    swallowed_keys: BTreeSet<u16>,
    swallowed_buttons: u32,
    released_prelock_buttons: u32,
    swallowed_mods: Modifiers,
    released_prelock_mods: Modifiers,
    held_mods: Modifiers,
    swallowed_events: usize,
    swallowed_key_downs: usize,
}

impl InputLock {
    /// Start a lock at `now_ms`, clamped to `MAX_LOCK_MS`, recording physical
    /// mouse buttons (`1 << slot`) and modifiers already held.
    #[must_use]
    pub fn new(
        now_ms: u64,
        max_lock_ms: u64,
        prelock_buttons: u32,
        prelock_mods: Modifiers,
    ) -> Self {
        Self {
            started_ms: now_ms,
            max_lock_ms: max_lock_ms.min(MAX_LOCK_MS),
            prelock_buttons,
            prelock_mods,
            swallowed_keys: BTreeSet::new(),
            swallowed_buttons: 0,
            released_prelock_buttons: 0,
            swallowed_mods: Modifiers::empty(),
            released_prelock_mods: Modifiers::empty(),
            held_mods: prelock_mods,
            swallowed_events: 0,
            swallowed_key_downs: 0,
        }
    }

    /// Union live hardware button and modifier state sampled immediately after
    /// the HID tap finishes enabling, so any press that landed between the
    /// initial snapshot and tap activation is still treated as pre-lock unless
    /// the tap already swallowed its press or passed its release.
    pub fn union_post_enable(&mut self, live_buttons: u32, live_mods: Modifiers) {
        let extra_buttons = live_buttons & !self.swallowed_buttons & !self.released_prelock_buttons;
        self.prelock_buttons |= extra_buttons;
        let extra_mods = (live_mods - self.swallowed_mods) - self.released_prelock_mods;
        self.prelock_mods |= extra_mods;
        self.held_mods |= extra_mods;
    }

    #[must_use]
    pub const fn deadline_ms(&self) -> u64 {
        self.started_ms.saturating_add(self.max_lock_ms)
    }

    #[must_use]
    pub const fn expired(&self, now_ms: u64) -> bool {
        now_ms >= self.deadline_ms()
    }

    #[must_use]
    pub const fn swallowed_events(&self) -> usize {
        self.swallowed_events
    }

    #[must_use]
    pub const fn swallowed_key_downs(&self) -> usize {
        self.swallowed_key_downs
    }

    #[must_use]
    pub const fn held_mods(&self) -> Modifiers {
        self.held_mods
    }

    #[must_use]
    pub fn see(&mut self, event: LockEvent, now_ms: u64) -> LockAction {
        if event == LockEvent::Ours {
            return LockAction::Pass;
        }
        if let LockEvent::KeyDown { keycode, mods, .. } = event {
            let effective = mods | self.held_mods;
            if stop_chord(keycode, effective.bits()) {
                return LockAction::UnlockStopChord;
            }
        }
        if self.expired(now_ms) {
            return LockAction::UnlockExpired(self.boundary_on_expiry(event));
        }
        match event {
            LockEvent::Ours | LockEvent::Other => LockAction::Pass,
            LockEvent::KeyDown {
                keycode, is_repeat, ..
            } => {
                // Autorepeat KeyDown can fire for a key already held before the
                // lock started; never add repeats to `swallowed_keys`, or its
                // later KeyUp would be dropped and leave the key stuck.
                if !is_repeat {
                    self.swallowed_keys.insert(keycode);
                    self.swallowed_key_downs += 1;
                }
                self.swallowed_events += 1;
                LockAction::Swallow
            }
            LockEvent::KeyUp { keycode } => {
                if self.swallowed_keys.remove(&keycode) {
                    self.swallowed_events += 1;
                    LockAction::Swallow
                } else {
                    LockAction::Pass
                }
            }
            LockEvent::MouseDown { slot } => {
                if let Some(bit) = slot_bit(slot) {
                    self.prelock_buttons &= !bit;
                    self.released_prelock_buttons |= bit;
                    self.swallowed_buttons |= bit;
                }
                self.swallowed_events += 1;
                LockAction::Swallow
            }
            LockEvent::MouseUp { slot } => {
                if self.release_mouse_up(slot) {
                    LockAction::PassMouseUpAtSaved
                } else {
                    self.swallowed_events += 1;
                    LockAction::Swallow
                }
            }
            LockEvent::Modifiers { mods, changed } => {
                if let Some(remaining) = self.handle_modifiers(mods, changed) {
                    LockAction::PassModifiers(remaining)
                } else {
                    self.swallowed_events += 1;
                    LockAction::Swallow
                }
            }
            LockEvent::PointerOrScroll => {
                self.swallowed_events += 1;
                LockAction::Swallow
            }
        }
    }

    fn release_mouse_up(&mut self, slot: u8) -> bool {
        let Some(bit) = slot_bit(slot) else {
            return false;
        };
        if self.swallowed_buttons & bit != 0 {
            self.swallowed_buttons &= !bit;
            return false;
        }
        if self.prelock_buttons & bit != 0 || self.released_prelock_buttons & bit == 0 {
            self.prelock_buttons &= !bit;
            self.released_prelock_buttons |= bit;
            return true;
        }
        false
    }

    fn handle_modifiers(&mut self, mods: Modifiers, changed: Modifiers) -> Option<Modifiers> {
        self.held_mods = mods;
        if !changed.is_empty() {
            if mods.contains(changed) {
                let other_down =
                    ((mods - changed) - self.swallowed_mods) - self.released_prelock_mods;
                self.prelock_mods |= other_down;
                if !self.prelock_mods.contains(changed) {
                    self.swallowed_mods |= changed;
                    self.released_prelock_mods |= changed;
                }
                return None;
            }
            if self.swallowed_mods.contains(changed) {
                self.swallowed_mods.remove(changed);
                if self.prelock_mods.contains(changed) {
                    self.prelock_mods.remove(changed);
                    self.released_prelock_mods |= changed;
                    return Some(self.prelock_mods.intersection(mods));
                }
                return None;
            }
            if self.prelock_mods.contains(changed) || !self.released_prelock_mods.contains(changed)
            {
                self.prelock_mods.remove(changed);
                self.released_prelock_mods |= changed;
                return Some(self.prelock_mods.intersection(mods));
            }
            return None;
        }
        if !self.prelock_mods.is_empty() && !mods.contains(self.prelock_mods) {
            let dropped = self.prelock_mods - mods;
            let remaining = mods.intersection(self.prelock_mods);
            self.prelock_mods = remaining;
            self.released_prelock_mods |= dropped;
            return Some(remaining);
        }
        None
    }

    fn boundary_on_expiry(&mut self, event: LockEvent) -> ExpiryEvent {
        match event {
            LockEvent::Ours | LockEvent::Other => ExpiryEvent::Pass,
            LockEvent::KeyUp { keycode } => {
                if self.swallowed_keys.remove(&keycode) {
                    ExpiryEvent::Swallow
                } else {
                    ExpiryEvent::Pass
                }
            }
            LockEvent::MouseUp { slot } => {
                if self.release_mouse_up(slot) {
                    ExpiryEvent::PassMouseUpAtSaved
                } else {
                    ExpiryEvent::Swallow
                }
            }
            LockEvent::Modifiers { mods, changed } => {
                if let Some(remaining) = self.handle_modifiers(mods, changed) {
                    ExpiryEvent::PassModifiers(remaining)
                } else {
                    ExpiryEvent::Swallow
                }
            }
            LockEvent::KeyDown { .. }
            | LockEvent::MouseDown { .. }
            | LockEvent::PointerOrScroll => ExpiryEvent::Swallow,
        }
    }
}

const fn slot_bit(slot: u8) -> Option<u32> {
    if slot < 32 { Some(1_u32 << slot) } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD_KEYCODE: u16 = 47;

    #[test]
    fn tagged_events_always_pass_even_past_expiry() {
        let mut lock = InputLock::new(100, 1_000, 0, Modifiers::empty());
        assert_eq!(lock.see(LockEvent::Ours, 200), LockAction::Pass);
        assert_eq!(lock.see(LockEvent::Ours, 5_000), LockAction::Pass);
        assert_eq!(lock.swallowed_events(), 0);
    }

    #[test]
    fn in_lock_user_input_is_swallowed_and_paired_releases_are_discarded() {
        let mut lock = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
        assert_eq!(
            lock.see(LockEvent::PointerOrScroll, 120),
            LockAction::Swallow
        );
        assert_eq!(
            lock.see(
                LockEvent::KeyDown {
                    keycode: 0,
                    mods: Modifiers::empty(),
                    is_repeat: false,
                },
                130
            ),
            LockAction::Swallow
        );
        assert_eq!(
            lock.see(LockEvent::KeyUp { keycode: 0 }, 140),
            LockAction::Swallow
        );
        assert_eq!(
            lock.see(LockEvent::MouseDown { slot: 0 }, 150),
            LockAction::Swallow
        );
        assert_eq!(
            lock.see(LockEvent::MouseUp { slot: 0 }, 160),
            LockAction::Swallow
        );
        assert_eq!(lock.swallowed_events(), 5);
        assert_eq!(lock.swallowed_key_downs(), 1);
    }

    #[test]
    fn prelock_key_button_and_modifier_releases_pass_safely() {
        let mut lock = InputLock::new(
            100,
            MAX_LOCK_MS,
            1 << 0,
            Modifiers::SHIFT | Modifiers::COMMAND,
        );
        assert_eq!(
            lock.see(LockEvent::KeyUp { keycode: 12 }, 150),
            LockAction::Pass
        );
        assert_eq!(
            lock.see(LockEvent::MouseUp { slot: 0 }, 160),
            LockAction::PassMouseUpAtSaved
        );
        assert_eq!(
            lock.see(LockEvent::MouseUp { slot: 0 }, 165),
            LockAction::Swallow
        );
        assert_eq!(
            lock.see(
                LockEvent::Modifiers {
                    mods: Modifiers::SHIFT | Modifiers::COMMAND | Modifiers::OPTION,
                    changed: Modifiers::OPTION,
                },
                170
            ),
            LockAction::Swallow
        );
        assert_eq!(
            lock.see(
                LockEvent::Modifiers {
                    mods: Modifiers::COMMAND | Modifiers::OPTION,
                    changed: Modifiers::SHIFT,
                },
                180
            ),
            LockAction::PassModifiers(Modifiers::COMMAND)
        );
        assert_eq!(
            lock.see(
                LockEvent::Modifiers {
                    mods: Modifiers::OPTION,
                    changed: Modifiers::COMMAND,
                },
                190
            ),
            LockAction::PassModifiers(Modifiers::empty())
        );
        assert_eq!(
            lock.see(
                LockEvent::Modifiers {
                    mods: Modifiers::empty(),
                    changed: Modifiers::OPTION,
                },
                200
            ),
            LockAction::Swallow
        );
    }

    #[test]
    fn left_and_right_same_modifier_release_clears_held_mods() {
        let mut lock = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
        assert_eq!(
            lock.see(
                LockEvent::Modifiers {
                    mods: Modifiers::STOP_CHORD,
                    changed: Modifiers::COMMAND,
                },
                120
            ),
            LockAction::Swallow
        );
        assert_eq!(lock.held_mods(), Modifiers::STOP_CHORD);
        // Releasing one Command key while the other stays down keeps COMMAND.
        assert_eq!(
            lock.see(
                LockEvent::Modifiers {
                    mods: Modifiers::STOP_CHORD,
                    changed: Modifiers::COMMAND,
                },
                130
            ),
            LockAction::Swallow
        );
        // Releasing the second Command key clears COMMAND cleanly.
        let ctrl_opt = Modifiers::CONTROL | Modifiers::OPTION;
        assert_eq!(
            lock.see(
                LockEvent::Modifiers {
                    mods: ctrl_opt,
                    changed: Modifiers::COMMAND,
                },
                140
            ),
            LockAction::Swallow
        );
        assert_eq!(lock.held_mods(), ctrl_opt);
        assert_eq!(
            lock.see(
                LockEvent::KeyDown {
                    keycode: PERIOD_KEYCODE,
                    mods: ctrl_opt,
                    is_repeat: false,
                },
                150
            ),
            LockAction::Swallow
        );
    }

    #[test]
    fn stop_chord_unlocks_immediately_by_event_flags_or_tracked_modifiers() {
        let mut lock = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
        assert_eq!(
            lock.see(
                LockEvent::KeyDown {
                    keycode: PERIOD_KEYCODE,
                    mods: Modifiers::STOP_CHORD,
                    is_repeat: false,
                },
                200
            ),
            LockAction::UnlockStopChord
        );

        let mut lock2 = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
        assert_eq!(
            lock2.see(
                LockEvent::Modifiers {
                    mods: Modifiers::CONTROL,
                    changed: Modifiers::CONTROL,
                },
                120
            ),
            LockAction::Swallow
        );
        assert_eq!(
            lock2.see(
                LockEvent::Modifiers {
                    mods: Modifiers::CONTROL | Modifiers::OPTION,
                    changed: Modifiers::OPTION,
                },
                130
            ),
            LockAction::Swallow
        );
        assert_eq!(
            lock2.see(
                LockEvent::Modifiers {
                    mods: Modifiers::STOP_CHORD,
                    changed: Modifiers::COMMAND,
                },
                140
            ),
            LockAction::Swallow
        );
        assert_eq!(
            lock2.see(
                LockEvent::KeyDown {
                    keycode: PERIOD_KEYCODE,
                    mods: Modifiers::empty(),
                    is_repeat: false,
                },
                150
            ),
            LockAction::UnlockStopChord
        );
    }

    #[test]
    fn dead_man_timeout_clamps_to_max_lock_and_unlocks_at_deadline() {
        let mut lock = InputLock::new(1_000, 99_999, 0, Modifiers::empty());
        assert_eq!(lock.deadline_ms(), 1_000 + MAX_LOCK_MS);
        assert!(!lock.expired(1_000 + MAX_LOCK_MS - 1));
        assert!(lock.expired(1_000 + MAX_LOCK_MS));
        assert_eq!(
            lock.see(LockEvent::PointerOrScroll, 1_000 + MAX_LOCK_MS - 1),
            LockAction::Swallow
        );
        assert_eq!(
            lock.see(LockEvent::PointerOrScroll, 1_000 + MAX_LOCK_MS),
            LockAction::UnlockExpired(ExpiryEvent::Swallow)
        );
    }

    #[test]
    fn prelock_autorepeat_does_not_swallow_eventual_key_up_during_or_at_expiry() {
        // Key 12 was already held before the lock started; macOS delivers an
        // autorepeat KeyDown during the lock, then the user releases key 12.
        let mut lock = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
        assert_eq!(
            lock.see(
                LockEvent::KeyDown {
                    keycode: 12,
                    mods: Modifiers::empty(),
                    is_repeat: true,
                },
                200
            ),
            LockAction::Swallow
        );
        assert_eq!(lock.swallowed_key_downs(), 0);
        assert_eq!(
            lock.see(LockEvent::KeyUp { keycode: 12 }, 300),
            LockAction::Pass
        );

        // Same pre-lock key released right at/after expiry must still pass!
        let mut lock_exp = InputLock::new(100, 500, 1 << 0, Modifiers::SHIFT);
        assert_eq!(
            lock_exp.see(
                LockEvent::KeyDown {
                    keycode: 12,
                    mods: Modifiers::empty(),
                    is_repeat: true,
                },
                200
            ),
            LockAction::Swallow
        );
        assert_eq!(
            lock_exp.see(LockEvent::KeyUp { keycode: 12 }, 600),
            LockAction::UnlockExpired(ExpiryEvent::Pass)
        );
        assert_eq!(
            lock_exp.see(LockEvent::MouseUp { slot: 0 }, 600),
            LockAction::UnlockExpired(ExpiryEvent::PassMouseUpAtSaved)
        );
        assert_eq!(
            lock_exp.see(
                LockEvent::Modifiers {
                    mods: Modifiers::empty(),
                    changed: Modifiers::SHIFT,
                },
                600
            ),
            LockAction::UnlockExpired(ExpiryEvent::PassModifiers(Modifiers::empty()))
        );
    }

    #[test]
    fn press_between_snapshot_and_tap_enable_still_releases_cleanly() {
        // Button 0 and Shift were pressed AFTER the initial snapshot (both 0)
        // and BEFORE the HID tap began intercepting; the app saw both downs.
        let mut lock = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());

        // Even before post-enable refresh runs, releasing button 0 passes once
        // and swallows any duplicate release.
        assert_eq!(
            lock.see(LockEvent::MouseUp { slot: 0 }, 120),
            LockAction::PassMouseUpAtSaved
        );
        assert_eq!(
            lock.see(LockEvent::MouseUp { slot: 0 }, 125),
            LockAction::Swallow
        );

        // User presses Command in-lock while pre-tap Shift is still held:
        // Shift is discovered as pre-lock and Command is tracked as swallowed.
        assert_eq!(
            lock.see(
                LockEvent::Modifiers {
                    mods: Modifiers::SHIFT | Modifiers::COMMAND,
                    changed: Modifiers::COMMAND,
                },
                130
            ),
            LockAction::Swallow
        );
        // Releasing Shift passes through with Command stripped out.
        assert_eq!(
            lock.see(
                LockEvent::Modifiers {
                    mods: Modifiers::COMMAND,
                    changed: Modifiers::SHIFT,
                },
                140
            ),
            LockAction::PassModifiers(Modifiers::empty())
        );
        // Releasing Command (pressed in-lock) is swallowed.
        assert_eq!(
            lock.see(
                LockEvent::Modifiers {
                    mods: Modifiers::empty(),
                    changed: Modifiers::COMMAND,
                },
                150
            ),
            LockAction::Swallow
        );

        // Direct pre-tap Shift release with no intervening in-lock modifier
        // press (before union_post_enable) also passes through cleanly.
        let mut lock2 = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
        assert_eq!(
            lock2.see(
                LockEvent::Modifiers {
                    mods: Modifiers::empty(),
                    changed: Modifiers::SHIFT,
                },
                120
            ),
            LockAction::PassModifiers(Modifiers::empty())
        );
        assert_eq!(
            lock2.see(
                LockEvent::Modifiers {
                    mods: Modifiers::empty(),
                    changed: Modifiers::SHIFT,
                },
                125
            ),
            LockAction::Swallow
        );

        // union_post_enable captures pre-tap held modifiers without misclassifying
        // an in-lock press as pre-lock.
        let mut lock3 = InputLock::new(100, MAX_LOCK_MS, 0, Modifiers::empty());
        assert_eq!(
            lock3.see(
                LockEvent::Modifiers {
                    mods: Modifiers::OPTION,
                    changed: Modifiers::OPTION,
                },
                110
            ),
            LockAction::Swallow
        );
        lock3.union_post_enable(1 << 1, Modifiers::SHIFT | Modifiers::OPTION);
        assert_eq!(
            lock3.see(
                LockEvent::Modifiers {
                    mods: Modifiers::OPTION,
                    changed: Modifiers::empty(),
                },
                120
            ),
            LockAction::PassModifiers(Modifiers::empty())
        );
        assert_eq!(
            lock3.see(
                LockEvent::Modifiers {
                    mods: Modifiers::empty(),
                    changed: Modifiers::OPTION,
                },
                130
            ),
            LockAction::Swallow
        );
        assert_eq!(
            lock3.see(LockEvent::MouseUp { slot: 1 }, 140),
            LockAction::PassMouseUpAtSaved
        );
    }

    #[test]
    fn in_lock_press_and_repeat_still_swallow_matching_release_even_at_expiry() {
        let mut lock = InputLock::new(100, 500, 0, Modifiers::empty());
        assert_eq!(
            lock.see(
                LockEvent::KeyDown {
                    keycode: 13,
                    mods: Modifiers::empty(),
                    is_repeat: false,
                },
                200
            ),
            LockAction::Swallow
        );
        assert_eq!(
            lock.see(
                LockEvent::KeyDown {
                    keycode: 13,
                    mods: Modifiers::empty(),
                    is_repeat: true,
                },
                250
            ),
            LockAction::Swallow
        );
        assert_eq!(lock.swallowed_key_downs(), 1);
        assert_eq!(
            lock.see(LockEvent::KeyUp { keycode: 13 }, 600),
            LockAction::UnlockExpired(ExpiryEvent::Swallow)
        );
    }

    #[test]
    fn only_yolo_locks_at_grant_open_preserving_auto_lead() {
        assert!(lock_at_grant_open(Mode::Yolo));
        assert!(!lock_at_grant_open(Mode::Auto));
        assert!(!lock_at_grant_open(Mode::Ask));
    }
}
