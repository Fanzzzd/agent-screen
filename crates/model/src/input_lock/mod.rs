//! Input lock rules while Red Glow occupies the user's pointer or keyboard.
//!
//! Discards user mouse and keyboard events except Agent Screen's own tagged
//! events, `⌃⌥⌘.` (`UnlockStopChord`), safe releases of pre-lock keys, buttons,
//! and modifiers, and automatic unlock at `MAX_LOCK_MS`.

#[cfg(test)]
mod tests;

use crate::autonomy::{FLAG_COMMAND, FLAG_CONTROL, FLAG_OPTION, FLAG_SHIFT, Mode, stop_chord};
use alloc::collections::BTreeSet;

/// Dead-man switch upper bound for a single locked input span, in ms.
pub const MAX_LOCK_MS: u64 = 8_000;

/// Bounded wait for a pre-lock held button or modifier to clear, in ms.
pub const BUSY_WAIT_MS: u64 = 300;

/// Poll interval during `BUSY_WAIT_MS`, in ms.
pub const BUSY_POLL_MS: u64 = 15;

/// `kCGEventFlagMaskAlphaShift` (Caps Lock).
pub const FLAG_ALPHA_SHIFT: u64 = 0x0001_0000;

/// `kCGEventFlagMaskSecondaryFn` (Fn key).
pub const FLAG_SECONDARY_FN: u64 = 0x0080_0000;

/// Hardware virtual keycodes for all physical macOS modifier keys:
/// Right/Left Command (54/55), Left/Right Shift (56/60), Caps Lock (57),
/// Left/Right Option (58/61), Left/Right Control (59/62), and Fn (63).
pub const MODIFIER_KEYCODES: [u16; 10] = [54, 55, 56, 57, 58, 59, 60, 61, 62, 63];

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
        const ALPHA_SHIFT = FLAG_ALPHA_SHIFT;
        const SHIFT = FLAG_SHIFT;
        const CONTROL = FLAG_CONTROL;
        const OPTION = FLAG_OPTION;
        const COMMAND = FLAG_COMMAND;
        const SECONDARY_FN = FLAG_SECONDARY_FN;
        const STOP_CHORD = FLAG_CONTROL | FLAG_OPTION | FLAG_COMMAND;
    }
}

const ALL_MODIFIER_BITS: [Modifiers; 6] = [
    Modifiers::ALPHA_SHIFT,
    Modifiers::SHIFT,
    Modifiers::CONTROL,
    Modifiers::OPTION,
    Modifiers::COMMAND,
    Modifiers::SECONDARY_FN,
];

/// Map a macOS virtual modifier keycode to its device-independent modifier bit.
#[must_use]
pub const fn modifier_for_keycode(keycode: u16) -> Modifiers {
    match keycode {
        54 | 55 => Modifiers::COMMAND,
        56 | 60 => Modifiers::SHIFT,
        57 => Modifiers::ALPHA_SHIFT,
        58 | 61 => Modifiers::OPTION,
        59 | 62 => Modifiers::CONTROL,
        63 => Modifiers::SECONDARY_FN,
        _ => Modifiers::empty(),
    }
}

const fn mod_keycode_bit(keycode: u16) -> u16 {
    if keycode >= 54 && keycode <= 63 {
        1_u16 << (keycode - 54)
    } else {
        0
    }
}

const fn mod_keycodes_for(bit: Modifiers) -> u16 {
    match bit {
        Modifiers::COMMAND => mod_keycode_bit(54) | mod_keycode_bit(55),
        Modifiers::SHIFT => mod_keycode_bit(56) | mod_keycode_bit(60),
        Modifiers::ALPHA_SHIFT => mod_keycode_bit(57),
        Modifiers::OPTION => mod_keycode_bit(58) | mod_keycode_bit(61),
        Modifiers::CONTROL => mod_keycode_bit(59) | mod_keycode_bit(62),
        Modifiers::SECONDARY_FN => mod_keycode_bit(63),
        _ => 0,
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
        /// Hardware virtual keycode from `FlagsChanged` (e.g. `56` Left Shift,
        /// `60` Right Shift), or `None` when unknown.
        keycode: Option<u16>,
        /// Whether `keycode` is down after this transition (from device-side
        /// modifier flags), or `None` when side state is unavailable.
        pressed: Option<bool>,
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
    swallowed_mod_keycodes: u16,
    ambiguous_mods: Modifiers,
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
            swallowed_mod_keycodes: 0,
            ambiguous_mods: Modifiers::empty(),
            released_prelock_mods: Modifiers::empty(),
            held_mods: prelock_mods,
            swallowed_events: 0,
            swallowed_key_downs: 0,
        }
    }

    /// Union live hardware button, modifier flag, and per-keycode modifier
    /// state sampled immediately after the HID tap finishes enabling, so any
    /// press that landed between the initial snapshot and tap activation is
    /// still treated as pre-lock. If any physical keycode for a modifier flag
    /// is down and was NOT swallowed, that flag enters `prelock_mods` even when
    /// its left/right sibling keycode was swallowed in-lock.
    pub fn union_post_enable(
        &mut self,
        live_buttons: u32,
        live_mods: Modifiers,
        live_mod_keycodes: &[u16],
    ) {
        let extra_buttons = live_buttons & !self.swallowed_buttons & !self.released_prelock_buttons;
        self.prelock_buttons |= extra_buttons;

        let mut extra_mods = Modifiers::empty();
        for &kc in live_mod_keycodes {
            if !self.is_swallowed_mod_keycode(kc) {
                let bit = modifier_for_keycode(kc);
                if !bit.is_empty()
                    && !self.released_prelock_mods.contains(bit)
                    && !self.ambiguous_mods.contains(bit)
                {
                    extra_mods |= bit;
                }
            }
        }
        for bit in ALL_MODIFIER_BITS {
            if live_mods.contains(bit)
                && !self.released_prelock_mods.contains(bit)
                && !self.has_swallowed_mod_for(bit)
                && !self.ambiguous_mods.contains(bit)
            {
                extra_mods |= bit;
            }
        }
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
            LockEvent::Modifiers {
                mods,
                keycode,
                pressed,
            } => {
                if let Some(remaining) = self.handle_modifiers(mods, keycode, pressed) {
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

    const fn is_swallowed_mod_keycode(&self, keycode: u16) -> bool {
        let bit = mod_keycode_bit(keycode);
        bit != 0 && self.swallowed_mod_keycodes & bit != 0
    }

    const fn has_swallowed_mod_for(&self, modifier: Modifiers) -> bool {
        self.swallowed_mod_keycodes & mod_keycodes_for(modifier) != 0
    }

    fn insert_swallowed_mod_keycode(&mut self, keycode: u16) {
        self.swallowed_mod_keycodes |= mod_keycode_bit(keycode);
    }

    fn remove_swallowed_mod_keycode(&mut self, keycode: u16) -> bool {
        let bit = mod_keycode_bit(keycode);
        let had = bit != 0 && self.swallowed_mod_keycodes & bit != 0;
        self.swallowed_mod_keycodes &= !bit;
        had
    }

    fn clear_swallowed_mods_for(&mut self, modifier: Modifiers) {
        self.swallowed_mod_keycodes &= !mod_keycodes_for(modifier);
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

    fn drop_cleared_prelock_mods(&mut self, mods: Modifiers) -> Option<Modifiers> {
        let tracked = self.prelock_mods | self.ambiguous_mods;
        if !tracked.is_empty() && !mods.contains(tracked) {
            let dropped = tracked - mods;
            self.prelock_mods &= mods;
            self.ambiguous_mods &= mods;
            self.released_prelock_mods |= dropped;
            return Some(self.prelock_mods.intersection(mods));
        }
        None
    }

    fn discover_other_prelock_mods(&mut self, mods: Modifiers, changed: Modifiers) {
        for bit in ALL_MODIFIER_BITS {
            if bit != changed
                && mods.contains(bit)
                && !self.has_swallowed_mod_for(bit)
                && !self.released_prelock_mods.contains(bit)
                && !self.ambiguous_mods.contains(bit)
            {
                self.prelock_mods |= bit;
            }
        }
    }

    fn record_swallowed_mod_down(&mut self, mods: Modifiers, kc: u16, changed: Modifiers) {
        self.discover_other_prelock_mods(mods, changed);
        self.insert_swallowed_mod_keycode(kc);
    }

    fn handle_sibling_still_held_up(&mut self, kc: u16, changed: Modifiers) {
        if changed == Modifiers::ALPHA_SHIFT {
            return;
        }
        let was_swallowed = self.remove_swallowed_mod_keycode(kc);
        if (!was_swallowed || !self.has_swallowed_mod_for(changed))
            && !self.released_prelock_mods.contains(changed)
            && !self.ambiguous_mods.contains(changed)
        {
            self.prelock_mods |= changed;
        }
    }

    fn clear_modifier_bit(
        &mut self,
        mods: Modifiers,
        kc: u16,
        changed: Modifiers,
    ) -> Option<Modifiers> {
        let was_swallowed = self.remove_swallowed_mod_keycode(kc);
        self.clear_swallowed_mods_for(changed);
        let was_prelock = self.prelock_mods.contains(changed);
        let was_ambiguous = self.ambiguous_mods.contains(changed);
        self.prelock_mods.remove(changed);
        self.ambiguous_mods.remove(changed);
        if was_prelock || was_ambiguous {
            self.released_prelock_mods |= changed;
            return Some(self.prelock_mods.intersection(mods));
        }
        if !was_swallowed && !self.released_prelock_mods.contains(changed) {
            self.released_prelock_mods |= changed;
            return Some(self.prelock_mods.intersection(mods));
        }
        self.released_prelock_mods |= changed;
        None
    }

    fn handle_modifiers(
        &mut self,
        mods: Modifiers,
        keycode: Option<u16>,
        pressed: Option<bool>,
    ) -> Option<Modifiers> {
        let prev_held = self.held_mods;
        self.held_mods = mods;
        let Some(kc) = keycode else {
            return self.drop_cleared_prelock_mods(mods);
        };
        let changed = modifier_for_keycode(kc);
        if changed.is_empty() {
            return self.drop_cleared_prelock_mods(mods);
        }
        if !mods.contains(changed) {
            return self.clear_modifier_bit(mods, kc, changed);
        }
        match pressed {
            Some(true) => {
                self.record_swallowed_mod_down(mods, kc, changed);
                None
            }
            Some(false) => {
                self.handle_sibling_still_held_up(kc, changed);
                None
            }
            None => {
                if self.is_swallowed_mod_keycode(kc) {
                    self.handle_sibling_still_held_up(kc, changed);
                } else if self.has_swallowed_mod_for(changed) || prev_held.contains(changed) {
                    // Ambiguous side-flags while `changed` is already high:
                    // `kc` may be a pre-lock sibling releasing while another
                    // keycode keeps the bit set. Do not mark `kc` swallowed,
                    // and fail safe so the final 1 -> 0 transition passes.
                    self.discover_other_prelock_mods(mods, changed);
                    if !self.released_prelock_mods.contains(changed) {
                        self.ambiguous_mods |= changed;
                    }
                } else {
                    self.record_swallowed_mod_down(mods, kc, changed);
                }
                None
            }
        }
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
            LockEvent::Modifiers {
                mods,
                keycode,
                pressed,
            } => {
                if let Some(remaining) = self.handle_modifiers(mods, keycode, pressed) {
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
