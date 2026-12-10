use super::delivery::{finish_id, is_release, prune_non_releases};
use super::{Held, Queued, State, TURN_WAIT, grace_later, limit_later, millis, state};
use agent_screen_model::autonomy::{Mode, stop_chord};
use agent_screen_model::key_hold::{ArmedEvent, ArmedVerdict, Kind};
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType,
};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(super) struct Tap(pub(super) CFRetained<CFMachPort>);

// A mach port is a kernel object; enabling a tap works from any thread.
unsafe impl Send for Tap {}

unsafe impl Sync for Tap {}

/// Made at the first hold that can make it: a refused tap is tried again
/// at the next hold (#342).
pub(super) static TAP: crate::try_once::TryOnce<Tap> = crate::try_once::TryOnce::new();

pub(super) fn tap_still_enabled() -> bool {
    TAP.get().is_none_or(|tap| CGEvent::tap_is_enabled(&tap.0))
}

/// The tap, on a thread of its own, disabled until a hold starts.
pub(super) fn install() -> Option<Tap> {
    let mask = [
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
        CGEventType::MouseMoved,
        CGEventType::ScrollWheel,
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::LeftMouseDragged,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::RightMouseDragged,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::OtherMouseDragged,
    ]
    .iter()
    .fold(0_u64, |mask, kind| mask | (1_u64 << kind.0));
    // One install at a time: one that answers after its caller gave up
    // keeps its thread and run loop, and serves the next hold instead of a
    // second tap thread starting beside it (#342).
    static INSTALLING: crate::try_once::InFlight<Tap> = crate::try_once::InFlight::new();
    let start = move |ready: crate::try_once::Report<Tap>| {
        std::thread::Builder::new()
            .name("armed-hold".into())
            .spawn(move || {
                let tap = unsafe {
                    CGEvent::tap_create(
                        CGEventTapLocation::HIDEventTap,
                        CGEventTapPlacement::HeadInsertEventTap,
                        CGEventTapOptions::Default,
                        mask,
                        Some(seen),
                        std::ptr::null_mut(),
                    )
                };
                let Some(tap) = tap else {
                    ready.made(None);
                    return;
                };
                let (Some(source), Some(run_loop)) = (
                    CFMachPort::new_run_loop_source(None, Some(&tap), 0),
                    CFRunLoop::current(),
                ) else {
                    ready.made(None);
                    return;
                };
                run_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
                CGEvent::tap_enable(&tap, false);
                ready.made(Some(Tap(tap)));
                CFRunLoop::run();
            })
            .is_ok()
    };
    let tap = INSTALLING.get(Duration::from_secs(1), start);
    // Tried again at each hold: said once until one is made.
    static SAID: AtomicBool = AtomicBool::new(false);
    if tap.is_none() && !SAID.swap(true, Ordering::Relaxed) {
        log::warn!("armed hold: no tap; no mode opens a grant until one can be made");
    }
    tap
}

fn kind_of(kind: CGEventType) -> Option<ArmedEvent> {
    Some(match kind {
        CGEventType::MouseMoved | CGEventType::ScrollWheel => ArmedEvent::Moved,
        CGEventType::KeyDown => ArmedEvent::Input(Kind::KeyDown),
        CGEventType::KeyUp => ArmedEvent::Input(Kind::KeyUp),
        CGEventType::FlagsChanged => ArmedEvent::Input(Kind::Modifiers),
        CGEventType::LeftMouseDown | CGEventType::RightMouseDown | CGEventType::OtherMouseDown => {
            ArmedEvent::Input(Kind::MouseDown)
        }
        CGEventType::LeftMouseUp | CGEventType::RightMouseUp | CGEventType::OtherMouseUp => {
            ArmedEvent::Input(Kind::MouseUp)
        }
        CGEventType::LeftMouseDragged
        | CGEventType::RightMouseDragged
        | CGEventType::OtherMouseDragged => ArmedEvent::Input(Kind::MouseDragged),
        _ => return None,
    })
}

/// Handle a `TapDisabledByTimeout` or `TapDisabledByUserInput` event while
/// armed or draining: under `STATE`, attempt to re-enable the tap. In `Armed`,
/// if re-enabling fails, mark `tap_failed = true` and return its id so the
/// caller releases held events off the tap thread. In `Draining`, re-enable
/// whenever pre-expiry or tail items are still draining so live presses cannot
/// overtake buffered releases.
pub(super) fn handle_tap_disabled_with(reenable_and_check: impl FnOnce() -> bool) -> Option<u64> {
    let mut s = state();
    match &mut *s {
        State::Armed {
            id,
            tap_failed,
            tap_broken,
            ..
        } => {
            // Even if re-enable succeeds, live releases may already have passed
            // through while the tap was disabled: mark sticky `tap_broken` so
            // the eventual drain drops held presses instead of replaying them.
            *tap_broken = true;
            if *tap_failed {
                return None;
            }
            if reenable_and_check() {
                return None;
            }
            *tap_failed = true;
            Some(*id)
        }
        State::Draining {
            expired,
            tap_broken,
            pending_tail,
            held,
            ..
        } => {
            if !*expired || *pending_tail > 0 || !held.is_empty() {
                // Tap was disabled by macOS while draining: even if re-enabling
                // succeeds now, live releases may already have passed through
                // while it was off. Set sticky `tap_broken = true` and keep
                // ONLY buffered releases (updating `pending_tail` for pruned
                // `post_expiry_live` presses) so neither `held` nor an already-
                // dequeued local batch can replay a press after its live
                // release; re-enable only if tail releases still remain.
                *tap_broken = true;
                *expired = true;
                prune_non_releases(held, pending_tail);
                if *pending_tail > 0 {
                    let _ = reenable_and_check();
                } else if let Some(tap) = TAP.get() {
                    CGEvent::tap_enable(&tap.0, false);
                }
            }
            None
        }
        State::Idle => None,
    }
}

/// Runs on the tap's thread.
pub(super) unsafe extern "C-unwind" fn seen(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    _context: *mut std::ffi::c_void,
) -> *mut CGEvent {
    if matches!(
        kind,
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
    ) {
        let failed_id = handle_tap_disabled_with(|| {
            let Some(tap) = TAP.get() else {
                return false;
            };
            CGEvent::tap_enable(&tap.0, true);
            CGEvent::tap_is_enabled(&tap.0)
        });
        if let Some(id) = failed_id {
            log::warn!("armed hold: tap stayed disabled after timeout; dropping hold {id}");
            let _ = std::thread::Builder::new()
                .name("armed-hold-failed".into())
                .spawn(move || finish_id(id, None, false));
        }
        return event.as_ptr();
    }
    let cg = unsafe { event.as_ref() };
    if handle_seen_with(kind, cg, crate::mac::real_input::held_user_buttons) {
        std::ptr::null_mut()
    } else {
        event.as_ptr()
    }
}

/// Process one tap event; returns `true` when swallowed, `false` to pass on.
/// `account_held` records a swallowed button change (in production
/// `real_input::held_user_buttons`) and MUST run while `STATE` is still locked
/// alongside `held.push`. An event of the user's swallowed here never reaches
/// the observer, so it is noted here (`real_input::note_user_input`,
/// lock-free), before `account_held` and inside the same critical section.
pub(super) fn handle_seen_with(
    kind: CGEventType,
    cg: &CGEvent,
    mut account_held: impl FnMut(&CGEvent),
) -> bool {
    let mark = CGEvent::integer_value_field(Some(cg), CGEventField::EventSourceUserData);
    let ours = crate::mac::real_input::is_agent_screen_tag(mark);
    let chord = kind == CGEventType::KeyDown
        && stop_chord(
            CGEvent::integer_value_field(Some(cg), CGEventField::KeyboardEventKeycode) as u16,
            CGEvent::flags(Some(cg)).0,
        );
    let Some(seen) = (if ours {
        Some(ArmedEvent::Ours)
    } else if chord {
        Some(ArmedEvent::StopChord)
    } else {
        kind_of(kind)
    }) else {
        return false;
    };
    let mut guard = state();
    if let State::Draining {
        borrow,
        deadline,
        expired,
        pending_tail,
        held,
        ..
    } = &mut *guard
    {
        if *expired || Instant::now() >= *deadline {
            *expired = true;
            // Prune stale pre-expiry presses before checking `MAX_EVENTS` so
            // they can never crowd out a fresh post-expiry live click/press
            // behind a pending release.
            held.retain(|q| is_release(q.kind) || q.post_expiry_live);
            if *borrow && seen == ArmedEvent::Input(Kind::KeyDown) {
                crate::mac::real_input::note_user_input();
                drop(guard);
                return true;
            }
            if *pending_tail == 0 {
                return false;
            }
            // While a buffered release/tail item is still draining, queue
            // fresh live events behind it as `post_expiry_live` so neither
            // clicks nor keystrokes disappear or overtake a buffered release.
            if let ArmedEvent::Input(input) = seen {
                if (held.len() < agent_screen_model::key_hold::MAX_EVENTS || is_release(input))
                    && let Some(copy) = CGEvent::new_copy(Some(cg))
                {
                    held.push(Queued::post_expiry(input, Held(copy)));
                    *pending_tail += 1;
                    crate::mac::real_input::note_user_input();
                    account_held(cg);
                    drop(guard);
                    return true;
                }
                crate::mac::real_input::note_user_input();
                drop(guard);
                return true;
            }
            return false;
        }
        // Behind what `finish` is sending on.
        // A release or modifier change always queues, so it can't pass a
        // held press; when the queue is full while buffered releases remain
        // ahead, drop fresh presses/drags rather than letting them pass out
        // of order.
        if let ArmedEvent::Input(input) = seen {
            if (held.len() < agent_screen_model::key_hold::MAX_EVENTS || is_release(input))
                && let Some(copy) = CGEvent::new_copy(Some(cg))
            {
                held.push(Queued::pre_expiry(input, Held(copy)));
                if is_release(input) {
                    *pending_tail += 1;
                }
                crate::mac::real_input::note_user_input();
                account_held(cg);
                drop(guard);
                return true;
            }
            if *pending_tail > 0 || !held.is_empty() {
                crate::mac::real_input::note_user_input();
                drop(guard);
                return true;
            }
        }
        return false;
    }
    let State::Armed {
        id,
        mode,
        borrow,
        armed,
        started,
        deadline,
        tap_failed,
        held,
        ..
    } = &mut *guard
    else {
        return false;
    };
    let now_instant = Instant::now();
    if seen != ArmedEvent::StopChord
        && (*tap_failed || deadline.is_some_and(|dl| now_instant >= dl))
    {
        // Never pass `KeyDown` straight through while Keyboard Borrow is still
        // in `State::Armed` (focus hand-back has not yet confirmed the user's
        // window): dropping beats routing keystrokes to the agent window.
        if *borrow && seen == ArmedEvent::Input(Kind::KeyDown) {
            crate::mac::real_input::note_user_input();
            drop(guard);
            return true;
        }
        // Prune stale pre-expiry presses before checking `MAX_EVENTS` so they
        // can never crowd out fresh post-expiry live input behind a release.
        held.retain(|q| is_release(q.kind) || q.post_expiry_live);
        // Hard 3 s limit reached while Armed (e.g. watchdog scheduling jitter):
        // if no buffered release/tail item is waiting in `held`, pass input
        // straight through immediately. Otherwise queue fresh live events as
        // `post_expiry_live` behind the buffered releases so they replay in
        // exact FIFO order instead of overtaking or disappearing.
        if held.is_empty() {
            return false;
        }
        if let ArmedEvent::Input(input) = seen {
            if (held.len() < agent_screen_model::key_hold::MAX_EVENTS || is_release(input))
                && let Some(copy) = CGEvent::new_copy(Some(cg))
            {
                held.push(Queued::post_expiry(input, Held(copy)));
                crate::mac::real_input::note_user_input();
                account_held(cg);
                drop(guard);
                return true;
            }
            crate::mac::real_input::note_user_input();
            drop(guard);
            return true;
        }
        return false;
    }
    let was_holding = armed.first().is_some();
    let mode = *mode;
    match armed.see(seen, mode, millis(*started)) {
        ArmedVerdict::Stop => {
            drop(guard);
            dispatch2::DispatchQueue::main()
                .exec_async(|| crate::mac::native::send(crate::mac::native::Native::StopChord));
            true
        }
        // In YOLO the mouse is detached for the loan and a move or a
        // scroll bends nothing: it is dropped, so it neither reaches the
        // agent's window under the cursor nor counts as a touch. While a
        // loan waits for an App Turn the mouse is still the user's: it
        // passes, and the touch ends the wait.
        ArmedVerdict::Pass
            if mode == Mode::Yolo
                && seen == ArmedEvent::Moved
                && !TURN_WAIT.load(Ordering::SeqCst) =>
        {
            true
        }
        ArmedVerdict::Pass | ArmedVerdict::Touched => false,
        ArmedVerdict::Drop => {
            // Not kept, and the user's all the same.
            crate::mac::real_input::note_user_input();
            true
        }
        verdict @ (ArmedVerdict::Hold | ArmedVerdict::HoldAndEnd) => {
            let Some(copy) = CGEvent::new_copy(Some(cg)) else {
                return false;
            };
            let ArmedEvent::Input(input) = seen else {
                return false;
            };
            let hold_deadline = *deadline.get_or_insert_with(|| {
                now_instant + Duration::from_millis(agent_screen_model::key_hold::MAX_HOLD_MS)
            });
            held.push(Queued::pre_expiry(input, Held(copy)));
            crate::mac::real_input::note_user_input();
            account_held(cg);
            let id = *id;
            drop(guard);
            if !was_holding {
                limit_later(id, hold_deadline);
            }
            // The observer never sees a held event: buttons were recorded under
            // STATE above so `finish()` can never clear them before they are
            // noted. In Auto the touch ends the grant; in YOLO the operation
            // runs on for `HELD_GRACE_MS`.
            if mode == Mode::Yolo {
                if !was_holding {
                    grace_later(id);
                }
            } else {
                crate::mac::real_input::note_user_touch(kind);
            }
            if verdict == ArmedVerdict::HoldAndEnd {
                log::warn!("armed hold: full; the operation ends now");
                dispatch2::DispatchQueue::main()
                    .exec_async(|| crate::mac::native::send(crate::mac::native::Native::GraceOver));
            }
            true
        }
    }
}
