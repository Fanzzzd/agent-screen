use super::buttons::{LEFT, OTHER, RIGHT};

use super::restore::cursor_location;
use super::{
    AFTER_RELEASE, DragPhase, HOVER, Outcome, PRESS_HOLD, Poster, Release, SESSION_INPUT, STEP_GAP,
    TAG, inputs_busy, secure_blocked, touched,
};
use agent_screen_model::real_click;
use agent_screen_model::real_click::Event;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventType, CGMouseButton, CGScrollEventUnit,
};
use std::thread;
use std::time::Duration;

/// Guard that releases a held synthetic key on drop.
struct ReleaseKey {
    pub(super) event: CFRetained<CGEvent>,
    pub(super) pressed: bool,
}

impl Drop for ReleaseKey {
    fn drop(&mut self) {
        if self.pressed {
            crate::mac::ime::note_posted();
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&self.event));
        }
    }
}

fn direct_button(
    button: real_click::Button,
) -> (CGMouseButton, u8, CGEventType, CGEventType, CGEventType) {
    match button {
        real_click::Button::Left => (
            CGMouseButton::Left,
            LEFT,
            CGEventType::LeftMouseDown,
            CGEventType::LeftMouseUp,
            CGEventType::LeftMouseDragged,
        ),
        real_click::Button::Right => (
            CGMouseButton::Right,
            RIGHT,
            CGEventType::RightMouseDown,
            CGEventType::RightMouseUp,
            CGEventType::RightMouseDragged,
        ),
        real_click::Button::Middle => (
            CGMouseButton::Center,
            OTHER,
            CGEventType::OtherMouseDown,
            CGEventType::OtherMouseUp,
            CGEventType::OtherMouseDragged,
        ),
    }
}

/// Direct click at global point `at` on a physical User Display without
/// requiring a single target window to come forward first (so system dialogs,
/// menu bar items, Dock icons and normal windows all receive the click).
pub fn direct_click(
    at: (f64, f64),
    click: real_click::Click,
    flags: CGEventFlags,
    go: impl Fn() -> bool,
) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let poster = Poster {
        source: Some(source),
        flags,
    };
    let allowed = || go() && !touched() && !secure_blocked();
    if !allowed() {
        return Outcome::Refused("the approval ended before the click");
    }
    let (button, bit, down, up, _) = direct_button(click.button);
    let mut release: Option<Release> = None;
    let mut pressed = false;
    for event in click.events() {
        if !allowed() {
            let why = if touched() {
                "the user moved the mouse or pressed a key"
            } else {
                "the approval ended"
            };
            drop(release.take());
            return if pressed {
                Outcome::Stopped(why)
            } else {
                Outcome::Refused(why)
            };
        }
        match event {
            Event::Move => {
                if !poster.post(CGEventType::MouseMoved, at) {
                    return Outcome::Refused("the mouse event could not be created");
                }
                thread::sleep(HOVER);
            }
            Event::Down(state) => {
                let Some(event) = poster.mouse(up, at, button, state) else {
                    let why = "the release event could not be created before pressing";
                    return if pressed {
                        Outcome::Stopped(why)
                    } else {
                        Outcome::Refused(why)
                    };
                };
                let held = release.insert(Release {
                    event,
                    at,
                    pressed: false,
                    button: bit,
                });
                if !poster.send(poster.mouse(down, at, button, state)) {
                    return if pressed {
                        Outcome::Stopped("the press could not be created")
                    } else {
                        Outcome::Refused("the press could not be created")
                    };
                }
                held.pressed = true;
                pressed = true;
                thread::sleep(Duration::from_millis(real_click::HOLD_MS));
            }
            Event::Up(_) => {
                drop(release.take());
                thread::sleep(Duration::from_millis(real_click::GAP_MS));
            }
        }
    }
    Outcome::Done
}

/// Direct pointer move to global point `at` on a physical User Display.
pub fn direct_move(at: (f64, f64), flags: CGEventFlags, go: impl Fn() -> bool) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let poster = Poster {
        source: Some(source),
        flags,
    };
    if !(go() && !touched() && !secure_blocked()) {
        return Outcome::Refused("the approval ended before the move");
    }
    if !poster.post(CGEventType::MouseMoved, at) {
        return Outcome::Refused("the mouse event could not be created");
    }
    thread::sleep(HOVER);
    Outcome::Done
}

/// Direct drag from `from` to `to` (global points) on a physical User Display.
/// `go_at(point, phase)` re-verifies authorization and live hit-testing before
/// moving/pressing at `from` (`DragPhase::Start`), before intermediate drag
/// steps (`DragPhase::Step`), and at the destination both before the final
/// drag step and right after its sleep before releasing (`DragPhase::Release`).
#[expect(
    clippy::too_many_arguments,
    reason = "direct_drag takes endpoints, button, modifier flags, and per-phase cancellation hooks"
)]
pub fn direct_drag(
    from: (f64, f64),
    to: (f64, f64),
    button: real_click::Button,
    flags: CGEventFlags,
    source_pid: Option<i32>,
    go_at: impl Fn((f64, f64), DragPhase) -> bool,
    can_escape: impl Fn() -> bool,
    find_safe_release: impl Fn((f64, f64)) -> Option<(f64, f64)>,
    verify_safe_release: impl Fn((f64, f64)) -> bool,
) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let poster = Poster {
        source: Some(source),
        flags,
    };
    let allowed =
        |pt: (f64, f64), phase: DragPhase| go_at(pt, phase) && !touched() && !secure_blocked();
    if !allowed(from, DragPhase::Start) {
        return Outcome::Refused("the approval ended before the drag");
    }
    if !poster.post(CGEventType::MouseMoved, from) {
        return Outcome::Refused("the mouse event could not be created");
    }
    thread::sleep(HOVER);
    if !allowed(from, DragPhase::Start) {
        return Outcome::Refused("the approval ended before the drag");
    }
    let (cg_button, bit, down, up, dragged) = direct_button(button);
    let Some(up_event) = poster.mouse(up, from, cg_button, 1) else {
        return Outcome::Refused("the release event could not be created before pressing");
    };
    let mut release = Release {
        event: up_event,
        at: from,
        pressed: false,
        button: bit,
    };
    if !poster.send(poster.mouse(down, from, cg_button, 1)) {
        return Outcome::Refused("the press could not be created");
    }
    release.pressed = true;
    thread::sleep(PRESS_HOLD);
    let dist = (to.0 - from.0).hypot(to.1 - from.1);
    let steps = ((dist / 8.0).ceil() as usize).clamp(4, 120);
    let mut stopped = None;
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let next = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
        let phase = if i == steps {
            DragPhase::Release
        } else {
            DragPhase::Step
        };
        if !allowed(next, phase) {
            stopped = Some(if touched() {
                "the user moved the mouse or pressed a key"
            } else {
                "the approval ended"
            });
            break;
        }
        if !poster.send(poster.mouse(dragged, next, cg_button, 1)) {
            stopped = Some("a drag event could not be created");
            break;
        }
        release.at = next;
        thread::sleep(STEP_GAP);
    }
    if stopped.is_none() && !allowed(release.at, DragPhase::Release) {
        stopped = Some(if touched() {
            "the user moved the mouse or pressed a key"
        } else {
            "the approval ended before release"
        });
    }
    if stopped.is_some() {
        if let Some(src_pid) = source_pid
            && !touched()
            && !secure_blocked()
            && can_escape()
            && crate::mac::app::frontmost_pid() == Some(src_pid)
            && crate::mac::input::server_front() == src_pid
        {
            let esc_down = CGEvent::new_keyboard_event(poster.source.as_deref(), 53, true);
            let esc_up = CGEvent::new_keyboard_event(poster.source.as_deref(), 53, false);
            if let (Some(esc_down), Some(esc_up)) = (esc_down, esc_up)
                && !touched()
                && !secure_blocked()
                && can_escape()
                && crate::mac::app::frontmost_pid() == Some(src_pid)
                && crate::mac::input::server_front() == src_pid
            {
                for esc in [&esc_down, &esc_up] {
                    CGEvent::set_integer_value_field(
                        Some(esc),
                        CGEventField::EventSourceUserData,
                        TAG,
                    );
                    crate::mac::ime::note_posted();
                    CGEvent::post_to_pid(src_pid, Some(esc));
                }
            }
        }
        let live_at = if touched() {
            cursor_location().unwrap_or(release.at)
        } else {
            release.at
        };
        match find_safe_release(live_at) {
            Some(safe_at) => {
                if !touched() && safe_at != release.at {
                    let _ = poster.send(poster.mouse(dragged, safe_at, cg_button, 1));
                }
                if verify_safe_release(safe_at) {
                    release.at = safe_at;
                } else {
                    release.pressed = false;
                    log::warn!(
                        "input queue: direct drag abort target became unsafe before release; suppressing mouse-up"
                    );
                }
            }
            None => {
                release.pressed = false;
                log::warn!(
                    "input queue: direct drag abort found no unprotected off-destination release point on any display; suppressing mouse-up"
                );
            }
        }
    }
    drop(release);
    thread::sleep(AFTER_RELEASE);
    match stopped {
        Some(why) => Outcome::Stopped(why),
        None => Outcome::Done,
    }
}

/// Direct scroll at global point `at` on a physical User Display.
pub fn direct_scroll(
    at: (f64, f64),
    delta: (f64, f64),
    flags: CGEventFlags,
    go: impl Fn() -> bool,
) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let poster = Poster {
        source: Some(source.clone()),
        flags,
    };
    if !(go() && !touched() && !secure_blocked()) {
        return Outcome::Refused("the approval ended before the scroll");
    }
    if !poster.post(CGEventType::MouseMoved, at) {
        return Outcome::Refused("the mouse event could not be created");
    }
    thread::sleep(HOVER);
    if !(go() && !touched() && !secure_blocked()) {
        return Outcome::Refused("the approval ended before the scroll");
    }
    let dy = delta.1.round().clamp(-120.0, 120.0) as i32;
    let dx = delta.0.round().clamp(-120.0, 120.0) as i32;
    let Some(event) =
        CGEvent::new_scroll_wheel_event2(Some(&source), CGScrollEventUnit::Line, 2, dy, dx, 0)
    else {
        return Outcome::Refused("the scroll event could not be created");
    };
    CGEvent::set_location(Some(&event), CGPoint::new(at.0, at.1));
    CGEvent::set_flags(Some(&event), flags);
    CGEvent::set_integer_value_field(Some(&event), CGEventField::EventSourceUserData, TAG);
    crate::mac::ime::note_posted();
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
    thread::sleep(Duration::from_millis(20));
    Outcome::Done
}

/// Direct Unicode text typing into whatever currently has focus on the
/// user's screen.
pub fn direct_type(text: &str, go: impl Fn() -> bool) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let allowed = || go() && !touched() && !secure_blocked();
    if !allowed() {
        return Outcome::Refused("the approval ended before typing");
    }
    let mut sent = 0usize;
    for ch in text.chars() {
        if !allowed() {
            let why = if touched() {
                "the user moved the mouse or pressed a key"
            } else {
                "the approval ended"
            };
            return if sent > 0 {
                Outcome::Stopped(why)
            } else {
                Outcome::Refused(why)
            };
        }
        let special = match ch {
            '\n' | '\r' => Some(36u16),
            '\t' => Some(48u16),
            _ => None,
        };
        let mut units = [0u16; 2];
        let units = ch.encode_utf16(&mut units);
        for down in [true, false] {
            let Some(event) =
                CGEvent::new_keyboard_event(Some(&source), special.unwrap_or(0), down)
            else {
                continue;
            };
            CGEvent::set_flags(Some(&event), CGEventFlags::empty());
            if special.is_none() {
                unsafe {
                    CGEvent::keyboard_set_unicode_string(
                        Some(&event),
                        units.len() as _,
                        units.as_ptr(),
                    )
                };
            }
            CGEvent::set_integer_value_field(Some(&event), CGEventField::EventSourceUserData, TAG);
            crate::mac::ime::note_posted();
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
            thread::sleep(Duration::from_millis(6));
        }
        sent += 1;
        thread::sleep(Duration::from_millis(8));
    }
    Outcome::Done
}

/// Direct key chord sequence into whatever currently has focus on the user's
/// screen.
pub fn direct_key(chords: &[crate::keychord::KeyChord], go: impl Fn() -> bool) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let allowed = || go() && !touched() && !secure_blocked();
    if !allowed() {
        return Outcome::Refused("the approval ended before the key press");
    }
    for (sent, chord) in chords.iter().enumerate() {
        if !allowed() {
            let why = if touched() {
                "the user moved the mouse or pressed a key"
            } else {
                "the approval ended"
            };
            return if sent > 0 {
                Outcome::Stopped(why)
            } else {
                Outcome::Refused(why)
            };
        }
        let flags = crate::mac::input::flags(chord.modifiers);
        let Some(up_event) = CGEvent::new_keyboard_event(Some(&source), chord.code, false) else {
            return if sent > 0 {
                Outcome::Stopped("the release key event could not be created")
            } else {
                Outcome::Refused("the release key event could not be created")
            };
        };
        CGEvent::set_flags(Some(&up_event), flags);
        CGEvent::set_integer_value_field(Some(&up_event), CGEventField::EventSourceUserData, TAG);
        let mut release = ReleaseKey {
            event: up_event,
            pressed: false,
        };
        let Some(down_event) = CGEvent::new_keyboard_event(Some(&source), chord.code, true) else {
            return if sent > 0 {
                Outcome::Stopped("the key event could not be created")
            } else {
                Outcome::Refused("the key event could not be created")
            };
        };
        CGEvent::set_flags(Some(&down_event), flags);
        CGEvent::set_integer_value_field(Some(&down_event), CGEventField::EventSourceUserData, TAG);
        crate::mac::ime::note_posted();
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&down_event));
        release.pressed = true;
        thread::sleep(Duration::from_millis(12));
        drop(release);
        thread::sleep(Duration::from_millis(12));
    }
    Outcome::Done
}

/// Hold one key chord for `duration_ms` on the user's screen, releasing it
/// early if the user touches input or the approval ends.
pub fn direct_hold_key(
    chord: crate::keychord::KeyChord,
    duration_ms: u64,
    go: impl Fn() -> bool,
) -> Outcome {
    let Ok(_session) = SESSION_INPUT.try_lock() else {
        return Outcome::Refused("another operation holds the session's keyboard or pointer");
    };
    if let Some(why) = inputs_busy() {
        return Outcome::Refused(why);
    }
    let Some(source) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        return Outcome::Refused("the input event source could not be created");
    };
    let allowed = || go() && !touched() && !secure_blocked();
    if !allowed() {
        return Outcome::Refused("the approval ended before the key hold");
    }
    let flags = crate::mac::input::flags(chord.modifiers);
    let Some(up_event) = CGEvent::new_keyboard_event(Some(&source), chord.code, false) else {
        return Outcome::Refused("the release key event could not be created");
    };
    CGEvent::set_flags(Some(&up_event), flags);
    CGEvent::set_integer_value_field(Some(&up_event), CGEventField::EventSourceUserData, TAG);
    let mut release = ReleaseKey {
        event: up_event,
        pressed: false,
    };
    let Some(down_event) = CGEvent::new_keyboard_event(Some(&source), chord.code, true) else {
        return Outcome::Refused("the key event could not be created");
    };
    CGEvent::set_flags(Some(&down_event), flags);
    CGEvent::set_integer_value_field(Some(&down_event), CGEventField::EventSourceUserData, TAG);
    crate::mac::ime::note_posted();
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&down_event));
    release.pressed = true;
    let deadline = std::time::Instant::now()
        + Duration::from_millis(duration_ms.min(agent_screen_model::direct_input::MAX_HOLD_MS));
    let mut stopped = None;
    while std::time::Instant::now() < deadline {
        if !allowed() {
            stopped = Some(if touched() {
                "the user moved the mouse or pressed a key"
            } else {
                "the approval ended"
            });
            break;
        }
        let step = Duration::from_millis(16)
            .min(deadline.saturating_duration_since(std::time::Instant::now()));
        thread::sleep(step);
    }
    drop(release);
    match stopped {
        Some(why) => Outcome::Stopped(why),
        None => Outcome::Done,
    }
}
