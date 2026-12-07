//! The user's input on the Viewer's display image, forwarded to the Agent
//! Display.
//!
//! A local event monitor takes the NSEvents themselves rather than GPUI's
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

use super::click_diagnostics::{self as diagnostics, Click, Event as ClickEvent, Phase};
use super::input::{Button, Forwarder};
use super::native::{self, Native};
use super::{cg, menubar_height};
use agent_screen_model::viewer_keys::{self, Call, Outcome, Press, Route, Secrecy, Source};
use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{
    NSEvent, NSEventMask, NSEventModifierFlags, NSEventPhase, NSEventType, NSWindow,
};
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
    /// The Viewer's NSWindow.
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
    /// The last time a Takeover's watch heard of input here: the display,
    /// whether a press was held, and when (`report_input`).
    reported: Option<(u32, bool, Instant)>,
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

/// How often a stream of motion, scrolls or keys reaches a Takeover's
/// watch. A press going down or up reaches it at once.
const REPORT_EVERY: Duration = Duration::from_millis(100);

/// The user's input reached the Viewer's display: a Takeover's watch hears
/// it, with whether a press is still held, so a long drag never reads as
/// idle (ADR 0027). Every forwarded event, AppKit's or not, and every
/// change of `pressed` while the Viewer shows the display comes through
/// here. When the Viewer stops showing a display, the shell's
/// `note_viewer_left` ends the hold there instead. The one input source
/// for Done Signals: Viewer Passthrough swaps it for HID idle here.
fn report_input_with<F>(s: &mut State<F>, mut send: impl FnMut(u32, bool)) {
    let Some(display) = s.display.as_ref().map(|(d, _)| *d) else {
        return;
    };
    let held = s.pressed.is_some();
    let now = Instant::now();
    if s.reported.is_some_and(|(d, h, at)| {
        d == display && h == held && now.saturating_duration_since(at) < REPORT_EVERY
    }) {
        return;
    }
    s.reported = Some((display, held, now));
    send(display, held);
}

fn report_input(s: &mut State) {
    report_input_with(s, |display, held| {
        native::send(Native::ViewerInput { display, held });
    });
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
            .unwrap_or_else(|| PRIVATE_GATE.lock().unwrap_or_else(|e| e.into_inner()).epoch)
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
pub enum Script {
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
    pub fn parse(text: &str) -> Option<Script> {
        Some(match text {
            "pass" => Script::Pass,
            "nothing" => Script::Nothing,
            _ => match text.split_once(':')? {
                ("mark", t) => Script::Mark(t.into()),
                ("insert", t) => Script::Insert(t.into()),
                ("insertcommand", t) => Script::InsertCommand(t.into()),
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
pub fn routes() -> Vec<(u16, &'static str)> {
    ROUTES.with(|r| r.borrow().clone())
}

/// How many compositions were dropped as a password field turned out to
/// have the keyboard, for tests: none should be, when the lookup came
/// first.
pub fn secure_found_count() -> u64 {
    SECURE_FOUND.with(Cell::get)
}

/// Whether a key, its wait over, may still wait: not while sending held
/// keys before a click, nor after a wait ran out.
fn given_up(s: &State) -> bool {
    s.gave_up || FLUSHING.with(Cell::get)
}

/// The user's input source, or the one a test stands in.
fn source_now() -> Source {
    SOURCE
        .with(|s| s.get())
        .unwrap_or_else(super::ime::current_kind)
}

/// The focus may have moved: look up whether it is a password field, and
/// its caret, for an input method only, off the main thread. Until the
/// answer, keys go to the target as keys.
fn inspect_for_input_method(forwarder: &Forwarder, display: u32) {
    if source_now() == Source::InputMethod {
        forwarder.inspect(cg::display_bounds(display), true);
    }
}

fn next_generation() -> u64 {
    GENERATION.with(|g| {
        g.set(g.get() + 1);
        g.get()
    })
}

/// The input method marked `text`, or None: it cancelled. A composition
/// that starts belongs to the current generation.
pub fn set_marked(text: Option<&str>) {
    CALLS.with(|c| {
        if let Some(calls) = c.borrow_mut().as_mut() {
            calls.push(Call::Marked(text.unwrap_or_default().into()));
        }
    });
    if text.is_none() {
        COMPOSED_KEYS.with(|k| k.borrow_mut().clear());
    }
    let generation = GENERATION.with(Cell::get);
    MARKED.with(|m| {
        let mut m = m.borrow_mut();
        *m = text.map(|t| {
            let started = m.as_ref().map_or(generation, |(_, g)| *g);
            (t.to_string(), started)
        });
    });
}

pub fn marked() -> Option<String> {
    MARKED.with(|m| m.borrow().as_ref().map(|(t, _)| t.clone()))
}

/// The input method made a call the Viewer can't follow, such as
/// replacing text already sent.
pub fn ignored() {
    CALLS.with(|c| {
        if let Some(calls) = c.borrow_mut().as_mut() {
            calls.push(Call::Ignored);
        }
    });
}

/// The Takeover of `display` started or ended. An end drops a composition,
/// now, before the card or anything else can take the keyboard and commit
/// it. A start keeps the one the key that started it began.
pub fn takeover_changed(display: u32, active: bool) {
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

/// The display the Viewer shows, if any.
fn shown_display() -> Option<u32> {
    STATE.with(|s| {
        s.try_borrow()
            .ok()
            .and_then(|s| s.display.as_ref().map(|(d, _)| *d))
    })
}

/// A Takeover ended on `display`: any held mouse press and keys the target
/// got the press of come up there now, as their releases may never reach the
/// Viewer. Always bumps the private-tap epoch when `display` is shown so a
/// tap press queued before handback cannot land after Takeover ends. Retries
/// only for the same `display` if `STATE` is currently borrowed.
fn release_after_takeover(display: u32) {
    let plan = STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut s) => {
            let shown_matches = s.display.as_ref().map(|(d, _)| *d) == Some(display);
            let plan = plan_release_after_takeover(&mut s, display);
            if shown_matches {
                bump_private_tap();
            }
            Ok(plan)
        }
        Err(_) => Err(()),
    });
    let Ok(plan) = plan else {
        native::main_async(move || release_after_takeover(display));
        return;
    };
    if plan.sent_keys {
        log::debug!("viewer: keys released as the Takeover ended");
    }
    execute_release_plan(plan, "takeover ended");
}

/// End the input method's composition without committing it: the
/// Takeover ended, the display changed or ended, or the sheet came up.
/// The input context discards its marked text too, and text from it that
/// comes after is dropped.
/// Keys held for a lookup go with it.
pub fn drop_composition() {
    drop_marked();
    clear_held();
}

/// The composition alone, uncommitted: a new generation.
fn drop_marked() {
    next_generation();
    COMPOSED_KEYS.with(|k| k.borrow_mut().clear());
    let had = MARKED.with(|m| m.borrow_mut().take()).is_some();
    if had {
        log::debug!("viewer: composition dropped");
        discard_in_input_context();
    }
}

/// Discard the held key events; a release of a key held down goes nowhere.
/// Queued key-ups and modifier reconciliation run strictly outside `STATE`.
fn clear_held() {
    let plan = STATE.with(|s| {
        // Busy inside an event: the generation tells the drain they're stale.
        let Ok(mut s) = s.try_borrow_mut() else {
            return None;
        };
        let dropped = std::mem::take(&mut s.held);
        s.held_since = None;
        let count = dropped.len();
        if count == 0 {
            return None;
        }
        let keys = dropped_keys_from(&dropped);
        let mut plan = ReleasePlan::default();
        plan_forget_downs(&mut s, &keys, &mut plan);
        log::debug!("viewer: {count} held key event(s) dropped");
        Some(plan)
    });
    if let Some(plan) = plan {
        execute_release_plan(plan, "held keys dropped");
    }
}

/// Held key events dropped: a press never sent has its release go
/// nowhere; a release of a key sent down goes out, as does the modifiers'
/// state after a held modifier change, so no key stays down in the target.
fn forget_downs(s: &mut State, dropped: &VecDeque<Held>) {
    let shown = s.display.clone();
    let mut modifier = None;
    for held in dropped {
        let code = held.event.keyCode();
        match held.event.r#type() {
            // A repeat keeps the way its key's press went: a press sent
            // as the key still gets its release.
            NSEventType::KeyDown => {
                s.downs.entry(code).or_insert(Down::Kept);
            }
            NSEventType::KeyUp => {
                if s.downs.remove(&code) == Some(Down::Raw)
                    && let Some((display, forwarder)) = &shown
                {
                    let bounds = cg::display_bounds(*display);
                    forwarder.key(code, false, flags(&held.event), bounds);
                }
            }
            NSEventType::FlagsChanged => modifier = Some(code),
            _ => {}
        }
    }
    if let (Some(code), Some((_, forwarder))) = (modifier, &shown) {
        forwarder.flags_changed(code, modifiers_now());
    }
}

/// The modifiers held on the keyboard now.
fn modifiers_now() -> CGEventFlags {
    CGEventFlags(NSEvent::modifierFlags_class().0 as u64)
}

/// Planned mouse-up release extracted from `State` so switching displays,
/// closing the Viewer, modal sheet blocking, Takeover end, and missed-tap
/// cleanup all run every side effect outside `STATE`'s `RefCell` borrow and
/// can be unit-tested without AppKit.
#[derive(Clone)]
struct PendingMouseUp<F> {
    display: u32,
    forwarder: F,
    at: (f64, f64),
    button: Button,
    click: Option<Click>,
}

/// OS-free description of one held keyboard event dropped during cleanup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DroppedKey {
    KeyDown(u16),
    KeyUp(u16, u64),
    FlagsChanged(u16),
}

fn dropped_keys_from(dropped: &VecDeque<Held>) -> Vec<DroppedKey> {
    dropped
        .iter()
        .filter_map(|held| {
            let code = held.event.keyCode();
            match held.event.r#type() {
                NSEventType::KeyDown => Some(DroppedKey::KeyDown(code)),
                NSEventType::KeyUp => Some(DroppedKey::KeyUp(code, flags(&held.event).0)),
                NSEventType::FlagsChanged => Some(DroppedKey::FlagsChanged(code)),
                _ => None,
            }
        })
        .collect()
}

/// All release side effects collected under `STATE.borrow_mut()` and executed
/// only after the borrow ends.
struct ReleasePlan<F> {
    had_mouse: bool,
    clear_menu: Option<Option<PressedButton>>,
    mouse_up: Option<PendingMouseUp<F>>,
    key_ups: Vec<(u32, F, u16, u64)>,
    flags_changed: Option<(F, u16)>,
    notify: Option<(u32, bool)>,
    after: Option<AfterList>,
    sent_keys: bool,
    had_dropped: bool,
}

impl<F> Default for ReleasePlan<F> {
    fn default() -> Self {
        Self {
            had_mouse: false,
            clear_menu: None,
            mouse_up: None,
            key_ups: Vec::new(),
            flags_changed: None,
            notify: None,
            after: None,
            sent_keys: false,
            had_dropped: false,
        }
    }
}

/// Clear any held mouse press from `State` (matching `only_button`, if given)
/// and record the deferred `mouse_up`, `AfterList`, and optional Takeover
/// held-input notification (`held = false`).
fn plan_release_mouse_matching<F: Clone>(
    s: &mut State<F>,
    notify: bool,
    only_button: Option<PressedButton>,
    plan: &mut ReleasePlan<F>,
) {
    if let Some(wanted) = only_button
        && s.pressed != Some(wanted)
    {
        return;
    }
    let Some(pressed) = s.pressed.take() else {
        // Even if no press is currently tracked, a same-display transition
        // can leave a cached `reported = (display, true, _)` that must clear.
        if notify
            && only_button.is_none()
            && let Some((display, _)) = &s.display
            && s.reported.is_some_and(|(d, held, _)| d == *display && held)
        {
            report_input_with(s, |d, held| plan.notify = Some((d, held)));
        }
        return;
    };
    s.pressed_epoch = None;
    let at = s.last_remote.take();
    let click = s.click.take();
    let after = s.front_after_release.take();
    if notify {
        report_input_with(s, |d, held| plan.notify = Some((d, held)));
    }
    plan.had_mouse = true;
    plan.clear_menu = Some(only_button);
    plan.mouse_up = at
        .zip(s.display.clone())
        .map(|(at, (display, forwarder))| PendingMouseUp {
            display,
            forwarder,
            at,
            button: pressed.button,
            click,
        });
    if after.is_some() {
        plan.after = after;
    }
}

fn plan_release_mouse<F: Clone>(s: &mut State<F>, notify: bool, plan: &mut ReleasePlan<F>) {
    plan_release_mouse_matching(s, notify, None, plan);
}

/// Apply `forget_downs` semantics to `dropped` without calling into forwarders
/// while `STATE` is borrowed: a repeat `KeyDown` keeps an existing `Down::Raw`,
/// a queued `KeyUp` releases its `Down::Raw` with its flags, and a queued
/// `FlagsChanged` schedules modifier reconciliation.
fn plan_forget_downs<F: Clone>(
    s: &mut State<F>,
    dropped: &[DroppedKey],
    plan: &mut ReleasePlan<F>,
) {
    let shown = s.display.clone();
    let mut modifier = None;
    for held in dropped {
        match *held {
            // A repeat keeps the way its key's press went: a press sent
            // as the key still gets its release.
            DroppedKey::KeyDown(code) => {
                s.downs.entry(code).or_insert(Down::Kept);
            }
            DroppedKey::KeyUp(code, raw_flags) => {
                if s.downs.remove(&code) == Some(Down::Raw)
                    && let Some((display, forwarder)) = &shown
                {
                    plan.key_ups
                        .push((*display, forwarder.clone(), code, raw_flags));
                    plan.sent_keys = true;
                }
            }
            DroppedKey::FlagsChanged(code) => modifier = Some(code),
        }
    }
    if let (Some(code), Some((_, forwarder))) = (modifier, &shown) {
        plan.flags_changed = Some((forwarder.clone(), code));
    }
}

/// Schedule key-up for every key the shown target got the press of.
fn plan_release_downs<F: Clone>(s: &mut State<F>, plan: &mut ReleasePlan<F>) {
    let shown = s.display.clone();
    for (code, down) in s.downs.iter_mut() {
        if *down == Down::Raw {
            if let Some((display, forwarder)) = &shown {
                plan.key_ups.push((*display, forwarder.clone(), *code, 0));
                plan.sent_keys = true;
            }
            *down = Down::UpSent;
        }
    }
}

/// Execute every side effect of a [`ReleasePlan`] strictly outside `STATE`'s
/// `RefCell` borrow.
fn execute_release_plan(plan: ReleasePlan<Forwarder>, reason: &str) {
    if let Some((display, held)) = plan.notify {
        native::send(Native::ViewerInput { display, held });
    }
    if let Some(up) = plan.mouse_up {
        log::debug!(
            "viewer: released held mouse press on display {} ({reason})",
            up.display
        );
        up.forwarder
            .mouse_up(up.at, up.button, 1, CGEventFlags::empty(), up.click);
    }
    for (display, forwarder, code, raw_flags) in plan.key_ups {
        forwarder.key(
            code,
            false,
            CGEventFlags(raw_flags),
            cg::display_bounds(display),
        );
    }
    if let Some((forwarder, code)) = plan.flags_changed {
        forwarder.flags_changed(code, modifiers_now());
    }
    drop(plan.after);
    if let Some(only_button) = plan.clear_menu {
        clear_menu_press_matching(only_button);
    }
}

/// Reset private-tap menu tracking after a synthetic mouse release.
fn clear_menu_press_matching(only_button: Option<PressedButton>) {
    MENU.with(|m| {
        let mut menu = m.get();
        menu.lost_release(only_button.map(|b| b.number));
        m.set(menu);
    });
}

fn plan_release_after_takeover<F: Clone>(s: &mut State<F>, display: u32) -> ReleasePlan<F> {
    let mut plan = ReleasePlan::default();
    if s.display.as_ref().map(|(d, _)| *d) != Some(display) {
        return plan;
    }
    plan_release_mouse(s, true, &mut plan);
    plan_release_downs(s, &mut plan);
    plan
}

/// The display changes or a modal sheet blocks the Viewer: any held mouse
/// button and keys sent down to the shown display come up there, and held
/// lookup keys are reconciled and dropped.
fn plan_release_all<F: Clone>(
    s: &mut State<F>,
    notify: bool,
    dropped: &[DroppedKey],
) -> ReleasePlan<F> {
    let mut plan = ReleasePlan {
        had_dropped: !dropped.is_empty(),
        ..ReleasePlan::default()
    };
    plan_release_mouse(s, notify, &mut plan);
    s.held_since = None;
    plan_forget_downs(s, dropped, &mut plan);
    plan_release_downs(s, &mut plan);
    // The next display's keys wait for its own lookup.
    s.gave_up = false;
    plan
}

fn apply_show_plan<F: Clone>(
    s: &mut State<F>,
    display: Option<(u32, F)>,
    dropped: &[DroppedKey],
) -> ReleasePlan<F> {
    let id = |d: &Option<(u32, F)>| d.as_ref().map(|(id, _)| *id);
    let old_display = id(&s.display);
    let mut plan = if old_display != id(&display) {
        let plan = plan_release_all(s, false, dropped);
        if let Some(old_id) = old_display
            && (plan.sent_keys || plan.had_dropped)
        {
            log::debug!("viewer: keys released on display {old_id} (display changed)");
        }
        plan
    } else {
        // Same-ID reshow: shell's viewer_back does not clear Takeover's held
        // watch for the same display, so notify `held = false` here.
        let mut plan = ReleasePlan::default();
        plan_release_mouse(s, true, &mut plan);
        plan
    };
    s.display = display;
    s.pressed = None;
    s.pressed_epoch = None;
    s.last_remote = None;
    s.reported = None;
    s.click = None;
    // A press on a list that never comes up holds no key.
    let stale_after = s.front_after_release.take();
    if plan.after.is_none() {
        plan.after = stale_after;
    }
    plan
}

fn apply_layout_plan<F: Clone>(
    s: &mut State<F>,
    content: Option<[f64; 4]>,
    blocked: bool,
    frame_pixels: Option<[usize; 2]>,
    dropped: &[DroppedKey],
) -> (bool, ReleasePlan<F>) {
    let newly_blocked = !s.blocked && blocked;
    s.content = content;
    s.blocked = blocked;
    s.frame_pixels = frame_pixels;
    let plan = if newly_blocked {
        let plan = plan_release_all(s, true, dropped);
        if let Some((display, _)) = &s.display
            && (plan.sent_keys || plan.had_dropped)
        {
            log::debug!("viewer: keys released on display {display} (modal sheet blocked viewer)");
        }
        plan
    } else {
        ReleasePlan::default()
    };
    (newly_blocked, plan)
}

/// Held key events stay current across a new generation that drops no
/// keys: a Takeover's start, or a composition dropped for a password field.
fn retag_held(generation: u64) {
    STATE.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut() {
            for held in s.held.iter_mut() {
                held.generation = generation;
            }
        }
    });
}

/// Hold `event` for the lookup, behind any held before it.
fn hold(s: &mut State, event: &NSEvent) {
    s.held.push_back(Held {
        event: objc2::Message::retain(event),
        source: source_now(),
        script: SCRIPT.with(|t| t.borrow_mut().take()),
        injected: INJECTING.with(Cell::get),
        generation: GENERATION.with(Cell::get),
    });
    if s.held_since.is_none() {
        start_wait(s);
    }
}

fn start_wait(s: &mut State) {
    s.held_since = Some(Instant::now());
    s.wait += 1;
    let wait = s.wait;
    native::main_after(Duration::from_millis(viewer_keys::HOLD_MS), move || {
        wait_ended(wait)
    });
}

fn note_wait(since: Instant) {
    HELD_MS.with(|h| {
        let mut h = h.borrow_mut();
        if h.len() >= 256 {
            h.remove(0);
        }
        h.push(since.elapsed().as_secs_f64() * 1000.0);
    });
}

/// How long held keys waited, in milliseconds, for tests.
pub fn held_ms() -> Vec<f64> {
    HELD_MS.with(|h| h.borrow().clone())
}

/// The wait ran out with no answer: held keys go as keys, the safe way
/// for a password field.
fn wait_ended(wait: u64) {
    let ended = STATE.with(|s| {
        s.try_borrow_mut().map(|mut s| {
            let ended = s.wait == wait && !s.held.is_empty();
            if ended {
                s.gave_up = true;
            }
            ended
        })
    });
    match ended {
        Err(_) => native::main_async(move || wait_ended(wait)),
        Ok(true) => {
            log::debug!(
                "viewer: no focus lookup answered in {} ms; held keys go as keys",
                viewer_keys::HOLD_MS
            );
            drain();
        }
        Ok(false) => {}
    }
}

/// A lookup of the shown target's focus answered: held keys go on as it
/// says, and a composition never reaches a password field.
pub fn lookup_answered() {
    secure_found();
    if secrecy() != Secrecy::Unknown {
        STATE.with(|s| {
            if let Ok(mut s) = s.try_borrow_mut() {
                s.gave_up = false;
            }
        });
    }
    drain();
}

/// Whether held keys wait for the click's own lookup instead: a click goes
/// after the keys typed before it, which go now, as keys unless a lookup
/// already answered.
fn flush_before_click(event: &NSEvent, mtm: MainThreadMarker) {
    let held = STATE.with(|s| {
        let Ok(s) = s.try_borrow() else {
            return false;
        };
        let ours = event
            .window(mtm)
            .is_some_and(|w| &*w as *const NSWindow as usize == s.window);
        ours && !s.held.is_empty()
    });
    if held {
        // Even a held Tab, which makes the focus unknown again, doesn't
        // hold back the keys after it: they were typed before the click.
        let was = FLUSHING.with(|f| f.replace(true));
        drain();
        FLUSHING.with(|f| f.set(was));
    }
}

/// Route held key events, oldest first, while none of them has to wait:
/// one may again, as after a Tab that moved the focus.
fn drain() {
    enum Next {
        Busy,
        Done,
        Replay(Held),
    }
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let mut replayed = false;
    loop {
        let next = STATE.with(|state| {
            let Ok(mut s) = state.try_borrow_mut() else {
                return Next::Busy;
            };
            let generation = GENERATION.with(Cell::get);
            // Stale held keys never go out.
            let (current, stale): (VecDeque<Held>, VecDeque<Held>) = std::mem::take(&mut s.held)
                .into_iter()
                .partition(|h| h.generation == generation);
            s.held = current;
            forget_downs(&mut s, &stale);
            let Some(front) = s.held.front() else {
                if let Some(since) = s.held_since.take() {
                    note_wait(since);
                }
                return Next::Done;
            };
            let secrecy = s
                .display
                .as_ref()
                .map_or(Secrecy::Unknown, |(_, f)| routing_secrecy(f));
            let waits = match front.event.r#type() {
                NSEventType::KeyDown => {
                    viewer_keys::holds(front.source, secrecy, press_of(&front.event), given_up(&s))
                }
                NSEventType::FlagsChanged => viewer_keys::holds_modifier(
                    front.source,
                    secrecy,
                    front.event.keyCode(),
                    given_up(&s),
                ),
                _ => false,
            };
            if waits {
                // A key replayed now made the focus unknown again.
                if replayed {
                    if let Some(since) = s.held_since.take() {
                        note_wait(since);
                    }
                    start_wait(&mut s);
                }
                return Next::Done;
            }
            s.held.pop_front().map_or(Next::Done, Next::Replay)
        });
        match next {
            Next::Busy => {
                native::main_async(drain);
                return;
            }
            Next::Done => return,
            Next::Replay(held) => {
                replayed = true;
                replay(held, mtm);
            }
        }
    }
}

/// Handle a held key event as when it was typed, with its input source.
fn replay(held: Held, mtm: MainThreadMarker) {
    let was = (
        REPLAYING.with(|r| r.replace(true)),
        SOURCE.with(|s| s.replace(Some(held.source))),
        INJECTING.with(|i| i.replace(held.injected)),
    );
    SCRIPT.with(|s| *s.borrow_mut() = held.script);
    handle(&held.event, mtm);
    SCRIPT.with(|s| s.borrow_mut().take());
    REPLAYING.with(|r| r.set(was.0));
    SOURCE.with(|s| s.set(was.1));
    INJECTING.with(|i| i.set(was.2));
}

/// Commit the input method's marked text as typed, as a native field does
/// when the Viewer gives up the keyboard.
pub fn commit_composition() {
    if let Some(text) = take_for_commit() {
        send_text(&text);
    }
}

/// The marked text of the current generation, to commit: the composition
/// ends, and the input context is told to drop its copy. Anything it then
/// commits belongs to no composition, and is dropped.
fn take_for_commit() -> Option<String> {
    let (text, started) = MARKED.with(|m| m.borrow_mut().take())?;
    COMPOSED_KEYS.with(|k| k.borrow_mut().clear());
    discard_in_input_context();
    if started != GENERATION.with(Cell::get) {
        log::warn!("viewer: a composition from an earlier Takeover dropped");
        return None;
    }
    log::debug!("viewer: composition committed by the Viewer");
    Some(text)
}

/// The input context's discardMarkedText, after the current event: the
/// input method may call back into the Viewer's view, inside GPUI.
fn discard_in_input_context() {
    native::main_async(|| {
        let window = STATE.with(|s| s.try_borrow().map(|s| s.window).unwrap_or(0));
        if window == 0 {
            return;
        }
        let window = unsafe { &*(window as *const NSWindow) };
        if let Some(context) = input_context(window) {
            let _: () = unsafe { objc2::msg_send![context, discardMarkedText] };
        }
    });
}

/// How many focus lookups the shown display's Viewer asked for, for tests.
pub fn inspections() -> Option<u64> {
    STATE.with(|s| {
        s.try_borrow()
            .ok()?
            .display
            .as_ref()
            .map(|(_, f)| f.inspections())
    })
}

/// Whether the target of the display the Viewer shows has a password
/// field focused, as last looked up, or secure input is on.
pub fn secure() -> bool {
    secrecy() == Secrecy::Secure
}

/// Whether the shown target's focus is a password field, or unknown since
/// it may have moved.
pub fn secrecy() -> Secrecy {
    STATE.with(|s| {
        s.try_borrow()
            .ok()
            .and_then(|s| s.display.as_ref().map(|(_, f)| secrecy_for(f)))
            .unwrap_or(Secrecy::Unknown)
    })
}

/// Secure input on is a password field focused somewhere, unless the
/// focus may have moved: an app turns it off only once it handled the
/// click or key that left its password field, so keys wait for the lookup
/// and then see whether it is still on.
fn secrecy_for(forwarder: &Forwarder) -> Secrecy {
    match (super::ime::secure_input(), forwarder.secrecy()) {
        (true, Secrecy::Unknown) => Secrecy::Unknown,
        (true, _) => Secrecy::Secure,
        (false, secrecy) => secrecy,
    }
}

/// What keys go by: as looked up, except that while the input method
/// composes, an unknown focus is open. The composition already shows the
/// focus is no password field, and a lookup that finds one drops it; a key
/// that waited, or went as the key, would land among its letters.
fn routing_secrecy(forwarder: &Forwarder) -> Secrecy {
    match secrecy_for(forwarder) {
        Secrecy::Unknown
            if MARKED.with(|m| m.borrow().is_some()) && !super::ime::secure_input() =>
        {
            Secrecy::Open
        }
        secrecy => secrecy,
    }
}

/// A lookup found a password field focused in a target: a composition in
/// the Viewer is dropped, never committed, so none of it reaches the field
/// as text, and the keys that made it go to the field as keys.
pub fn secure_found() {
    if marked().is_none() || !secure() {
        return;
    }
    let keys = COMPOSED_KEYS.with(|k| std::mem::take(&mut *k.borrow_mut()));
    SECURE_FOUND.with(|c| c.set(c.get() + 1));
    log::warn!(
        "viewer: a password field has the keyboard; composition dropped, its {} key(s) sent as keys",
        keys.len()
    );
    drop_marked();
    retag_held(GENERATION.with(Cell::get));
    let shown = STATE.with(|s| s.try_borrow().ok().and_then(|s| s.display.clone()));
    if let Some((display, forwarder)) = shown {
        let bounds = cg::display_bounds(display);
        for (code, flags) in keys {
            forwarder.key(code, true, flags, bounds);
            forwarder.key(code, false, flags, bounds);
        }
    }
}

/// Text the input method inserted in the Viewer. For a key going through
/// it, the key's outcome decides; otherwise, as for a candidate the user
/// clicked, it goes to the target only if it ends a composition of the
/// current generation.
pub fn commit(text: &str) {
    let in_key = CALLS.with(|c| {
        c.borrow_mut()
            .as_mut()
            .map(|calls| calls.push(Call::Inserted(text.into())))
            .is_some()
    });
    if in_key {
        MARKED.with(|m| m.borrow_mut().take());
        return;
    }
    let started = MARKED.with(|m| m.borrow_mut().take()).map(|(_, g)| g);
    COMPOSED_KEYS.with(|k| k.borrow_mut().clear());
    if started != Some(GENERATION.with(Cell::get)) {
        log::warn!("viewer: input method text dropped, it belongs to no current composition");
        return;
    }
    send_text(text);
}

/// Text to the target where the user's keys go, through the same checks,
/// as Unicode text that no keyboard layout changes.
fn send_text(text: &str) {
    if text.is_empty() {
        return;
    }
    let shown = STATE.with(|s| match s.try_borrow() {
        Ok(s) if !s.blocked => Ok(s.display.clone()),
        Ok(_) => Ok(None),
        Err(_) => Err(()),
    });
    match shown {
        Ok(Some((display, forwarder))) => {
            native::send(Native::ScreenTouched { display });
            super::catch::agent_acted(display);
            forwarder.text(text.to_string(), cg::display_bounds(display));
            // Looks run, as the app may move its focus on the text, as a
            // form that advances to its password field does, but the focus
            // stays known: the next word's first letter mustn't wait. One
            // now, and one 100 ms on, by when a page's tree has caught up.
            // A Return or Tab that follows as the key looks up the focus
            // again itself, and a look that finds a password field drops a
            // composition.
            if source_now() == Source::InputMethod {
                let bounds = cg::display_bounds(display);
                forwarder.inspect(bounds, false);
                native::main_after(Duration::from_millis(100), move || {
                    if shown_display() == Some(display) {
                        forwarder.inspect(bounds, false);
                    }
                });
            }
        }
        Ok(None) => log::debug!("viewer: composed text dropped, no display to send it to"),
        // Inside the event handler, which holds the state: after it.
        Err(()) => {
            let text = text.to_string();
            native::main_async(move || send_text(&text));
        }
    }
}

/// A key through the input context, and what the target gets for it.
fn through_input_method(key: Through) {
    let code = key.event.keyCode();
    let characters = key
        .event
        .characters()
        .map(|c| c.to_string())
        .unwrap_or_default();
    let composing = MARKED.with(|m| m.borrow().is_some());
    watch_commands(&key.window);
    CALLS.with(|c| *c.borrow_mut() = Some(Vec::new()));
    match SCRIPT.with(|s| s.borrow_mut().take()) {
        Some(script) => run_script(&key.window, script, &characters),
        None => {
            if let Some(context) = input_context(&key.window) {
                let _: bool = unsafe { objc2::msg_send![context, handleEvent: &*key.event] };
            }
        }
    }
    let calls = CALLS.with(|c| c.borrow_mut().take()).unwrap_or_default();
    let outcome = viewer_keys::outcome(composing, &characters, &calls);
    note_route(code, outcome.name());
    let bounds = cg::display_bounds(key.display);
    let press = press_of(&key.event);
    // The keys of the composition under way, from the one that began it.
    let only_marked = outcome == Outcome::Nothing;
    COMPOSED_KEYS.with(|k| {
        let mut k = k.borrow_mut();
        if !composing || !only_marked {
            k.clear();
        }
        if MARKED.with(|m| m.borrow().is_some()) {
            k.push((code, flags(&key.event)));
        }
    });
    let down = match outcome {
        Outcome::Key => {
            key.forwarder.key(code, true, flags(&key.event), bounds);
            Down::Raw
        }
        // The text first, then the key, down now and up on its release.
        Outcome::TextThenKey(text) => {
            send_text(&text);
            key.forwarder.key(code, true, flags(&key.event), bounds);
            Down::Raw
        }
        Outcome::Text(text) => {
            send_text(&text);
            Down::Kept
        }
        Outcome::Nothing => Down::Kept,
    };
    STATE.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut() {
            s.downs.insert(code, down);
        }
    });
    if down == Down::Raw && viewer_keys::moves_focus(press) {
        key.forwarder.inspect(bounds, true);
        STATE.with(|s| {
            if let Ok(mut s) = s.try_borrow_mut() {
                s.gave_up = false;
            }
        });
    } else if MARKED.with(|m| m.borrow().is_some()) {
        // Composing: the app may have moved its focus by itself, maybe to
        // a password field, which drops the composition. Without waiting.
        key.forwarder.inspect(bounds, false);
    }
}

fn press_of(event: &NSEvent) -> Press {
    let held = event.modifierFlags();
    Press {
        code: event.keyCode(),
        command: held.contains(NSEventModifierFlags::Command),
        control: held.contains(NSEventModifierFlags::Control),
        repeat: event.isARepeat(),
    }
}

/// GPUI's view drops the input method's doCommandBySelector: when no key
/// of its own is in flight, so the Viewer can't see a command that
/// follows composed text. Its implementation is wrapped once: while a key
/// goes through the input context, the call is noted; otherwise GPUI's
/// runs.
fn watch_commands(window: &NSWindow) {
    use objc2::runtime::{AnyObject, Imp, Sel};
    type Command = unsafe extern "C-unwind" fn(*mut AnyObject, Sel, Sel);
    static ORIGINAL: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    unsafe extern "C-unwind" fn noted(this: *mut AnyObject, cmd: Sel, selector: Sel) {
        let in_key = CALLS.with(|c| {
            c.borrow_mut()
                .as_mut()
                .map(|calls| calls.push(Call::Command))
                .is_some()
        });
        if in_key {
            return;
        }
        if let Some(Some(original)) = ORIGINAL.get() {
            let original: Command = unsafe { std::mem::transmute::<usize, Command>(*original) };
            unsafe { original(this, cmd, selector) };
        }
    }
    ORIGINAL.get_or_init(|| {
        let view = window.firstResponder()?;
        let method = view
            .class()
            .instance_method(objc2::sel!(doCommandBySelector:))?;
        let ours: Imp = unsafe { std::mem::transmute::<Command, Imp>(noted) };
        let original = unsafe { method.set_implementation(ours) };
        Some(original as usize)
    });
}

/// Tests: what the input method does, through the view's own
/// NSTextInputClient methods.
fn run_script(window: &NSWindow, script: Script, characters: &str) {
    let result = match script {
        Script::Mark(text) => text_input(window, &text, false),
        Script::Insert(text) => text_input(window, &text, true),
        Script::Pass => text_input(window, characters, true),
        Script::InsertCommand(text) => text_input(window, &text, true).map(|()| {
            let view = window.firstResponder();
            if let Some(view) = view {
                let _: () = unsafe {
                    objc2::msg_send![&*view, doCommandBySelector: objc2::sel!(insertNewline:)]
                };
            }
        }),
        Script::Nothing => Ok(()),
    };
    if let Err(e) = result {
        log::warn!("viewer: test input method failed: {e}");
    }
}

/// The target's caret in the Viewer's window, in points from its top-left
/// corner, as x, y, width, height: where the input method shows its
/// candidates. The point last clicked when the target doesn't say.
pub fn caret_in_window() -> Option<[f64; 4]> {
    STATE.with(|s| {
        let s = s.try_borrow().ok()?;
        let (display, forwarder) = s.display.as_ref()?;
        let content = s.content?;
        let caret = forwarder.caret()?;
        Some(caret_on_image(caret, cg::display_bounds(*display), content))
    })
}

/// A rect on the display, in global points, on the display image at
/// `content` in the window.
fn caret_on_image(
    caret: crate::model::Rect,
    display: crate::model::Rect,
    content: [f64; 4],
) -> [f64; 4] {
    let [cx, cy, cw, ch] = content;
    let (sx, sy) = (cw / display.width, ch / display.height);
    [
        cx + (caret.x - display.x) * sx,
        cy + (caret.y - display.y) * sy,
        caret.width * sx,
        caret.height * sy,
    ]
}

/// Tests: a click at a point of the display image, given as fractions of
/// its width and height, handled as if the user made it. With `key`, the
/// Viewer first gives up the keyboard and the click takes it back, as the
/// user's click on a Viewer behind another window does.
pub fn inject_click(x: f64, y: f64, key: bool, source: Option<Source>) -> Result<(), String> {
    SOURCE.with(|s| s.set(source));
    let clicked = inject_click_now(x, y, key);
    SOURCE.with(|s| s.set(None));
    clicked
}

fn inject_click_now(x: f64, y: f64, key: bool) -> Result<(), String> {
    if key {
        let window = STATE.with(|s| s.borrow().window);
        if window == 0 {
            return Err("no Viewer".into());
        }
        unsafe { &*(window as *const NSWindow) }.resignKeyWindow();
        TAKE_KEY.with(|k| k.set(true));
    }
    let down = inject_mouse(NSEventType::LeftMouseDown, x, y);
    TAKE_KEY.with(|k| k.set(false));
    down?;
    inject_mouse(NSEventType::LeftMouseUp, x, y)
}

/// Tests: one left-button event at a point of the display image, given as
/// fractions of its width and height, handled as if the user made it.
pub fn inject_mouse(kind: NSEventType, x: f64, y: f64) -> Result<(), String> {
    let (window, content) = STATE.with(|s| {
        let s = s.borrow();
        (s.window, s.content)
    });
    let [cx, cy, cw, ch] = content.ok_or("the Viewer shows no display")?;
    if window == 0 {
        return Err("no Viewer".into());
    }
    let window = unsafe { &*(window as *const NSWindow) };
    let height = window.contentView().ok_or("no Viewer")?.frame().size.height;
    let at = objc2_foundation::NSPoint::new(cx + x * cw, height - (cy + y * ch));
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        kind,
        at,
        objc2_app_kit::NSEventModifierFlags::empty(),
        0.0,
        window.windowNumber(),
        None,
        0,
        1,
        1.0,
    )
    .ok_or("no event")?;
    inject(&event)
}

/// Tests: press and release a key on the Viewer, as if the user typed it,
/// with Shift and Command held as asked, typing `characters`. `source`,
/// when given, stands in for the input source selected, and `script` for
/// what the input method does with the key. What the key came to: "raw"
/// for the key itself, "text" for composed text, "inputMethod" for
/// nothing yet, "held" for waiting on the focus lookup.
/// A key a test types in the Viewer.
pub struct TestKey<'a> {
    pub code: u16,
    pub shift: bool,
    pub command: bool,
    pub characters: &'a str,
    /// A held key's repeat.
    pub repeat: bool,
}

pub fn inject_key(
    key: TestKey,
    source: Option<Source>,
    script: Option<Script>,
    kinds: &[NSEventType],
) -> Result<&'static str, String> {
    let TestKey {
        code,
        shift,
        command,
        characters,
        repeat,
    } = key;
    let window = STATE.with(|s| s.borrow().window);
    if window == 0 {
        return Err("no Viewer".into());
    }
    let window = unsafe { &*(window as *const NSWindow) };
    let mut flags = objc2_app_kit::NSEventModifierFlags::empty();
    if shift {
        flags |= objc2_app_kit::NSEventModifierFlags::Shift;
    }
    if command {
        flags |= objc2_app_kit::NSEventModifierFlags::Command;
    }
    let characters = objc2_foundation::NSString::from_str(characters);
    let mut routed = "raw";
    for &kind in kinds {
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            kind,
            objc2_foundation::NSPoint::new(0.0, 0.0),
            flags,
            0.0,
            window.windowNumber(),
            None,
            &characters,
            &characters,
            repeat && kind == NSEventType::KeyDown,
            code,
        )
        .ok_or("no event")?;
        SOURCE.with(|s| s.set(source));
        SCRIPT.with(|s| *s.borrow_mut() = script.clone());
        ROUTED.with(|r| r.set(None));
        let injected = inject(&event);
        SOURCE.with(|s| s.set(None));
        SCRIPT.with(|s| s.borrow_mut().take());
        if kind == NSEventType::KeyDown {
            routed = ROUTED.with(|r| r.get()).unwrap_or("raw");
        }
        injected?;
    }
    Ok(routed)
}

/// Tests: Shift pressed (`down`) or released in the Viewer, with `source`
/// standing in for the user's input source.
pub fn inject_shift(down: bool, source: Option<Source>) -> Result<(), String> {
    let window = STATE.with(|s| s.borrow().window);
    if window == 0 {
        return Err("no Viewer".into());
    }
    let window = unsafe { &*(window as *const NSWindow) };
    let flags = if down {
        objc2_app_kit::NSEventModifierFlags::Shift
    } else {
        objc2_app_kit::NSEventModifierFlags::empty()
    };
    let none = objc2_foundation::NSString::from_str("");
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::FlagsChanged,
        objc2_foundation::NSPoint::new(0.0, 0.0),
        flags,
        0.0,
        window.windowNumber(),
        None,
        &none,
        &none,
        false,
        56,
    )
    .ok_or("no event")?;
    SOURCE.with(|s| s.set(source));
    let injected = inject(&event);
    SOURCE.with(|s| s.set(None));
    injected
}

/// Tests: an input method's call on the Viewer's view, as the user's makes
/// it while they compose. With `commit`, insertText: the composition ends
/// with `text`. Otherwise setMarkedText: `text` is marked, the caret at its
/// end. Calls AppKit's NSTextInputClient methods on the view, so GPUI's own
/// routing runs. Never from inside a GPUI update: the view calls back into
/// it.
pub fn inject_text_input(text: &str, commit: bool) -> Result<(), String> {
    let window = STATE.with(|s| s.borrow().window);
    if window == 0 {
        return Err("no Viewer".into());
    }
    text_input(unsafe { &*(window as *const NSWindow) }, text, commit)
}

fn text_input(window: &NSWindow, text: &str, commit: bool) -> Result<(), String> {
    use objc2::msg_send;
    use objc2_foundation::{NSNotFound, NSString};
    /// NSRange as GPUI's view declares it, `{NSRange=QQ}`, which
    /// objc2's checked sends tell apart from AppKit's `{_NSRange=QQ}`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NSRange(usize, usize);
    unsafe impl objc2::Encode for NSRange {
        const ENCODING: objc2::Encoding =
            objc2::Encoding::Struct("NSRange", &[usize::ENCODING, usize::ENCODING]);
    }
    let view = window
        .firstResponder()
        .ok_or("the Viewer has no first responder")?;
    let string = NSString::from_str(text);
    let none = NSRange(NSNotFound as usize, 0);
    if commit {
        let _: () = unsafe { msg_send![&*view, insertText: &*string, replacementRange: none] };
    } else {
        let caret = NSRange(string.length(), 0);
        let _: () = unsafe {
            msg_send![&*view, setMarkedText: &*string, selectedRange: caret, replacementRange: none]
        };
    }
    Ok(())
}

fn inject(event: &NSEvent) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    INJECTING.with(|i| i.set(true));
    let handled = handle(event, mtm);
    INJECTING.with(|i| i.set(false));
    handled
        .then_some(())
        .ok_or_else(|| "the Viewer let the event through".into())
}

pub fn attach(window: &NSWindow) {
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.window = window as *const NSWindow as usize;
        publish_picture_and_bump(&s, false);
    });
}

/// The display the Viewer shows, or None once it is closed.
pub fn show(display: Option<(u32, Forwarder)>) {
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
pub fn layout(content: Option<[f64; 4]>, blocked: bool, frame_pixels: Option<[usize; 2]>) {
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
        log::debug!("viewer: layout reported during input handling, applied after it");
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
pub fn debug_layout() -> Option<([f64; 4], [f64; 4], bool)> {
    STATE.with(|s| {
        let s = s.borrow();
        s.display.as_ref()?;
        let [cx, cy, cw, ch] = s.content?;
        let window = unsafe { &*(s.window as *const NSWindow) };
        let f = window.frame();
        let top = native::primary_height() - (f.origin.y + f.size.height);
        Some((
            [f.origin.x, top, f.size.width, f.size.height],
            [f.origin.x + cx, top + cy, cw, ch],
            window.isKeyWindow(),
        ))
    })
}

fn flags(event: &NSEvent) -> CGEventFlags {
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
fn remote_point(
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
fn handle(event: &NSEvent, mtm: MainThreadMarker) -> bool {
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
    remote(event, window, content, display, false, frame_pixels).is_some_and(super::input::on_list)
}

/// What a press on a list owes once its release is delivered.
struct AfterList {
    viewer: u32,
    /// Make the Viewer key: the user's press, or a test's that takes it.
    take_key: bool,
    /// Make Agent Screen the front process: the user's press only.
    front: bool,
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
        super::input::note_viewer_press(after.viewer);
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
fn pressed_viewer(event: &NSEvent, mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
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
                    super::input::note_viewer_press(window.windowNumber() as u32);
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
                super::catch::agent_acted(display);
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
                    super::catch::agent_acted(display);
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
                super::catch::agent_acted(display);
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

/// Hand `event` to the input context of the Viewer's view, as AppKit's
/// own text views do with modifier changes.
fn input_method_sees(window: &NSWindow, event: &NSEvent) {
    if let Some(context) = input_context(window) {
        let _: bool = unsafe { objc2::msg_send![context, handleEvent: event] };
    }
}

/// Whether the Viewer's input context is AppKit's current one, for tests:
/// the input method composes only through the current context.
pub fn input_context_current() -> bool {
    let window = STATE.with(|s| s.try_borrow().map(|s| s.window).unwrap_or(0));
    if window == 0 {
        return false;
    }
    let window = unsafe { &*(window as *const NSWindow) };
    let Some(ours) = input_context(window) else {
        return false;
    };
    let current: *mut objc2::runtime::AnyObject =
        unsafe { objc2::msg_send![objc2::class!(NSTextInputContext), currentInputContext] };
    std::ptr::eq(current.cast_const(), ours)
}

/// The input context of the Viewer's view, GPUI's.
fn input_context(window: &NSWindow) -> Option<&objc2::runtime::AnyObject> {
    let view = window.firstResponder()?;
    let context: *mut objc2::runtime::AnyObject = unsafe { objc2::msg_send![&*view, inputContext] };
    unsafe { context.as_ref() }
}

// MARK: Private press

/// The Viewer's window number and its picture, in points from the window's
/// top-left corner, for the private press's thread. None while the Viewer
/// shows no display or the sheet covers it.
/// Shared private-tap picture, held-button mask, and generation epoch so
/// switching displays, closing the Viewer, blocking with a modal sheet, or
/// ending Takeover invalidates in-flight private-tap presses and late releases
/// atomically without holding any lock across WindowServer calls.
struct PrivateTapGate {
    epoch: u64,
    picture: Option<(u32, [f64; 4])>,
    held: u8,
    button_epoch: [u64; 3],
}

impl PrivateTapGate {
    const fn new() -> Self {
        Self {
            epoch: 1,
            picture: None,
            held: 0,
            button_epoch: [0; 3],
        }
    }

    fn publish(&mut self, picture: Option<(u32, [f64; 4])>, bump: bool) {
        if bump {
            self.bump_and_clear_held();
        }
        self.picture = picture;
    }

    fn bump_and_clear_held(&mut self) -> u64 {
        self.epoch = self.epoch.wrapping_add(1).max(1);
        self.held = 0;
        self.button_epoch = [0; 3];
        self.epoch
    }

    fn clear_button(&mut self, slot: usize, bit: u8) {
        self.held &= !bit;
        self.button_epoch[slot] = 0;
    }

    fn on_tap_down(&mut self, slot: usize, bit: u8, expected_epoch: u64) -> Option<u64> {
        self.clear_button(slot, bit);
        if self.epoch != expected_epoch || self.picture.is_none() {
            return None;
        }
        self.held |= bit;
        self.button_epoch[slot] = self.epoch;
        Some(self.epoch)
    }

    fn on_tap_follow(&mut self, slot: usize, bit: u8, is_up: bool) -> Option<u64> {
        if self.held & bit == 0 {
            return None;
        }
        let ep = self.button_epoch[slot];
        if is_up {
            self.clear_button(slot, bit);
        }
        if ep != self.epoch {
            self.clear_button(slot, bit);
            return None;
        }
        Some(ep)
    }

    fn on_tap_disabled(&mut self) -> Option<u64> {
        if self.held == 0 {
            return None;
        }
        Some(self.bump_and_clear_held())
    }

    fn accept_taken(&self, taken_epoch: u64) -> bool {
        taken_epoch == self.epoch
    }
}

static PRIVATE_GATE: std::sync::Mutex<PrivateTapGate> =
    std::sync::Mutex::new(PrivateTapGate::new());

fn bump_private_tap() -> u64 {
    PRIVATE_GATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .bump_and_clear_held()
}

/// Taken presses the main thread hasn't handled yet. Handling one makes the
/// Viewer key and Agent Screen the front process, so a key typed right
/// after it waits for that, as it did while the tap ran on the main thread.
static PRIVATE_PENDING: std::sync::Mutex<u32> = std::sync::Mutex::new(0);
static PRIVATE_DONE: std::sync::Condvar = std::sync::Condvar::new();
/// The longest a key waits for the presses before it.
const KEY_WAIT: std::time::Duration = std::time::Duration::from_millis(100);

/// The private press's tap, to enable it again after macOS disables it.
struct PrivateTap(objc2_core_foundation::CFRetained<objc2_core_foundation::CFMachPort>);
// A mach port is a kernel object; enabling the tap and asking whether it
// is enabled work from any thread.
unsafe impl Send for PrivateTap {}
unsafe impl Sync for PrivateTap {}
static PRIVATE_TAP: std::sync::OnceLock<PrivateTap> = std::sync::OnceLock::new();

/// Tell the private press's thread where the picture is now, optionally
/// bumping the epoch and clearing held buttons under the same lock acquisition
/// so the tap can never snapshot an old picture paired with a new epoch.
fn publish_picture_and_bump(s: &State, bump: bool) {
    let picture = (s.window != 0 && !s.blocked && s.display.is_some())
        .then_some(s.content)
        .flatten()
        .map(|content| {
            let window = unsafe { &*(s.window as *const NSWindow) };
            (window.windowNumber() as u32, content)
        });
    PRIVATE_GATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .publish(picture, bump);
}

/// Whether the private press's tap is installed and enabled.
pub fn private_press() -> bool {
    PRIVATE_TAP
        .get()
        .is_some_and(|tap| objc2_core_graphics::CGEvent::tap_is_enabled(&tap.0))
}

/// Take the user's presses on the Viewer's picture before WindowServer
/// routes them, and hand them to the Viewer's handler. A press routed to
/// Agent Screen also reaches every other app's global event monitor as a
/// click outside it, and a Qt pop-up, such as WeCom's search results,
/// closes on one: the press then hit the window under the closed list.
/// Taken here, no other app sees the press (ADR 0014).
///
/// The tap runs on its own thread and decides from the published picture
/// and one window list call, so no mouse event on the Mac waits for Agent
/// Screen's main thread. A press passes where another window covers the
/// picture and while a menu is open, which the press then closes. Installed
/// after `real_input::watch`, so this tap runs first; it tells that observer
/// about each press it swallows right on the tap thread so stale main-thread
/// drops can never hide a release from `real_input`.
pub fn install_private_press() {
    use objc2_core_foundation::{CFMachPort, CFRunLoop, kCFRunLoopDefaultMode};
    use objc2_core_graphics::{
        CGEvent, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
    };
    // To tell a problem the tap causes from one it fixes.
    if std::env::var("AGENTSCREEN_NO_PRIVATE_PRESS").as_deref() == Ok("1") {
        log::info!("viewer: private press off (AGENTSCREEN_NO_PRIVATE_PRESS)");
        return;
    }
    let kinds = [
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::LeftMouseDragged,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::RightMouseDragged,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::OtherMouseDragged,
    ];
    let keys = [
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
    ];
    let mask = kinds
        .iter()
        .chain(&keys)
        .fold(0, |mask, kind| mask | (1_u64 << kind.0));
    let spawned = std::thread::Builder::new()
        .name("private-press".into())
        .spawn(move || {
            let Some(tap) = (unsafe {
                CGEvent::tap_create(
                    CGEventTapLocation::HIDEventTap,
                    CGEventTapPlacement::HeadInsertEventTap,
                    CGEventTapOptions::Default,
                    mask,
                    Some(private_press_seen),
                    std::ptr::null_mut(),
                )
            }) else {
                log::warn!(
                    "viewer: private press unavailable; other apps see presses in the Viewer"
                );
                return;
            };
            let Some(source) = CFMachPort::new_run_loop_source(None, Some(&tap), 0) else {
                return;
            };
            let Some(run_loop) = CFRunLoop::current() else {
                return;
            };
            run_loop.add_source(Some(&source), unsafe { kCFRunLoopDefaultMode });
            CGEvent::tap_enable(&tap, true);
            let _ = PRIVATE_TAP.set(PrivateTap(tap));
            CFRunLoop::run();
        });
    if let Err(error) = spawned {
        log::warn!("viewer: private press unavailable: {error}");
    }
}

thread_local! {
    /// The Viewer's Give menu, a panel of its own, and the press on the
    /// picture that closes it (`viewer_press::MenuPress`).
    static MENU: Cell<agent_screen_model::viewer_press::MenuPress> =
        Cell::new(Default::default());
    /// Epoch of the `Taken` event currently being dispatched by `private_taken`.
    static TAKEN_EPOCH: Cell<Option<u64>> = const { Cell::new(None) };
    /// Whether the Viewer was key right before the latest press on it,
    /// which makes it key: until the Give menu reads it.
    static KEY_AT_PRESS: Cell<Option<bool>> = const { Cell::new(None) };
}

/// The Give menu opened or closed: a press on the picture closes it
/// meanwhile, and goes nowhere.
pub fn set_menu_open(open: bool) {
    MENU.with(|m| {
        let mut menu = m.get();
        menu.set_open(open);
        m.set(menu);
    });
}

/// Whether the Viewer was key right before the latest press on it, once.
pub fn key_before_press() -> Option<bool> {
    KEY_AT_PRESS.take()
}

fn event_button(event: &NSEvent) -> Option<PressedButton> {
    match event.r#type() {
        NSEventType::LeftMouseDown | NSEventType::LeftMouseDragged | NSEventType::LeftMouseUp => {
            Some(PressedButton::LEFT)
        }
        NSEventType::RightMouseDown
        | NSEventType::RightMouseDragged
        | NSEventType::RightMouseUp => Some(PressedButton::RIGHT),
        NSEventType::OtherMouseDown
        | NSEventType::OtherMouseDragged
        | NSEventType::OtherMouseUp => Some(PressedButton::other(event.buttonNumber() as i64)),
        _ => None,
    }
}

/// Whether the Give menu takes this mouse event: a press on the picture
/// while it is open, which closes it, and that press's drags and release.
fn menu_takes(event: &NSEvent, mtm: MainThreadMarker) -> bool {
    use agent_screen_model::viewer_press::{MenuTake, Phase};
    let Some(button) = event_button(event) else {
        return false;
    };
    let phase = match event.r#type() {
        NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown => {
            Phase::Down
        }
        NSEventType::LeftMouseDragged
        | NSEventType::RightMouseDragged
        | NSEventType::OtherMouseDragged => Phase::Drag,
        NSEventType::LeftMouseUp | NSEventType::RightMouseUp | NSEventType::OtherMouseUp => {
            Phase::Up
        }
        _ => return false,
    };
    let mut menu = MENU.with(Cell::get);
    let take = menu.take(phase, button.number, || {
        pressed_viewer(event, mtm).is_some()
    });
    MENU.with(|m| m.set(menu));
    if take == MenuTake::Close {
        native::send(native::Native::PressOutsideMenu);
    }
    take != MenuTake::Pass
}

/// A mouse event the private press took, for the main thread.
#[derive(Clone, Copy)]
struct Taken {
    kind: NSEventType,
    button: PressedButton,
    /// Global top-left points.
    at: (f64, f64),
    clicks: i64,
    flags: u64,
    /// Nanoseconds since startup.
    timestamp: u64,
    /// Private-tap epoch when the tap accepted this event.
    epoch: u64,
}
// Plain values.
unsafe impl Send for Taken {}

/// Runs on the private press's thread.
unsafe extern "C-unwind" fn private_press_seen(
    _proxy: objc2_core_graphics::CGEventTapProxy,
    kind: objc2_core_graphics::CGEventType,
    event: NonNull<objc2_core_graphics::CGEvent>,
    _context: *mut std::ffi::c_void,
) -> *mut objc2_core_graphics::CGEvent {
    use objc2_core_graphics::{CGEvent, CGEventField, CGEventType};
    if matches!(
        kind,
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
    ) {
        log::warn!("viewer: private press tap disabled ({kind:?}); enabling it again");
        // Releases went by unseen meanwhile. A press still open never hears
        // its release: the main thread ends it, or the target keeps its
        // button down and every key waits behind a list's press (#287).
        let lost_epoch = PRIVATE_GATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_tap_disabled();
        if let Some(epoch) = lost_epoch {
            dispatch2::DispatchQueue::main()
                .exec_async(move || release_lost_press_after_disable(epoch));
        }
        if let Some(tap) = PRIVATE_TAP.get() {
            CGEvent::tap_enable(&tap.0, true);
        }
        return event.as_ptr();
    }
    let cg = unsafe { event.as_ref() };
    // Input Agent Screen posts for an Input Loan is not the user's.
    if CGEvent::integer_value_field(Some(cg), CGEventField::EventSourceUserData)
        == super::real_input::TAG
    {
        return event.as_ptr();
    }
    if matches!(
        kind,
        CGEventType::KeyDown | CGEventType::KeyUp | CGEventType::FlagsChanged
    ) {
        wait_for_presses();
        return event.as_ptr();
    }
    let Some(press) = private_kind(kind, cg) else {
        return event.as_ptr();
    };
    let location = CGEvent::location(Some(cg));
    let at = (location.x, location.y);
    let epoch = if press.down {
        let snapshot = {
            let g = PRIVATE_GATE.lock().unwrap_or_else(|e| e.into_inner());
            g.picture.map(|(w, c)| (w, c, g.epoch))
        };
        let Some((pic_window, pic_content, pic_epoch)) = snapshot else {
            PRIVATE_GATE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear_button(press.slot, press.bit);
            return event.as_ptr();
        };
        if !point_on_picture(pic_window, pic_content, at) {
            PRIVATE_GATE
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear_button(press.slot, press.bit);
            return event.as_ptr();
        }
        let Some(ep) = PRIVATE_GATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_tap_down(press.slot, press.bit, pic_epoch)
        else {
            return event.as_ptr();
        };
        ep
    } else {
        let Some(ep) = PRIVATE_GATE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .on_tap_follow(press.slot, press.bit, is_release(press.kind))
        else {
            return event.as_ptr();
        };
        ep
    };
    let timestamp = CGEvent::timestamp(Some(cg));
    // Inform `real_input` right here with the HID timestamp before swallowing,
    // so stale drops never hide a release and older passed events on the
    // passive observer thread never clobber newer swallowed presses.
    super::real_input::user_event_at(kind, timestamp);
    let taken = Taken {
        kind: press.kind,
        button: press.button,
        at,
        clicks: CGEvent::integer_value_field(Some(cg), CGEventField::MouseEventClickState),
        flags: CGEvent::flags(Some(cg)).0,
        timestamp,
        epoch,
    };
    let hold = KeyHold::new();
    dispatch2::DispatchQueue::main().exec_async(move || {
        private_taken(taken);
        drop(hold);
    });
    std::ptr::null_mut()
}

fn is_release(kind: NSEventType) -> bool {
    matches!(
        kind,
        NSEventType::LeftMouseUp | NSEventType::RightMouseUp | NSEventType::OtherMouseUp
    )
}

/// Recovery queued right after `on_tap_disabled()` already bumped `epoch` and
/// cleared `held`: releases any pre-disable press without bumping `epoch` a
/// second time (so a fresh press accepted in `epoch` after tap re-enable is
/// preserved) and skips presses started in `epoch`.
fn release_lost_press_after_disable(epoch: u64) {
    release_lost_press_inner(epoch, None, false, true);
}

fn release_lost_press_matching(epoch: u64, only_button: Option<PressedButton>) {
    release_lost_press_inner(epoch, only_button, true, false);
}

fn release_lost_press_inner(
    epoch: u64,
    only_button: Option<PressedButton>,
    bump_on_release: bool,
    skip_current_epoch_press: bool,
) {
    let outcome = STATE.with(|s| match s.try_borrow_mut() {
        Ok(mut s) => {
            let current = PRIVATE_GATE.lock().unwrap_or_else(|e| e.into_inner()).epoch;
            if current != epoch {
                return Ok(None);
            }
            if skip_current_epoch_press && s.pressed_epoch == Some(epoch) {
                return Ok(None);
            }
            let mut plan = ReleasePlan::default();
            plan_release_mouse_matching(&mut s, true, only_button, &mut plan);
            if plan.had_mouse && bump_on_release {
                bump_private_tap();
            }
            Ok(Some(plan))
        }
        Err(_) => Err(()),
    });
    let Ok(matched) = outcome else {
        native::main_async(move || {
            release_lost_press_inner(
                epoch,
                only_button,
                bump_on_release,
                skip_current_epoch_press,
            )
        });
        return;
    };
    let Some(plan) = matched else {
        // Stale retry from a superseded epoch (or a fresh press already started
        // in the post-disable epoch): leave current menu/press state alone.
        return;
    };
    let had_mouse = plan.had_mouse;
    execute_release_plan(plan, "private tap missed release");
    if had_mouse {
        log::info!("viewer: released the press the private tap missed");
    } else {
        // Clears Give-menu dismissal press tracking only when `only_button`
        // matches the held menu button (or unconditionally when `None`), even
        // if a different button is actively dragging in the Viewer.
        clear_menu_press_matching(only_button);
    }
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

/// Keys wait, as behind a press not handled yet, while this lives.
struct KeyHold;

impl KeyHold {
    fn new() -> Self {
        *PRIVATE_PENDING.lock().unwrap() += 1;
        KeyHold
    }
}

impl Drop for KeyHold {
    fn drop(&mut self) {
        let mut pending = PRIVATE_PENDING.lock().unwrap_or_else(|e| e.into_inner());
        *pending = pending.saturating_sub(1);
        PRIVATE_DONE.notify_all();
    }
}

/// Hold a key on the tap's thread until the main thread has handled the
/// presses taken before it, for at most `KEY_WAIT`.
fn wait_for_presses() {
    let pending = PRIVATE_PENDING.lock().unwrap();
    if *pending == 0 {
        return;
    }
    let (pending, waited) = PRIVATE_DONE
        .wait_timeout_while(pending, KEY_WAIT, |p| *p > 0)
        .unwrap();
    if waited.timed_out() {
        log::debug!(
            "viewer: a key went on with {} press(es) not handled yet",
            *pending
        );
    }
}

/// Whether a press at `at`, in global top-left points, lands on the
/// Viewer's picture with nothing over it, and no menu is open: an open menu
/// closes on a press anywhere and takes it.
fn point_on_picture(window: u32, [cx, cy, cw, ch]: [f64; 4], at: (f64, f64)) -> bool {
    let Some((bounds, covered, menu)) = cg::above(window, at) else {
        return false;
    };
    let picture = crate::model::Rect {
        x: bounds.x + cx,
        y: bounds.y + cy,
        width: cw,
        height: ch,
    };
    if !picture.contains(at) {
        return false;
    }
    // On the picture but passed on: say why, as other apps see this press.
    if menu || covered {
        log::debug!(
            "viewer: a press on the picture passes: {}",
            if menu {
                "a menu is open"
            } else {
                "a window covers it"
            }
        );
        return false;
    }
    true
}

/// The main thread's half: the press goes to the Viewer's handler, or to
/// the Viewer's window as AppKit would have sent it when the handler lets
/// it go. Stale events from an older display/sheet/takeover epoch are dropped.
fn private_taken(taken: Taken) {
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    if !PRIVATE_GATE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .accept_taken(taken.epoch)
    {
        return;
    }
    // AppKit drops a press outside a modal window, and so does this. A
    // release dropped here still releases a matching held button and list hold.
    let modal = objc2_app_kit::NSApplication::sharedApplication(mtm)
        .modalWindow()
        .is_some();
    let Some((window, ns)) = (!modal).then(|| viewer_event(&taken)).flatten() else {
        if is_release(taken.kind) {
            release_lost_press_matching(taken.epoch, Some(taken.button));
        }
        return;
    };
    super::native::report_mouse(&ns);
    TAKEN_EPOCH.with(|e| e.set(Some(taken.epoch)));
    let handled = handle(&ns, mtm);
    TAKEN_EPOCH.with(|e| e.set(None));
    if !handled {
        window.sendEvent(&ns);
    }
}

/// One mouse event the private press may take.
struct PrivateKind {
    kind: NSEventType,
    button: PressedButton,
    slot: usize,
    bit: u8,
    down: bool,
}

fn private_kind(
    kind: objc2_core_graphics::CGEventType,
    cg: &objc2_core_graphics::CGEvent,
) -> Option<PrivateKind> {
    use objc2_core_graphics::{CGEvent, CGEventField, CGEventType as T};
    let (kind, button, down) = match kind {
        T::LeftMouseDown => (NSEventType::LeftMouseDown, PressedButton::LEFT, true),
        T::LeftMouseDragged => (NSEventType::LeftMouseDragged, PressedButton::LEFT, false),
        T::LeftMouseUp => (NSEventType::LeftMouseUp, PressedButton::LEFT, false),
        T::RightMouseDown => (NSEventType::RightMouseDown, PressedButton::RIGHT, true),
        T::RightMouseDragged => (NSEventType::RightMouseDragged, PressedButton::RIGHT, false),
        T::RightMouseUp => (NSEventType::RightMouseUp, PressedButton::RIGHT, false),
        T::OtherMouseDown | T::OtherMouseDragged | T::OtherMouseUp => {
            // Only swallow middle button (number 2): `NSEvent::mouseEventWithType:...`
            // always reconstructs `OtherMouse*` with `buttonNumber == 2`, so auxiliary
            // buttons (4/5, number >= 3) pass through to AppKit unmodified and keep
            // their exact `buttonNumber` on both Viewer and fallback paths.
            if CGEvent::integer_value_field(Some(cg), CGEventField::MouseEventButtonNumber) != 2 {
                return None;
            }
            let (ns, down) = match kind {
                T::OtherMouseDown => (NSEventType::OtherMouseDown, true),
                T::OtherMouseDragged => (NSEventType::OtherMouseDragged, false),
                _ => (NSEventType::OtherMouseUp, false),
            };
            (ns, PressedButton::other(2), down)
        }
        _ => return None,
    };
    let slot = button.number as usize;
    Some(PrivateKind {
        kind,
        button,
        slot,
        bit: 1u8 << slot,
        down,
    })
}

/// The taken event as the NSEvent AppKit would have made of it for the
/// Viewer's window, with that window. None once the Viewer shows no display.
fn viewer_event(taken: &Taken) -> Option<(Retained<NSWindow>, Retained<NSEvent>)> {
    let viewer = STATE.with(|s| {
        s.try_borrow()
            .ok()
            .filter(|s| s.window != 0 && s.display.is_some())
            .map(|s| s.window)
    })?;
    let window: Retained<NSWindow> = unsafe { Retained::retain(viewer as *mut NSWindow) }?;
    let top = cg::display_bounds(cg::main_display()).height;
    let cocoa = objc2_foundation::NSPoint::new(taken.at.0, top - taken.at.1);
    let frame = window.frame();
    let at = objc2_foundation::NSPoint::new(cocoa.x - frame.origin.x, cocoa.y - frame.origin.y);
    let flags = NSEventModifierFlags::from_bits_retain(taken.flags as usize);
    let pressure = if is_release(taken.kind) { 0.0 } else { 1.0 };
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        taken.kind,
        at,
        flags,
        taken.timestamp as f64 / 1e9,
        window.windowNumber(),
        None,
        0,
        taken.clicks as isize,
        pressure,
    )?;
    Some((window, event))
}

pub fn install() {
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
        if handle(unsafe { event.as_ref() }, mtm) {
            std::ptr::null_mut()
        } else {
            event.as_ptr()
        }
    });
    if let Some(monitor) =
        unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &block) }
    {
        native::keep_monitor(monitor);
    }
    // Fallback when the private press tap is unavailable (or for auxiliary
    // buttons >= 3 that pass through to AppKit): if a Viewer press or Give-menu
    // dismissal ends outside Agent Screen, the local monitor never sees the
    // mouse-up, so release only when the matching button came up.
    let up_mask = NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp | NSEventMask::OtherMouseUp;
    let global_up = RcBlock::new(move |event: NonNull<NSEvent>| {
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
        let epoch = PRIVATE_GATE.lock().unwrap_or_else(|e| e.into_inner()).epoch;
        release_lost_press_matching(epoch, Some(button));
    });
    if let Some(monitor) =
        NSEvent::addGlobalMonitorForEventsMatchingMask_handler(up_mask, &global_up)
    {
        native::keep_monitor(monitor);
    }
}

#[cfg(test)]
mod click_diagnostics_tests {
    use super::*;
    use crate::model::Rect;
    use serde_json::json;

    const CONTENT: [f64; 4] = [20.0, 60.0, 640.0, 450.0];

    fn metadata(point: (f64, f64), bounds: Option<Rect>, global: Option<(f64, f64)>) -> ClickEvent {
        ClickEvent::Mapping {
            display: 66,
            window_frame: [10.0, 20.0, 680.0, 530.0],
            frame_pixels: Some([1280, 900]),
            content: CONTENT,
            view_height: 530.0,
            point: [point.0, point.1],
            display_bounds: bounds,
            global,
        }
    }

    #[test]
    fn a_caret_on_the_display_lands_on_its_image() {
        // A 1280x900 display shown at half size, 20 pt in and 60 pt down.
        let display = Rect::new(4288.0, -2340.0, 1280.0, 900.0);
        let image = [20.0, 60.0, 640.0, 450.0];
        let caret = Rect::new(4288.0 + 100.0, -2340.0 + 200.0, 2.0, 20.0);
        assert_eq!(
            caret_on_image(caret, display, image),
            [70.0, 160.0, 1.0, 10.0]
        );
    }

    #[test]
    fn real_mapping_and_stamp_coordinates_remain_correlated() {
        let point = (438.0, 215.5);
        let display = Rect::new(4288.0, -2340.0, 1280.0, 900.0);
        let mut mapped = None;
        let rows = diagnostics::tests::capture(|| {
            diagnostics::within(Click::when(true), Phase::Down, || {
                mapped = remote_point(
                    point,
                    530.0,
                    CONTENT,
                    false,
                    || display,
                    |b, g| metadata(point, b, g),
                );
            })
        });
        let global = mapped.unwrap();
        let modal = Rect::new(4680.0, -1981.0, 497.0, 182.0);
        let local = diagnostics::local_point(global, Some(modal));
        assert!((global.0 - 5123.346875).abs() < 0.000001);
        assert!((global.1 + 1831.565555555556).abs() < 0.000001);
        assert!(Rect::new(5090.0, -1844.0, 68.0, 26.0).contains(global));
        assert_eq!((local.0 + modal.x, local.1 + modal.y), global);
        assert_eq!(rows[0]["global"], json!([global.0, global.1]));
        assert_eq!(rows[0]["content"], json!(CONTENT));
        assert_eq!(rows[0]["accepted"], true);
    }

    #[test]
    fn rejected_mapping_keeps_the_click_id_without_a_bounds_query() {
        let click = Click::when(true);
        let point = (0.0, 600.0);
        let rows = diagnostics::tests::capture(|| {
            diagnostics::within(click, Phase::Down, || {
                assert!(
                    remote_point(
                        point,
                        530.0,
                        CONTENT,
                        false,
                        || panic!("rejected point queried CG bounds"),
                        |b, g| metadata(point, b, g)
                    )
                    .is_none()
                );
            });
            diagnostics::within(click, Phase::Up, || {
                assert!(
                    remote_point(
                        point,
                        530.0,
                        CONTENT,
                        true,
                        || Rect::new(4288.0, -2340.0, 1280.0, 900.0),
                        |b, g| metadata(point, b, g)
                    )
                    .is_some()
                );
            });
        });
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["click"], rows[1]["click"]);
        assert_eq!(rows[0]["accepted"], false);
        assert_eq!(rows[0]["point"], json!([0.0, 600.0]));
        assert_eq!(rows[0]["content"], json!(CONTENT));
        assert!(rows[0]["global"].is_null());
        assert!(rows[0]["display_bounds"].is_null());
        assert_eq!(rows[1]["global"], json!([4288.0, -2340.0]));
    }

    #[test]
    fn disabled_mapping_does_not_collect_metadata_or_change_query_order() {
        let point = (438.0, 215.5);
        let queries = std::cell::Cell::new(0);
        let rows = diagnostics::tests::capture(|| {
            diagnostics::within(Click::when(false), Phase::Down, || {
                assert!(
                    remote_point(
                        point,
                        530.0,
                        CONTENT,
                        false,
                        || {
                            queries.set(queries.get() + 1);
                            Rect::new(0.0, 0.0, 1280.0, 900.0)
                        },
                        |_, _| panic!("disabled metadata collected")
                    )
                    .is_some()
                );
            })
        });
        assert_eq!(queries.get(), 1);
        assert!(rows.is_empty());
    }
}

#[cfg(test)]
mod held_release_tests {
    use super::*;

    type FakeForwarder = u32;

    #[test]
    fn switching_displays_releases_held_mouse_and_preserves_repeat_and_modifier_cleanup() {
        let mut s: State<FakeForwarder> = State::default();
        let _ = apply_show_plan(&mut s, Some((10, 100)), &[]);
        s.pressed = Some(PressedButton::LEFT);
        s.last_remote = Some((240.0, 310.0));
        // Key 49 was sent Raw earlier; a queued repeat KeyDown must NOT delete
        // Down::Raw before release_downs runs. Key 50 was also sent Raw and has
        // a queued KeyUp with flags; key 56 has a queued FlagsChanged.
        s.downs.insert(49, Down::Raw);
        s.downs.insert(50, Down::Raw);
        let dropped = [
            DroppedKey::KeyDown(49),
            DroppedKey::KeyDown(51),
            DroppedKey::KeyUp(50, 0x20000),
            DroppedKey::FlagsChanged(56),
        ];

        let plan = apply_show_plan(&mut s, Some((20, 200)), &dropped);

        assert!(plan.had_mouse);
        let up = plan.mouse_up.expect("planned mouse_up");
        assert_eq!(
            (up.display, up.forwarder, up.button, up.at),
            (10, 100, Button::Left, (240.0, 310.0))
        );
        assert!(plan.key_ups.contains(&(10, 100, 49, 0)));
        assert!(plan.key_ups.contains(&(10, 100, 50, 0x20000)));
        assert!(!plan.key_ups.iter().any(|(_, _, code, _)| *code == 51));
        assert_eq!(plan.flags_changed, Some((100, 56)));
        assert_eq!(s.display, Some((20, 200)));
        assert!(s.pressed.is_none());
        assert!(s.last_remote.is_none());
        assert_eq!(s.downs.get(&49), Some(&Down::UpSent));
        assert_eq!(s.downs.get(&50), None);
        assert_eq!(s.downs.get(&51), Some(&Down::Kept));
    }

    #[test]
    fn closing_viewer_releases_held_mouse_and_keys() {
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            pressed: Some(PressedButton::RIGHT),
            last_remote: Some((55.0, 88.0)),
            ..Default::default()
        };
        s.downs.insert(12, Down::Raw);

        let plan = apply_show_plan(&mut s, None, &[]);

        assert!(plan.had_mouse);
        let up = plan.mouse_up.expect("planned mouse_up");
        assert_eq!(
            (up.display, up.forwarder, up.button, up.at),
            (10, 100, Button::Right, (55.0, 88.0))
        );
        assert_eq!(plan.key_ups, vec![(10, 100, 12, 0)]);
        assert!(s.pressed.is_none());
        assert!(s.display.is_none());
    }

    #[test]
    fn reshowing_same_display_releases_held_mouse_and_clears_takeover_watch() {
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            pressed: Some(PressedButton::LEFT),
            last_remote: Some((12.0, 34.0)),
            reported: Some((10, true, Instant::now())),
            ..Default::default()
        };

        let plan = apply_show_plan(&mut s, Some((10, 101)), &[]);

        assert!(plan.had_mouse);
        let up = plan.mouse_up.expect("planned mouse_up");
        assert_eq!(
            (up.display, up.forwarder, up.button, up.at),
            (10, 100, Button::Left, (12.0, 34.0))
        );
        assert_eq!(plan.notify, Some((10, false)));
        assert!(plan.key_ups.is_empty());
        assert_eq!(s.display, Some((10, 101)));
        assert!(s.pressed.is_none());

        // Even without a tracked `pressed` button, a cached `reported = true`
        // clears on same-display reshow so Takeover watch never stays held.
        s.reported = Some((10, true, Instant::now()));
        let plan2 = apply_show_plan(&mut s, Some((10, 102)), &[]);
        assert!(!plan2.had_mouse);
        assert_eq!(plan2.notify, Some((10, false)));
    }

    #[test]
    fn modal_sheet_blocking_releases_held_mouse_and_keys_once_and_notifies() {
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            pressed: Some(PressedButton::other(2)),
            last_remote: Some((300.0, 400.0)),
            ..Default::default()
        };
        s.downs.insert(0, Down::Raw);

        let (newly_blocked, plan) =
            apply_layout_plan(&mut s, Some([0.0, 0.0, 640.0, 400.0]), true, None, &[]);
        assert!(newly_blocked && plan.had_mouse);
        let up = plan.mouse_up.expect("planned mouse_up");
        assert_eq!(
            (up.display, up.forwarder, up.button, up.at),
            (10, 100, Button::Middle, (300.0, 400.0))
        );
        assert_eq!(plan.key_ups, vec![(10, 100, 0, 0)]);
        assert_eq!(plan.notify, Some((10, false)));

        // Repeated blocked paints and unblocking emit no duplicate releases.
        let (newly_blocked2, plan2) =
            apply_layout_plan(&mut s, Some([0.0, 0.0, 640.0, 400.0]), true, None, &[]);
        assert!(!newly_blocked2 && !plan2.had_mouse && plan2.mouse_up.is_none());

        let (newly_blocked3, plan3) =
            apply_layout_plan(&mut s, Some([0.0, 0.0, 640.0, 400.0]), false, None, &[]);
        assert!(!newly_blocked3 && !plan3.had_mouse && plan3.mouse_up.is_none());
        assert!(s.pressed.is_none());
        assert!(s.last_remote.is_none());
    }

    #[test]
    fn takeover_end_cleanup_checks_display_id_and_releases_mouse_and_keys() {
        let mut s: State<FakeForwarder> = State {
            display: Some((20, 200)),
            pressed: Some(PressedButton::LEFT),
            last_remote: Some((80.0, 90.0)),
            reported: Some((20, true, Instant::now())),
            ..Default::default()
        };
        s.downs.insert(36, Down::Raw);

        // Retry for a previous display 10 must NOT touch display 20.
        let stale = plan_release_after_takeover(&mut s, 10);
        assert!(!stale.had_mouse);
        assert!(stale.mouse_up.is_none());
        assert!(stale.key_ups.is_empty());
        assert_eq!(s.pressed, Some(PressedButton::LEFT));

        // Matching display 20 releases both mouse and keys and clears held watch.
        let plan = plan_release_after_takeover(&mut s, 20);
        assert!(plan.had_mouse);
        let up = plan.mouse_up.expect("planned mouse_up");
        assert_eq!(
            (up.display, up.forwarder, up.button, up.at),
            (20, 200, Button::Left, (80.0, 90.0))
        );
        assert_eq!(plan.key_ups, vec![(20, 200, 36, 0)]);
        assert_eq!(plan.notify, Some((20, false)));
        assert!(s.pressed.is_none());
    }

    #[test]
    fn private_tap_gate_rejects_stale_downs_and_releases_after_epoch_bump() {
        let mut gate = PrivateTapGate::new();
        gate.publish(Some((1, [0.0, 0.0, 400.0, 300.0])), false);
        let ep1 = gate.on_tap_down(0, 1, 1).expect("down accepted in epoch 1");
        assert_eq!(ep1, 1);

        // Atomic publish + bump clears held buttons and updates picture in one step.
        gate.publish(None, true);
        let ep2 = gate.epoch;
        assert_ne!(ep2, ep1);
        // Queued down or late release from epoch 1 is rejected on main thread.
        assert!(!gate.accept_taken(ep1));
        // Even with the new epoch, no hit is accepted when picture is cleared.
        assert_eq!(gate.on_tap_down(0, 1, ep2), None);
        // Late drag/up on tap thread for epoch 1 is ignored.
        assert_eq!(gate.on_tap_follow(0, 1, false), None);
        assert_eq!(gate.on_tap_follow(0, 1, true), None);

        // A fresh Right press on display B in epoch 2 succeeds and is unaffected.
        gate.publish(Some((1, [0.0, 0.0, 400.0, 300.0])), false);
        let ep_right = gate.on_tap_down(1, 2, ep2).expect("right press in epoch 2");
        assert_eq!(ep_right, ep2);
        assert!(gate.accept_taken(ep_right));

        // Tap disable clears held bits and returns the new epoch for lost-press cleanup.
        let lost_ep = gate
            .on_tap_disabled()
            .expect("held press triggers lost release");
        assert!(!gate.accept_taken(ep_right));
        assert_eq!(gate.on_tap_disabled(), None);
        assert_eq!(gate.epoch, lost_ep);
    }

    #[test]
    fn fallback_global_mouse_up_ignores_mismatched_button_and_auxiliary_numbers() {
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            pressed: Some(PressedButton::other(2)),
            last_remote: Some((50.0, 60.0)),
            reported: Some((10, true, Instant::now())),
            ..Default::default()
        };

        // An unrelated right mouse-up or auxiliary button 4 (number 3) leaves
        // the middle-button (number 2) drag intact.
        for unrelated in [PressedButton::RIGHT, PressedButton::other(3)] {
            let mut plan = ReleasePlan::default();
            plan_release_mouse_matching(&mut s, true, Some(unrelated), &mut plan);
            assert!(!plan.had_mouse);
            assert!(plan.mouse_up.is_none());
            assert!(plan.notify.is_none());
            assert!(plan.clear_menu.is_none());
            assert_eq!(s.pressed, Some(PressedButton::other(2)));
        }

        // The matching middle-button (number 2) up releases the drag and clears
        // Takeover held watch while targeting only button 2 for menu cleanup.
        let mut plan_mid = ReleasePlan::default();
        plan_release_mouse_matching(&mut s, true, Some(PressedButton::other(2)), &mut plan_mid);
        assert!(plan_mid.had_mouse);
        assert_eq!(plan_mid.notify, Some((10, false)));
        assert_eq!(plan_mid.clear_menu, Some(Some(PressedButton::other(2))));
        assert!(s.pressed.is_none());
    }

    #[test]
    fn outside_release_clears_matching_menu_press_while_another_button_drags() {
        use agent_screen_model::viewer_press::{MenuPress, MenuTake, Phase};
        // Give menu dismissed with middle (2), while Viewer holds a right drag (1).
        MENU.with(|m| {
            let mut menu = MenuPress::default();
            menu.set_open(true);
            assert_eq!(menu.take(Phase::Down, 2, || true), MenuTake::Close);
            m.set(menu);
        });
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            pressed: Some(PressedButton::RIGHT),
            last_remote: Some((50.0, 60.0)),
            ..Default::default()
        };

        // Releasing button 4 (3) touches neither Viewer right drag nor middle menu press.
        let mut plan_aux = ReleasePlan::default();
        plan_release_mouse_matching(&mut s, true, Some(PressedButton::other(3)), &mut plan_aux);
        assert!(!plan_aux.had_mouse);
        clear_menu_press_matching(Some(PressedButton::other(3)));
        assert_eq!(s.pressed, Some(PressedButton::RIGHT));
        MENU.with(|m| {
            let mut menu = m.get();
            assert_eq!(menu.take(Phase::Drag, 2, || true), MenuTake::Swallow);
        });

        // Releasing middle (2) leaves Viewer right drag intact AND clears middle menu press.
        let mut plan_mid = ReleasePlan::default();
        plan_release_mouse_matching(&mut s, true, Some(PressedButton::other(2)), &mut plan_mid);
        assert!(!plan_mid.had_mouse);
        clear_menu_press_matching(Some(PressedButton::other(2)));
        assert_eq!(s.pressed, Some(PressedButton::RIGHT));
        MENU.with(|m| {
            let mut menu = m.get();
            assert_eq!(menu.take(Phase::Drag, 2, || true), MenuTake::Pass);
            m.set(MenuPress::default());
        });
    }

    #[test]
    fn releasing_without_held_button_emits_nothing() {
        let mut s: State<FakeForwarder> = State {
            display: Some((10, 100)),
            ..Default::default()
        };

        let (newly_blocked, plan) = apply_layout_plan(&mut s, None, true, None, &[]);
        assert!(newly_blocked && !plan.had_mouse && plan.mouse_up.is_none());

        let plan_switch = apply_show_plan(&mut s, Some((20, 200)), &[]);
        assert!(!plan_switch.had_mouse && plan_switch.mouse_up.is_none());

        let plan_close = apply_show_plan(&mut s, None, &[]);
        assert!(!plan_close.had_mouse && plan_close.mouse_up.is_none());
        assert!(
            plan.key_ups.is_empty()
                && plan_switch.key_ups.is_empty()
                && plan_close.key_ups.is_empty()
        );
        assert!(
            plan.notify.is_none() && plan_switch.notify.is_none() && plan_close.notify.is_none()
        );
    }
}
