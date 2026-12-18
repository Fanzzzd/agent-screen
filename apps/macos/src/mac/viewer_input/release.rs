use super::STATE;
use super::events::{AfterList, flags};
use super::{Down, Held, State, report_input_with, send_input};
use crate::mac::click_diagnostics::Click;
use crate::mac::input::Forwarder;
use crate::mac::{cg, native};
use agent_screen_model::viewer_gesture::{Admission, Cancel, Post};
use objc2_app_kit::{NSEvent, NSEventType};
use objc2_core_graphics::CGEventFlags;
use std::collections::VecDeque;

/// The display the Viewer shows, if any.
pub(super) fn shown_display() -> Option<u32> {
    STATE.with(|s| {
        s.try_borrow()
            .ok()
            .and_then(|s| s.display.as_ref().map(|(d, _)| *d))
    })
}

/// A Takeover ended on `display`: any held mouse press and keys the target
/// got the press of come up there now, as their releases may never reach the
/// Viewer. Always bumps the private-tap epoch when `display` is shown so a
/// tap press queued before handback cannot land after Takeover ends. Retries
/// only for the same `display` if `STATE` is currently borrowed.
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
    crate::mac::real_input::cancel_release();
    if plan.sent_keys {
        tracing::debug!("viewer: keys released as the Takeover ended");
    }
    execute_release_plan(plan, "takeover ended");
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
        execute_release_plan(plan, "held keys dropped");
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

/// Deferred adapter effects. The gesture has already ended.
pub(super) struct ReleasePlan<F> {
    pub(super) release: Option<(F, Post, Option<Click>)>,
    pub(super) key_ups: Vec<(u32, F, u16, u64)>,
    pub(super) flags_changed: Option<(F, u16)>,
    pub(super) notify: Option<(F, u32, bool)>,
    pub(super) after: Option<AfterList>,
    sent_keys: bool,
    had_dropped: bool,
}

impl<F> Default for ReleasePlan<F> {
    fn default() -> Self {
        Self {
            release: None,
            key_ups: Vec::new(),
            flags_changed: None,
            notify: None,
            after: None,
            sent_keys: false,
            had_dropped: false,
        }
    }
}

pub(super) fn cancel<F: Clone>(
    s: &mut State<F>,
    notify: bool,
    cause: Cancel,
    plan: &mut ReleasePlan<F>,
) {
    let end = s.gesture.lock().cancel(cause);
    if let Some(up) = end {
        plan.release = s
            .display
            .as_ref()
            .map(|(_, f)| (f.clone(), up, s.click.take()));
        plan.after = s.front_after_release.take();
    }
    if notify
        && (end.is_some() || (cause == Cancel::Reset && s.reported.is_some_and(|(_, held)| held)))
    {
        report_input_with(s, |f, d, held| {
            plan.notify = Some((f.clone(), d, held));
        });
    }
}

fn plan_release_mouse<F: Clone>(s: &mut State<F>, notify: bool, plan: &mut ReleasePlan<F>) {
    cancel(s, notify, Cancel::Reset, plan);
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
pub(super) fn execute_release_plan(plan: ReleasePlan<Forwarder>, reason: &str) {
    if let Some((forwarder, display, held)) = plan.notify {
        send_input(&forwarder, display, false, held);
    }
    if let Some((forwarder, post, click)) = plan.release {
        crate::mac::real_input::stop_tracking(post.token);
        tracing::debug!("viewer: released held mouse press ({reason})");
        forwarder.viewer_post(post, 1, CGEventFlags::empty(), click);
    }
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
    drop(plan.after);
}

pub(super) fn plan_release_after_takeover<F: Clone>(
    s: &mut State<F>,
    display: u32,
) -> Option<ReleasePlan<F>> {
    if s.display.as_ref().map(|(d, _)| *d) != Some(display) {
        return None;
    }
    let mut plan = ReleasePlan::default();
    s.gesture.lock().invalidate();
    plan_release_mouse(s, true, &mut plan);
    plan_release_downs(s, &mut plan);
    Some(plan)
}

/// The display changes or a modal sheet blocks the Viewer: any held mouse
/// button and keys sent down to the shown display come up there, and held
/// lookup keys are reconciled and dropped.
fn plan_release_all<F: Clone>(
    s: &mut State<F>,
    notify: bool,
    dropped: &[DroppedKey],
) -> ReleasePlan<F> {
    let mut plan = ReleasePlan {
        had_dropped: !dropped.is_empty(),
        ..ReleasePlan::default()
    };
    plan_release_mouse(s, notify, &mut plan);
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
    let mut plan = if old_display != id(&display) {
        let plan = plan_release_all(s, false, dropped);
        if let Some(old_id) = old_display
            && (plan.sent_keys || plan.had_dropped)
        {
            tracing::debug!("viewer: keys released on display {old_id} (display changed)");
        }
        plan
    } else {
        // Same-ID reshow: shell's viewer_back does not clear Takeover's held
        // watch for the same display, so notify `held = false` here.
        let mut plan = ReleasePlan::default();
        plan_release_mouse(s, true, &mut plan);
        plan
    };
    if display.is_none() {
        s.content = None;
    }
    s.display = display;
    s.reported = None;
    s.click = None;
    // A press on a list that never comes up holds no key.
    let stale_after = s.front_after_release.take();
    if plan.after.is_none() {
        plan.after = stale_after;
    }
    plan
}

pub(super) fn apply_layout_plan<F: Clone>(
    s: &mut State<F>,
    content: Option<[f64; 4]>,
    blocked: bool,
    frame_pixels: Option<[usize; 2]>,
    dropped: &[DroppedKey],
) -> (bool, ReleasePlan<F>) {
    let newly_blocked = !s.blocked && blocked;
    s.content = content;
    s.blocked = blocked;
    s.frame_pixels = frame_pixels;
    let plan = if newly_blocked {
        let plan = plan_release_all(s, true, dropped);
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

/// Button-filtered recovery for an unhandled local, modal-dropped, or outside
/// global mouse-up: never bumps the gesture epoch so releasing
/// one button (such as an auxiliary button >= 3 on `global_up`) cannot
/// invalidate an unrelated queued press accepted by the private tap.
pub(super) fn release_lost_press_matching(epoch: u64, only_button: Option<i64>) {
    release_lost_press_inner(epoch, only_button.map_or(Cancel::Modal, Cancel::Missed));
}

pub(super) fn release_lost_press_after_disable(epoch: u64) {
    release_lost_press_inner(epoch, Cancel::TapDisabled);
}

pub(super) fn release_replaced_press(next: Admission) {
    let epoch = super::GESTURE.lock().epoch();
    release_lost_press_inner(
        epoch,
        Cancel::Replaced {
            button: next.button,
            next: next.token,
        },
    );
}

fn release_lost_press_inner(epoch: u64, cause: Cancel) {
    let outcome = STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut s) => {
            if s.gesture.lock().epoch() != epoch {
                return Ok(None);
            }
            let mut plan = ReleasePlan::default();
            cancel(&mut s, true, cause, &mut plan);
            Ok(Some(plan))
        }
        Err(_) => Err(()),
    });
    let Ok(matched) = outcome else {
        native::main_async(move || {
            release_lost_press_inner(epoch, cause);
        });
        return;
    };
    let Some(plan) = matched else {
        // Stale retry from a superseded epoch (or a fresh press already started
        // in the post-disable epoch): leave current menu/press state alone.
        return;
    };
    execute_release_plan(plan, "private tap missed release");
}
