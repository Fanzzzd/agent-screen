use super::delivery::{draining_expired, is_release, prune_non_releases};
use super::tap::TAP;
use super::{Held, Queued, State, TAG, state};
use agent_screen_model::key_hold::{Kind, sent_on_discard};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{CGEvent, CGEventField};
use std::time::Instant;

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
#[expect(
    clippy::too_many_arguments,
    reason = "replay helper accepts injected event posting and timing hooks for unit tests"
)]
pub(super) fn send_with(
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
                        crate::mac::real_input::replayed_user_buttons(event);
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
                        crate::mac::real_input::replayed_user_buttons(event);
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
                    crate::mac::real_input::replayed_user_buttons(event);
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
