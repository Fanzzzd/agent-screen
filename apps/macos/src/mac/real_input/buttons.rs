use crate::mac::clock::{Stamp, ns};
use agent_screen_model::key_hold::UserButtons;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventType};
use std::sync::atomic::{AtomicU64, Ordering};

/// Lock-free per-button tracker packing `(last_ts << 2) | (held << 1) | delivered`
/// into one `AtomicU64` per physical mouse button (0 = Left, 1 = Right,
/// 2 = Middle, 3..31 = auxiliary buttons). Separating physical button numbers
/// and comparing HID event timestamps prevents an auxiliary button release from
/// clearing a still-held middle press, and prevents an older passed event on
/// the passive `ListenOnly` observer thread from clobbering a newer swallowed
/// event reported from the active `private-press` tap thread.
pub(super) struct UserButtonState {
    slots: [AtomicU64; 32],
}

impl UserButtonState {
    const DELIVERED: u64 = 1;
    const HELD: u64 = 2;
    const MAX_TS: u64 = (1u64 << 62) - 1;

    pub(super) const fn new() -> Self {
        Self {
            slots: [const { AtomicU64::new(0) }; 32],
        }
    }

    const fn slot_bit(slot: usize) -> u8 {
        match slot {
            0 => LEFT,
            1 => RIGHT,
            _ => OTHER,
        }
    }

    const fn pack(ts: u64, delivered: bool, held: bool) -> u64 {
        (ts << 2) | if held { Self::HELD } else { 0 } | if delivered { Self::DELIVERED } else { 0 }
    }

    fn update_slot(
        &self,
        slot: usize,
        timestamp: Option<Stamp>,
        change: impl Fn(&mut UserButtons),
    ) {
        if slot >= self.slots.len() {
            return;
        }
        let bit = Self::slot_bit(slot);
        let ts = timestamp.map(|t| ns(t).min(Self::MAX_TS));
        // The closure returns None to leave a newer timestamp alone: that refusal is
        // the expected `Err`.
        self.slots[slot]
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |raw| {
                let prev_ts = raw >> 2;
                let new_ts = match ts {
                    Some(t) if t < prev_ts => return None,
                    Some(t) => t.max(prev_ts),
                    None => prev_ts,
                };
                let mut buttons = UserButtons {
                    delivered: if (raw & Self::DELIVERED) != 0 { bit } else { 0 },
                    held: if (raw & Self::HELD) != 0 { bit } else { 0 },
                };
                change(&mut buttons);
                Some(Self::pack(
                    new_ts,
                    (buttons.delivered & bit) != 0,
                    (buttons.held & bit) != 0,
                ))
            })
            .ok();
    }

    pub(super) fn on_delivered_at(&self, slot: usize, down: bool, timestamp: Option<Stamp>) {
        let bit = Self::slot_bit(slot);
        self.update_slot(slot, timestamp, |b| b.on_delivered(bit, down));
    }

    pub(super) fn on_held(&self, slot: usize, down: bool) {
        let bit = Self::slot_bit(slot);
        self.update_slot(slot, None, |b| b.on_held(bit, down));
    }

    pub(super) fn on_replayed(&self, slot: usize, down: bool, timestamp: Option<Stamp>) {
        let bit = Self::slot_bit(slot);
        self.update_slot(slot, timestamp, |b| b.on_replayed(bit, down));
    }

    pub(super) fn clear_held(&self) {
        for slot in &self.slots {
            slot.fetch_and(!Self::HELD, Ordering::SeqCst);
        }
    }

    pub(super) fn snapshot(&self) -> UserButtons {
        let mut delivered = 0u8;
        let mut held = 0u8;
        for (idx, slot) in self.slots.iter().enumerate() {
            let raw = slot.load(Ordering::SeqCst);
            let bit = Self::slot_bit(idx);
            if (raw & Self::DELIVERED) != 0 {
                delivered |= bit;
            }
            if (raw & Self::HELD) != 0 {
                held |= bit;
            }
        }
        UserButtons { delivered, held }
    }
}

/// The user's mouse buttons as `UserButtons` packs them: a press macOS has
/// takes precedence over releasing our synthetic button, and one the armed
/// hold swallowed does not. Lock-free, as the observer tap's callback
/// updates it.
static USER_DOWN: UserButtonState = UserButtonState::new();

pub(super) const LEFT: u8 = UserButtons::LEFT;

pub(super) const RIGHT: u8 = UserButtons::RIGHT;

pub(super) const OTHER: u8 = UserButtons::OTHER;

pub(super) fn buttons() -> UserButtons {
    USER_DOWN.snapshot()
}

/// The user holds a mouse button, as the observer saw it or the armed hold
/// swallowed it.
pub(crate) fn user_button_down() -> bool {
    button_down_except(None)
}

pub(crate) fn button_down_except(except: Option<u8>) -> bool {
    USER_DOWN.slots.iter().enumerate().any(|(i, slot)| {
        Some(i) != except.map(usize::from)
            && slot.load(Ordering::SeqCst) & (UserButtonState::DELIVERED | UserButtonState::HELD)
                != 0
    })
}

/// Test helper: note one delivered mouse button transition by event type alone.
#[cfg(test)]
pub(crate) fn user_buttons(kind: CGEventType) {
    user_buttons_at(kind, default_button_number(kind), None);
}

/// Note the button transition carried by a real or held `CGEvent`, preserving
/// its physical `MouseEventButtonNumber` and HID timestamp.
pub(crate) fn user_buttons_event(event: &CGEvent, timestamp: Option<Stamp>) {
    if let Some((down, slot)) = event_button_slot(event) {
        USER_DOWN.on_delivered_at(slot, down, timestamp);
    }
}

#[cfg(test)]
pub(super) fn default_button_number(kind: CGEventType) -> i64 {
    match kind {
        CGEventType::LeftMouseDown | CGEventType::LeftMouseUp => 0,
        CGEventType::RightMouseDown | CGEventType::RightMouseUp => 1,
        CGEventType::OtherMouseDown | CGEventType::OtherMouseUp => 2,
        _ => 0,
    }
}

pub(super) fn user_buttons_at(kind: CGEventType, button_number: i64, timestamp: Option<Stamp>) {
    if let Some((down, slot)) = button_slot_change(kind, button_number) {
        USER_DOWN.on_delivered_at(slot, down, timestamp);
    }
}

pub(super) fn event_button_slot(event: &CGEvent) -> Option<(bool, usize)> {
    let kind = CGEvent::r#type(Some(event));
    let button_number =
        CGEvent::integer_value_field(Some(event), CGEventField::MouseEventButtonNumber);
    button_slot_change(kind, button_number)
}

pub(crate) fn button_slot_change(kind: CGEventType, button_number: i64) -> Option<(bool, usize)> {
    Some(match kind {
        CGEventType::LeftMouseDown => (true, 0),
        CGEventType::LeftMouseUp => (false, 0),
        CGEventType::RightMouseDown => (true, 1),
        CGEventType::RightMouseUp => (false, 1),
        CGEventType::OtherMouseDown => (
            true,
            usize::try_from(button_number.clamp(2, 31)).unwrap_or(2),
        ),
        CGEventType::OtherMouseUp => (
            false,
            usize::try_from(button_number.clamp(2, 31)).unwrap_or(2),
        ),
        _ => return None,
    })
}

/// Note a button change the armed hold swallowed: macOS has not seen it, so
/// a loan still releases its own button. Lock-free so callers invoke it inside
/// `armed_hold`'s `STATE` critical section alongside `held.push`.
pub(crate) fn held_user_buttons(event: &CGEvent) {
    if let Some((down, slot)) = event_button_slot(event) {
        USER_DOWN.on_held(slot, down);
    }
}

/// Does macOS still need this specific button's release?
pub(crate) fn owes_release(event: &CGEvent) -> bool {
    event_button_slot(event).is_some_and(|(down, slot)| {
        !down && USER_DOWN.slots[slot].load(Ordering::SeqCst) & UserButtonState::DELIVERED != 0
    })
}

/// The armed hold posted a held button change to macOS.
pub(crate) fn replayed_user_buttons(event: &CGEvent, timestamp: Option<Stamp>) {
    if let Some((down, slot)) = event_button_slot(event) {
        USER_DOWN.on_replayed(slot, down, timestamp);
    }
}

/// The armed hold is over: presses it never replayed are gone.
pub(crate) fn clear_held_user_buttons() {
    USER_DOWN.clear_held();
}
