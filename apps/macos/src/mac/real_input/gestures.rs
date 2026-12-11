use super::buttons::{LEFT, OTHER, RIGHT};
use super::{
    AFTER_RELEASE, HOVER, Holding, Outcome, PRESS_HOLD, Poster, Release, SESSION_INPUT,
    SESSION_WAIT, STEP_GAP, TAG, inputs_busy, secure_blocked, touched,
};
use super::{come_forward, cursor_location};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::real_click;
use agent_screen_model::real_click::Event;
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventType,
    CGMouseButton,
};
use std::thread;
use std::time::Duration;

/// How many drags the system drag pasteboard has carried: a source that
/// starts a system drag session writes its items there first. The loan's
/// thread has no autorelease pool of its own, so the read gets one.
fn drag_board() -> isize {
    objc2::rc::autoreleasepool(|_| {
        unsafe {
            objc2_app_kit::NSPasteboard::pasteboardWithName(objc2_app_kit::NSPasteboardNameDrag)
        }
        .changeCount()
    })
}

/// Drag from `from` to `to`, global points, with the user's pointer, from
/// `target`'s window to `drop`, framed `drop_frame`, which may be a window
/// of another app. The pointer is over the drop window for
/// `real_drag::OVER_DROP_MS` before the release, so a web page there has
/// heard the drag and answered. `go`
/// is checked before every event, with the user's touch: a loan the queue
/// stopped, or a window that left the display, ends it. It gets exactly
/// `from` at the press and exactly `to` at the release. The button goes up
/// before this returns, however it ends.
#[expect(
    clippy::too_many_arguments,
    reason = "real_input::drag takes target, drop, endpoints, and drag gesture callbacks explicitly"
)]
pub fn drag(
    target: WindowTarget,
    drop: WindowTarget,
    drop_frame: Rect,
    from: (f64, f64),
    to: (f64, f64),
    flags: CGEventFlags,
    go: impl Fn((f64, f64)) -> bool,
    can_escape: impl Fn() -> bool,
    find_safe_release: impl Fn((f64, f64)) -> Option<(f64, f64)>,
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
    let began = std::time::Instant::now();
    let checks = std::cell::Cell::new((0u32, Duration::ZERO));
    let allowed = |at| {
        let t = std::time::Instant::now();
        let ok = go(at) && !touched() && !secure_blocked();
        let (n, spent) = checks.get();
        checks.set((n + 1, spent + t.elapsed()));
        ok
    };
    const BEFORE_PRESS: &str = "nothing was pressed: before the press, the approval ended, the user used their pointer or keyboard, secure input came on, or a window moved or now covers the drag's start or end";
    if !allowed(from) {
        return Outcome::Refused(BEFORE_PRESS);
    }
    // A click on an app in the background only brings it forward, and the
    // page never sees the press: the app comes to the front first. The
    // grant's end puts the user's app back.
    let _holding = Holding::new(target.pid);
    if let Err(why) = come_forward(target, || allowed(from)) {
        return Outcome::Refused(why);
    }
    let forward = began.elapsed();
    if !poster.post(CGEventType::MouseMoved, from) {
        return Outcome::Refused("the mouse event could not be created");
    }
    thread::sleep(HOVER);
    if !allowed(from) || crate::mac::app::frontmost_pid() != Some(target.pid) {
        return Outcome::Refused(BEFORE_PRESS);
    }
    let Some(up) = poster.event(CGEventType::LeftMouseUp, from) else {
        return Outcome::Refused("the release event could not be created before pressing");
    };
    let mut release = Release {
        event: up,
        at: from,
        pressed: false,
        button: LEFT,
    };
    // Only a drag between windows needs a system drag session.
    let between = drop != target;
    let board = between.then(drag_board);
    if !poster.post(CGEventType::LeftMouseDown, from) {
        return Outcome::Refused("the press could not be created");
    }
    release.pressed = true;
    let pressed = began.elapsed();
    thread::sleep(PRESS_HOLD);
    let points = agent_screen_model::real_drag::travel(from, to, drop_frame);
    let mut over: Option<std::time::Instant> = None;
    let wait_after = between
        .then(|| agent_screen_model::real_drag::session_step(from, &points))
        .flatten();
    let mut session: Option<Duration> = None;
    let mut at = from;
    let mut stopped = None;
    for (i, &next) in points.iter().enumerate() {
        if crate::mac::app::frontmost_pid() != Some(target.pid) {
            stopped = Some("the foreground app changed");
            break;
        }
        if !allowed(next) {
            stopped = Some(if touched() {
                "the user moved the mouse or pressed a key"
            } else {
                "the approval or target geometry changed"
            });
            break;
        }
        if !poster.post(CGEventType::LeftMouseDragged, next) {
            stopped = Some("a drag event could not be created");
            break;
        }
        at = next;
        release.at = at;
        if over.is_none() && drop_frame.contains(at) {
            over = Some(std::time::Instant::now());
        }
        thread::sleep(STEP_GAP);
        if session.is_none()
            && let Some(board) = board
        {
            // Past the threshold, the rest of the travel waits for the
            // session, which may take the source a moment to start.
            let limit = if wait_after == Some(i) {
                SESSION_WAIT
            } else {
                Duration::ZERO
            };
            let waiting = std::time::Instant::now();
            loop {
                if drag_board() != board {
                    session = Some(began.elapsed().saturating_sub(pressed));
                    break;
                }
                if waiting.elapsed() >= limit || touched() {
                    break;
                }
                thread::sleep(Duration::from_millis(2));
            }
        }
    }
    let travelled = began.elapsed();
    if stopped.is_none() {
        let so_far = over.map_or(0, |t| t.elapsed().as_millis() as u64);
        let rest = agent_screen_model::real_drag::rest_before_release(so_far);
        thread::sleep(Duration::from_millis(rest));
    }
    if stopped.is_none() && (!allowed(at) || crate::mac::app::frontmost_pid() != Some(target.pid)) {
        stopped = Some("the approval ended before release");
    }
    // If the drag aborted, cancel any active drag session with Escape directed
    // ONLY to `target.pid` via `CGEvent::post_to_pid` while `!touched()`,
    // `!secure_blocked()`, and `can_escape()`. Then ALWAYS pick a verified
    // unprotected release point — even if `touched()` fired (the user may have
    // moved the pointer over a Protected App or pressed a key while the pointer
    // sat over a newly protected destination). If every active display is
    // covered by unapproved Protected Apps, deliver the release only directly to
    // `target.pid` when unprotected, or suppress global HID release.
    if stopped.is_some() {
        if !touched()
            && !secure_blocked()
            && can_escape()
            && crate::mac::app::frontmost_pid() == Some(target.pid)
            && crate::mac::input::server_front() == target.pid
        {
            let esc_down = CGEvent::new_keyboard_event(poster.source.as_deref(), 53, true);
            let esc_up = CGEvent::new_keyboard_event(poster.source.as_deref(), 53, false);
            if let (Some(esc_down), Some(esc_up)) = (esc_down, esc_up)
                && !touched()
                && !secure_blocked()
                && can_escape()
                && crate::mac::app::frontmost_pid() == Some(target.pid)
                && crate::mac::input::server_front() == target.pid
            {
                for esc in [&esc_down, &esc_up] {
                    CGEvent::set_integer_value_field(
                        Some(esc),
                        CGEventField::EventSourceUserData,
                        TAG,
                    );
                    crate::mac::ime::note_posted();
                    CGEvent::post_to_pid(target.pid, Some(esc));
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
                    let _ = poster.post(CGEventType::LeftMouseDragged, safe_at);
                }
                release.at = safe_at;
            }
            None => {
                if !secure_blocked() && can_escape() {
                    CGEvent::set_location(Some(&release.event), CGPoint::new(from.0, from.1));
                    CGEvent::set_integer_value_field(
                        Some(&release.event),
                        CGEventField::EventSourceUserData,
                        TAG,
                    );
                    crate::mac::ime::note_posted();
                    CGEvent::post_to_pid(target.pid, Some(&release.event));
                }
                release.pressed = false;
                log::warn!(
                    "input queue: drag abort found no unprotected release point on any display; avoiding global mouse-up over protected destination"
                );
            }
        }
    }
    std::mem::drop(release);
    let released = began.elapsed();
    let over_ms = over.map_or(0, |t| t.elapsed().as_millis());
    thread::sleep(AFTER_RELEASE);
    let (count, spent) = checks.get();
    let ms = |d: Duration| d.as_millis();
    log::info!(
        "input queue: drag of {:.0} pt took {} ms: window forward {} ms, press at {} ms, {} moves until {} ms, release at {} ms after {over_ms} ms over the drop window; {count} checks took {} ms; {}",
        (to.0 - from.0).hypot(to.1 - from.1),
        ms(began.elapsed()),
        ms(forward),
        ms(pressed),
        points.len(),
        ms(travelled),
        ms(released),
        ms(spent),
        match (between, session) {
            (false, _) => "within one window".to_string(),
            (true, Some(after)) => format!("drag session began {} ms after the press", ms(after)),
            (true, None) => "no drag session seen".to_string(),
        }
    );
    match stopped {
        Some(why) => Outcome::Stopped(why),
        None => Outcome::Done,
    }
}

/// One complete click at `at`, global points, with the user's pointer
/// (ADR 0013, "Clicks"): the window comes forward as for a drag, the
/// pointer goes to the point, and each press is released before the next.
/// `go` is checked before every event, with the user's touch, secure input
/// and the app still in front; `still`, that the element at the point is
/// the one the agent aimed at, once the window is forward. Every button
/// pressed goes up before this returns, however it ends. A press that has
/// to stop goes up where `find_safe_release` says, never over Agent
/// Screen's own windows or a Protected App; with no such point, the
/// release goes to the target's process alone when `can_post_to_target`.
#[expect(
    clippy::too_many_arguments,
    reason = "real_input::click_at takes target, coordinates, flags, and fallback hooks explicitly"
)]
pub fn click_at(
    target: WindowTarget,
    at: (f64, f64),
    click: real_click::Click,
    flags: CGEventFlags,
    go: impl Fn((f64, f64)) -> bool,
    still: impl Fn() -> bool,
    find_safe_release: impl Fn((f64, f64)) -> Option<(f64, f64)>,
    can_post_to_target: impl Fn() -> bool,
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
    let (button, bit, down, up, dragged) = match click.button {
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
    };
    let pid = target.pid;
    let front = || crate::mac::app::frontmost_pid() == Some(pid);
    let allowed = |at| go(at) && !touched() && !secure_blocked();
    if !allowed(at) {
        return Outcome::Refused("the approval ended before the click");
    }
    // An app in the background takes a click as a click on its window to
    // bring it forward: the app comes to the front first. The grant's end
    // puts the user's app back.
    let _holding = Holding::new(pid);
    if let Err(why) = come_forward(target, || allowed(at)) {
        return Outcome::Refused(why);
    }
    // Under AeroSpace the window takes a second to settle: a list could
    // reorder meanwhile. The element at the point is checked once more.
    if !still() {
        return Outcome::Refused(real_click::CONTENT_CHANGED);
    }
    let mut release: Option<Release> = None;
    let mut pressed = false;
    for event in click.events() {
        if !allowed(at) || !front() {
            let why = if touched() {
                "the user moved the mouse or pressed a key"
            } else if !front() {
                "the foreground app changed"
            } else {
                "the approval or target geometry changed"
            };
            if let Some(held) = release.as_mut().filter(|held| held.pressed) {
                // The point may now be under Agent Screen's own window or a
                // Protected App: the button goes up where it is safe.
                let live_at = if touched() {
                    cursor_location().unwrap_or(held.at)
                } else {
                    held.at
                };
                match find_safe_release(live_at) {
                    Some(safe_at) => {
                        if !touched() && safe_at != held.at {
                            let _ = poster.send(poster.mouse(dragged, safe_at, button, 1));
                        }
                        held.at = safe_at;
                    }
                    None => {
                        if !secure_blocked() && can_post_to_target() {
                            crate::mac::ime::note_posted();
                            CGEvent::post_to_pid(pid, Some(&held.event));
                        }
                        held.pressed = false;
                        log::warn!(
                            "input queue: click abort found no safe release point on any display; avoiding a global mouse-up"
                        );
                    }
                }
            }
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
                thread::sleep(Duration::from_millis(60));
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

/// How a menu click that has to stop while its button is down ends.
pub(super) struct Abort<'a> {
    pub(super) pid: i32,
    /// Closes the open menu, so the release picks nothing.
    pub(super) close: &'a dyn Fn(),
    pub(super) find_safe_release: &'a dyn Fn((f64, f64)) -> Option<(f64, f64)>,
    pub(super) can_post_to_target: &'a dyn Fn() -> bool,
}

/// One click at `at`. The button goes up however this ends: at `at` when
/// the point is still allowed after the hold, else as `abort` says.
pub(super) fn click(
    poster: &Poster,
    at: (f64, f64),
    allowed: &dyn Fn((f64, f64)) -> bool,
    front: &dyn Fn() -> bool,
    abort: &Abort,
) -> Result<(), &'static str> {
    let why = || {
        if touched() {
            "the user moved the mouse or pressed a key"
        } else {
            "the approval, the display or the front app changed"
        }
    };
    if !allowed(at) || !front() {
        return Err(why());
    }
    let Some(up) = poster.event(CGEventType::LeftMouseUp, at) else {
        return Err("the release event could not be created before pressing");
    };
    let mut release = Release {
        event: up,
        at,
        pressed: false,
        button: LEFT,
    };
    if !poster.post(CGEventType::LeftMouseDown, at) {
        return Err("the press could not be created");
    }
    release.pressed = true;
    thread::sleep(Duration::from_millis(50));
    // The point may have gone under Agent Screen's own window or a
    // Protected App, or the approval ended, while the button was down.
    if !allowed(at) || !front() {
        let stopped = why();
        (abort.close)();
        let live_at = if touched() {
            cursor_location().unwrap_or(at)
        } else {
            at
        };
        match (abort.find_safe_release)(live_at) {
            Some(safe_at) => {
                if !touched() && safe_at != at {
                    let _ = poster.post(CGEventType::LeftMouseDragged, safe_at);
                }
                release.at = safe_at;
            }
            None => {
                if !secure_blocked() && (abort.can_post_to_target)() {
                    crate::mac::ime::note_posted();
                    CGEvent::post_to_pid(abort.pid, Some(&release.event));
                }
                release.pressed = false;
                log::warn!(
                    "input queue: menu click abort found no safe release point on any display; avoiding a global mouse-up"
                );
            }
        }
        drop(release);
        return Err(stopped);
    }
    drop(release);
    thread::sleep(Duration::from_millis(30));
    Ok(())
}
