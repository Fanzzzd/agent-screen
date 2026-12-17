use super::events::{flags, handle};
use super::inject::text_input;
use super::release::{clear_held, forget_downs, shown_display};
use super::{
    CALLS, COMPOSED_KEYS, FLUSHING, GENERATION, HELD_MS, INJECTING, MARKED, REPLAYING, SCRIPT,
    SECURE_FOUND, SOURCE, STATE,
};
use super::{Down, Held, Script, State, Through, given_up, note_route, window_at};
use crate::mac::input::Forwarder;
use crate::mac::{cg, native};
use agent_screen_model::viewer_keys;
use agent_screen_model::viewer_keys::{Call, Outcome, Press, Secrecy, Source};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSWindow};
use std::cell::Cell;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The user's input source, or the one a test stands in.
pub(super) fn source_now() -> Source {
    SOURCE
        .with(Cell::get)
        .unwrap_or_else(crate::mac::ime::current_kind)
}

/// The focus may have moved: look up whether it is a password field, and
/// its caret, for an input method only, off the main thread. Until the
/// answer, keys go to the target as keys.
pub(super) fn inspect_for_input_method(forwarder: &Forwarder, display: u32) {
    if source_now() == Source::InputMethod {
        forwarder.inspect(cg::display_bounds(display), true);
    }
}

pub(super) fn next_generation() -> u64 {
    GENERATION.with(|g| {
        g.set(g.get() + 1);
        g.get()
    })
}

/// The input method marked `text`, or None: it cancelled. A composition
/// that starts belongs to the current generation.
pub(crate) fn set_marked(text: Option<&str>) {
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

pub(crate) fn marked() -> Option<String> {
    MARKED.with(|m| m.borrow().as_ref().map(|(t, _)| t.clone()))
}

/// The input method made a call the Viewer can't follow, such as
/// replacing text already sent.
pub(crate) fn ignored() {
    CALLS.with(|c| {
        if let Some(calls) = c.borrow_mut().as_mut() {
            calls.push(Call::Ignored);
        }
    });
}

/// End the input method's composition without committing it: the
/// Takeover ended, the display changed or ended, or the sheet came up.
/// The input context discards its marked text too, and text from it that
/// comes after is dropped.
/// Keys held for a lookup go with it.
pub(crate) fn drop_composition() {
    drop_marked();
    clear_held();
}

/// The composition alone, uncommitted: a new generation.
fn drop_marked() {
    next_generation();
    COMPOSED_KEYS.with(|k| k.borrow_mut().clear());
    let had = MARKED.with(|m| m.borrow_mut().take()).is_some();
    if had {
        tracing::debug!("viewer: composition dropped");
        discard_in_input_context();
    }
}

/// Held key events stay current across a new generation that drops no
/// keys: a Takeover's start, or a composition dropped for a password field.
pub(super) fn retag_held(generation: u64) {
    STATE.with(|s| {
        if let Ok(mut s) = s.try_borrow_mut() {
            for held in &mut s.held {
                held.generation = generation;
            }
        }
    });
}

/// Hold `event` for the lookup, behind any held before it.
pub(super) fn hold(s: &mut State, event: &NSEvent) {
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
        wait_ended(wait);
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
pub(crate) fn held_ms() -> Vec<f64> {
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
            tracing::debug!(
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
pub(crate) fn lookup_answered() {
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
pub(super) fn flush_before_click(event: &NSEvent, mtm: MainThreadMarker) {
    let held = STATE.with(|s| {
        let Ok(s) = s.try_borrow() else {
            return false;
        };
        let ours = event
            .window(mtm)
            .is_some_and(|w| &raw const *w as usize == s.window);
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
pub(crate) fn commit_composition() {
    if let Some(text) = take_for_commit() {
        send_text(&text);
    }
}

/// The marked text of the current generation, to commit: the composition
/// ends, and the input context is told to drop its copy. Anything it then
/// commits belongs to no composition, and is dropped.
pub(super) fn take_for_commit() -> Option<String> {
    let (text, started) = MARKED.with(|m| m.borrow_mut().take())?;
    COMPOSED_KEYS.with(|k| k.borrow_mut().clear());
    discard_in_input_context();
    if started != GENERATION.with(Cell::get) {
        tracing::warn!("viewer: a composition from an earlier Takeover dropped");
        return None;
    }
    tracing::debug!("viewer: composition committed by the Viewer");
    Some(text)
}

/// The input context's discardMarkedText, after the current event: the
/// input method may call back into the Viewer's view, inside GPUI.
fn discard_in_input_context() {
    native::main_async(|| {
        let window = STATE.with(|s| s.try_borrow().map(|s| s.window).unwrap_or(0));
        let Some(window) = window_at(window) else {
            return;
        };
        if let Some(context) = input_context(window) {
            // SAFETY: `context` is the live NSTextInputContext of the Viewer's view; `discardMarkedText` takes no arguments and returns nothing.
            let _: () = unsafe { objc2::msg_send![context, discardMarkedText] };
        }
    });
}

/// How many focus lookups the shown display's Viewer asked for, for tests.
pub(crate) fn inspections() -> Option<u64> {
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
pub(crate) fn secure() -> bool {
    secrecy() == Secrecy::Secure
}

/// Whether the shown target's focus is a password field, or unknown since
/// it may have moved.
pub(crate) fn secrecy() -> Secrecy {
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
    match (crate::mac::ime::secure_input(), forwarder.secrecy()) {
        (true, Secrecy::Unknown) => Secrecy::Unknown,
        (true, _) => Secrecy::Secure,
        (false, secrecy) => secrecy,
    }
}

/// What keys go by: as looked up, except that while the input method
/// composes, an unknown focus is open. The composition already shows the
/// focus is no password field, and a lookup that finds one drops it; a key
/// that waited, or went as the key, would land among its letters.
pub(super) fn routing_secrecy(forwarder: &Forwarder) -> Secrecy {
    match secrecy_for(forwarder) {
        Secrecy::Unknown
            if MARKED.with(|m| m.borrow().is_some()) && !crate::mac::ime::secure_input() =>
        {
            Secrecy::Open
        }
        secrecy => secrecy,
    }
}

/// A lookup found a password field focused in a target: a composition in
/// the Viewer is dropped, never committed, so none of it reaches the field
/// as text, and the keys that made it go to the field as keys.
pub(crate) fn secure_found() {
    if marked().is_none() || !secure() {
        return;
    }
    let keys = COMPOSED_KEYS.with(|k| std::mem::take(&mut *k.borrow_mut()));
    SECURE_FOUND.with(|c| c.set(c.get() + 1));
    tracing::warn!(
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
pub(crate) fn commit(text: &str) {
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
        tracing::warn!("viewer: input method text dropped, it belongs to no current composition");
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
        Ok(s) if !s.blocked => Ok(s
            .display
            .clone()
            .map(|d| (d, s.gesture.lock().held().is_some()))),
        Ok(_) => Ok(None),
        Err(_) => Err(()),
    });
    match shown {
        Ok(Some(((display, forwarder), held))) => {
            super::send_input(&forwarder, display, true, held);
            crate::mac::catch::agent_acted(display);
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
        Ok(None) => tracing::debug!("viewer: composed text dropped, no display to send it to"),
        // Inside the event handler, which holds the state: after it.
        Err(()) => {
            let text = text.to_string();
            native::main_async(move || send_text(&text));
        }
    }
}

/// A key through the input context, and what the target gets for it.
pub(super) fn through_input_method(key: &Through) {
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
                // SAFETY: `context` is the live NSTextInputContext of the Viewer's view;
                // `handleEvent:` takes an `NSEvent` (retained by `key`) and returns BOOL.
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

pub(super) fn press_of(event: &NSEvent) -> Press {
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
            // SAFETY: `original` is the address of the view's own `doCommandBySelector:` implementation, which
            // `watch_commands` stored from `set_implementation`, so it has the `Command` signature.
            let original: Command = unsafe { std::mem::transmute::<usize, Command>(*original) };
            // SAFETY: AppKit called `noted` with the receiver, selector and argument of that very message, and `original` is its implementation.
            unsafe { original(this, cmd, selector) };
        }
    }
    ORIGINAL.get_or_init(|| {
        let view = window.firstResponder()?;
        let method = view
            .class()
            .instance_method(objc2::sel!(doCommandBySelector:))?;
        // SAFETY: `Imp` is the untyped form of an implementation pointer; `noted` has the `(id, SEL, SEL)` signature `doCommandBySelector:` expects.
        let ours: Imp = unsafe { std::mem::transmute::<Command, Imp>(noted) };
        // SAFETY: the replacement has the method's signature (see above), and the old implementation is kept in `ORIGINAL` and called through.
        let original = unsafe { method.set_implementation(ours) };
        Some(original as usize)
    });
}

/// Tests: what the input method does, through the view's own
/// `NSTextInputClient` methods.
fn run_script(window: &NSWindow, script: Script, characters: &str) {
    let result = match script {
        Script::Mark(text) => text_input(window, &text, false),
        Script::Insert(text) => text_input(window, &text, true),
        Script::Pass => text_input(window, characters, true),
        Script::InsertCommand(text) => text_input(window, &text, true).map(|()| {
            let view = window.firstResponder();
            if let Some(view) = view {
                // SAFETY: `view` is the Viewer window's live first responder, retained for this call.
                // `doCommandBySelector:` is NSResponder's NSTextInputClient method taking one SEL and returning void.
                unsafe {
                    let () =
                        objc2::msg_send![&*view, doCommandBySelector: objc2::sel!(insertNewline:)];
                }
            }
        }),
        Script::Nothing => Ok(()),
    };
    if let Err(e) = result {
        tracing::warn!("viewer: test input method failed: {e}");
    }
}

/// The target's caret in the Viewer's window, in points from its top-left
/// corner, as x, y, width, height: where the input method shows its
/// candidates. The point last clicked when the target doesn't say.
pub(crate) fn caret_in_window() -> Option<[f64; 4]> {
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
pub(super) fn caret_on_image(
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

/// Hand `event` to the input context of the Viewer's view, as AppKit's
/// own text views do with modifier changes.
pub(super) fn input_method_sees(window: &NSWindow, event: &NSEvent) {
    if let Some(context) = input_context(window) {
        // SAFETY: `context` is the live NSTextInputContext of the Viewer's view; `handleEvent:` takes an `NSEvent` and returns BOOL.
        let _: bool = unsafe { objc2::msg_send![context, handleEvent: event] };
    }
}

/// Whether the Viewer's input context is AppKit's current one, for tests:
/// the input method composes only through the current context.
pub(crate) fn input_context_current() -> bool {
    let window = STATE.with(|s| s.try_borrow().map(|s| s.window).unwrap_or(0));
    let Some(window) = window_at(window) else {
        return false;
    };
    let Some(ours) = input_context(window) else {
        return false;
    };
    // SAFETY: `currentInputContext` is a class method taking no arguments and returning an NSTextInputContext or nil.
    let current: *mut objc2::runtime::AnyObject =
        unsafe { objc2::msg_send![objc2::class!(NSTextInputContext), currentInputContext] };
    std::ptr::eq(current.cast_const(), ours)
}

/// The input context of the Viewer's view, GPUI's.
fn input_context(window: &NSWindow) -> Option<&objc2::runtime::AnyObject> {
    let view = window.firstResponder()?;
    if !objc2_foundation::NSObjectProtocol::respondsToSelector(&*view, objc2::sel!(inputContext)) {
        return None;
    }
    // SAFETY: `inputContext` takes no arguments and returns an NSTextInputContext or nil, on any NSView-like responder; a responder without it is not a view.
    let context: *mut objc2::runtime::AnyObject = unsafe { objc2::msg_send![&*view, inputContext] };
    // SAFETY: `context` is nil or an input context the view owns, valid while `window` (and so the view) is, which the returned lifetime ties to.
    unsafe { context.as_ref() }
}
