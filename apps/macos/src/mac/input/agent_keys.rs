use super::focus::{KeyDelivery, KeyPrep, deliver_guarded_key_with};
use super::forwarder::Forwarder;
use super::readback::{ReadbackOutcome, wait_readback_with};
use super::stamping::{
    character_events, deliver, deliver_guarded, key_event, post_now, post_now_if,
    unicode_key_events,
};
use super::worker::Worker;
use super::{
    FrontState, PopupTyped, Refused, Sent, app_or_host_front_cached, app_or_host_front_live,
    app_or_host_front_state, flags, on_agent_display, typed_text,
};
use crate::keychord::KeyChord;
use crate::mac::{app_turn, cg};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::app_turn::What;
use agent_screen_model::key_window::PostGate;
use objc2_core_graphics::CGEvent;
use std::thread;
use std::time::{Duration, Instant};

fn popup_front_allowed(
    key_target: WindowTarget,
    target: WindowTarget,
    front_at_start: bool,
) -> bool {
    let front = app_or_host_front_state(key_target, target);
    front != FrontState::Unknown && (front_at_start || front.is_background())
}

fn deliver_agent_key(
    w: &mut Worker,
    target: WindowTarget,
    host: WindowTarget,
    gate: PostGate,
    stopped: &dyn Fn() -> bool,
    down: &CGEvent,
    after_down: impl FnOnce(&mut Worker),
) -> KeyDelivery {
    let fronted_cached = || app_or_host_front_cached(target, host);
    let front_live = || app_or_host_front_live(target, host);
    deliver_guarded_key_with(
        w,
        gate,
        stopped,
        &fronted_cached,
        &front_live,
        |worker| worker.keys_still_reach_now(target, host, gate, stopped),
        |wait_allowed, post_allowed| {
            deliver_guarded(down, target.pid, true, wait_allowed, post_allowed)
        },
        after_down,
    )
}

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
    let _ = w.focus_waking_checked(target, target, false, &is_stopped);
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
    if !crate::mac::ax::is_window_or_sheet_focused(target)
        && app_or_host_front_state(target, target).is_background()
    {
        if is_stopped() {
            return Err(PopupTyped::Stopped(0));
        }
        let _ = crate::mac::ax::make_main_if(target, || {
            !is_stopped() && app_or_host_front_state(target, target).is_background()
        });
        let _ = w.send_focus_checked(target, target, &is_stopped);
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
    pub(crate) async fn type_text(&self, text: String, within: Rect, gate: PostGate) -> Sent {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            let is_stopped = || stopped.load(std::sync::atomic::Ordering::Relaxed);
            match w.focus_something_waking_checked(within, true, Some(gate), &is_stopped) {
                KeyPrep::Ready => {}
                KeyPrep::Regate => return Sent::Fronted(0),
                KeyPrep::Unavailable => return Sent::Nowhere,
            }
            if is_stopped() {
                return Sent::Nowhere;
            }
            let Some(target) = w.focused.target() else {
                return Sent::Nowhere;
            };
            let host = w.focused.host().unwrap_or(target);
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
                let Some((down, up)) = character_events(w.source.as_deref(), character) else {
                    continue;
                };
                match deliver_agent_key(w, target, host, gate, &is_stopped, &down, |worker| {
                    let _ = deliver(&up, target.pid, true);
                    worker.last_key = Some(Instant::now());
                }) {
                    KeyDelivery::Sent => {}
                    KeyDelivery::Stopped => return Sent::Typed(typed),
                    KeyDelivery::Regate => return Sent::Fronted(typed),
                    KeyDelivery::Refused | KeyDelivery::Busy => {
                        return if typed == 0 {
                            Sent::Nowhere
                        } else {
                            Sent::Fronted(typed)
                        };
                    }
                }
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
            let key_target = WindowTarget {
                pid: key_pid,
                window_id: target.window_id,
            };
            let focused_button = || button_focused(target, &element, element_pid);
            let front_at_start = match app_or_host_front_state(key_target, target) {
                FrontState::Background => false,
                FrontState::Front => true,
                FrontState::Unknown => return PopupTyped::Interrupted(0),
            };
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
                let Some((down, up)) = unicode_key_events(w.source.as_deref(), character) else {
                    continue;
                };
                // The key goes to another process, as a pop-up's own:
                // take its turn too, before the gap is measured.
                let turn = app_turn::take_while(key_pid, What::Keys, || {
                    !is_stopped() && (front_at_start || !app_or_host_front_cached(key_target, target))
                });
                if is_stopped() {
                    return PopupTyped::Stopped(typed);
                }
                if !front_at_start && app_or_host_front_cached(key_target, target) {
                    return PopupTyped::Interrupted(typed);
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
                let reaches_button = popup_front_allowed(key_target, target, front_at_start)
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
                // stamped as it goes out. Re-check cancellation and live front
                // state after `prepare_post` right before posting key-down, and
                // pair key-up only when key-down is accepted.
                pacer.sent(clock(Instant::now()));
                if !post_now_if(&down, key_pid, true, || {
                    !is_stopped()
                        && popup_front_allowed(key_target, target, front_at_start)
                        && !is_stopped()
                }) {
                    return if is_stopped() {
                        PopupTyped::Stopped(typed)
                    } else {
                        PopupTyped::Interrupted(typed)
                    };
                }
                post_now(&up, key_pid, true);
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
                let _ = w.wake_checked(target, target, bounds, &is_stopped);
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
                let _ = w.wake_checked(target, target, bounds, &is_stopped);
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
                let _ = w.focus_waking_checked(target, target, true, &is_stopped);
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
        gate: PostGate,
    ) -> Option<WindowTarget> {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            // A takeover since the agent asked: no key goes down. The caller
            // reads `agent_stopped`.
            let is_stopped = || down && stopped.load(std::sync::atomic::Ordering::Relaxed);
            if is_stopped() {
                w.refused = None;
                w.lost = None;
                return None;
            }
            match w.focus_something_waking_checked(within, true, down.then_some(gate), &is_stopped)
            {
                KeyPrep::Ready => {}
                KeyPrep::Regate => {
                    w.refused = None;
                    w.lost = None;
                    return None;
                }
                KeyPrep::Unavailable => return None,
            }
            if is_stopped() {
                return None;
            }
            let target = w.focused.target()?;
            let host = w.focused.host().unwrap_or(target);
            if !down {
                w.key_to(target, chord.code, false, flags(chord.modifiers), true);
                return Some(target);
            }
            let event = key_event(
                w.source.as_deref(),
                chord.code,
                true,
                flags(chord.modifiers),
                true,
            )?;
            match deliver_agent_key(w, target, host, gate, &is_stopped, &event, |worker| {
                worker.last_key = Some(Instant::now());
            }) {
                KeyDelivery::Sent => Some(target),
                KeyDelivery::Stopped | KeyDelivery::Regate => {
                    w.refused = None;
                    w.lost = None;
                    None
                }
                KeyDelivery::Refused | KeyDelivery::Busy => None,
            }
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
            if w.focus_something_waking_checked(within, false, None, &is_stopped) != KeyPrep::Ready
            {
                return None;
            }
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
    pub(crate) async fn press(
        &self,
        chord: KeyChord,
        count: i64,
        within: Rect,
        gate: PostGate,
    ) -> Option<i64> {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            let is_stopped = || stopped.load(std::sync::atomic::Ordering::Relaxed);
            match w.focus_something_waking_checked(within, true, Some(gate), &is_stopped) {
                KeyPrep::Ready => {}
                KeyPrep::Regate => return Some(0),
                KeyPrep::Unavailable => return None,
            }
            if is_stopped() {
                return None;
            }
            let target = w.focused.target()?;
            let host = w.focused.host().unwrap_or(target);
            let mods = flags(chord.modifiers);
            for pressed in 0..count.max(1) {
                // A takeover stops the presses still to go, the first
                // included (#287). The caller reads `agent_stopped`.
                if is_stopped() {
                    return Some(pressed);
                }
                let Some(down) = key_event(w.source.as_deref(), chord.code, true, mods, true)
                else {
                    return Some(pressed);
                };
                let Some(up) = key_event(w.source.as_deref(), chord.code, false, mods, true) else {
                    return Some(pressed);
                };
                match deliver_agent_key(w, target, host, gate, &is_stopped, &down, |worker| {
                    worker.last_key = Some(Instant::now());
                    thread::sleep(Duration::from_millis(20));
                    let _ = deliver(&up, target.pid, true);
                    worker.last_key = Some(Instant::now());
                }) {
                    KeyDelivery::Sent => {}
                    KeyDelivery::Stopped | KeyDelivery::Regate => return Some(pressed),
                    KeyDelivery::Refused | KeyDelivery::Busy => {
                        return (pressed > 0).then_some(pressed);
                    }
                }
            }
            Some(count.max(1))
        })
        .await
        .flatten()
    }
}
