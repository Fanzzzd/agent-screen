//! The user's input on the Viewer's display image, forwarded to the Agent
//! Display.
//!
//! A local event monitor takes the `NSEvents` themselves rather than GPUI's
//! versions of them: those drop scroll and momentum phases, turn a
//! Control-click into a right click, and keep only five modifier flags.
//! Events outside the image, and every event while the Dismissal sheet is
//! up, go on to GPUI.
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
mod private_tap;
mod release;
pub(crate) use ime_bridge::{
    caret_in_window, commit, commit_composition, drop_composition, held_ms, ignored,
    input_context_current, inspections, lookup_answered, marked, secrecy, secure, secure_found,
    set_marked,
};
pub(crate) use inject::{inject_click, inject_key, inject_mouse, inject_shift, inject_text_input};
pub(crate) use private_tap::{
    install_private_press, key_before_press, private_press, set_menu_open,
};

#[cfg(test)]
mod tests;

use self::events::{AfterList, handle};
use self::ime_bridge::{inspect_for_input_method, next_generation, retag_held};
use self::private_tap::{PRIVATE_GATE, event_button, publish_picture_and_bump};
use self::release::{
    apply_layout_plan, apply_show_plan, dropped_keys_from, execute_release_plan,
    release_after_takeover, release_lost_press_matching,
};
use super::click_diagnostics::Click;
use super::input::{Button, Forwarder};
use super::native;
use super::native::Native;
use agent_screen_model::takeover_end::UserInput;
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

/// Exact mouse button identity: `Button` for forwarding plus raw macOS button
/// number (0 = left, 1 = right, 2 = middle, 3+ = auxiliary) so an unrelated
/// button release never cancels a live drag or Give-menu dismissal press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PressedButton {
    button: Button,
    number: i64,
}

impl PressedButton {
    const LEFT: Self = Self {
        button: Button::Left,
        number: 0,
    };
    const RIGHT: Self = Self {
        button: Button::Right,
        number: 1,
    };
    const fn other(number: i64) -> Self {
        Self {
            button: Button::Middle,
            number,
        }
    }
}

struct State<F = Forwarder> {
    /// The Viewer's `NSWindow`.
    window: usize,
    display: Option<(u32, F)>,
    /// The display image in window points, top-left origin.
    content: Option<[f64; 4]>,
    /// The Dismissal sheet is up: everything goes to GPUI.
    blocked: bool,
    /// The button the user pressed on the image, until it comes up.
    pressed: Option<PressedButton>,
    /// Private-tap epoch in which `pressed` started, so a deferred tap-disable
    /// recovery from before an epoch bump never releases a fresh press started
    /// in the new epoch.
    pressed_epoch: Option<u64>,
    /// Last valid global point mapped during the current press or drag, so a
    /// release after the display goes offline still releases the gesture.
    last_remote: Option<(f64, f64)>,
    click: Option<Click>,
    /// When the press went to a list or panel: Agent Screen takes the
    /// front only after its release, and keys wait until then.
    front_after_release: Option<AfterList>,
    frame_pixels: Option<[usize; 2]>,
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
    /// The last input a Takeover's watch heard of here: the display and
    /// whether a press was held (`report_input`).
    reported: Option<(u32, bool)>,
}

impl<F> Default for State<F> {
    fn default() -> Self {
        Self {
            window: 0,
            display: None,
            content: None,
            blocked: false,
            pressed: None,
            pressed_epoch: None,
            last_remote: None,
            click: None,
            front_after_release: None,
            frame_pixels: None,
            downs: HashMap::new(),
            held: VecDeque::new(),
            held_since: None,
            wait: 0,
            gave_up: false,
            reported: None,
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

/// The user's input reached the Viewer's display: a Takeover's watch hears
/// it, with whether a press is still held, so a long drag never reads as
/// idle (ADR 0027). Every forwarded event, AppKit's or not, and every
/// change of `pressed` while the Viewer shows the display comes through
/// here. When the Viewer stops showing a display, the shell's
/// `note_viewer_left` ends the hold there instead. The one input source
/// for Done Signals.
fn report_input_with<F>(s: &mut State<F>, mut send: impl FnMut(&F, u32, bool)) {
    let Some(display) = s.display.as_ref().map(|(d, _)| *d) else {
        return;
    };
    let held = s.pressed.is_some();
    s.reported = Some((display, held));
    if let Some((_, forwarder)) = &s.display {
        send(forwarder, display, held);
    }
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
    report_input_with(s, |f, display, held| {
        send_input(f, display, takes_over, held);
    });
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

/// The press the user holds on the picture changes: the watch hears it.
/// Uses the current `Taken.epoch` when dispatching a private-tap event so a
/// concurrent tap disable between `accept_taken` and `set_pressed` cannot
/// stamp a pre-disable press with the post-disable epoch.
fn set_pressed(s: &mut State, pressed: Option<PressedButton>) {
    s.pressed = pressed;
    s.pressed_epoch = pressed.map(|_| {
        TAKEN_EPOCH
            .with(Cell::get)
            .unwrap_or_else(|| PRIVATE_GATE.lock().epoch)
    });
    report_input(s);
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
    /// Except this one, which takes it as the user's click does.
    static TAKE_KEY: Cell<bool> = const { Cell::new(false) };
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

pub(crate) fn attach(window: &NSWindow) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.window = std::ptr::from_ref::<NSWindow>(window) as usize;
        publish_picture_and_bump(&s, false);
    });
}

/// The display the Viewer shows, or None once it is closed.
pub(crate) fn show(display: Option<(u32, Forwarder)>) {
    let (plan, inspect) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let changing = s.display.as_ref().map(|(id, _)| *id) != display.as_ref().map(|(id, _)| *id);
        let dropped = if changing {
            dropped_keys_from(&std::mem::take(&mut s.held))
        } else {
            Vec::new()
        };
        let plan = apply_show_plan(&mut s, display, &dropped);
        publish_picture_and_bump(&s, true);
        let inspect = s.display.clone();
        (plan, inspect)
    });
    execute_release_plan(plan, "display changed");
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
pub(crate) fn layout(content: Option<[f64; 4]>, blocked: bool, frame_pixels: Option<[usize; 2]>) {
    let result = STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut s) => {
            let newly_blocked = !s.blocked && blocked;
            let dropped = if newly_blocked {
                dropped_keys_from(&std::mem::take(&mut s.held))
            } else {
                Vec::new()
            };
            let (blocked_now, plan) =
                apply_layout_plan(&mut s, content, blocked, frame_pixels, &dropped);
            publish_picture_and_bump(&s, blocked_now);
            Ok((blocked_now, plan))
        }
        Err(_) => Err(()),
    });
    let Ok((newly_blocked, plan)) = result else {
        tracing::debug!("viewer: layout reported during input handling, applied after it");
        native::main_async(move || layout(content, blocked, frame_pixels));
        return;
    };
    execute_release_plan(plan, "modal sheet blocked viewer");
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
    /// The Viewer's Give menu, a panel of its own, and the press on the
    /// picture that closes it (`viewer_press::MenuPress`).
    static MENU: Cell<agent_screen_model::viewer_press::MenuPress> =
        Cell::new(agent_screen_model::viewer_press::MenuPress::default());
    /// Epoch of the `Taken` event currently being dispatched by `private_taken`.
    static TAKEN_EPOCH: Cell<Option<u64>> = const { Cell::new(None) };
    /// Whether the Viewer was key right before the latest press on it,
    /// which makes it key: until the Give menu reads it.
    static KEY_AT_PRESS: Cell<Option<bool>> = const { Cell::new(None) };
}

/// End a press on a list's key hold whose release went unhandled: until it
/// ends, every key on the Mac waits.
fn drop_list_hold() {
    let after = STATE.with(|s| {
        s.try_borrow_mut()
            .ok()
            .and_then(|mut s| s.front_after_release.take())
    });
    drop(after);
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
        | NSEventMask::MouseMoved
        | NSEventMask::ScrollWheel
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
    // Fallback when the private press tap is unavailable (or for auxiliary
    // buttons >= 3 that pass through to AppKit): if a Viewer press or Give-menu
    // dismissal ends outside Agent Screen, the local monitor never sees the
    // mouse-up, so release only when the matching button came up.
    let up_mask = NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp | NSEventMask::OtherMouseUp;
    let global_up = RcBlock::new(move |event: NonNull<NSEvent>| {
        // SAFETY: AppKit passes a non-null `NSEvent` that outlives this block call.
        let ev = unsafe { event.as_ref() };
        if super::real_input::is_ours(ev) {
            return;
        }
        let Some(button) = event_button(ev) else {
            return;
        };
        if private_press() && button.number <= 2 {
            return;
        }
        let epoch = PRIVATE_GATE.lock().epoch;
        release_lost_press_matching(epoch, Some(button));
    });
    if let Some(monitor) =
        NSEvent::addGlobalMonitorForEventsMatchingMask_handler(up_mask, &global_up)
    {
        native::keep_monitor(monitor);
    }
}
