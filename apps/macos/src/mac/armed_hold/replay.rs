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
    let mut drain = Drain {
        id: drain_id,
        deadline: drain_deadline,
        still_confirmed,
        saw_mouse_down,
        discarded: 0,
        now,
        tap_enabled,
        post_locked,
    };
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
            drain.post_expiry_live(*kind, event)
        } else if !sent_on_discard(*kind) {
            let pre_ok = drain.pre_ok(allow_key_down);
            drain.pre_expiry_input(event, pre_ok)
        } else if matches!(kind, Kind::MouseDown | Kind::MouseDragged) {
            drain.press(*kind, event)
        } else if is_release(*kind) {
            drain.release(*kind, event)
        } else {
            false
        };
        if posted {
            after_post(event);
        }
    }
    drain.discarded
}

/// What one drain of the held events reads and changes as it posts them.
struct Drain<'a, N, T, P> {
    id: u64,
    deadline: Instant,
    still_confirmed: &'a mut bool,
    saw_mouse_down: &'a mut bool,
    discarded: usize,
    now: &'a mut N,
    tap_enabled: &'a mut T,
    post_locked: &'a mut P,
}

/// Turn the tap off once the hold's limit passed and nothing buffered is left.
fn tap_off_when_done(expired: bool, pending_tail: usize) {
    if expired
        && pending_tail == 0
        && let Some(tap) = TAP.get()
    {
        CGEvent::tap_enable(&tap.0, false);
    }
}

/// The limit passed or the tap broke: keep only what must still go out, and
/// turn the tap off when nothing buffered is left. If the tap was disabled
/// (even transiently), live releases may already have passed through macOS,
/// so only buffered releases stay, and a queued press never replays after its
/// live release.
fn expire_draining(
    tap_live: bool,
    tap_broken: &mut bool,
    expired: &mut bool,
    queued: &mut Vec<Queued>,
    pending_tail: &mut usize,
) {
    if !tap_live {
        *tap_broken = true;
    }
    *expired = true;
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
}

impl<N, T, P> Drain<'_, N, T, P>
where
    N: FnMut() -> Instant,
    T: FnMut() -> bool,
    P: FnMut(&CGEvent),
{
    /// A fresh live event that arrived after the limit, behind buffered
    /// releases. Whether it was posted.
    fn post_expiry_live(&mut self, kind: Kind, event: &CGEvent) -> bool {
        let mut s = state();
        let State::Draining {
            id,
            borrow,
            expired,
            tap_broken,
            pending_tail,
            held: queued,
            ..
        } = &mut *s
        else {
            return false;
        };
        if *id != self.id {
            return false;
        }
        // Once a Keyboard Borrow hold expires, we cannot run per-key
        // AX focus verification past `MAX_HOLD_MS`; drop post-expiry
        // `KeyDown` unconditionally instead of trusting stale cached
        // focus confirmation. Non-borrow Input Grants keep full FIFO
        // replay for both keys and clicks ONLY while the tap has never
        // been disabled during this drain (if the tap disabled even
        // transiently, live releases may already have passed through
        // macOS, so discard non-release presses/drags).
        let tap_ok = is_release(kind) || (!*tap_broken && (self.tap_enabled)());
        if (*borrow && kind == Kind::KeyDown) || !tap_ok {
            if !tap_ok {
                *tap_broken = true;
                *expired = true;
                prune_non_releases(queued, pending_tail);
            }
            *pending_tail = pending_tail.saturating_sub(1);
            tap_off_when_done(*expired, *pending_tail);
            self.discarded += 1;
            return false;
        }
        if kind == Kind::MouseDown {
            *self.saw_mouse_down = true;
        }
        if matches!(kind, Kind::MouseDown | Kind::MouseUp) {
            crate::mac::real_input::replayed_user_buttons(event);
        }
        (self.post_locked)(event);
        *pending_tail = pending_tail.saturating_sub(1);
        tap_off_when_done(*expired, *pending_tail);
        true
    }

    /// Whether a pre-expiry key down or press may still go out, checked
    /// before the lock is taken for it.
    fn pre_ok(&mut self, allow_key_down: &mut Option<&mut dyn FnMut(Instant) -> bool>) -> bool {
        if !*self.still_confirmed
            || (self.now)() >= self.deadline
            || draining_expired(self.id)
            || !(self.tap_enabled)()
        {
            false
        } else if let Some(check) = allow_key_down.as_deref_mut() {
            !*self.saw_mouse_down && check(self.deadline)
        } else {
            true
        }
    }

    /// A pre-expiry key down, which `pre_ok` already judged. Whether it was
    /// posted.
    fn pre_expiry_input(&mut self, event: &CGEvent, pre_ok: bool) -> bool {
        let mut s = state();
        let State::Draining {
            id,
            deadline,
            expired,
            tap_broken,
            pending_tail,
            held: queued,
            ..
        } = &mut *s
        else {
            *self.still_confirmed = false;
            self.discarded += 1;
            return false;
        };
        if *id != self.id {
            *self.still_confirmed = false;
            self.discarded += 1;
            return false;
        }
        if !pre_ok {
            *self.still_confirmed = false;
            self.discarded += 1;
            return false;
        }
        let tap_live = !*tap_broken && (self.tap_enabled)();
        if *expired || (self.now)() >= *deadline || !tap_live || (self.now)() >= *deadline {
            expire_draining(tap_live, tap_broken, expired, queued, pending_tail);
            *self.still_confirmed = false;
            self.discarded += 1;
            return false;
        }
        (self.post_locked)(event);
        true
    }

    /// A pre-expiry press or drag, whose release is buffered behind it.
    /// Whether it was posted.
    fn press(&mut self, kind: Kind, event: &CGEvent) -> bool {
        let mut s = state();
        let State::Draining {
            id,
            deadline,
            expired,
            tap_broken,
            pending_tail,
            held: queued,
            ..
        } = &mut *s
        else {
            *self.still_confirmed = false;
            self.discarded += 1;
            return false;
        };
        if *id != self.id {
            *self.still_confirmed = false;
            self.discarded += 1;
            return false;
        }
        let tap_live = !*tap_broken && (self.tap_enabled)();
        if *expired || (self.now)() >= *deadline || !tap_live || (self.now)() >= *deadline {
            expire_draining(tap_live, tap_broken, expired, queued, pending_tail);
            *self.still_confirmed = false;
            self.discarded += 1;
            return false;
        }
        if kind == Kind::MouseDown {
            *self.saw_mouse_down = true;
            crate::mac::real_input::replayed_user_buttons(event);
        }
        (self.post_locked)(event);
        true
    }

    /// A buffered release or modifier change, which always goes out. Whether
    /// it was posted.
    fn release(&mut self, kind: Kind, event: &CGEvent) -> bool {
        let mut s = state();
        let State::Draining {
            id,
            expired,
            pending_tail,
            ..
        } = &mut *s
        else {
            return false;
        };
        if *id != self.id {
            return false;
        }
        if kind == Kind::MouseUp {
            crate::mac::real_input::replayed_user_buttons(event);
        }
        (self.post_locked)(event);
        *pending_tail = pending_tail.saturating_sub(1);
        tap_off_when_done(*expired, *pending_tail);
        true
    }
}
