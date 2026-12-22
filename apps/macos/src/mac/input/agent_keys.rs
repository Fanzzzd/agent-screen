use super::forwarder::Forwarder;
use super::stamping::post_now;
use super::worker::Worker;
use super::{PopupTyped, Refused, Sent, flags, is_front, on_agent_display, typed_text};
use crate::keychord::KeyChord;
use crate::mac::{app_turn, cg};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::app_turn::What;
use objc2_core_graphics::{CGEvent, CGEventFlags};
use std::thread;
use std::time::{Duration, Instant};

/// After a key, give the app a moment to take it and to run what a new
/// choice triggers, such as a change handler that focuses another field,
/// so the focus check before the next key sees it: until the pop-up shows
/// another item, at most `KEY_SETTLE`, then a little longer, never past
/// `until`, which leaves time for that check before the next key is due
/// (`type_ahead::Pacer`). `before` is what the pop-up showed just before
/// the key.
fn settle_key(element: &crate::mac::ax::Sendable, before: Option<&str>, until: Instant) {
    let shows_by = until.min(Instant::now() + KEY_SETTLE);
    loop {
        let left = shows_by.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        thread::sleep(Duration::from_millis(15).min(left));
        if crate::mac::ax::string_attribute(element.get(), "AXValue").as_deref() != before {
            let left = until.saturating_duration_since(Instant::now());
            thread::sleep(Duration::from_millis(80).min(left));
            return;
        }
    }
}

/// How long `settle_key` waits for the pop-up to show a new item.
const KEY_SETTLE: Duration = Duration::from_millis(90);

/// Wait out a type-ahead search an earlier title may have started, or
/// until the user takes over. False on a Takeover.
pub(super) fn wait_typeahead(stopped: &std::sync::atomic::AtomicBool) -> bool {
    let until = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < until {
        if stopped.load(std::sync::atomic::Ordering::Relaxed) {
            return false;
        }
        thread::sleep(
            Duration::from_millis(10).min(until.saturating_duration_since(Instant::now())),
        );
    }
    !stopped.load(std::sync::atomic::Ordering::Relaxed)
}

fn ready_popup_button(
    w: &mut Worker,
    target: WindowTarget,
    element: &crate::mac::ax::Sendable,
    within: Rect,
    stopped: &std::sync::atomic::AtomicBool,
) -> Result<(i32, i32, Instant), PopupTyped> {
    let is_stopped = || stopped.load(std::sync::atomic::Ordering::Relaxed);
    let placed = || cg::window_bounds(target.window_id).is_some_and(|b| within.contains(b.mid()));
    if !placed() {
        return Err(PopupTyped::Gone);
    }
    let turn = app_turn::take_while(target.pid, What::Keys, || !is_stopped());
    if is_stopped() {
        return Err(PopupTyped::Stopped(0));
    }
    if !turn {
        return Err(PopupTyped::Busy);
    }
    // Keys typed while an earlier search goes on add to it.
    if !wait_typeahead(stopped) {
        return Err(PopupTyped::Stopped(0));
    }
    if !placed() {
        return Err(PopupTyped::Gone);
    }
    w.refused = None;
    w.focus_waking_checked(target, target, false, &is_stopped);
    if is_stopped() {
        return Err(PopupTyped::Stopped(0));
    }
    if !w.keys_reach_checked(target, target, &is_stopped) {
        return Err(if is_stopped() {
            PopupTyped::Stopped(0)
        } else {
            PopupTyped::Refused
        });
    }
    if !crate::mac::ax::is_window_or_sheet_focused(target) && !is_front(target.pid) {
        if is_stopped() {
            return Err(PopupTyped::Stopped(0));
        }
        let _ = crate::mac::ax::make_main_if(target, || !is_stopped());
        w.send_focus_checked(target, &is_stopped);
    }
    if is_stopped() {
        return Err(PopupTyped::Stopped(0));
    }
    // The keys go to the app's focused element, which must be the
    // button: read it back. An `ExtensionKit` `.appex` button may report
    // its own service pid while hosted inside `target.pid` (#205).
    let element_pid = crate::mac::ax::pid_of(element.get()).unwrap_or(target.pid);
    let key_pid = if element_pid != target.pid && cg::is_remote_view_service(element_pid) {
        element_pid
    } else {
        target.pid
    };
    let focused_button = || button_focused(target, element, element_pid);
    match crate::mac::ax::set_attribute_result_if(
        element.get(),
        "AXFocused",
        objc2_core_foundation::CFBoolean::new(true),
        || !is_stopped(),
    ) {
        None if is_stopped() => return Err(PopupTyped::Stopped(0)),
        Some(crate::mac::ax::Action::Done) => {}
        _ => return Err(PopupTyped::Unfocused),
    }
    // Chromium moves focus a moment after it answers: look for up
    // to 300 ms, and send nothing if it never arrives.
    let asked = Instant::now();
    while !focused_button() {
        if is_stopped() {
            return Err(PopupTyped::Stopped(0));
        }
        if asked.elapsed() >= Duration::from_millis(300) {
            return Err(PopupTyped::Unfocused);
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok((key_pid, element_pid, asked))
}

fn button_focused(
    target: WindowTarget,
    element: &crate::mac::ax::Sendable,
    element_pid: i32,
) -> bool {
    crate::mac::ax::is_focused_element(target.pid, element.get())
        || (element_pid != target.pid
            && crate::mac::ax::is_focused_element(element_pid, element.get()))
}

impl Forwarder {
    /// Type text as Unicode, independent of the keyboard layout. One
    /// character per event: many apps read only the first character of a
    /// key event, so batching drops text. Newlines and tabs are the Return
    /// and Tab keys, so they submit and move between fields. The events
    /// carry no modifiers, whatever the user holds down meanwhile. False
    /// when no window on the display can take the text.
    pub(crate) async fn type_text(&self, text: String, within: Rect) -> Sent {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            let is_stopped = || stopped.load(std::sync::atomic::Ordering::Relaxed);
            let Some(()) = w.focus_something_waking_checked(within, true, &is_stopped) else {
                return Sent::Nowhere;
            };
            if is_stopped() {
                return Sent::Nowhere;
            }
            let Some(target) = w.focused.target() else {
                return Sent::Nowhere;
            };
            let host = w.focused.host().unwrap_or(target);
            let app_is_front =
                || is_front(target.pid) || (host.pid != target.pid && is_front(host.pid));
            // Stop before the next key if a background app comes to the front,
            // or if a frontmost app switches away from this Agent Display (#696).
            let front_at_start = app_is_front();
            let text = typed_text(&text);
            // Right after another call, the first key waits, so a page
            // that drops keys coming too fast gets it (#369). Before the
            // field is read, so a cmd+a or Delete just sent has applied.
            if let Some(at) = w.last_key {
                let since = crate::num::elapsed_ms(at);
                let wait = agent_screen_model::typing::first_key_wait(since);
                if wait > 0 {
                    thread::sleep(Duration::from_millis(wait));
                }
            }
            // A field that says what it holds is read back after, unless
            // Return or Tab moves on from it.
            let field = (!text.contains(['\n', '\r', '\t']))
                .then(|| crate::mac::ax::focused_text(target))
                .flatten()
                .and_then(|f| {
                    let before = crate::mac::ax::string_attribute(&f, "AXValue")?;
                    Some((f, before))
                });
            for (typed, character) in text.chars().enumerate() {
                if is_stopped() {
                    return Sent::Typed(typed);
                }
                if !agent_screen_model::key_window::stream_key_allowed(
                    front_at_start,
                    app_is_front(),
                    || w.keys_still_reach_now(target, host, &is_stopped),
                ) {
                    return if is_stopped() {
                        Sent::Typed(typed)
                    } else if typed == 0 && front_at_start {
                        Sent::Nowhere
                    } else {
                        Sent::Fronted(typed)
                    };
                }
                w.character(target, character);
                thread::sleep(Duration::from_millis(4));
            }
            // A page can drop keys that come faster than its script runs
            // (#50): the text is in the field, or the call says it isn't.
            // A busy page is still taking keys in while its text grows, and
            // Chromium's accessibility shows nothing new until the page's
            // script is idle: judge once the text has changed and then held
            // still for 1.5 s, within 5 s.
            // A field that never changes, as a word typed over the same
            // word, is given up on sooner. A Takeover ends the wait.
            if let Some((field, before)) = field {
                let started = Instant::now();
                let outcome = wait_readback_with(
                    &text,
                    &before,
                    || stopped.load(std::sync::atomic::Ordering::Relaxed),
                    || started.elapsed(),
                    |budget| {
                        crate::mac::ax::try_string_attribute_with_timeout(&field, "AXValue", budget)
                    },
                    thread::sleep,
                );
                match outcome {
                    ReadbackOutcome::Landed => {
                        // The page may take the key a while after it went out:
                        // spacing counts from when the field showed it.
                        w.last_key = Some(Instant::now());
                        return Sent::All;
                    }
                    ReadbackOutcome::Unconfirmed => return Sent::All,
                    ReadbackOutcome::Dropped(shown) => return Sent::Dropped(shown),
                    ReadbackOutcome::Unverified => return Sent::Unverified,
                    ReadbackOutcome::Stopped => return Sent::Typed(text.chars().count()),
                }
            }
            Sent::All
        })
        .await
        .unwrap_or(Sent::Nowhere)
    }

    /// Type `keys` into a closed pop-up button, as type-ahead, with keys
    /// posted to the button's process only. No menu opens, so nothing takes
    /// the user's keyboard (ADR 0001): the keys never hold a space, and no
    /// click wakes the window. The first key goes out only once the button
    /// is its app's focused element. Each key goes out only while the
    /// button's window is on this display and is its app's key window, the
    /// app hasn't come to the front, no Takeover started, and the last key
    /// went out less than `type_ahead::KEY_GAP` before.
    ///
    /// A user who clicks their own window of the same app between the check
    /// and the key could still get that one key: the check is an AX call,
    /// the key a post, and nothing makes them one step.
    pub(crate) async fn choose_closed_popup(
        &self,
        target: WindowTarget,
        element: crate::mac::ax::Sendable,
        keys: String,
        within: Rect,
    ) -> PopupTyped {
        if keys.contains(char::is_whitespace) || keys.is_empty() {
            return PopupTyped::Spaced;
        }
        let stopped = self.stopped.clone();
        self.run(move |w| {
            let is_stopped = || stopped.load(std::sync::atomic::Ordering::Relaxed);
            let placed =
                || cg::window_bounds(target.window_id).is_some_and(|b| within.contains(b.mid()));
            let (key_pid, element_pid, asked) =
                match ready_popup_button(w, target, &element, within, &stopped) {
                    Ok(ready) => ready,
                    Err(typed) => return typed,
                };
            let focused_button = || button_focused(target, &element, element_pid);
            let front_at_start = is_front(target.pid);
            // The pacing reads one clock, from the button's focus check on.
            let mut pacer = agent_screen_model::type_ahead::Pacer::new();
            let clock = |at: Instant| at.saturating_duration_since(asked);
            let mut checked_from = Instant::now();
            let mut shown = None;
            for (typed, character) in keys.chars().enumerate() {
                if typed > 0 {
                    let until = asked + pacer.settle_until(clock(Instant::now()));
                    settle_key(&element, shown.as_deref(), until);
                    checked_from = Instant::now();
                }
                if is_stopped() {
                    return PopupTyped::Stopped(typed);
                }
                shown = crate::mac::ax::string_attribute(element.get(), "AXValue");
                let mut units = [0u16; 2];
                let units = character.encode_utf16(&mut units);
                let events: Vec<_> = [true, false]
                    .into_iter()
                    .filter_map(|down| {
                        let event = CGEvent::new_keyboard_event(w.source.as_deref(), 0, down)?;
                        CGEvent::set_flags(Some(&event), CGEventFlags::empty());
                        // SAFETY: `units` is a live buffer of exactly `units.len()` UTF-16 code units, which
                        // CoreGraphics copies into the event before returning.
                        unsafe {
                            CGEvent::keyboard_set_unicode_string(
                                Some(&event),
                                units.len() as _,
                                units.as_ptr(),
                            );
                        };
                        Some(event)
                    })
                    .collect();
                // The key goes to another process, as a pop-up's own:
                // take its turn too, before the gap is measured.
                let turn = app_turn::take_while(key_pid, What::Keys, || !is_stopped());
                if is_stopped() {
                    return PopupTyped::Stopped(typed);
                }
                if !turn {
                    return PopupTyped::Busy;
                }
                // The app sends every key to its key window and focused
                // element: another one now would get the rest, as a window
                // the user clicked, or a field the page's change handler or
                // the pop-up's action focused. A Take Back moves the window
                // off the display. Checked once per key, with the turn held
                // just before the key, so nothing comes between the check
                // and the key; a second check would push the key past
                // type_ahead::KEY_GAP.
                let reaches_button = (front_at_start || !is_front(target.pid))
                    && placed()
                    && (crate::mac::ax::is_window_or_sheet_focused(target)
                        || (key_pid != target.pid
                            && crate::mac::ax::focused_window_id(target.pid).is_none()))
                    && focused_button();
                if !reaches_button {
                    return PopupTyped::Interrupted(typed);
                }
                let now = clock(Instant::now());
                pacer.checked(clock(checked_from), now);
                if pacer.too_late(now) {
                    tracing::info!(
                        "input: pop-up key {typed} of {} would go out {:?} after the last, past {:?}; the slowest check took {:?}",
                        keys.chars().count(),
                        pacer.gap(now).unwrap_or_default(),
                        agent_screen_model::type_ahead::KEY_GAP,
                        pacer.slowest_check(),
                    );
                    return PopupTyped::Slow(typed);
                }
                // The key's event time, which the app's search measures, is
                // stamped as it goes out.
                pacer.sent(clock(Instant::now()));
                for event in &events {
                    post_now(event, key_pid, true);
                }
                thread::sleep(Duration::from_millis(4));
            }
            PopupTyped::Typed
        })
        .await
        .unwrap_or(PopupTyped::Gone)
    }

    /// Note the app's key window, if it is the user's, to hand key focus
    /// back to once the agent is done: before an action that makes one of
    /// the agent's windows key, such as asking a running app for a new one.
    pub(crate) async fn remember_user_window(&self, pid: i32) {
        self.run(move |w| {
            let focused = crate::mac::ax::focused_window_id(pid);
            let agents = focused.is_some_and(on_agent_display);
            if let Some(id) =
                agent_screen_model::shared_app::user_window_to_remember(focused, agents)
            {
                tracing::debug!(
                    "input: pid {pid}'s user window {id} has focus; handing it back after"
                );
                w.remember(WindowTarget { pid, window_id: id });
            } else {
                tracing::debug!(
                    "input: pid {pid}'s focused window {focused:?} isn't the user's; nothing to hand back"
                );
            }
        })
        .await;
    }

    /// Note `window` as the user's, to hand key focus back to at the next
    /// [`Self::keys_done`]: the agent's keys meanwhile used up an earlier
    /// note of it.
    pub(crate) async fn remember_window(&self, window: WindowTarget) {
        self.run(move |w| w.remember(window)).await;
    }

    /// Send keys to `target` from now on, as a click on it would.
    /// Make the first window of an app just started in the background
    /// take clicks: see `Worker::wake`.
    /// Spend the click a new window drops, without waiting for it: finding
    /// an empty spot asks the app, which takes a while just after it
    /// starts. Input sent after it on this display waits its turn.
    pub(crate) fn wake(&self, target: WindowTarget, bounds: Rect) {
        let stopped = self.stopped.clone();
        self.send(move |w| {
            let is_stopped = || stopped.load(std::sync::atomic::Ordering::Relaxed);
            if is_stopped() {
                return;
            }
            if app_turn::take_while(target.pid, What::Pointer, || !is_stopped()) && !is_stopped() {
                w.wake_checked(target, target, bounds, &is_stopped);
            }
        });
    }

    /// Like `wake`, waiting for it and also checking `extra_stop()` before and
    /// after `app_turn::take` and inside `wake_checked` so a keyboard Stop,
    /// mode change, or armed-hold expiry while queued cancels the wake click.
    pub(crate) async fn wake_now_if(
        &self,
        target: WindowTarget,
        bounds: Rect,
        extra_stop: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    ) {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            let is_stopped = || stopped.load(std::sync::atomic::Ordering::Relaxed) || extra_stop();
            if is_stopped() {
                return;
            }
            // Keep the caller's extra check outside the App Turn lock.
            if app_turn::take_while(target.pid, What::Pointer, || {
                !stopped.load(std::sync::atomic::Ordering::Relaxed)
            }) && !is_stopped()
            {
                w.wake_checked(target, target, bounds, &is_stopped);
            }
        })
        .await;
    }

    pub(crate) async fn focus(&self, target: WindowTarget) {
        self.focus_if(target, || true).await;
    }

    /// Like `focus`, also checking `still_valid()` before and after
    /// `app_turn::take` and inside `focus_waking_checked` so a Take Back,
    /// Hand Over, or onward transfer while queued cancels focus/wake (#413).
    pub(crate) async fn focus_if(
        &self,
        target: WindowTarget,
        still_valid: impl Fn() -> bool + Send + Sync + 'static,
    ) {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            let is_stopped =
                || stopped.load(std::sync::atomic::Ordering::Relaxed) || !still_valid();
            if is_stopped() {
                return;
            }
            if app_turn::take_while(target.pid, What::Pointer, || {
                !stopped.load(std::sync::atomic::Ordering::Relaxed)
            }) && !is_stopped()
            {
                w.focus_waking_checked(target, target, true, &is_stopped);
            }
        })
        .await;
    }

    /// Press a key chord and keep it down, for apps that act on held keys.
    /// The caller waits off the worker, so other input on the display isn't
    /// held up. The window it went to, or None when nothing can take keys.
    pub(crate) async fn chord(
        &self,
        chord: KeyChord,
        down: bool,
        within: Rect,
    ) -> Option<WindowTarget> {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            // A takeover since the agent asked: no key goes down. The caller
            // reads `agent_stopped`.
            let is_stopped = || down && stopped.load(std::sync::atomic::Ordering::Relaxed);
            if is_stopped() {
                return None;
            }
            w.focus_something_waking_checked(within, true, &is_stopped)?;
            if is_stopped() {
                return None;
            }
            let target = w.focused.target()?;
            w.key(chord.code, down, flags(chord.modifiers), true);
            Some(target)
        })
        .await
        .flatten()
    }

    /// Release a held chord in the window it was pressed in, even if keys
    /// go elsewhere now or it left the display.
    pub(crate) async fn release_chord(&self, chord: KeyChord, target: WindowTarget) {
        self.run(move |w| w.key_to(target, chord.code, false, flags(chord.modifiers), true))
            .await;
    }

    /// The user left the Viewer: hand focus back to their window in a
    /// shared app, if keys typed there took it.
    pub(crate) fn hand_back(&self) {
        let stopped = self.stopped.clone();
        self.send(move |w| w.restore_focus(&stopped));
    }

    /// Done with keys for now: hand focus back to the user's window in a
    /// shared app, if the agent's keys took it.
    pub(crate) async fn keys_done(&self) {
        let stopped = self.stopped.clone();
        self.run(move |w| w.restore_focus(&stopped)).await;
    }

    /// Mark the keyboard target lost (`Lost(Left)`) if it is `target`, as when
    /// the user takes that window back.
    pub(crate) async fn forget_target(&self, target: WindowTarget) {
        self.run(move |w| {
            w.focused.forget_target(target);
        })
        .await;
    }

    pub(crate) async fn take_lost(&self) -> Option<agent_screen_model::key_window::Lost> {
        self.run(|w| w.lost.take()).await.flatten()
    }

    /// Why the last keys found nowhere to go, if the app's focused window
    /// was off the Agent Displays; cleared by reading it.
    pub(crate) async fn take_refused(&self) -> Option<Refused> {
        self.run(|w| w.refused.take()).await.flatten()
    }

    /// The app keys on the display would go to, without focusing or
    /// sending anything.
    pub(crate) async fn keys_app(&self, within: Rect) -> Option<i32> {
        self.run(move |w| w.peek_for_keys(within).map(|h| h.host.pid))
            .await
            .flatten()
    }

    /// The `(target, host)` pair keys would go to now, if any (`target` receives
    /// key events; `host` owns frontmost state and window focus, #696).
    pub(crate) async fn keys_focus(&self, within: Rect) -> Option<(WindowTarget, WindowTarget)> {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            let is_stopped = || stopped.load(std::sync::atomic::Ordering::Relaxed);
            if is_stopped() {
                return None;
            }
            // No wake: its click would count as the user's input and stop
            // the borrow, which brings the app to the front itself.
            w.focus_something_waking_checked(within, false, &is_stopped)?;
            if is_stopped() {
                return None;
            }
            let target = w.focused.target()?;
            Some((target, w.focused.host().unwrap_or(target)))
        })
        .await
        .flatten()
    }

    /// The window keys would go to now, if any.
    pub(crate) async fn keys_target(&self, within: Rect) -> Option<WindowTarget> {
        self.keys_focus(within).await.map(|(target, _)| target)
    }

    /// How many times the chord went out, or None when no window on the
    /// display can take the keys. Fewer than `count` when the target's app
    /// came to the front meanwhile, where its focused window may be the
    /// user's (#110).
    pub(crate) async fn press(&self, chord: KeyChord, count: i64, within: Rect) -> Option<i64> {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            let is_stopped = || stopped.load(std::sync::atomic::Ordering::Relaxed);
            w.focus_something_waking_checked(within, true, &is_stopped)?;
            if is_stopped() {
                return None;
            }
            let target = w.focused.target()?;
            let host = w.focused.host().unwrap_or(target);
            let app_is_front =
                || is_front(target.pid) || (host.pid != target.pid && is_front(host.pid));
            let front_at_start = app_is_front();
            for pressed in 0..count.max(1) {
                // A takeover stops the presses still to go, the first
                // included (#287). The caller reads `agent_stopped`.
                if is_stopped() {
                    return Some(pressed);
                }
                if !agent_screen_model::key_window::stream_key_allowed(
                    front_at_start,
                    app_is_front(),
                    || w.keys_still_reach_now(target, host, &is_stopped),
                ) {
                    return if is_stopped() {
                        Some(pressed)
                    } else {
                        (pressed > 0 || !front_at_start).then_some(pressed)
                    };
                }
                w.key(chord.code, true, flags(chord.modifiers), true);
                thread::sleep(Duration::from_millis(20));
                w.key(chord.code, false, flags(chord.modifiers), true);
            }
            Some(count.max(1))
        })
        .await
        .flatten()
    }
}

const READBACK_DEADLINE: Duration = Duration::from_secs(5);
const READBACK_SLICE: Duration = Duration::from_millis(100);

#[derive(Debug, PartialEq, Eq)]
enum ReadbackOutcome {
    Landed,
    Unconfirmed,
    Dropped(String),
    Unverified,
    Stopped,
}

fn wait_readback_with(
    text: &str,
    before: &str,
    mut stopped: impl FnMut() -> bool,
    mut elapsed: impl FnMut() -> Duration,
    mut read_with_budget: impl FnMut(Duration) -> crate::mac::ax::StringRead,
    mut sleep: impl FnMut(Duration),
) -> ReadbackOutcome {
    use crate::mac::ax::{MIN_READ_TIMEOUT, StringRead};
    use agent_screen_model::typing::{READ_EVERY_MS, Readback, readback};

    let deadline = elapsed() + READBACK_DEADLINE;
    let step = Duration::from_millis(READ_EVERY_MS);
    let mut shown = before.to_string();
    let mut still = 0;
    let mut last_unreadable = false;
    for _ in 0..200 {
        if stopped() {
            return ReadbackOutcome::Stopped;
        }
        let Some(remaining) = deadline.checked_sub(elapsed()) else {
            break;
        };
        if remaining < MIN_READ_TIMEOUT {
            break;
        }
        let budget = remaining.min(READBACK_SLICE);
        let read = read_with_budget(budget);
        if stopped() {
            return ReadbackOutcome::Stopped;
        }
        match read {
            StringRead::Text(value) => {
                last_unreadable = false;
                still = if value == shown { still + 1 } else { 0 };
                shown = value;
                match readback(text, before, &shown, still) {
                    Readback::Landed => return ReadbackOutcome::Landed,
                    Readback::Unconfirmed => return ReadbackOutcome::Unconfirmed,
                    Readback::Dropped => return ReadbackOutcome::Dropped(shown),
                    Readback::Wait => {}
                }
            }
            StringRead::NoValue | StringRead::Unavailable => {
                last_unreadable = true;
                still = 0;
            }
        }
        let remaining = deadline.saturating_sub(elapsed());
        if remaining < MIN_READ_TIMEOUT {
            break;
        }
        sleep(step.min(remaining));
    }
    if stopped() {
        return ReadbackOutcome::Stopped;
    }
    if last_unreadable {
        ReadbackOutcome::Unverified
    } else {
        ReadbackOutcome::Unconfirmed
    }
}

#[cfg(test)]
mod readback_tests {
    use super::{READBACK_DEADLINE, READBACK_SLICE, ReadbackOutcome, wait_readback_with};
    use crate::mac::ax::{MIN_READ_TIMEOUT, StringRead};
    use std::cell::Cell;
    use std::time::Duration;

    #[test]
    fn persistent_unreadable_readback_caps_each_read_and_total_wait_within_deadline() {
        for (initial_skew, read_cost) in [
            (Duration::ZERO, Duration::from_secs(1)),
            (Duration::from_millis(37), Duration::from_secs(1)),
            (Duration::ZERO, Duration::from_millis(60)),
        ] {
            let clock = Cell::new(initial_skew);
            let max_budget = Cell::new(Duration::ZERO);
            let outcome = wait_readback_with(
                "abc",
                "old",
                || false,
                || clock.get(),
                |budget| {
                    assert!(budget >= MIN_READ_TIMEOUT);
                    assert!(budget <= READBACK_SLICE);
                    max_budget.set(max_budget.get().max(budget));
                    // Hung AX query blocks up to the per-element timeout `budget`.
                    clock.set(clock.get() + read_cost.min(budget));
                    StringRead::Unavailable
                },
                |dt| clock.set(clock.get() + dt),
            );
            assert_eq!(outcome, ReadbackOutcome::Unverified);
            let total = clock.get().saturating_sub(initial_skew);
            assert!(
                total <= READBACK_DEADLINE,
                "elapsed {total:?} exceeded {READBACK_DEADLINE:?}"
            );
            assert_eq!(max_budget.get(), READBACK_SLICE);
        }
    }

    #[test]
    fn transient_unreadable_readback_recovers_when_text_lands() {
        let clock = Cell::new(Duration::ZERO);
        let calls = Cell::new(0usize);
        let outcome = wait_readback_with(
            "abc",
            "old",
            || false,
            || clock.get(),
            |_| {
                let n = calls.get();
                calls.set(n + 1);
                if n < 2 {
                    StringRead::Unavailable
                } else {
                    StringRead::Text("oldabc".into())
                }
            },
            |dt| clock.set(clock.get() + dt),
        );
        assert_eq!(outcome, ReadbackOutcome::Landed);
        assert_eq!(calls.get(), 3);
    }

    #[test]
    fn takeover_during_unreadable_readback_returns_stopped() {
        let clock = Cell::new(Duration::ZERO);
        let stopped = Cell::new(false);
        let outcome = wait_readback_with(
            "abc",
            "old",
            || stopped.get(),
            || clock.get(),
            |_| {
                stopped.set(true);
                StringRead::Unavailable
            },
            |dt| clock.set(clock.get() + dt),
        );
        assert_eq!(outcome, ReadbackOutcome::Stopped);
    }
}
