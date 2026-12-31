use super::focus::{
    KeyDelivery, KeyPrep, Stops, WakeKind, deliver_guarded_key_with, stream_keys_with,
};
use super::forwarder::Forwarder;
use super::hand_back::TakenBy;
use super::held_chord::HeldChord;
use super::readback::{ReadbackOutcome, wait_readback_with};
use super::routing::{focused_hit, hits};
use super::stamping::{character_events, deliver_guarded, key_event, post_now, space_flags};
use super::worker::Worker;
use super::{
    Refused, Sent, app_or_host_front_cached, app_or_host_front_live, flags, on_agent_display,
    typed_text,
};
use crate::keychord::KeyChord;
use crate::mac::app_turn;
use crate::mac::devtools::engine;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::app_turn::What;
use agent_screen_model::devtools::Engine;
use agent_screen_model::key_window::PostGate;
use objc2_core_graphics::CGEvent;
use std::thread;
use std::time::{Duration, Instant};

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

impl Forwarder {
    /// Type text as Unicode, independent of the keyboard layout. One
    /// character per event: many apps read only the first character of a
    /// key event, so batching drops text. Newlines and tabs are the Return
    /// and Tab keys, so they submit and move between fields. The events
    /// carry no modifiers, whatever the user holds down meanwhile, but for
    /// Option on some spaces in Chromium (`stamping::space_flags`). False
    /// when no window on the display can take the text.
    pub(crate) async fn type_text(&self, text: String, within: Rect, gate: PostGate) -> Sent {
        let stopped = self.stopped.clone();
        let taken_over = self.taken_over();
        self.run(move |w| {
            let is_stopped = || stopped.is_set();
            match w.focus_something_waking_checked(
                within,
                true,
                Some(gate),
                TakenBy::Agent,
                &is_stopped,
            ) {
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
            let navigates = |c| matches!(c, '\n' | '\r' | '\t');
            let stays = !text.contains(navigates);
            let spaced = text
                .split(navigates)
                .next()
                .is_some_and(|s| s.contains(' '));
            let focused = (stays || spaced)
                .then(|| crate::mac::ax::focused_text(target))
                .flatten();
            // Until Return or Tab, which may move to another field.
            let mut spaces_pair = spaced
                && focused
                    .as_ref()
                    .is_some_and(|f| !crate::mac::ax::may_be_web_terminal(f))
                && engine(target.pid) == Some(Engine::Chromium);
            let field = focused.filter(|_| stays).and_then(|f| {
                let before = crate::mac::ax::string_attribute(&f, "AXValue")?;
                Some((f, before))
            });
            let (typed, end) = stream_keys_with(
                w,
                &text,
                &is_stopped,
                |w, character| {
                    let (down, up) = character_events(w.source.as_deref(), character)?;
                    let space = character == ' ';
                    spaces_pair &= !navigates(character);
                    if space && spaces_pair {
                        let since = w.last_space.map(|at| at.elapsed());
                        CGEvent::set_flags(Some(&down), space_flags(since));
                    }
                    Some((down, up, space))
                },
                |w, _, (down, up, space)| {
                    let press =
                        deliver_agent_key(w, target, host, gate, &is_stopped, &down, |worker| {
                            // The press took the turn.
                            post_now(&up, target.pid, true);
                            worker.last_key = Some(Instant::now());
                            if space {
                                worker.last_space = worker.last_key;
                            }
                        });
                    if press == KeyDelivery::Sent {
                        thread::sleep(Duration::from_millis(4));
                    }
                    press
                },
            );
            match end {
                KeyDelivery::Sent => {}
                KeyDelivery::Stopped => return Sent::Typed(typed),
                KeyDelivery::Unbuilt => return Sent::Unbuilt(typed),
                KeyDelivery::Refused | KeyDelivery::Busy if typed == 0 => return Sent::Nowhere,
                KeyDelivery::Regate | KeyDelivery::Refused | KeyDelivery::Busy => {
                    return Sent::Fronted(typed);
                }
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
                    || taken_over.is_set(),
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
                w.remember(WindowTarget { pid, window_id: id }, TakenBy::Agent);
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
        self.run(move |w| w.remember(window, TakenBy::Agent)).await;
    }

    /// Make the first window of an app just started in the background
    /// take clicks: see `Worker::wake`.
    /// Spend the click a new window drops, without waiting for it: finding
    /// an empty spot asks the app, which takes a while just after it
    /// starts. Input sent after it on this display waits its turn.
    pub(crate) fn wake(&self, target: WindowTarget, bounds: Rect) {
        let stopped = self.stopped.clone();
        self.send(move |w| {
            let is_stopped = || stopped.is_set();
            if is_stopped() {
                return;
            }
            if app_turn::take_while(target.pid, What::Pointer, || !is_stopped()) && !is_stopped() {
                let _ = w.wake_checked(target, target, bounds, Stops::flag(&is_stopped));
            }
        });
    }

    /// Like `wake`, waiting for it and also checking `extra_stop()` before and
    /// after `app_turn::take` and inside `wake_checked` so a keyboard Stop,
    /// mode change, or armed-hold expiry while queued cancels the wake click.
    /// For a Keyboard Borrow, which has brought the app to the front.
    pub(crate) async fn wake_now_if(
        &self,
        target: WindowTarget,
        bounds: Rect,
        extra_stop: std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    ) {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            // `extra_stop` asks WindowServer, so it stays out of every wait
            // for an App Turn, the wake click's own included.
            let flagged = || stopped.is_set();
            let is_stopped = || flagged() || extra_stop();
            if is_stopped() {
                return;
            }
            if app_turn::take_while(target.pid, What::Pointer, || !flagged()) && !is_stopped() {
                let stops = Stops {
                    flagged: &flagged,
                    full: &is_stopped,
                };
                let _ = w.wake_strip_checked(target, target, bounds, WakeKind::Borrowed, stops);
            }
        })
        .await;
    }

    /// Send the next keys to `target`. The keys wake it themselves: a wake
    /// is a click, which orders the window above the user's.
    pub(crate) async fn aim(&self, target: WindowTarget) {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            if !stopped.is_set() {
                w.select_target(target, target);
                w.known = None;
            }
        })
        .await;
    }

    /// Send the next keys to `target`, unless a click in it already picked
    /// where they go: in a file panel, the window of the process drawing it.
    pub(crate) async fn aim_at_window(&self, target: WindowTarget) {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            if stopped.is_set() {
                return;
            }
            let there = focused_hit(&hits(), w.focused.target())
                .is_some_and(|h| [h.target, h.host].contains(&target));
            if !there {
                w.select_target(target, target);
            }
            w.known = None;
            w.named = w.focused.target();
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
            let flagged = || stopped.is_set();
            let is_stopped = || flagged() || !still_valid();
            if is_stopped() {
                return;
            }
            if app_turn::take_while(target.pid, What::Pointer, || !flagged()) && !is_stopped() {
                let stops = Stops {
                    flagged: &flagged,
                    full: &is_stopped,
                };
                let _ = w.focus_waking_checked(target, target, true, TakenBy::Agent, stops);
            }
        })
        .await;
    }

    /// Press a key chord and keep it down, for apps that act on held keys.
    /// The caller waits off the worker, so other input on the display isn't
    /// held up, then releases it where it was pressed. The App Turns at the
    /// process pressed and at its host app stay taken until then. None when
    /// nothing can take keys.
    pub(crate) async fn hold_chord(
        &self,
        chord: KeyChord,
        within: Rect,
        gate: PostGate,
    ) -> Option<HeldChord> {
        let stopped = self.stopped.clone();
        let forwarder = self.clone();
        self.run(move |w| {
            // A takeover since the agent asked: no key goes down. The caller
            // reads `agent_stopped`.
            let is_stopped = || stopped.is_set();
            if is_stopped() {
                w.refused = None;
                w.lost = None;
                return None;
            }
            match w.focus_something_waking_checked(
                within,
                true,
                Some(gate),
                TakenBy::Agent,
                &is_stopped,
            ) {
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
            let [down, up] = [true, false].map(|down| {
                let mods = flags(chord.modifiers);
                key_event(w.source.as_deref(), chord.code, down, mods, true)
            });
            let (down, up) = (down?, up?);
            let held = forwarder.hold_pressed(w, (target, host), up, &is_stopped, |w| {
                deliver_agent_key(w, target, host, gate, &is_stopped, &down, |worker| {
                    worker.last_key = Some(Instant::now());
                })
            });
            if let Err(KeyDelivery::Stopped | KeyDelivery::Regate) = held {
                w.refused = None;
                w.lost = None;
            }
            held.ok()
        })
        .await
        .flatten()
    }

    /// The user left the Viewer: hand focus back to their window in a
    /// shared app, if keys typed there took it.
    pub(crate) fn hand_back(&self) {
        let taken_over = self.taken_over().until_takeover();
        self.send(move |w| w.restore_focus(&taken_over));
    }

    /// Done with keys for now: hand focus back to the user's window in a
    /// shared app, if the agent's keys took it.
    pub(crate) async fn keys_done(&self) {
        let taken_over = self.taken_over().until_takeover();
        self.run(move |w| {
            w.named = None;
            w.restore_focus(&taken_over);
        })
        .await;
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

    /// The processes keys on the display would go through, without focusing
    /// or sending anything: the one that gets them and its host app, the same
    /// one unless a hosted panel has the keys.
    pub(crate) async fn keys_pids(&self, within: Rect) -> Option<[i32; 2]> {
        self.run(move |w| w.peek_for_keys(within).map(|h| [h.host.pid, h.target.pid]))
            .await
            .flatten()
    }

    /// The `(target, host)` pair keys would go to now, if any (`target` receives
    /// key events; `host` owns frontmost state and window focus, #696).
    pub(crate) async fn keys_focus(&self, within: Rect) -> Option<(WindowTarget, WindowTarget)> {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            let is_stopped = || stopped.is_set();
            if is_stopped() {
                return None;
            }
            // No wake: its click would count as the user's input and stop
            // the borrow, which brings the app to the front itself.
            if w.focus_something_waking_checked(within, false, None, TakenBy::Agent, &is_stopped)
                != KeyPrep::Ready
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
            let is_stopped = || stopped.is_set();
            match w.focus_something_waking_checked(
                within,
                true,
                Some(gate),
                TakenBy::Agent,
                &is_stopped,
            ) {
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
                    // The press took the turn.
                    post_now(&up, target.pid, true);
                    worker.last_key = Some(Instant::now());
                }) {
                    KeyDelivery::Sent => {}
                    KeyDelivery::Stopped | KeyDelivery::Regate | KeyDelivery::Unbuilt => {
                        return Some(pressed);
                    }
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
