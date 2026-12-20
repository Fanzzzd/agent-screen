use super::STATE;
use super::events::flags;
use super::{Down, Held, State};
use crate::mac::input::Forwarder;
use crate::mac::{cg, native};
use objc2_app_kit::{NSEvent, NSEventType};
use objc2_core_graphics::CGEventFlags;
use std::collections::VecDeque;

/// The display the Viewer shows, if any.
pub(crate) fn shown_display() -> Option<u32> {
    STATE.with(|s| {
        s.try_borrow()
            .ok()
            .and_then(|s| s.display.as_ref().map(|(d, _)| *d))
    })
}

pub(super) fn release_after_takeover(display: u32) {
    let plan = STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut s) => Ok(plan_release_after_takeover(&mut s, display)),
        Err(_) => Err(()),
    });
    let Ok(plan) = plan else {
        native::main_async(move || release_after_takeover(display));
        return;
    };
    let Some(plan) = plan else { return };
    if plan.sent_keys {
        tracing::debug!("viewer: keys released as the Takeover ended");
    }
    execute_release_plan(plan);
}

/// Discard the held key events; a release of a key held down goes nowhere.
/// Queued key-ups and modifier reconciliation run strictly outside `STATE`.
pub(super) fn clear_held() {
    let plan = STATE.with(|s| {
        // Busy inside an event: the generation tells the drain they're stale.
        let Ok(mut s) = s.try_borrow_mut() else {
            return None;
        };
        let dropped = std::mem::take(&mut s.held);
        s.held_since = None;
        let count = dropped.len();
        if count == 0 {
            return None;
        }
        let keys = dropped_keys_from(&dropped);
        let mut plan = ReleasePlan::default();
        plan_forget_downs(&mut s, &keys, &mut plan);
        tracing::debug!("viewer: {count} held key event(s) dropped");
        Some(plan)
    });
    if let Some(plan) = plan {
        execute_release_plan(plan);
    }
}

/// Held key events dropped: a press never sent has its release go
/// nowhere; a release of a key sent down goes out, as does the modifiers'
/// state after a held modifier change, so no key stays down in the target.
pub(super) fn forget_downs(s: &mut State, dropped: &VecDeque<Held>) {
    let shown = s.display.clone();
    let mut modifier = None;
    for held in dropped {
        let code = held.event.keyCode();
        match held.event.r#type() {
            // A repeat keeps the way its key's press went: a press sent
            // as the key still gets its release.
            NSEventType::KeyDown => {
                s.downs.entry(code).or_insert(Down::Kept);
            }
            NSEventType::KeyUp => {
                if s.downs.remove(&code) == Some(Down::Raw)
                    && let Some((display, forwarder)) = &shown
                {
                    let bounds = cg::display_bounds(*display);
                    forwarder.key(code, false, flags(&held.event), bounds);
                }
            }
            NSEventType::FlagsChanged => modifier = Some(code),
            _ => {}
        }
    }
    if let (Some(code), Some((_, forwarder))) = (modifier, &shown) {
        forwarder.flags_changed(code, modifiers_now());
    }
}

/// The modifiers held on the keyboard now.
fn modifiers_now() -> CGEventFlags {
    CGEventFlags(NSEvent::modifierFlags_class().0 as u64)
}

/// OS-free description of one held keyboard event dropped during cleanup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DroppedKey {
    KeyDown(u16),
    KeyUp(u16, u64),
    FlagsChanged(u16),
}

pub(super) fn dropped_keys_from(dropped: &VecDeque<Held>) -> Vec<DroppedKey> {
    dropped
        .iter()
        .filter_map(|held| {
            let code = held.event.keyCode();
            match held.event.r#type() {
                NSEventType::KeyDown => Some(DroppedKey::KeyDown(code)),
                NSEventType::KeyUp => Some(DroppedKey::KeyUp(code, flags(&held.event).0)),
                NSEventType::FlagsChanged => Some(DroppedKey::FlagsChanged(code)),
                _ => None,
            }
        })
        .collect()
}

pub(super) struct ReleasePlan<F> {
    pub(super) key_ups: Vec<(u32, F, u16, u64)>,
    pub(super) flags_changed: Option<(F, u16)>,
    sent_keys: bool,
    had_dropped: bool,
}

impl<F> Default for ReleasePlan<F> {
    fn default() -> Self {
        Self {
            key_ups: Vec::new(),
            flags_changed: None,
            sent_keys: false,
            had_dropped: false,
        }
    }
}

/// Apply `forget_downs` semantics to `dropped` without calling into forwarders
/// while `STATE` is borrowed: a repeat `KeyDown` keeps an existing `Down::Raw`,
/// a queued `KeyUp` releases its `Down::Raw` with its flags, and a queued
/// `FlagsChanged` schedules modifier reconciliation.
fn plan_forget_downs<F: Clone>(
    s: &mut State<F>,
    dropped: &[DroppedKey],
    plan: &mut ReleasePlan<F>,
) {
    let shown = s.display.clone();
    let mut modifier = None;
    for held in dropped {
        match *held {
            // A repeat keeps the way its key's press went: a press sent
            // as the key still gets its release.
            DroppedKey::KeyDown(code) => {
                s.downs.entry(code).or_insert(Down::Kept);
            }
            DroppedKey::KeyUp(code, raw_flags) => {
                if s.downs.remove(&code) == Some(Down::Raw)
                    && let Some((display, forwarder)) = &shown
                {
                    plan.key_ups
                        .push((*display, forwarder.clone(), code, raw_flags));
                    plan.sent_keys = true;
                }
            }
            DroppedKey::FlagsChanged(code) => modifier = Some(code),
        }
    }
    if let (Some(code), Some((_, forwarder))) = (modifier, &shown) {
        plan.flags_changed = Some((forwarder.clone(), code));
    }
}

/// Schedule key-up for every key the shown target got the press of.
fn plan_release_downs<F: Clone>(s: &mut State<F>, plan: &mut ReleasePlan<F>) {
    let shown = s.display.clone();
    for (code, down) in &mut s.downs {
        if *down == Down::Raw {
            if let Some((display, forwarder)) = &shown {
                plan.key_ups.push((*display, forwarder.clone(), *code, 0));
                plan.sent_keys = true;
            }
            *down = Down::UpSent;
        }
    }
}

/// Execute every side effect of a [`ReleasePlan`] strictly outside `STATE`'s
/// `RefCell` borrow.
pub(super) fn execute_release_plan(plan: ReleasePlan<Forwarder>) {
    for (display, forwarder, code, raw_flags) in plan.key_ups {
        forwarder.key(
            code,
            false,
            CGEventFlags(raw_flags),
            cg::display_bounds(display),
        );
    }
    if let Some((forwarder, code)) = plan.flags_changed {
        forwarder.flags_changed(code, modifiers_now());
    }
}

pub(super) fn plan_release_after_takeover<F: Clone>(
    s: &mut State<F>,
    display: u32,
) -> Option<ReleasePlan<F>> {
    if s.display.as_ref().map(|(d, _)| *d) != Some(display) {
        return None;
    }
    let mut plan = ReleasePlan::default();
    plan_release_downs(s, &mut plan);
    Some(plan)
}

fn plan_release_all<F: Clone>(s: &mut State<F>, dropped: &[DroppedKey]) -> ReleasePlan<F> {
    let mut plan = ReleasePlan {
        had_dropped: !dropped.is_empty(),
        ..ReleasePlan::default()
    };
    s.held_since = None;
    plan_forget_downs(s, dropped, &mut plan);
    plan_release_downs(s, &mut plan);
    // The next display's keys wait for its own lookup.
    s.gave_up = false;
    plan
}

pub(super) fn apply_show_plan<F: Clone>(
    s: &mut State<F>,
    display: Option<(u32, F)>,
    dropped: &[DroppedKey],
) -> ReleasePlan<F> {
    let id = |d: &Option<(u32, F)>| d.as_ref().map(|(id, _)| *id);
    let old_display = id(&s.display);
    let plan = if old_display != id(&display) {
        let plan = plan_release_all(s, dropped);
        if let Some(old_id) = old_display
            && (plan.sent_keys || plan.had_dropped)
        {
            tracing::debug!("viewer: keys released on display {old_id} (display changed)");
        }
        plan
    } else {
        ReleasePlan::default()
    };
    if display.is_none() {
        s.content = None;
    }
    s.display = display;
    plan
}

pub(super) fn apply_layout_plan<F: Clone>(
    s: &mut State<F>,
    content: Option<[f64; 4]>,
    blocked: bool,
    dropped: &[DroppedKey],
) -> (bool, ReleasePlan<F>) {
    let newly_blocked = !s.blocked && blocked;
    s.content = content;
    s.blocked = blocked;
    let plan = if newly_blocked {
        let plan = plan_release_all(s, dropped);
        if let Some((display_id, _)) = &s.display
            && (plan.sent_keys || plan.had_dropped)
        {
            tracing::debug!(
                "viewer: keys released on display {display_id} (modal sheet blocked viewer)"
            );
        }
        plan
    } else {
        ReleasePlan::default()
    };
    (newly_blocked, plan)
}
