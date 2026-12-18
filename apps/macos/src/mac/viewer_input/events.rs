use super::ime_bridge::{
    flush_before_click, hold, input_method_sees, inspect_for_input_method, press_of,
    routing_secrecy, source_now, take_for_commit, through_input_method,
};
use super::private_tap::{KeyHold, event_button, is_release, menu_takes};
use super::release::{release_lost_press_matching, release_replaced_press};
use super::secure_found;
use super::{
    Down, EVENT_AT, GESTURE, State, Through, event_time, given_up, note_route, report_input,
    touched,
};
use super::{INJECTING, KEY_AT_PRESS, MARKED, REPLAYING, ROUTED, STATE, TAKE_KEY};
use super::{window_at, window_number};
use crate::mac::click_diagnostics::{Click, Event as ClickEvent, Phase};
use crate::mac::input::Forwarder;
use crate::mac::native::Native;
use crate::mac::{cg, click_diagnostics as diagnostics, menubar_height, native};
use agent_screen_model::viewer_gesture::{Admission, Picture, global};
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
    handle_admitted(event, mtm, None)
}

fn local(event: &NSEvent) -> (f64, f64) {
    let p = event.locationInWindow();
    (p.x, p.y)
}

fn admission(event: &NSEvent, mtm: MainThreadMarker) -> Option<Admission> {
    let number = event_button(event)?;
    let window = event.window(mtm)?;
    let id = window_number(&window);
    let local_up = (event.r#type() == NSEventType::LeftMouseUp && !INJECTING.with(Cell::get))
        .then(|| {
            let stamp = std::time::Duration::try_from_secs_f64(event.timestamp()).ok()?;
            let point = window.convertPointToScreen(event.locationInWindow());
            Some((
                crate::mac::clock::Stamp(stamp),
                (point.x, native::primary_height() - point.y),
                crate::mac::clock::now(),
                crate::mac::real_input::cursor_location()?,
            ))
        })
        .flatten();
    let origin = (event.r#type() == NSEventType::LeftMouseDown).then(|| {
        let frame = window.frame();
        (
            frame.origin.x,
            native::primary_height() - frame.origin.y - frame.size.height,
        )
    });
    match event.r#type() {
        NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown => {
            if !INJECTING.with(Cell::get) && super::private_tap::dismissed_menu(number) {
                return None;
            }
            let mut g = GESTURE.lock();
            let snapshot = g.snapshot()?;
            if snapshot.0.window != id {
                return None;
            }
            g.admit(snapshot, number, origin.unwrap_or_default())
        }
        _ => {
            let mut g = GESTURE.lock();
            let a = g.active(number).filter(|a| a.picture.window == id)?;
            if let Some((stamp, point, observed, cursor)) = local_up {
                g.confirm_local_up(a, stamp, point, observed, cursor);
            }
            Some(a)
        }
    }
}

pub(super) fn handle_admitted(
    event: &NSEvent,
    mtm: MainThreadMarker,
    taken: Option<Admission>,
) -> bool {
    let outer = EVENT_AT.replace(Some(event_time(event)));
    let handled = handle_event(event, mtm, taken);
    EVENT_AT.set(outer);
    handled
}

fn handle_event(event: &NSEvent, mtm: MainThreadMarker, taken: Option<Admission>) -> bool {
    let receipt = taken.or_else(|| admission(event, mtm));
    let target = receipt.and_then(|a| {
        let at = a.picture.map_local(local(event), false)?;
        global(at, cg::display_bounds(a.picture.display))
    });
    if receipt.is_some()
        && objc2_app_kit::NSApplication::sharedApplication(mtm)
            .modalWindow()
            .is_some()
    {
        let epoch = GESTURE.lock().epoch();
        release_lost_press_matching(epoch, None);
        return true;
    }
    let down = matches!(
        event.r#type(),
        NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown
    );
    if !REPLAYING.with(Cell::get) {
        if down && let Some(next) = receipt {
            release_replaced_press(next);
        }
        // Before AppKit makes the Viewer key for this press.
        if event.r#type() == NSEventType::LeftMouseDown
            && let Some(window) = event.window(mtm)
            && STATE.with(|s| {
                s.try_borrow()
                    .is_ok_and(|s| s.window == &raw const *window as usize)
            })
        {
            KEY_AT_PRESS.set(Some(window.isKeyWindow()));
        }
        // With the Give menu open, a press on the picture closes it and
        // reaches nothing, through the private press or AppKit alike.
        if menu_takes(event, target.is_some() && takes_key()) {
            return true;
        }
    }
    let click = if down && receipt.is_some() {
        Click::begin()
    } else {
        None
    };
    if click.is_some() {
        diagnostics::within(click, Phase::Down, || {
            diagnostics::emit(|| ClickEvent::Press {
                private: taken.is_some(),
                event_us: std::time::Duration::try_from_secs_f64(event.timestamp())
                    .unwrap_or_default()
                    .as_micros(),
            });
        });
    }
    // Only keys are replayed, so replay needs no list lookup.
    let mut list_press = false;
    if !REPLAYING.with(Cell::get) && down {
        // Outside the state: a window becoming key draws at once, and its
        // paint reports the layout here.
        if takes_key()
            && let Some(at) = target
            && let Some(window) = event.window(mtm)
        {
            // A list or panel there may close as its app loses active, and
            // the Viewer becoming key activates Agent Screen: the press and
            // its release reach the list first (`viewer_press`).
            let key = window.isKeyWindow();
            let own = crate::num::own_pid();
            let already_front = key
                && crate::mac::input::front() == Some(own)
                && crate::mac::input::server_front() == own;
            list_press = !already_front && crate::mac::input::on_list(at);
            if !key && !list_press {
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
    let handled = handle_in(event, mtm, list_press, receipt, click, &mut after);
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
    if is_release(event.r#type()) && !handled && taken.is_none() {
        let epoch = GESTURE.lock().epoch();
        release_lost_press_matching(epoch, event_button(event));
    }
    // Outside the state: the input method calls back into the Viewer.
    match after {
        Some(After::Through(key)) => through_input_method(&key),
        Some(After::Sees(window, event)) => input_method_sees(&window, &event),
        None => {}
    }
    handled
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
/// Viewer becomes key first: once Agent Screen is the front process, AppKit
/// waits for the press the Viewer withholds, `makeKeyWindow` does nothing,
/// and the input method composes nothing.
fn take_keyboard_after_list(after: &AfterList) {
    let window = STATE.with(|s| s.try_borrow().map(|s| s.window).unwrap_or(0));
    let Some(window) = window_at(window) else {
        return;
    };
    if window_number(window) != after.viewer {
        return;
    }
    if after.take_key {
        native::make_key(window);
    }
    if after.front {
        crate::mac::input::note_viewer_press(after.viewer);
    }
}

fn takes_key() -> bool {
    !INJECTING.with(Cell::get) || TAKE_KEY.with(Cell::get)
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
    content: [f64; 4],
    display: u32,
    forwarder: Forwarder,
}

impl Viewer {
    fn remote(&self, event: &NSEvent, clamp: bool, s: &State) -> Option<(f64, f64)> {
        remote(
            event,
            &self.window,
            self.content,
            self.display,
            clamp,
            s.frame_pixels,
        )
    }
}

fn handle_in(
    event: &NSEvent,
    mtm: MainThreadMarker,
    list_press: bool,
    receipt: Option<Admission>,
    click: Option<Click>,
    after: &mut Option<After>,
) -> bool {
    STATE.with(|state| {
        let mut s = state.borrow_mut();
        let Some(window) = event.window(mtm) else {
            return false;
        };
        if s.window == 0 || &raw const *window as usize != s.window || s.blocked {
            return false;
        }
        let content = receipt.map(|a| a.picture.content).or(s.content);
        let (Some((display, forwarder)), Some(content)) = (s.display.clone(), content) else {
            return false;
        };
        let view = Viewer {
            window,
            content,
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
            NSEventType::LeftMouseDown
            | NSEventType::RightMouseDown
            | NSEventType::OtherMouseDown => {
                receipt.is_some_and(|a| mouse_down(&mut s, event, &view, list_press, a, click))
            }
            NSEventType::LeftMouseDragged
            | NSEventType::RightMouseDragged
            | NSEventType::OtherMouseDragged => {
                receipt.is_some_and(|a| motion(&mut s, event, &view, a, false))
            }
            NSEventType::LeftMouseUp | NSEventType::RightMouseUp | NSEventType::OtherMouseUp => {
                receipt.is_some_and(|a| motion(&mut s, event, &view, a, true))
            }
            NSEventType::MouseMoved => mouse_moved(&mut s, event, &view),
            NSEventType::ScrollWheel => scrolled(&mut s, event, &view),
            NSEventType::KeyDown => key_down(&mut s, event, view, after),
            NSEventType::KeyUp => key_up(&mut s, event, &view),
            NSEventType::FlagsChanged => flags_changed(&mut s, event, view, after),
            _ => false,
        }
    })
}

fn mouse_down(
    s: &mut State,
    event: &NSEvent,
    view: &Viewer,
    list_press: bool,
    a: Admission,
    click: Option<Click>,
) -> bool {
    let Viewer {
        window,
        display,
        forwarder,
        ..
    } = view;
    let display = *display;
    if display != a.picture.display || !s.gesture.lock().current(a.token) {
        return false;
    }
    let Some((at, bounds)) = trace_mapping(click, Phase::Down, a, event, view, s) else {
        return false;
    };
    if s.gesture.lock().held().is_some() {
        return true;
    }
    // A test's press never takes the user's keyboard. A press
    // on a list takes it once the release is delivered.
    s.front_after_release = None;
    let injected = INJECTING.with(Cell::get);
    if list_press {
        tracing::debug!("viewer: a press on a list at {at:?} takes the front after its release");
        s.front_after_release = Some(AfterList {
            viewer: window_number(window),
            take_key: !injected || TAKE_KEY.with(Cell::get),
            front: !injected,
            _keys: KeyHold::new(),
        });
    } else if !injected {
        crate::mac::input::note_viewer_press(window_number(window));
    }
    // The menu bar strip: only a click that opens a menu takes
    // the display over, which the shell decides.
    if a.button == 0 && at.1 - bounds.y < menubar_height(display) {
        native::send(Native::MenuBarClick {
            display,
            x: event.locationInWindow().x,
        });
        // No release follows here to end a list's key hold.
        s.front_after_release = None;
        return true;
    }
    let point = local(event);
    let Some(post) = s.gesture.lock().down(a, point) else {
        s.front_after_release = None;
        return true;
    };
    // A click commits a composition, where the keys went, before
    // the focus moves.
    if MARKED.with(|m| m.borrow().is_some())
        && let Some(text) = take_for_commit()
    {
        forwarder.text(text, bounds);
    }
    // The user's first input takes the display over from its agent.
    touched(s);
    crate::mac::catch::agent_acted(display);
    // The focus may move: a new wait may begin.
    s.gave_up = false;
    s.click = click;
    forwarder.viewer_post(post, event.clickCount() as i64, flags(event), click);
    true
}

/// Emit rejected downs too. Off-picture points need no display query.
pub(super) fn press_point(
    picture: Picture,
    point: (f64, f64),
    clamp: bool,
    live: impl FnOnce() -> crate::model::Rect,
    metadata: impl FnOnce(Option<crate::model::Rect>, Option<(f64, f64)>) -> ClickEvent,
) -> Option<((f64, f64), crate::model::Rect)> {
    let local = picture.map_local(point, clamp);
    let bounds = local.map(|_| live());
    let mapped = local.zip(bounds).and_then(|(at, area)| global(at, area));
    diagnostics::emit(|| metadata(bounds, mapped));
    mapped.zip(bounds)
}

fn trace_mapping(
    click: Option<Click>,
    phase: Phase,
    receipt: Admission,
    event: &NSEvent,
    view: &Viewer,
    s: &State,
) -> Option<((f64, f64), crate::model::Rect)> {
    diagnostics::within(click, phase, || {
        press_point(
            receipt.picture,
            local(event),
            matches!(phase, Phase::Up),
            || cg::display_bounds(receipt.picture.display),
            |bounds, mapped| {
                let frame = view.window.frame();
                let (x, y) = local(event);
                ClickEvent::Mapping {
                    display: receipt.picture.display,
                    window_frame: [
                        frame.origin.x,
                        frame.origin.y,
                        frame.size.width,
                        frame.size.height,
                    ],
                    frame_pixels: s.frame_pixels,
                    content: receipt.picture.content,
                    view_height: receipt.picture.height,
                    point: [x, y],
                    display_bounds: bounds,
                    global: mapped,
                }
            },
        )
    })
}

fn motion(s: &mut State, event: &NSEvent, view: &Viewer, a: Admission, up: bool) -> bool {
    let point = local(event);
    let Some(post) = s.gesture.lock().motion(a, point, up) else {
        return false;
    };
    if !up {
        if post.forwards_motion() {
            view.forwarder.viewer_post(post, 1, flags(event), None);
        }
        return true;
    }
    let click = s.click.take();
    trace_mapping(click, Phase::Up, a, event, view, s);
    view.forwarder
        .viewer_post(post, event.clickCount() as i64, flags(event), click);
    if let Some(after) = s.front_after_release.take() {
        // Once the release is delivered. Keys wait meanwhile,
        // at most `KEY_WAIT` each, and the hold ends however
        // the job ends, dropped with it included.
        view.forwarder.after(move || {
            dispatch2::DispatchQueue::main().exec_async(move || {
                if GESTURE.lock().current(a.token) {
                    take_keyboard_after_list(&after);
                }
                drop(after);
            });
        });
    }
    // The click may have focused a field: once it lands.
    inspect_for_input_method(&view.forwarder, view.display);
    true
}

fn mouse_moved(s: &mut State, event: &NSEvent, view: &Viewer) -> bool {
    if s.gesture.lock().held().is_none()
        && let Some(at) = view.remote(event, false, s)
    {
        view.forwarder.mouse_moved(at, flags(event));
        // AppKit gets the motion too, but the user is at the
        // display all the same.
        report_input(s);
    }
    false
}

fn scrolled(s: &mut State, event: &NSEvent, view: &Viewer) -> bool {
    let Some(at) = view.remote(event, false, s) else {
        return false;
    };
    // Fingers resting on the trackpad send MayBegin and empty
    // events: only a scroll that moves something takes over.
    let moved = event.scrollingDeltaX() != 0.0 || event.scrollingDeltaY() != 0.0;
    if moved && !event.phase().contains(NSEventPhase::MayBegin) {
        touched(s);
        crate::mac::catch::agent_acted(view.display);
    }
    view.forwarder.scroll(
        at,
        (event.scrollingDeltaX(), event.scrollingDeltaY()),
        event.hasPreciseScrollingDeltas(),
        scroll_phase(event.phase()),
        momentum_phase(event.momentumPhase()),
        flags(event),
    );
    true
}

fn key_down(s: &mut State, event: &NSEvent, view: Viewer, after: &mut Option<After>) -> bool {
    let code = event.keyCode();
    let Viewer {
        window,
        display,
        forwarder,
        ..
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
