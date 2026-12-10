use super::ime_bridge::{
    flush_before_click, hold, input_method_sees, inspect_for_input_method, press_of,
    routing_secrecy, source_now, take_for_commit, through_input_method,
};
use super::private_tap::{KeyHold, PRIVATE_GATE, event_button, is_release, menu_takes};
use super::release::release_lost_press_matching;
use super::secure_found;
use super::{Down, Through, drop_list_hold, given_up, note_route, report_input, set_pressed};
use super::{INJECTING, KEY_AT_PRESS, MARKED, REPLAYING, ROUTED, STATE, TAKE_KEY};
use crate::mac::click_diagnostics::{Click, Event as ClickEvent, Phase};
use crate::mac::input::Button;
use crate::mac::native::Native;
use crate::mac::{cg, click_diagnostics as diagnostics, menubar_height, native};
use agent_screen_model::viewer_keys;
use agent_screen_model::viewer_keys::{Route, Secrecy, Source};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSEvent, NSEventPhase, NSEventType, NSWindow};
use objc2_core_graphics::CGEventFlags;
use std::cell::Cell;

pub(super) fn flags(event: &NSEvent) -> CGEventFlags {
    CGEventFlags(event.modifierFlags().0 as u64)
}

/// NSEventPhase to CGScrollPhase.
fn scroll_phase(phase: NSEventPhase) -> i64 {
    if phase.contains(NSEventPhase::Began) {
        1
    } else if phase.contains(NSEventPhase::Changed) {
        2
    } else if phase.contains(NSEventPhase::Ended) {
        4
    } else if phase.contains(NSEventPhase::Cancelled) {
        8
    } else if phase.contains(NSEventPhase::MayBegin) {
        128
    } else {
        0
    }
}

/// NSEventPhase to CGMomentumScrollPhase.
fn momentum_phase(phase: NSEventPhase) -> i64 {
    if phase.contains(NSEventPhase::Began) {
        1
    } else if phase.contains(NSEventPhase::Changed) {
        2
    } else if phase.contains(NSEventPhase::Ended) || phase.contains(NSEventPhase::Cancelled) {
        3
    } else {
        0
    }
}

/// The event's point on the display, in global CG coordinates, or None
/// outside the image unless `clamp`.
fn remote(
    event: &NSEvent,
    window: &NSWindow,
    content: [f64; 4],
    display: u32,
    clamp: bool,
    frame_pixels: Option<[usize; 2]>,
) -> Option<(f64, f64)> {
    let at = event.locationInWindow();
    let height = window.contentView()?.frame().size.height;
    remote_point(
        (at.x, at.y),
        height,
        content,
        clamp,
        || cg::display_bounds(display),
        |bounds, global| {
            let f = window.frame();
            ClickEvent::Mapping {
                display,
                window_frame: [f.origin.x, f.origin.y, f.size.width, f.size.height],
                frame_pixels,
                content,
                view_height: height,
                point: [at.x, at.y],
                display_bounds: bounds,
                global,
            }
        },
    )
}

// The real mapping seam. A rejected point still emits opt-in metadata,
// without querying display bounds. The metadata closure stays lazy.
pub(super) fn remote_point(
    at: (f64, f64),
    height: f64,
    content: [f64; 4],
    clamp: bool,
    bounds: impl FnOnce() -> crate::model::Rect,
    metadata: impl FnOnce(Option<crate::model::Rect>, Option<(f64, f64)>) -> ClickEvent,
) -> Option<(f64, f64)> {
    let normalized = normalized_point(at, height, content, clamp);
    let bounds = normalized.map(|_| bounds());
    let global = normalized
        .zip(bounds)
        .and_then(|(n, b)| agent_screen_model::viewer_press::map_viewer_point(n, b));
    diagnostics::emit(|| metadata(bounds, global));
    global
}

fn normalized_point(
    at: (f64, f64),
    height: f64,
    content: [f64; 4],
    clamp: bool,
) -> Option<(f64, f64)> {
    agent_screen_model::viewer_press::normalize_viewer_point(at, height, content, clamp)
}

/// Handle one event; false lets it go on to GPUI.
pub(super) fn handle(event: &NSEvent, mtm: MainThreadMarker) -> bool {
    if !REPLAYING.with(Cell::get) {
        // Before AppKit makes the Viewer key for this press.
        if event.r#type() == NSEventType::LeftMouseDown
            && let Some(window) = event.window(mtm)
            && STATE.with(|s| {
                s.try_borrow()
                    .is_ok_and(|s| s.window == &*window as *const NSWindow as usize)
            })
        {
            KEY_AT_PRESS.set(Some(window.isKeyWindow()));
        }
        // With the Give menu open, a press on the picture closes it and
        // reaches nothing, through the private press or AppKit alike.
        if menu_takes(event, mtm) {
            return true;
        }
    }
    // Whether this press hits a list or panel on the display. Only key
    // events are replayed, so a replay never needs it.
    let mut list_press = false;
    if !REPLAYING.with(Cell::get)
        && matches!(
            event.r#type(),
            NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown
        )
    {
        // Outside the state: a window becoming key draws at once, and its
        // paint reports the layout here.
        if let Some(window) = pressed_viewer(event, mtm) {
            // A list or panel there may close as its app loses active, and
            // the Viewer becoming key activates Agent Screen: the press and
            // its release reach the list first (`viewer_press`).
            list_press = press_hits_list(event, &window);
            if !list_press {
                native::make_key(&window);
            }
        }
        flush_before_click(event, mtm);
    }
    // A composition's keys reach a password field before any key typed
    // after them, which the field gets as a key.
    if event.r#type() == NSEventType::KeyDown {
        secure_found();
    }
    let mut after = None;
    let handled = handle_in(event, mtm, list_press, &mut after);
    // Every event the Viewer took (press, drag, release, scroll, key) is
    // the user at the display. Motion, which AppKit gets too, reports
    // where it is forwarded.
    if handled {
        STATE.with(|s| {
            if let Ok(mut s) = s.try_borrow_mut() {
                report_input(&mut s);
            }
        });
    }
    // A release the handler let go, as with a sheet up mid-press or an up on
    // another Agent Screen window, only releases a matching held button so an
    // unrelated local mouse-up never cancels a live Viewer drag or menu press.
    if is_release(event.r#type()) {
        if !handled {
            let epoch = PRIVATE_GATE.lock().unwrap_or_else(|e| e.into_inner()).epoch;
            release_lost_press_matching(epoch, event_button(event));
        } else {
            drop_list_hold();
        }
    }
    // Outside the state: the input method calls back into the Viewer.
    match after {
        Some(After::Through(key)) => through_input_method(key),
        Some(After::Sees(window, event)) => input_method_sees(&window, &event),
        None => {}
    }
    handled
}

/// Whether a press on the Viewer's picture lands on a list or panel of an
/// app on the display (`viewer_press`).
fn press_hits_list(event: &NSEvent, window: &NSWindow) -> bool {
    let mapped = STATE.with(|s| {
        let s = s.try_borrow().ok()?;
        let (display, _) = s.display.clone()?;
        Some((display, s.content?, s.frame_pixels))
    });
    let Some((display, content, frame_pixels)) = mapped else {
        return false;
    };
    remote(event, window, content, display, false, frame_pixels)
        .is_some_and(crate::mac::input::on_list)
}

/// What a press on a list owes once its release is delivered.
pub(super) struct AfterList {
    pub(super) viewer: u32,
    /// Make the Viewer key: the user's press, or a test's that takes it.
    take_key: bool,
    /// Make Agent Screen the front process: the user's press only.
    pub(super) front: bool,
    /// Keys wait from the press until this goes.
    _keys: KeyHold,
}

/// After a press on a list: the Viewer takes the keyboard, as it does at
/// any other press, now that the list has the press and its release. The
/// Viewer becomes key first (ADR 0008).
fn take_keyboard_after_list(after: &AfterList) {
    let window = STATE.with(|s| s.try_borrow().map(|s| s.window).unwrap_or(0));
    if window == 0 {
        return;
    }
    let window = unsafe { &*(window as *const NSWindow) };
    if window.windowNumber() as u32 != after.viewer {
        return;
    }
    if after.take_key {
        native::make_key(window);
    }
    if after.front {
        crate::mac::input::note_viewer_press(after.viewer);
    }
}

/// The Viewer's window, when `event` is a press on its picture that takes
/// the keyboard: the user's, or a test's that stands in for one. The window
/// becomes key before the press is handled, as handling it makes Agent
/// Screen WindowServer's front process (`note_viewer_press`). The other
/// way round, AppKit takes that for an activation by a click and waits for
/// the press to finish it, and the monitor keeps the press from AppKit: the
/// app then has no key window, the Viewer's input context is never the
/// current one, and the input method composes nothing (ADR 0008).
pub(super) fn pressed_viewer(event: &NSEvent, mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
    if INJECTING.with(Cell::get) && !TAKE_KEY.with(Cell::get) {
        return None;
    }
    let window = event.window(mtm)?;
    let height = window.contentView()?.frame().size.height;
    let at = event.locationInWindow();
    let on_picture = STATE.with(|s| {
        s.try_borrow().is_ok_and(|s| {
            s.window == &*window as *const NSWindow as usize
                && !s.blocked
                && s.display.is_some()
                && s.content.is_some_and(|content| {
                    normalized_point((at.x, at.y), height, content, false).is_some()
                })
        })
    });
    on_picture.then_some(window)
}

/// Work for after the event's state borrow, as it may come back into it.
enum After {
    /// A key through the input context.
    Through(Through),
    /// A modifier change for the input context to see.
    Sees(Retained<NSWindow>, Retained<NSEvent>),
}

fn handle_in(
    event: &NSEvent,
    mtm: MainThreadMarker,
    list_press: bool,
    after: &mut Option<After>,
) -> bool {
    STATE.with(|state| {
        let mut s = state.borrow_mut();
        let Some(window) = event.window(mtm) else {
            return false;
        };
        if s.window == 0 || &*window as *const NSWindow as usize != s.window || s.blocked {
            return false;
        }
        let (Some((display, forwarder)), Some(content)) = (s.display.clone(), s.content) else {
            return false;
        };
        let kind = event.r#type();
        // Key events wait behind held ones, in order.
        if matches!(
            kind,
            NSEventType::KeyDown | NSEventType::KeyUp | NSEventType::FlagsChanged
        ) && !REPLAYING.with(Cell::get)
            && !s.held.is_empty()
        {
            if kind == NSEventType::KeyDown {
                ROUTED.with(|r| r.set(Some("held")));
            }
            hold(&mut s, event);
            return true;
        }
        match kind {
            NSEventType::LeftMouseDown
            | NSEventType::RightMouseDown
            | NSEventType::OtherMouseDown => {
                let Some(pressed) = event_button(event) else {
                    return false;
                };
                let click = Click::begin();
                let Some(at) = diagnostics::within(click, Phase::Down, || {
                    remote(event, &window, content, display, false, s.frame_pixels)
                }) else {
                    return false;
                };
                // A test's press never takes the user's keyboard. A press
                // on a list takes it once the release is delivered.
                s.front_after_release = None;
                let injected = INJECTING.with(Cell::get);
                if list_press {
                    log::debug!(
                        "viewer: a press on a list at {at:?} takes the front after its release"
                    );
                    s.front_after_release = Some(AfterList {
                        viewer: window.windowNumber() as u32,
                        take_key: !injected || TAKE_KEY.with(Cell::get),
                        front: !injected,
                        _keys: KeyHold::new(),
                    });
                } else if !injected {
                    crate::mac::input::note_viewer_press(window.windowNumber() as u32);
                }
                // The menu bar strip: only a click that opens a menu takes
                // the display over, which the shell decides.
                if pressed.button == Button::Left
                    && at.1 - cg::display_bounds(display).y < menubar_height(display)
                {
                    native::send(Native::MenuBarClick {
                        display,
                        x: event.locationInWindow().x,
                    });
                    // No release follows here to end a list's key hold.
                    s.front_after_release = None;
                    return true;
                }
                // A click commits a composition, where the keys went, before
                // the focus moves.
                if MARKED.with(|m| m.borrow().is_some())
                    && let Some(text) = take_for_commit()
                {
                    forwarder.text(text, cg::display_bounds(display));
                }
                // The user's first input takes the display over from its agent.
                native::send(Native::ScreenTouched { display });
                crate::mac::catch::agent_acted(display);
                // The focus may move: a new wait may begin.
                s.gave_up = false;
                set_pressed(&mut s, Some(pressed));
                s.last_remote = Some(at);
                s.click = click;
                forwarder.mouse_down(
                    at,
                    pressed.button,
                    event.clickCount() as i64,
                    flags(event),
                    click,
                );
                true
            }
            NSEventType::LeftMouseDragged
            | NSEventType::RightMouseDragged
            | NSEventType::OtherMouseDragged => {
                let Some(pressed) = s.pressed else {
                    return false;
                };
                if event_button(event) != Some(pressed) {
                    return false;
                }
                if let Some(at) = remote(event, &window, content, display, true, s.frame_pixels) {
                    s.last_remote = Some(at);
                    forwarder.mouse_dragged(at, pressed.button, flags(event));
                }
                true
            }
            NSEventType::LeftMouseUp | NSEventType::RightMouseUp | NSEventType::OtherMouseUp => {
                let Some(pressed) = s.pressed else {
                    return false;
                };
                if event_button(event) != Some(pressed) {
                    return false;
                }
                set_pressed(&mut s, None);
                let last_remote = s.last_remote.take();
                let click = s.click.take();
                if let Some(at) = diagnostics::within(click, Phase::Up, || {
                    remote(event, &window, content, display, true, s.frame_pixels)
                })
                .or(last_remote)
                {
                    forwarder.mouse_up(
                        at,
                        pressed.button,
                        event.clickCount() as i64,
                        flags(event),
                        click,
                    );
                }
                if let Some(after) = s.front_after_release.take() {
                    // Once the release is delivered. Keys wait meanwhile,
                    // at most `KEY_WAIT` each, and the hold ends however
                    // the job ends, dropped with it included.
                    forwarder.after(move || {
                        dispatch2::DispatchQueue::main().exec_async(move || {
                            take_keyboard_after_list(&after);
                            drop(after);
                        });
                    });
                }
                // The click may have focused a field: once it lands.
                inspect_for_input_method(&forwarder, display);
                true
            }
            NSEventType::MouseMoved => {
                if s.pressed.is_none()
                    && let Some(at) =
                        remote(event, &window, content, display, false, s.frame_pixels)
                {
                    forwarder.mouse_moved(at, flags(event));
                    // AppKit gets the motion too, but the user is at the
                    // display all the same.
                    report_input(&mut s);
                }
                false
            }
            NSEventType::ScrollWheel => {
                let Some(at) = remote(event, &window, content, display, false, s.frame_pixels)
                else {
                    return false;
                };
                // Fingers resting on the trackpad send MayBegin and empty
                // events: only a scroll that moves something takes over.
                let moved = event.scrollingDeltaX() != 0.0 || event.scrollingDeltaY() != 0.0;
                if moved && !event.phase().contains(NSEventPhase::MayBegin) {
                    native::send(Native::ScreenTouched { display });
                    crate::mac::catch::agent_acted(display);
                }
                forwarder.scroll(
                    at,
                    (event.scrollingDeltaX(), event.scrollingDeltaY()),
                    event.hasPreciseScrollingDeltas(),
                    scroll_phase(event.phase()),
                    momentum_phase(event.momentumPhase()),
                    flags(event),
                );
                true
            }
            NSEventType::KeyDown => {
                let code = event.keyCode();
                native::send(Native::ScreenTouched { display });
                crate::mac::catch::agent_acted(display);
                let press = press_of(event);
                let source = source_now();
                // As last looked up, never waited for.
                let secrecy = routing_secrecy(&forwarder);
                let bounds = cg::display_bounds(display);
                // A lookup is on its way, or this asks for one.
                if source == Source::InputMethod && secrecy == Secrecy::Unknown {
                    forwarder.inspect_unless_pending(bounds);
                }
                if viewer_keys::holds(source, secrecy, press, given_up(&s)) {
                    ROUTED.with(|r| r.set(Some("held")));
                    hold(&mut s, event);
                    return true;
                }
                let route = viewer_keys::route(source, secrecy, press);
                if route == Route::InputMethod {
                    s.downs.remove(&code);
                    *after = Some(After::Through(Through {
                        event: objc2::Message::retain(event),
                        window: window.clone(),
                        display,
                        forwarder: forwarder.clone(),
                    }));
                    return true;
                }
                note_route(code, "raw");
                forwarder.key(code, true, flags(event), bounds);
                // Command shortcuts often never report their release, so
                // send it now and skip the real one if it comes.
                if flags(event).contains(CGEventFlags::MaskCommand) {
                    forwarder.key(code, false, flags(event), bounds);
                    s.downs.insert(code, Down::UpSent);
                } else {
                    s.downs.insert(code, Down::Raw);
                }
                if source == Source::InputMethod && viewer_keys::moves_focus(press) {
                    forwarder.inspect(bounds, true);
                    s.gave_up = false;
                }
                true
            }
            NSEventType::KeyUp => {
                let code = event.keyCode();
                // As its press went; one the Viewer never saw goes out.
                match s.downs.remove(&code) {
                    Some(Down::Kept) | Some(Down::UpSent) => {}
                    Some(Down::Raw) | None => {
                        forwarder.key(code, false, flags(event), cg::display_bounds(display));
                    }
                }
                true
            }
            NSEventType::FlagsChanged => {
                let source = source_now();
                let secrecy = routing_secrecy(&forwarder);
                // Shift switches the input method's mode: while the focus
                // is unknown, it waits with the keys, so the input method
                // sees it once the focus is known to be no password field.
                if viewer_keys::holds_modifier(source, secrecy, event.keyCode(), given_up(&s)) {
                    forwarder.inspect_unless_pending(cg::display_bounds(display));
                    hold(&mut s, event);
                    return true;
                }
                forwarder.flags_changed(event.keyCode(), flags(event));
                // An input method switches modes on Shift alone: it sees
                // the modifiers too, after the state's borrow.
                if !INJECTING.with(|i| i.get())
                    && source == Source::InputMethod
                    && secrecy == Secrecy::Open
                {
                    *after = Some(After::Sees(window.clone(), objc2::Message::retain(event)));
                }
                true
            }
            _ => false,
        }
    })
}
