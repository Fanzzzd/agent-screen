use super::buttons::{LEFT, OTHER, RIGHT};

use super::restore::cursor_location;
use super::{
    AFTER_RELEASE, DragPhase, HOVER, Outcome, PRESS_HOLD, Poster, Release, STEP_GAP, TAG,
    begin_poster, begin_session, post_gated_event, secure_blocked, touched,
};
use crate::mac::armed_hold::LoanGate;
use agent_screen_model::real_click;
use agent_screen_model::real_click::Event;
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventTapLocation, CGEventType,
    CGMouseButton, CGScrollEventUnit,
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

fn press_chord(
    source: &CGEventSource,
    chord: crate::keychord::KeyChord,
    gate: LoanGate<'_>,
    started: bool,
) -> Result<ReleaseKey, Outcome> {
    let flags = crate::mac::input::flags(chord.modifiers);
    let make = |down, err| {
        let Some(event) = CGEvent::new_keyboard_event(Some(source), chord.code, down) else {
            return Err(Outcome::fail(started, err));
        };
        CGEvent::set_flags(Some(&event), flags);
        CGEvent::set_integer_value_field(Some(&event), CGEventField::EventSourceUserData, TAG);
        Ok(event)
    };
    let up = make(false, "the release key event could not be created")?;
    let mut release = ReleaseKey {
        event: up,
        pressed: false,
    };
    let down = make(true, "the key event could not be created")?;
    if !post_gated_event(gate, &down) {
        return Err(Outcome::fail(started, "the loan was cancelled"));
    }
    release.pressed = true;
    Ok(release)
}

pub(super) fn direct_button(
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
/// `pressing` runs right before the first press.
pub(crate) fn direct_click(
    at: (f64, f64),
    click: real_click::Click,
    flags: CGEventFlags,
    gate: LoanGate<'_>,
    go: impl Fn() -> bool,
    pressing: impl FnOnce(),
) -> Outcome {
    let (_session, poster) = match begin_poster(None, flags, gate) {
        Ok(v) => v,
        Err(out) => return out,
    };
    let allowed = || go() && !touched() && !secure_blocked();
    if !allowed() {
        return Outcome::Refused("the approval ended before the click");
    }
    let (button, bit, down, up, _) = direct_button(click.button);
    let mut release: Option<Release> = None;
    let mut pressed = false;
    let mut pressing = Some(pressing);
    for event in click.events() {
        if !allowed() {
            drop(release.take());
            return Outcome::interrupted(pressed);
        }
        match event {
            Event::Move => {
                if let Err(err) = poster.post_gated(CGEventType::MouseMoved, at) {
                    return err.outcome(pressed, "the mouse event could not be created");
                }
                thread::sleep(HOVER);
            }
            Event::Down(state) => {
                let Some(event) = poster.mouse(up, at, button, state) else {
                    return Outcome::fail(
                        pressed,
                        "the release event could not be created before pressing",
                    );
                };
                let held = release.insert(Release {
                    event,
                    at,
                    pressed: false,
                    button: bit,
                });
                if let Some(pressing) = pressing.take() {
                    pressing();
                }
                if let Err(err) = poster.send_gated(poster.mouse(down, at, button, state)) {
                    return err.outcome(pressed, "the press could not be created");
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
pub(crate) fn direct_move(
    at: (f64, f64),
    flags: CGEventFlags,
    gate: LoanGate<'_>,
    go: impl Fn() -> bool,
) -> Outcome {
    let (_session, poster) = match begin_poster(None, flags, gate) {
        Ok(v) => v,
        Err(out) => return out,
    };
    if !(go() && !touched() && !secure_blocked()) {
        return Outcome::Refused("the approval ended before the move");
    }
    if let Err(err) = poster.post_gated(CGEventType::MouseMoved, at) {
        return err.outcome(false, "the mouse event could not be created");
    }
    thread::sleep(HOVER);
    Outcome::Done
}

fn abort_release(
    candidate: Option<(f64, f64)>,
    verify: impl Fn((f64, f64)) -> bool,
    move_to: impl FnOnce((f64, f64)) -> bool,
) -> Option<(f64, f64)> {
    let at = candidate.filter(|&p| verify(p))?;
    (move_to(at) && verify(at)).then_some(at)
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
pub(crate) fn direct_drag(
    from: (f64, f64),
    to: (f64, f64),
    button: real_click::Button,
    flags: CGEventFlags,
    gate: LoanGate<'_>,
    source_pid: Option<i32>,
    go_at: impl Fn((f64, f64), DragPhase) -> bool,
    can_escape: impl Fn() -> bool,
    find_safe_release: impl Fn((f64, f64)) -> Option<(f64, f64)>,
    verify_safe_release: impl Fn((f64, f64)) -> bool,
) -> Outcome {
    let (_session, poster) = match begin_poster(None, flags, gate) {
        Ok(v) => v,
        Err(out) => return out,
    };
    let allowed =
        |pt: (f64, f64), phase: DragPhase| go_at(pt, phase) && !touched() && !secure_blocked();
    if !allowed(from, DragPhase::Start) {
        return Outcome::Refused("the approval ended before the drag");
    }
    if let Err(err) = poster.post_gated(CGEventType::MouseMoved, from) {
        return err.outcome(false, "the mouse event could not be created");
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
    if let Err(err) = poster.send_gated(poster.mouse(down, from, cg_button, 1)) {
        return err.outcome(false, "the press could not be created");
    }
    release.pressed = true;
    thread::sleep(PRESS_HOLD);
    let dist = (to.0 - from.0).hypot(to.1 - from.1);
    let steps = super::step_count(dist, 8.0, 4, 120);
    let mut stopped = None;
    for i in 1..=steps {
        let t = f64::from(i) / f64::from(steps);
        let next = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
        let phase = if i == steps {
            DragPhase::Release
        } else {
            DragPhase::Step
        };
        if !allowed(next, phase) {
            stopped = Some(super::interruption().unwrap_or("the approval ended"));
            break;
        }
        if let Err(err) = poster.send_gated(poster.mouse(dragged, next, cg_button, 1)) {
            stopped = Some(err.reason("a drag event could not be created"));
            break;
        }
        release.at = next;
        thread::sleep(STEP_GAP);
    }
    if stopped.is_none() && !allowed(release.at, DragPhase::Release) {
        stopped = Some(super::interruption().unwrap_or("the approval ended before release"));
    }
    if stopped.is_some() {
        if let Some(src_pid) = source_pid {
            super::press_escape(&poster, src_pid, &can_escape);
        }
        let live_at = if touched() {
            cursor_location().unwrap_or(release.at)
        } else {
            release.at
        };
        let safe = abort_release(find_safe_release(live_at), verify_safe_release, |at| {
            if touched() {
                return cursor_location() == Some(at);
            }
            at == release.at || Poster::send_abort(poster.mouse(dragged, at, cg_button, 1))
        });
        if let Some(at) = safe {
            release.at = at;
        } else {
            release.abort_to_source(source_pid, from, can_escape);
            tracing::warn!(
                "input queue: no safe direct drag release on the target display; suppressing global mouse-up"
            );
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
pub(crate) fn direct_scroll(
    at: (f64, f64),
    delta: (f64, f64),
    flags: CGEventFlags,
    gate: LoanGate<'_>,
    go: impl Fn() -> bool,
) -> Outcome {
    let (_session, source) = match begin_session(None) {
        Ok(v) => v,
        Err(out) => return out,
    };
    let poster = Poster {
        source: Some(source.clone()),
        flags,
        gate,
    };
    if !(go() && !touched() && !secure_blocked()) {
        return Outcome::Refused("the approval ended before the scroll");
    }
    if let Err(err) = poster.post_gated(CGEventType::MouseMoved, at) {
        return err.outcome(false, "the mouse event could not be created");
    }
    thread::sleep(HOVER);
    if !(go() && !touched() && !secure_blocked()) {
        return Outcome::Refused("the approval ended before the scroll");
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "clamped to ±120 just before the cast"
    )]
    let dy = delta.1.round().clamp(-120.0, 120.0) as i32;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "clamped to ±120 just before the cast"
    )]
    let dx = delta.0.round().clamp(-120.0, 120.0) as i32;
    let Some(event) =
        CGEvent::new_scroll_wheel_event2(Some(&source), CGScrollEventUnit::Line, 2, dy, dx, 0)
    else {
        return Outcome::Refused("the scroll event could not be created");
    };
    CGEvent::set_location(Some(&event), CGPoint::new(at.0, at.1));
    CGEvent::set_flags(Some(&event), flags);
    CGEvent::set_integer_value_field(Some(&event), CGEventField::EventSourceUserData, TAG);
    if !post_gated_event(gate, &event) {
        return Outcome::Refused("the loan was cancelled");
    }
    thread::sleep(Duration::from_millis(20));
    Outcome::Done
}

/// Direct Unicode text typing into whatever currently has focus on the
/// user's screen.
pub(crate) fn direct_type(text: &str, gate: LoanGate<'_>, go: impl Fn() -> bool) -> Outcome {
    let (_session, source) = match begin_session(None) {
        Ok(v) => v,
        Err(out) => return out,
    };
    let allowed = || go() && !touched() && !secure_blocked();
    if !allowed() {
        return Outcome::Refused("the approval ended before typing");
    }
    let mut sent = 0usize;
    for ch in text.chars() {
        if !allowed() {
            return Outcome::interrupted(sent > 0);
        }
        let special = match ch {
            '\n' | '\r' => Some(36u16),
            '\t' => Some(48u16),
            _ => None,
        };
        let mut units = [0u16; 2];
        let units = ch.encode_utf16(&mut units);
        let mut down_posted = false;
        for down in [true, false] {
            if !down && !down_posted {
                continue;
            }
            let Some(event) =
                CGEvent::new_keyboard_event(Some(&source), special.unwrap_or(0), down)
            else {
                continue;
            };
            CGEvent::set_flags(Some(&event), CGEventFlags::empty());
            if special.is_none() {
                // SAFETY: `units` is a live buffer of exactly `units.len()` UTF-16 code units, which CoreGraphics copies into the event before returning.
                unsafe {
                    CGEvent::keyboard_set_unicode_string(
                        Some(&event),
                        units.len() as _,
                        units.as_ptr(),
                    );
                };
            }
            CGEvent::set_integer_value_field(Some(&event), CGEventField::EventSourceUserData, TAG);
            if down {
                if !post_gated_event(gate, &event) {
                    return Outcome::fail(sent > 0, "the loan was cancelled");
                }
                down_posted = true;
            } else {
                crate::mac::ime::note_posted();
                CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
            }
            thread::sleep(Duration::from_millis(6));
        }
        sent += 1;
        thread::sleep(Duration::from_millis(8));
    }
    Outcome::Done
}

/// Direct key chord sequence into whatever currently has focus on the user's
/// screen.
pub(crate) fn direct_key(
    chords: &[crate::keychord::KeyChord],
    gate: LoanGate<'_>,
    go: impl Fn() -> bool,
) -> Outcome {
    let (_session, source) = match begin_session(None) {
        Ok(v) => v,
        Err(out) => return out,
    };
    let allowed = || go() && !touched() && !secure_blocked();
    if !allowed() {
        return Outcome::Refused("the approval ended before the key press");
    }
    for (sent, &chord) in chords.iter().enumerate() {
        if !allowed() {
            return Outcome::interrupted(sent > 0);
        }
        let release = match press_chord(&source, chord, gate, sent > 0) {
            Ok(release) => release,
            Err(out) => return out,
        };
        thread::sleep(Duration::from_millis(12));
        drop(release);
        thread::sleep(Duration::from_millis(12));
    }
    Outcome::Done
}

/// Hold one key chord for `duration_ms` on the user's screen, releasing it
/// early if the user touches input or the approval ends.
pub(crate) fn direct_hold_key(
    chord: crate::keychord::KeyChord,
    duration_ms: u64,
    gate: LoanGate<'_>,
    go: impl Fn() -> bool,
) -> Outcome {
    let (_session, source) = match begin_session(None) {
        Ok(v) => v,
        Err(out) => return out,
    };
    let allowed = || go() && !touched() && !secure_blocked();
    if !allowed() {
        return Outcome::Refused("the approval ended before the key hold");
    }
    let release = match press_chord(&source, chord, gate, false) {
        Ok(release) => release,
        Err(out) => return out,
    };
    let deadline = std::time::Instant::now()
        + Duration::from_millis(duration_ms.min(agent_screen_model::direct_input::MAX_HOLD_MS));
    let mut stopped = None;
    while std::time::Instant::now() < deadline {
        if !allowed() {
            stopped = Some(super::interruption().unwrap_or("the approval ended"));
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

#[cfg(test)]
mod abort_tests {
    use super::abort_release;
    use std::cell::Cell;

    #[test]
    fn missing_or_stale_points_skip_both_drag_and_global_release() {
        for candidate in [None, Some((50.0, 20.0))] {
            let mut moved = false;
            let release = abort_release(
                candidate,
                |_| candidate.is_none(),
                |_| {
                    moved = true;
                    true
                },
            );
            assert!(!moved);
            assert_eq!(release, None);
        }
    }

    #[test]
    fn a_point_must_stay_safe_through_the_abort_move() {
        let at = (50.0, 20.0);
        for stays_safe in [false, true] {
            let moved = Cell::new(None);
            let release = abort_release(
                Some(at),
                |_| moved.get().is_none() || stays_safe,
                |p| {
                    moved.set(Some(p));
                    true
                },
            );
            assert_eq!(moved.get(), Some(at));
            assert_eq!(release, stays_safe.then_some(at));
        }
    }

    #[test]
    fn a_failed_move_cannot_release_at_the_unreached_point() {
        assert_eq!(abort_release(Some((50.0, 20.0)), |_| true, |_| false), None);
    }

    #[test]
    fn only_an_allowed_source_can_receive_a_pid_only_release() {
        use super::super::abort_pid;

        assert_eq!(abort_pid(Some(42), false, || true), Some(42));
        assert_eq!(abort_pid(Some(42), true, || true), None);
        assert_eq!(abort_pid(Some(42), false, || false), None);
        assert_eq!(abort_pid(None, false, || true), None);
        assert_eq!(abort_pid(Some(0), false, || true), None);
    }
}
