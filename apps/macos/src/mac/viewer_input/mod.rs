//! WindowServer delivers pointer events routed by the Portal. AppKit handles
//! the Viewer controls, keyboard input and composition.
//!
//! Keys follow `viewer_keys` (ADR 0008). With a keyboard layout they go to
//! the target as keys. With an input method, every key without Command or
//! Control goes through the Viewer's input context; a key the input method
//! passes through goes on as the key itself, and text it composed goes as
//! text. A composition belongs to one generation: a drop, a Takeover's
//! start or end and a display switch each start a new one, and text from
//! an older composition is dropped.
//!
//! While it is unknown whether a password field has the target's keyboard,
//! keys the input method would see wait, in order, for the lookup, up to
//! `viewer_keys::HOLD_MS`; every key event after them waits behind them.
//! The answer routes them; when the wait runs out they go as keys. Held
//! keys belong to a generation too, and a drop discards them.

mod events;
mod ime_bridge;
mod inject;
pub(crate) mod portal;
pub(crate) mod portal_cursor;
pub(crate) mod portal_focus;
mod portal_tap;
mod release;
mod resize;
pub(crate) use ime_bridge::{
    caret_in_window, commit, commit_composition, drop_composition, has_marked_text, held_ms,
    ignored, input_context_current, inspections, lookup_answered, marked, secrecy, secure,
    secure_found, set_marked,
};
#[cfg(debug_assertions)]
pub(crate) use inject::prepare_keyboard_fixture;
pub(crate) use inject::{inject_key, inject_shift, inject_text_input};
pub(crate) use portal_tap::{
    install_portal_tap, key_before_press, portal_tap_active, set_menu_open,
};
#[cfg(debug_assertions)]
pub(crate) use release::shown_display;
pub(crate) use resize::{begin_resize, finish_resize};

#[cfg(test)]
mod tests;

use self::events::handle;
use self::ime_bridge::{inspect_for_input_method, next_generation, retag_held};
use self::release::{
    apply_layout_plan, apply_show_plan, dropped_keys_from, execute_release_plan,
    release_after_takeover,
};
use agent_screen_model::takeover_end::UserInput;

use super::input::Forwarder;
use super::native;
use super::native::Native;
use agent_screen_model::viewer_keys::{Call, Source};
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSEvent, NSEventMask, NSWindow};
use objc2_core_graphics::CGEventFlags;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

#[derive(Default)]
struct PortalGate {
    /// Additional Portal-only blocks (morphing, collapsing, Handover drop target).
    blocked: bool,
    /// The Give menu is open.
    menu_open: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct LayoutKey {
    displays: crate::mac::cg::DisplayChangeState,
    frame: objc2_foundation::NSRect,
    interactive: bool,
}

struct SpaceSnapshot {
    display_stamp: u64,
    displays: Vec<agent_screen_model::spaces::DisplaySpaces>,
    online: Vec<(String, crate::model::Rect)>,
}

impl SpaceSnapshot {
    fn read(display_stamp: u64) -> Option<Self> {
        let displays = crate::mac::cg::display_spaces()?;
        let online = crate::mac::cg::active_displays()
            .into_iter()
            .filter_map(|id| {
                Some((
                    crate::mac::cg::display_uuid(id)?,
                    crate::mac::cg::display_bounds(id),
                ))
            })
            .collect();
        Some(Self {
            display_stamp,
            displays,
            online,
        })
    }
}

fn interactive(window: &NSWindow) -> bool {
    window.isVisible()
        && window.alphaValue() > 0.01
        && MainThreadMarker::new().is_some_and(|mtm| {
            objc2_app_kit::NSApplication::sharedApplication(mtm)
                .modalWindow()
                .is_none()
        })
}

struct State<F = Forwarder> {
    /// The Viewer's `NSWindow`.
    window: usize,
    display: Option<(u32, F)>,
    /// The display image in window points, top-left origin.
    content: Option<[f64; 4]>,
    /// The Dismissal sheet is up: everything goes to GPUI.
    blocked: bool,
    portal_gate: PortalGate,
    last_layout: Option<LayoutKey>,
    space_snapshot: Option<SpaceSnapshot>,
    confirmed_clip: Option<agent_screen_model::spaces::ConfirmedClip>,
    clip_recheck_pending: bool,
    /// How each key's last press went, so its release goes the same way
    /// whatever changed meanwhile.
    downs: HashMap<u16, Down>,
    /// Key events waiting for the lookup of the target's focus, in order.
    held: VecDeque<Held>,
    /// When the current wait started.
    held_since: Option<Instant>,
    /// Counts waits, so the timer of an earlier one ends nothing.
    wait: u64,
    /// A wait ran out before any lookup answered: keys go as keys until
    /// one does, or the focus may have moved again.
    gave_up: bool,
}

impl<F> Default for State<F> {
    fn default() -> Self {
        Self {
            window: 0,
            display: None,
            content: None,
            blocked: false,
            portal_gate: PortalGate::default(),
            last_layout: None,
            space_snapshot: None,
            confirmed_clip: None,
            clip_recheck_pending: false,
            downs: HashMap::new(),
            held: VecDeque::new(),
            held_since: None,
            wait: 0,
            gave_up: false,
        }
    }
}

thread_local! {
    /// The user's input the Viewer forwarded that Core hasn't admitted
    /// yet, in order (`take_input`).
    static INPUT: RefCell<Vec<(u32, UserInput)>> = const { RefCell::new(Vec::new()) };
    /// When the user made the event being handled (`handle`).
    static EVENT_AT: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn report_input(s: &mut State) {
    report(s, false);
}

/// The user's press, scroll or key on the picture: the first takes the
/// display over.
fn touched(s: &mut State) {
    report(s, true);
}

fn report(s: &mut State, takes_over: bool) {
    if let Some((display, f)) = &s.display {
        send_input(f, *display, takes_over, portal::held(*display));
    }
}

/// Queue the user's input on `display` for Core, stamped with when they
/// made it and the Takeover it was forwarded under, which Core admits in
/// order before it decides anything on a Takeover. A run of motion keeps
/// one entry with its latest time (`UserInput::enqueue`).
fn send_input(forwarder: &Forwarder, display: u32, takes_over: bool, held: bool) {
    let input = UserInput {
        at: EVENT_AT.get().unwrap_or_else(Instant::now),
        epoch: forwarder.takeover_epoch(),
        takes_over,
        held,
    };
    let first = INPUT.with(|q| UserInput::enqueue(&mut q.borrow_mut(), display, input));
    if first {
        native::send(Native::UserInput);
    }
}

/// The user's input the Viewer forwarded since the last call, in order.
pub(crate) fn take_input() -> Vec<(u32, UserInput)> {
    INPUT.with(RefCell::take)
}

/// When the user made `event`, on `Instant`'s clock, which AppKit's
/// uptime timestamp shares; now for an event without one, as a test's.
fn event_time(event: &NSEvent) -> Instant {
    let now = Instant::now();
    let age = objc2_foundation::NSProcessInfo::processInfo().systemUptime() - event.timestamp();
    if event.timestamp() <= 0.0 || age < 0.0 {
        return now;
    }
    now.checked_sub(Duration::from_secs_f64(age)).unwrap_or(now)
}

/// A key event waiting for the lookup, with what it was typed with.
struct Held {
    event: Retained<NSEvent>,
    source: Source,
    /// Tests: what the input method does with it.
    script: Option<Script>,
    injected: bool,
    generation: u64,
}

/// How a key's press went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Down {
    /// To the target as the key: its release goes there too.
    Raw,
    /// To the target with its release, as for a Command shortcut, whose
    /// release AppKit may never report.
    UpSent,
    /// The input method kept it: its release goes nowhere.
    Kept,
}

/// A key on its way through the input context, out of the state's borrow:
/// the input method calls back into the Viewer.
struct Through {
    event: Retained<NSEvent>,
    window: Retained<NSWindow>,
    display: u32,
    forwarder: Forwarder,
}

/// Tests: what the input method does with a key, in place of the user's.
#[derive(Clone, Debug)]
pub(crate) enum Script {
    /// Marks this text.
    Mark(String),
    /// Inserts this text.
    Insert(String),
    /// Inserts the key's own characters.
    Pass,
    /// Inserts this text, then asks for the key's command, as Korean input
    /// does for Return after a syllable.
    InsertCommand(String),
    /// Nothing the Viewer sees, as for a command such as an arrow.
    Nothing,
}

impl Script {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "pass" => Self::Pass,
            "nothing" => Self::Nothing,
            _ => match text.split_once(':')? {
                ("mark", t) => Self::Mark(t.into()),
                ("insert", t) => Self::Insert(t.into()),
                ("insertcommand", t) => Self::InsertCommand(t.into()),
                _ => return None,
            },
        })
    }
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    /// Handling an event a test made: the Viewer must not take the keyboard.
    static INJECTING: Cell<bool> = const { Cell::new(false) };
    /// The text the input method has marked in the Viewer, while it
    /// composes, and the generation it started in.
    static MARKED: RefCell<Option<(String, u64)>> = const { RefCell::new(None) };
    /// Counts drops, Takeover starts and ends, and display switches.
    static GENERATION: Cell<u64> = const { Cell::new(0) };
    /// What the input method did with the key going through it now.
    static CALLS: RefCell<Option<Vec<Call>>> = const { RefCell::new(None) };
    /// Tests: the input source a key or click made by `inject_key` or
    /// `inject_click` is typed with, and what the input method does.
    static SOURCE: Cell<Option<Source>> = const { Cell::new(None) };
    static SCRIPT: RefCell<Option<Script>> = const { RefCell::new(None) };
    /// What the last key down came to: its route, or its outcome.
    static ROUTED: Cell<Option<&'static str>> = const { Cell::new(None) };
    /// Replaying a held key event: it waits no longer.
    static REPLAYING: Cell<bool> = const { Cell::new(false) };
    /// The keys that made the composition under way, with their modifiers:
    /// should a password field turn out to have the keyboard, they go to
    /// it as keys, as they would have had the Viewer known.
    static COMPOSED_KEYS: RefCell<Vec<(u16, CGEventFlags)>> = const { RefCell::new(Vec::new()) };
    /// Tests: how long held keys waited, in milliseconds.
    static HELD_MS: RefCell<Vec<f64>> = const { RefCell::new(Vec::new()) };
    /// Sending held keys before a click: none waits again until the click.
    static FLUSHING: Cell<bool> = const { Cell::new(false) };
    /// Tests: each key press's final route, in order, by key code, and how
    /// many compositions a password field found under way.
    static ROUTES: RefCell<Vec<(u16, &'static str)>> = const { RefCell::new(Vec::new()) };
    static SECURE_FOUND: Cell<u64> = const { Cell::new(0) };
}

/// A key press went this way: its route, or its outcome.
fn note_route(code: u16, route: &'static str) {
    ROUTED.with(|r| r.set(Some(route)));
    ROUTES.with(|r| {
        let mut r = r.borrow_mut();
        if r.len() >= 256 {
            r.remove(0);
        }
        r.push((code, route));
    });
}

/// Each key press's final route, by key code, for tests.
pub(crate) fn routes() -> Vec<(u16, &'static str)> {
    ROUTES.with(|r| r.borrow().clone())
}

/// How many compositions were dropped as a password field turned out to
/// have the keyboard, for tests: none should be, when the lookup came
/// first.
pub(crate) fn secure_found_count() -> u64 {
    SECURE_FOUND.with(Cell::get)
}

/// Whether a key, its wait over, may still wait: not while sending held
/// keys before a click, nor after a wait ran out.
fn given_up(s: &State) -> bool {
    s.gave_up || FLUSHING.with(Cell::get)
}

/// The Takeover of `display` started or ended. An end drops a composition,
/// now, before the card or anything else can take the keyboard and commit
/// it. A start keeps the one the key that started it began.
pub(crate) fn takeover_changed(display: u32, active: bool) {
    // STATE can be borrowed during handback. Do not leave the Portal running while AppKit defers the rest of the cleanup.
    if !active {
        if portal::active_display() == Some(display) {
            let _ = portal::force_exit("takeover_ended");
        }
        restore_portal_front_async(display);
    }
    let shown = STATE.with(|s| match s.try_borrow() {
        Ok(s) => Ok(s.display.as_ref().map(|(d, _)| *d)),
        Err(_) => Err(()),
    });
    let Ok(shown) = shown else {
        native::main_async(move || takeover_changed(display, active));
        return;
    };
    if shown != Some(display) {
        return;
    }
    if active {
        let generation = next_generation();
        MARKED.with(|m| {
            if let Some((_, g)) = m.borrow_mut().as_mut() {
                *g = generation;
            }
        });
        retag_held(generation);
    } else {
        drop_composition();
        release_after_takeover(display);
    }
}

/// Tests: press and release a key on the Viewer, as if the user typed it,
/// with Shift and Command held as asked, typing `characters`. `source`,
/// when given, stands in for the input source selected, and `script` for
/// what the input method does with the key. What the key came to: "raw"
/// for the key itself, "text" for composed text, "inputMethod" for
/// nothing yet, "held" for waiting on the focus lookup.
/// A key a test types in the Viewer.
#[derive(Clone, Copy)]
pub(crate) struct TestKey<'a> {
    pub code: u16,
    pub shift: bool,
    pub command: bool,
    pub characters: &'a str,
    /// A held key's repeat.
    pub repeat: bool,
}

/// The Viewer window `attach` recorded at `address`, or None before it.
pub(super) fn window_at<'a>(address: usize) -> Option<&'a NSWindow> {
    if address == 0 {
        return None;
    }
    // SAFETY: a non-zero `address` is the one `attach` stored from a live `&NSWindow` on the main thread. The Viewer
    // window lives as long as the app and every caller runs on the main thread, so the pointer stays valid and is only
    // used for AppKit calls there.
    Some(unsafe { &*(address as *const NSWindow) })
}

/// The window's number as the u32 the taps and the press log use. A window
/// off screen has a negative number: 0, which no window has.
pub(super) fn window_number(window: &NSWindow) -> u32 {
    u32::try_from(window.windowNumber()).unwrap_or(0)
}

pub(crate) fn cursor_host() -> Option<Retained<objc2_app_kit::NSView>> {
    STATE.with(|s| {
        let window = window_at(s.try_borrow().ok()?.window)?;
        window.isVisible().then(|| window.contentView()).flatten()
    })
}

pub(super) fn ensure_viewer_mouse_at(at: (f64, f64)) {
    let window = STATE.with(|s| s.try_borrow().ok().map(|s| s.window).unwrap_or(0));
    if let Some(window) = window_at(window) {
        native::ensure_viewer_accepts_mouse(window, at);
    }
}

pub(super) fn report_portal_input(
    display: u32,
    takes_over: bool,
    held: bool,
    press: Option<(f64, f64)>,
) {
    let forwarder = STATE.with(|s| {
        s.try_borrow().ok().and_then(|s| {
            s.display
                .as_ref()
                .filter(|(d, _)| *d == display)
                .map(|(_, f)| f.clone())
        })
    });
    if let Some(forwarder) = forwarder {
        if let Some(at) = press {
            forwarder.note_press(at);
        }
        send_input(&forwarder, display, takes_over, held);
    }
}

fn restore_portal_front_async(display: u32) {
    portal_focus::restore_front_async(display);
}

const CLIP_RECHECK_DELAY: Duration = Duration::from_millis(150);

fn schedule_clip_recheck(s: &mut State) {
    if !s.clip_recheck_pending {
        s.clip_recheck_pending = true;
        native::main_after(CLIP_RECHECK_DELAY, run_clip_recheck);
    }
}

fn run_clip_recheck() {
    let outcome = STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut s) => {
            if s.display.is_none() || !window_at(s.window).is_some_and(interactive) {
                s.clip_recheck_pending = false;
                return Ok(None);
            }
            if NSEvent::pressedMouseButtons() != 0 {
                native::main_after(CLIP_RECHECK_DELAY, run_clip_recheck);
                return Ok(None);
            }
            s.clip_recheck_pending = false;
            s.space_snapshot = None;
            Ok(Some(build_portal_geometry(&mut s, false)))
        }
        Err(_) => Err(()),
    });
    match outcome {
        Err(()) => native::main_async(run_clip_recheck),
        Ok(Some(geom)) => {
            portal::publish_geometry(geom);
            portal_cursor::refresh();
        }
        Ok(None) => {}
    }
}

/// Where macOS shows the Viewer, if separate Spaces keep it to one display.
/// While `WindowServer` can't say, the last answer that still fits stands.
fn viewer_visible_clip(
    s: &mut State,
    window: &NSWindow,
    card: crate::model::Rect,
    allow_recheck: bool,
) -> Option<crate::model::Rect> {
    use agent_screen_model::spaces::{
        ConfirmedClip, clip_covers_exclusively, is_shared_spaces, window_display_bounds,
    };
    let stamp = crate::mac::cg::display_change_stamp();
    let confirmed = s
        .confirmed_clip
        .and_then(|confirmed| confirmed.still_holds(stamp, card));
    let renewed = s
        .space_snapshot
        .as_ref()
        .is_none_or(|snap| snap.display_stamp != stamp);
    if renewed {
        s.space_snapshot = SpaceSnapshot::read(stamp);
    }
    let (known, settled) = match &s.space_snapshot {
        // Shared-Space mode spans all displays and the Viewer joins all Spaces, so
        // no per-display Space clip applies.
        Some(snap) if is_shared_spaces(&snap.displays) => return None,
        Some(snap) => {
            let fits =
                |clip: &crate::model::Rect| clip_covers_exclusively(*clip, card, &snap.online);
            if !renewed && let Some(clip) = confirmed.filter(fits) {
                return Some(clip);
            }
            let spaces = crate::mac::cg::window_spaces(window_number(window)).unwrap_or_default();
            let known = window_display_bounds(&snap.displays, &snap.online, &spaces);
            (known, known.as_ref().is_some_and(fits))
        }
        None => (None, false),
    };
    if !settled && allow_recheck {
        schedule_clip_recheck(s);
    }
    let clip = known.or(confirmed);
    s.confirmed_clip = clip.map(|clip| ConfirmedClip {
        display_stamp: stamp,
        card,
        clip,
    });
    clip
}

fn build_portal_geometry(
    s: &mut State,
    allow_recheck: bool,
) -> Option<agent_screen_model::viewer_portal::PortalGeometry> {
    let window = window_at(s.window)?;
    let (display, _) = s.display.as_ref()?;
    let display = *display;
    let [cx, cy, cw, ch] = s.content?;
    let primary_h = native::primary_height();
    let frame = window.frame();
    let origin = (
        frame.origin.x,
        primary_h - (frame.origin.y + frame.size.height),
    );
    let card_cocoa = native::frame(window);
    let card = crate::model::Rect::new(
        card_cocoa.origin.x,
        primary_h - (card_cocoa.origin.y + card_cocoa.size.height),
        card_cocoa.size.width,
        card_cocoa.size.height,
    );
    let picture = crate::model::Rect::new(origin.0 + cx, origin.1 + cy, cw, ch);
    let bounds = crate::mac::cg::display_bounds(display);
    let menubar = crate::mac::menubar_height(display);
    let eligible = !s.blocked
        && !resize::active()
        && !s.portal_gate.blocked
        && !s.portal_gate.menu_open
        && interactive(window)
        && crate::mac::cg::window_display_role(display) == crate::model::DisplayRole::Agent;
    let visible_clip = eligible
        .then(|| viewer_visible_clip(s, window, card, allow_recheck))
        .flatten();
    let mut geom = agent_screen_model::viewer_portal::PortalGeometry::new(
        window_number(window),
        display,
        picture,
        bounds,
        menubar,
        eligible,
    )
    .with_visible_clip(visible_clip);
    geom.window_origin = origin;
    Some(geom)
}

fn refresh_portal_geometry_from_main() {
    let snapshot = STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut s) => {
            s.last_layout = None;
            Ok(build_portal_geometry(&mut s, true))
        }
        Err(_) => Err(()),
    });
    let Ok(geom) = snapshot else {
        native::main_async(refresh_portal_geometry_from_main);
        return;
    };
    portal::publish_geometry(geom);
    portal_cursor::refresh();
}

/// Drop the cached Space snapshot and refresh Portal visibility after macOS
/// switches Spaces or reconfigures displays.
pub(crate) fn refresh_spaces() {
    let snapshot = STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut s) => {
            s.space_snapshot = None;
            s.last_layout = None;
            Ok(build_portal_geometry(&mut s, true))
        }
        Err(_) => Err(()),
    });
    let Ok(geom) = snapshot else {
        native::main_async(refresh_spaces);
        return;
    };
    portal::publish_geometry(geom);
    portal_cursor::refresh();
}

pub(super) fn refresh_portal_menu(open: bool) {
    let snapshot = STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut s) => {
            s.portal_gate.menu_open = open;
            s.last_layout = None;
            Ok(build_portal_geometry(&mut s, true))
        }
        Err(_) => Err(()),
    });
    let Ok(geom) = snapshot else {
        if open {
            let _ = portal::force_exit("give_menu");
        }
        native::main_async(move || refresh_portal_menu(open));
        return;
    };
    portal::publish_geometry(geom);
}

pub(crate) fn attach(window: &NSWindow) {
    let geom = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.window = std::ptr::from_ref::<NSWindow>(window) as usize;
        s.last_layout = None;
        s.confirmed_clip = None;
        build_portal_geometry(&mut s, true)
    });
    portal::publish_geometry(geom);
    native::observe_viewer_geometry(window, refresh_portal_geometry_from_main);
}

/// The display the Viewer shows, or None once it is closed.
pub(crate) fn show(display: Option<(u32, Forwarder)>) {
    resize::cancel();
    let (old_display, plan, inspect, geom) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let old = s.display.as_ref().map(|(id, _)| *id);
        let changing = old != display.as_ref().map(|(id, _)| *id);
        let dropped = if changing {
            dropped_keys_from(&std::mem::take(&mut s.held))
        } else {
            Vec::new()
        };
        let plan = apply_show_plan(&mut s, display, &dropped);
        s.last_layout = None;
        // The open window keeps its Space when it shows another display.
        if old.is_none() || s.display.is_none() {
            s.confirmed_clip = None;
        }
        let inspect = s.display.clone();
        let geom = build_portal_geometry(&mut s, true);
        (old, plan, inspect, geom)
    });
    portal::publish_geometry(geom);
    if let Some(old) = old_display
        && inspect.as_ref().map(|(id, _)| *id) != Some(old)
    {
        restore_portal_front_async(old);
    }
    execute_release_plan(plan);
    if let Some((display, forwarder)) = inspect {
        inspect_for_input_method(&forwarder, display);
    }
    // A composition belongs to the display it started on.
    drop_composition();
}

/// Where the image is, and whether the sheet covers it. The Viewer reports
/// this on every paint.
///
/// AppKit paints a window that becomes key at once, inside whatever made it
/// key. When that is the input handler, which holds the state, the report
/// waits for the event to finish: a second borrow would panic inside an
/// AppKit callback and abort the app (issue #40).
pub(crate) fn layout(content: Option<[f64; 4]>, blocked: bool, portal_blocked: bool) {
    let result = STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut s) => {
            let key = window_at(s.window).map(|window| LayoutKey {
                displays: crate::mac::cg::display_change_state(),
                frame: window.frame(),
                interactive: interactive(window),
            });
            if key.is_some()
                && key == s.last_layout
                && s.content == content
                && s.blocked == blocked
                && s.portal_gate.blocked == portal_blocked
            {
                return Ok(None);
            }
            if s.portal_gate.blocked != portal_blocked {
                s.space_snapshot = None;
            }
            s.last_layout = key;
            s.portal_gate.blocked = portal_blocked;
            let newly_blocked = !s.blocked && blocked;
            let dropped = if newly_blocked {
                dropped_keys_from(&std::mem::take(&mut s.held))
            } else {
                Vec::new()
            };
            let (blocked_now, plan) = apply_layout_plan(&mut s, content, blocked, &dropped);
            let geom = build_portal_geometry(&mut s, true);
            Ok(Some((blocked_now, plan, geom)))
        }
        Err(_) => Err(()),
    });
    let Ok(changed) = result else {
        tracing::debug!("viewer: layout reported during input handling, applied after it");
        native::main_async(move || layout(content, blocked, portal_blocked));
        return;
    };
    let Some((newly_blocked, plan, geom)) = changed else {
        return;
    };
    portal::publish_geometry(geom);
    execute_release_plan(plan);
    if newly_blocked {
        drop_composition();
    }
}

/// The Viewer's frame and its display image, in global top-left points,
/// for tests. None while the Viewer shows no display.
pub(crate) fn debug_layout() -> Option<([f64; 4], [f64; 4], bool)> {
    STATE.with(|s| {
        let s = s.borrow();
        s.display.as_ref()?;
        let [cx, cy, cw, ch] = s.content?;
        let window = window_at(s.window)?;
        let f = window.frame();
        let top = native::primary_height() - (f.origin.y + f.size.height);
        Some((
            [f.origin.x, top, f.size.width, f.size.height],
            [f.origin.x + cx, top + cy, cw, ch],
            window.isKeyWindow(),
        ))
    })
}

thread_local! {
    /// Whether the Viewer was key right before the latest press on it,
    /// which makes it key: until the Give menu reads it.
    static KEY_AT_PRESS: Cell<Option<bool>> = const { Cell::new(None) };
}

pub(crate) fn install() {
    let mask = NSEventMask::LeftMouseDown
        | NSEventMask::LeftMouseDragged
        | NSEventMask::LeftMouseUp
        | NSEventMask::RightMouseDown
        | NSEventMask::RightMouseDragged
        | NSEventMask::RightMouseUp
        | NSEventMask::OtherMouseDown
        | NSEventMask::OtherMouseDragged
        | NSEventMask::OtherMouseUp
        | NSEventMask::KeyDown
        | NSEventMask::KeyUp
        | NSEventMask::FlagsChanged;
    let block = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
        let mtm = MainThreadMarker::new().expect("main thread");
        // SAFETY: AppKit passes a non-null `NSEvent` that outlives this block call.
        if handle(unsafe { event.as_ref() }, mtm) {
            std::ptr::null_mut()
        } else {
            event.as_ptr()
        }
    });
    // SAFETY: the block takes and returns what AppKit's local-monitor handler signature requires, and runs on the main thread; AppKit copies the block.
    let monitor = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) };
    if let Some(monitor) = monitor {
        native::keep_monitor(monitor);
    }
}
