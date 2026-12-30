use super::{
    LOCKED, LockId, State, dispatch_stop_chord, dispatch_timeout, state, sync_tap_enabled,
    unlock_matching, update_held_stop_mods,
};
use agent_screen_model::input_lock::{
    ExpiryEvent, LockAction, LockEvent, Modifiers, modifier_for_keycode,
};
use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, CGPoint, kCFRunLoopCommonModes};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventTapOptions,
    CGEventTapPlacement, CGEventTapProxy, CGEventType,
};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

// IOKit `IOLLEvent.h` device-dependent left/right modifier masks carried in
// the low 16 bits of `CGEvent::flags`.
const NX_DEVICELCTLKEYMASK: u64 = 0x0000_0001;
const NX_DEVICELSHIFTKEYMASK: u64 = 0x0000_0002;
const NX_DEVICERSHIFTKEYMASK: u64 = 0x0000_0004;
const NX_DEVICELCMDKEYMASK: u64 = 0x0000_0008;
const NX_DEVICERCMDKEYMASK: u64 = 0x0000_0010;
const NX_DEVICELALTKEYMASK: u64 = 0x0000_0020;
const NX_DEVICERALTKEYMASK: u64 = 0x0000_0040;
const NX_DEVICERCTLKEYMASK: u64 = 0x0000_2000;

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

fn modifier_pressed(keycode: u16, raw_flags: u64, mods: Modifiers) -> Option<bool> {
    let (side_bit, pair_mask) = match keycode {
        59 => (
            NX_DEVICELCTLKEYMASK,
            NX_DEVICELCTLKEYMASK | NX_DEVICERCTLKEYMASK,
        ),
        62 => (
            NX_DEVICERCTLKEYMASK,
            NX_DEVICELCTLKEYMASK | NX_DEVICERCTLKEYMASK,
        ),
        56 => (
            NX_DEVICELSHIFTKEYMASK,
            NX_DEVICELSHIFTKEYMASK | NX_DEVICERSHIFTKEYMASK,
        ),
        60 => (
            NX_DEVICERSHIFTKEYMASK,
            NX_DEVICELSHIFTKEYMASK | NX_DEVICERSHIFTKEYMASK,
        ),
        55 => (
            NX_DEVICELCMDKEYMASK,
            NX_DEVICELCMDKEYMASK | NX_DEVICERCMDKEYMASK,
        ),
        54 => (
            NX_DEVICERCMDKEYMASK,
            NX_DEVICELCMDKEYMASK | NX_DEVICERCMDKEYMASK,
        ),
        58 => (
            NX_DEVICELALTKEYMASK,
            NX_DEVICELALTKEYMASK | NX_DEVICERALTKEYMASK,
        ),
        61 => (
            NX_DEVICERALTKEYMASK,
            NX_DEVICELALTKEYMASK | NX_DEVICERALTKEYMASK,
        ),
        57 => return Some(mods.contains(Modifiers::ALPHA_SHIFT)),
        63 => return Some(mods.contains(Modifiers::SECONDARY_FN)),
        _ => return None,
    };
    let flag = modifier_for_keycode(keycode);
    if !mods.contains(flag) {
        return Some(false);
    }
    if raw_flags & pair_mask != 0 {
        Some(raw_flags & side_bit != 0)
    } else {
        None
    }
}

fn apply_pass_modifiers(cg: &CGEvent, remaining: Modifiers) {
    let mut clear = Modifiers::all().bits();
    for (flag, device_bits) in [
        (
            Modifiers::SHIFT,
            NX_DEVICELSHIFTKEYMASK | NX_DEVICERSHIFTKEYMASK,
        ),
        (
            Modifiers::CONTROL,
            NX_DEVICELCTLKEYMASK | NX_DEVICERCTLKEYMASK,
        ),
        (
            Modifiers::OPTION,
            NX_DEVICELALTKEYMASK | NX_DEVICERALTKEYMASK,
        ),
        (
            Modifiers::COMMAND,
            NX_DEVICELCMDKEYMASK | NX_DEVICERCMDKEYMASK,
        ),
    ] {
        if !remaining.contains(flag) {
            clear |= device_bits;
        }
    }
    let raw = (CGEvent::flags(Some(cg)).0 & !clear) | remaining.bits();
    CGEvent::set_flags(Some(cg), CGEventFlags::from_bits_retain(raw));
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
            .ok();
            let raw_flags = CGEvent::flags(Some(cg)).0;
            let mods = Modifiers::from_bits_truncate(raw_flags);
            let pressed = keycode.and_then(|kc| modifier_pressed(kc, raw_flags, mods));
            LockEvent::Modifiers {
                mods,
                keycode,
                pressed,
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
    handle_seen_with(kind, cg, |id| unlock_matching(Some(id), true))
}

/// `emergency_unlock` answers false when another unlock came first.
pub(super) fn handle_seen_with(
    kind: CGEventType,
    cg: &CGEvent,
    emergency_unlock: impl FnOnce(LockId) -> bool,
) -> bool {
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
        crate::mac::real_input::note_user_activity();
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
            apply_pass_modifiers(cg, remaining);
            update_held_stop_mods(held_mods);
            false
        }
        LockAction::Swallow => {
            if matches!(ev, LockEvent::Modifiers { .. }) {
                update_held_stop_mods(held_mods);
            }
            true
        }
        LockAction::UnlockStopChord => {
            super::note_stop_chord();
            if emergency_unlock(id) {
                tracing::info!("input lock: Stop chord unlocked immediately on tap thread");
                dispatch_stop_chord();
            }
            true
        }
        LockAction::UnlockExpired(boundary) => {
            if emergency_unlock(id) {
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
                    apply_pass_modifiers(cg, remaining);
                    false
                }
            }
        }
    }
}
