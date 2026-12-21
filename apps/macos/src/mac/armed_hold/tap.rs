use super::{
    LOCKED, State, dispatch_stop_chord, dispatch_timeout, state, sync_tap_enabled, unlock_matching,
    update_held_stop_mods,
};
use agent_screen_model::input_lock::{ExpiryEvent, LockAction, LockEvent, Modifiers};
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, CGPoint, kCFRunLoopCommonModes};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventTapOptions,
    CGEventTapPlacement, CGEventTapProxy, CGEventType,
};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub(super) struct Tap(pub(super) CFRetained<CFMachPort>);

// SAFETY: a mach port is a kernel object, and enabling or disabling a tap works from any thread.
unsafe impl Send for Tap {}

// SAFETY: see `Send`; the port is only enabled, disabled or queried through thread-safe CoreGraphics calls.
unsafe impl Sync for Tap {}

/// Made at the first lock that can make it: a refused tap is tried again
/// at the next lock (#342).
pub(super) static TAP: crate::try_once::TryOnce<Tap> = crate::try_once::TryOnce::new();

/// One install at a time: one that answers after its caller gave up keeps its
/// thread and run loop, and serves the next lock instead of starting a second
/// tap thread beside it (#342).
static INSTALLING: crate::try_once::InFlight<Tap> = crate::try_once::InFlight::new();

static SAID: AtomicBool = AtomicBool::new(false);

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
    let start = move |ready: crate::try_once::Report<Tap>| {
        std::thread::Builder::new()
            .name("armed-hold".into())
            .spawn(move || {
                // SAFETY: `seen` matches `CGEventTapCallBack` and only accesses the live event handed by CoreGraphics.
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
                // SAFETY: `kCFRunLoopCommonModes` is a process-lifetime CoreFoundation constant.
                run_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
                CGEvent::tap_enable(&tap, false);
                ready.made(Some(Tap(tap)));
                CFRunLoop::run();
            })
            .is_ok()
    };
    let tap = INSTALLING.get(Duration::from_secs(1), start);
    if tap.is_none() && !SAID.swap(true, Ordering::Relaxed) {
        tracing::warn!("input lock: no tap; no mode opens a grant until one can be made");
    }
    tap
}

fn modifier_from_keycode(keycode: u16) -> Modifiers {
    match keycode {
        54 | 55 => Modifiers::COMMAND,
        56 | 60 => Modifiers::SHIFT,
        58 | 61 => Modifiers::OPTION,
        59 | 62 => Modifiers::CONTROL,
        _ => Modifiers::empty(),
    }
}

fn button_slot(kind: CGEventType, cg: &CGEvent) -> u8 {
    match kind {
        CGEventType::LeftMouseDown | CGEventType::LeftMouseUp => 0,
        CGEventType::RightMouseDown | CGEventType::RightMouseUp => 1,
        _ => {
            let n = CGEvent::integer_value_field(Some(cg), CGEventField::MouseEventButtonNumber);
            u8::try_from(n.clamp(2, 31)).unwrap_or(2)
        }
    }
}

fn classify(kind: CGEventType, cg: &CGEvent) -> LockEvent {
    let mark = CGEvent::integer_value_field(Some(cg), CGEventField::EventSourceUserData);
    if crate::mac::real_input::is_agent_screen_tag(mark) {
        return LockEvent::Ours;
    }
    match kind {
        CGEventType::KeyDown => {
            let keycode = u16::try_from(CGEvent::integer_value_field(
                Some(cg),
                CGEventField::KeyboardEventKeycode,
            ))
            .unwrap_or(u16::MAX);
            let mods = Modifiers::from_bits_truncate(CGEvent::flags(Some(cg)).0);
            let is_repeat =
                CGEvent::integer_value_field(Some(cg), CGEventField::KeyboardEventAutorepeat) != 0;
            LockEvent::KeyDown {
                keycode,
                mods,
                is_repeat,
            }
        }
        CGEventType::KeyUp => {
            let keycode = u16::try_from(CGEvent::integer_value_field(
                Some(cg),
                CGEventField::KeyboardEventKeycode,
            ))
            .unwrap_or(u16::MAX);
            LockEvent::KeyUp { keycode }
        }
        CGEventType::FlagsChanged => {
            let keycode = u16::try_from(CGEvent::integer_value_field(
                Some(cg),
                CGEventField::KeyboardEventKeycode,
            ))
            .unwrap_or(u16::MAX);
            LockEvent::Modifiers {
                mods: Modifiers::from_bits_truncate(CGEvent::flags(Some(cg)).0),
                changed: modifier_from_keycode(keycode),
            }
        }
        CGEventType::LeftMouseDown | CGEventType::RightMouseDown | CGEventType::OtherMouseDown => {
            LockEvent::MouseDown {
                slot: button_slot(kind, cg),
            }
        }
        CGEventType::LeftMouseUp | CGEventType::RightMouseUp | CGEventType::OtherMouseUp => {
            LockEvent::MouseUp {
                slot: button_slot(kind, cg),
            }
        }
        CGEventType::MouseMoved
        | CGEventType::ScrollWheel
        | CGEventType::LeftMouseDragged
        | CGEventType::RightMouseDragged
        | CGEventType::OtherMouseDragged => LockEvent::PointerOrScroll,
        _ => LockEvent::Other,
    }
}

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
        if LOCKED.load(Ordering::Acquire) {
            let recovered = TAP.get().is_some_and(|tap| sync_tap_enabled(&tap.0));
            if !recovered && LOCKED.load(Ordering::Acquire) {
                tracing::warn!("input lock: tap stayed disabled; releasing lock immediately");
                if unlock_matching(None, true) {
                    dispatch_timeout();
                }
            }
        }
        return event.as_ptr();
    }
    if !LOCKED.load(Ordering::Acquire) {
        return event.as_ptr();
    }
    // SAFETY: CoreGraphics hands a live, unaliased `CGEvent` for the duration of the callback.
    let cg = unsafe { event.as_ref() };
    if handle_seen(kind, cg) {
        std::ptr::null_mut()
    } else {
        event.as_ptr()
    }
}

pub(super) fn handle_seen(kind: CGEventType, cg: &CGEvent) -> bool {
    let ev = classify(kind, cg);
    if ev == LockEvent::Ours {
        return false;
    }
    let (action, id, saved_pointer, held_mods) = {
        let mut s = state();
        let State::Locked {
            id,
            lock,
            started,
            saved_pointer,
            ..
        } = &mut *s
        else {
            return false;
        };
        let now_ms = crate::num::elapsed_ms(*started);
        let action = lock.see(ev, now_ms);
        (action, *id, *saved_pointer, lock.held_mods())
    };
    match action {
        LockAction::Pass => false,
        LockAction::PassMouseUpAtSaved => {
            if let Some((x, y)) = saved_pointer {
                CGEvent::set_location(Some(cg), CGPoint::new(x, y));
            }
            crate::mac::real_input::user_buttons_event(cg, None);
            false
        }
        LockAction::PassModifiers(remaining) => {
            let mod_mask = CGEventFlags::from_bits_retain(Modifiers::all().bits());
            let preserved = (CGEvent::flags(Some(cg)) - mod_mask)
                | CGEventFlags::from_bits_retain(remaining.bits());
            CGEvent::set_flags(Some(cg), preserved);
            update_held_stop_mods(held_mods);
            false
        }
        LockAction::Swallow => {
            if matches!(ev, LockEvent::Modifiers { .. }) {
                update_held_stop_mods(held_mods);
            }
            crate::mac::real_input::note_user_activity();
            true
        }
        LockAction::UnlockStopChord => {
            if unlock_matching(Some(id), true) {
                tracing::info!("input lock: Stop chord unlocked immediately on tap thread");
                dispatch_stop_chord();
            }
            true
        }
        LockAction::UnlockExpired(boundary) => {
            if unlock_matching(Some(id), true) {
                tracing::warn!("input lock: dead-man timeout unlocked on tap thread");
                dispatch_timeout();
            }
            // Pre-lock releases must never be dropped across the expiry
            // boundary; other boundary events are swallowed so the observer
            // cannot race ahead of `LockTimedOut` and suppress restoration.
            match boundary {
                ExpiryEvent::Swallow => true,
                ExpiryEvent::Pass => false,
                ExpiryEvent::PassMouseUpAtSaved => {
                    if let Some((x, y)) = saved_pointer {
                        CGEvent::set_location(Some(cg), CGPoint::new(x, y));
                    }
                    crate::mac::real_input::user_buttons_event(cg, None);
                    false
                }
                ExpiryEvent::PassModifiers(remaining) => {
                    let mod_mask = CGEventFlags::from_bits_retain(Modifiers::all().bits());
                    let preserved = (CGEvent::flags(Some(cg)) - mod_mask)
                        | CGEventFlags::from_bits_retain(remaining.bits());
                    CGEvent::set_flags(Some(cg), preserved);
                    false
                }
            }
        }
    }
}
