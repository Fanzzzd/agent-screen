#[cfg(test)]
use super::STATE;
use super::replay::{ReplayPointer, send_with};
use super::tap::{TAP, tap_still_enabled};
use super::{LAST, Queued, State, Stats, state};
use agent_screen_model::key_hold::Kind;
use objc2_core_graphics::{CGEvent, CGEventTapLocation};
use std::time::{Duration, Instant};

fn post_to_session(event: &CGEvent) {
    CGEvent::post(CGEventTapLocation::SessionEventTap, Some(event));
}

/// Resolve the grant's pointer at each held mouse event. Drop key downs
/// unless restoration was confirmed.
pub(crate) fn finish(saved: Option<&crate::mac::real_input::Saved>, confirmed: bool) {
    let resolve = || saved?.pointer();
    finish_matching_with_hooks(
        None,
        if saved.is_some() {
            ReplayPointer::Grant(&resolve)
        } else {
            ReplayPointer::Fixed(None)
        },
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
pub(crate) fn finish_id(id: u64, pointer: Option<(f64, f64)>, confirmed: bool) {
    finish_matching_with_hooks(
        Some(id),
        ReplayPointer::Fixed(pointer),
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
pub(crate) fn finish_id_checked(
    id: u64,
    pointer: Option<(f64, f64)>,
    confirmed: bool,
    mut allow_key_down: impl FnMut(Instant) -> bool,
) -> bool {
    finish_matching_with_hooks(
        Some(id),
        ReplayPointer::Fixed(pointer),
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
pub(super) fn finish_with(
    pointer: Option<(f64, f64)>,
    confirmed: bool,
    post: impl FnMut(&CGEvent),
) {
    finish_matching(None, pointer, confirmed, None, post);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FinishOutcome {
    pub(super) took_armed: bool,
    pub(super) confirmed: bool,
}

#[cfg(test)]
pub(super) fn finish_matching(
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
pub(super) fn finish_matching_with_clock(
    only_id: Option<u64>,
    pointer: Option<(f64, f64)>,
    confirmed: bool,
    allow_key_down: Option<&mut dyn FnMut(Instant) -> bool>,
    now_instant: impl FnMut(Instant) -> Instant,
    post: impl FnMut(&CGEvent),
) -> FinishOutcome {
    finish_matching_with_hooks(
        only_id,
        ReplayPointer::Fixed(pointer),
        confirmed,
        allow_key_down,
        now_instant,
        || true,
        |_| {
            // Prove production's `post_to_session` always runs with `STATE` held.
            assert!(
                STATE.try_lock().is_none(),
                "post_locked must run while STATE is locked"
            );
        },
        post,
    )
}

fn take_armed_for_drain(
    only_id: Option<u64>,
    confirmed: bool,
    now_instant: &mut impl FnMut(Instant) -> Instant,
) -> Result<(State, u64, Instant), FinishOutcome> {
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
            let now_ms = crate::num::millis(now_inst.saturating_duration_since(*started));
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
            Ok((taken, now_ms, drain_deadline))
        }
        State::Armed { .. } => Err(FinishOutcome {
            took_armed: false,
            confirmed,
        }),
        // Another finish is draining: it lets go.
        State::Draining { .. } => Err(FinishOutcome {
            took_armed: false,
            confirmed,
        }),
        State::Idle => {
            if only_id.is_none()
                && let Some(tap) = TAP.get()
            {
                CGEvent::tap_enable(&tap.0, false);
            }
            Err(FinishOutcome {
                took_armed: false,
                confirmed,
            })
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "armed-hold finish helper accepts injected replay and wake hooks for unit tests"
)]
pub(super) fn finish_matching_with_hooks(
    only_id: Option<u64>,
    pointer: ReplayPointer<'_>,
    confirmed: bool,
    mut allow_key_down: Option<&mut dyn FnMut(Instant) -> bool>,
    mut now_instant: impl FnMut(Instant) -> Instant,
    mut tap_enabled: impl FnMut() -> bool,
    mut post_locked: impl FnMut(&CGEvent),
    mut after_post: impl FnMut(&CGEvent),
) -> FinishOutcome {
    let (taken, now_ms, drain_deadline) =
        match take_armed_for_drain(only_id, confirmed, &mut now_instant) {
            Ok(taken) => taken,
            Err(outcome) => return outcome,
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
                    crate::mac::real_input::drained(drain_id);
                    *s = State::Idle;
                    crate::mac::activation_hold::set_slot(
                        crate::mac::activation_hold::Slot::ArmedHold,
                        false,
                    );
                    if let Some(tap) = TAP.get() {
                        CGEvent::tap_enable(&tap.0, false);
                    }
                    crate::mac::real_input::clear_held_user_buttons();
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
        tracing::info!("armed hold: off, nothing held");
    } else if still_confirmed {
        tracing::info!("armed hold: off, sent on {stats:?}");
    } else {
        tracing::warn!(
            "armed hold: off; restoration unconfirmed, held key downs dropped: {stats:?}"
        );
    }
    *LAST.lock() = Some(stats);
    FinishOutcome {
        took_armed: true,
        confirmed: still_confirmed,
    }
}

pub(super) fn draining_expired(drain_id: u64) -> bool {
    matches!(
        &*state(),
        State::Draining {
            id,
            expired: true,
            ..
        } if *id == drain_id
    )
}

pub(super) fn is_release(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::MouseUp | Kind::KeyUp | Kind::Modifiers | Kind::ModifiersUp
    )
}

/// Remove all non-release entries (both pre-expiry presses/drags and
/// `post_expiry_live` presses/drags) from `queued`, decrementing
/// `pending_tail` for every dropped `post_expiry_live` non-release entry so
/// stale counts never keep swallowing fresh user input after the last release
/// drains.
pub(super) fn prune_non_releases(queued: &mut Vec<Queued>, pending_tail: &mut usize) {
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
