use super::ime_bridge::{
    flush_before_click, hold, input_method_sees, press_of, routing_secrecy, source_now,
    through_input_method,
};
use super::portal_tap::menu_takes;
use super::secure_found;
use super::{
    Down, EVENT_AT, State, Through, event_time, given_up, note_route, report_input, touched,
};
use super::{INJECTING, KEY_AT_PRESS, REPLAYING, ROUTED, STATE};
use crate::mac::input::Forwarder;
use crate::mac::native::Native;
use crate::mac::{cg, menubar_height, native};
use agent_screen_model::viewer_keys;
use agent_screen_model::viewer_keys::{Route, Secrecy, Source};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSEvent, NSEventType, NSWindow};
use objc2_core_graphics::CGEventFlags;
use std::cell::Cell;

pub(super) fn flags(event: &NSEvent) -> CGEventFlags {
    CGEventFlags(event.modifierFlags().0 as u64)
}
/// Handle one event; false lets it go on to GPUI.
pub(super) fn handle(event: &NSEvent, mtm: MainThreadMarker) -> bool {
    let outer = EVENT_AT.replace(Some(event_time(event)));
    let handled = handle_event(event, mtm);
    EVENT_AT.set(outer);
    handled
}

fn handle_event(event: &NSEvent, mtm: MainThreadMarker) -> bool {
    if !matches!(
        event.r#type(),
        NSEventType::KeyDown | NSEventType::KeyUp | NSEventType::FlagsChanged
    ) {
        return handle_chrome(event, mtm);
    }
    // A composition's keys reach a password field before any key typed
    // after them, which the field gets as a key.
    if event.r#type() == NSEventType::KeyDown {
        secure_found();
    }
    let mut after = None;
    let handled = handle_in(event, mtm, &mut after);
    if handled {
        STATE.with(|s| {
            if let Ok(mut s) = s.try_borrow_mut() {
                report_input(&mut s);
            }
        });
    }
    // Outside the state: the input method calls back into the Viewer.
    match after {
        Some(After::Through(key)) => through_input_method(&key),
        Some(After::Sees(window, event)) => input_method_sees(&window, &event),
        None => {}
    }
    handled
}

fn handle_chrome(event: &NSEvent, mtm: MainThreadMarker) -> bool {
    let Some(window) = event.window(mtm) else {
        return false;
    };
    if super::resize::track(&window, event) {
        return true;
    }
    let picture = STATE.with(|s| {
        let s = s.try_borrow().ok()?;
        if s.window != &raw const *window as usize || s.blocked {
            return None;
        }
        if event.r#type() == NSEventType::LeftMouseDown {
            KEY_AT_PRESS.set(Some(window.isKeyWindow()));
        }
        let at = event.locationInWindow();
        let p = agent_screen_model::viewer_press::normalize_viewer_point(
            (at.x, at.y),
            window.contentView()?.frame().size.height,
            s.content?,
        )?;
        Some((s.display.as_ref()?.0, p.1))
    });
    if menu_takes(event, picture.is_some()) {
        return true;
    }
    if event.r#type() == NSEventType::LeftMouseDown
        && let Some((display, y)) = picture
        && !super::portal_tap::dismissed_menu(0)
        && y * cg::display_bounds(display).height < menubar_height(display)
    {
        flush_before_click();
        native::send(Native::MenuBarClick {
            display,
            x: event.locationInWindow().x,
        });
        return true;
    }
    false
}
/// Work for after the event's state borrow, as it may come back into it.
enum After {
    /// A key through the input context.
    Through(Through),
    /// A modifier change for the input context to see.
    Sees(Retained<NSWindow>, Retained<NSEvent>),
}

struct Viewer {
    window: Retained<NSWindow>,
    display: u32,
    forwarder: Forwarder,
}

fn handle_in(event: &NSEvent, mtm: MainThreadMarker, after: &mut Option<After>) -> bool {
    STATE.with(|state| {
        let mut s = state.borrow_mut();
        let Some(window) = event.window(mtm) else {
            return false;
        };
        if s.window == 0 || &raw const *window as usize != s.window || s.blocked {
            return false;
        }
        let Some((display, forwarder)) = s.display.clone() else {
            return false;
        };
        let view = Viewer {
            window,
            display,
            forwarder,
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
            NSEventType::KeyDown => key_down(&mut s, event, view, after),
            NSEventType::KeyUp => key_up(&mut s, event, &view),
            NSEventType::FlagsChanged => flags_changed(&mut s, event, view, after),
            _ => false,
        }
    })
}

fn key_down(s: &mut State, event: &NSEvent, view: Viewer, after: &mut Option<After>) -> bool {
    let code = event.keyCode();
    let Viewer {
        window,
        display,
        forwarder,
    } = view;
    touched(s);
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
    if viewer_keys::holds(source, secrecy, press, given_up(s)) {
        ROUTED.with(|r| r.set(Some("held")));
        hold(s, event);
        return true;
    }
    let route = viewer_keys::route(source, secrecy, press);
    if route == Route::InputMethod {
        s.downs.remove(&code);
        *after = Some(After::Through(Through {
            event: objc2::Message::retain(event),
            window,
            display,
            forwarder,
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

fn key_up(s: &mut State, event: &NSEvent, view: &Viewer) -> bool {
    let code = event.keyCode();
    // As its press went; one the Viewer never saw goes out.
    match s.downs.remove(&code) {
        Some(Down::Kept | Down::UpSent) => {}
        Some(Down::Raw) | None => {
            view.forwarder
                .key(code, false, flags(event), cg::display_bounds(view.display));
        }
    }
    true
}

fn flags_changed(s: &mut State, event: &NSEvent, view: Viewer, after: &mut Option<After>) -> bool {
    let source = source_now();
    let secrecy = routing_secrecy(&view.forwarder);
    // Shift switches the input method's mode: while the focus
    // is unknown, it waits with the keys, so the input method
    // sees it once the focus is known to be no password field.
    if viewer_keys::holds_modifier(source, secrecy, event.keyCode(), given_up(s)) {
        view.forwarder
            .inspect_unless_pending(cg::display_bounds(view.display));
        hold(s, event);
        return true;
    }
    view.forwarder.flags_changed(event.keyCode(), flags(event));
    // An input method switches modes on Shift alone: it sees
    // the modifiers too, after the state's borrow.
    if !INJECTING.with(Cell::get) && source == Source::InputMethod && secrecy == Secrecy::Open {
        *after = Some(After::Sees(view.window, objc2::Message::retain(event)));
    }
    true
}
