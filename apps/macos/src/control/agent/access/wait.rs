//! Waits for a request or an in-use window to become available.

use super::super::displays::lifetime::{ended_during_lifetime, ended_during_lifetime_in};
use super::ask::{Asked, ask_window};
use super::current_window::{Now, where_now, window_autonomy_state};
use super::handover::hand_over;
use super::mode_grant::after_mode_grant;
use super::request::{ByMode, HELD_ELSEWHERE, ask_from_now, card_note, subjects, take_by_mode};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{app, windows};
use crate::model::DisplayId;
use agent_screen_model::access::Authority;
use agent_screen_model::held::Held;
use agent_screen_model::request::NamedWindow;
use agent_screen_model::{autonomy, held, window_turn};
use gpui::{AsyncApp, Entity};
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

/// In Auto, the window the agent asked for is In Use: the request waits
/// as a line on the display's tile, with no card, and the window moves the
/// moment it is no longer In Use. Hand Over and Keep on the line answer
/// it; a change to Ask shows the card; the call's timeout ends it with
/// `window_in_use`.
#[expect(
    clippy::too_many_arguments,
    reason = "window wait loop threads display, session, window, and timeout context"
)]
pub(in crate::control::agent) async fn wait_for_window(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    candidates: &[(windows::Window, Option<String>)],
    index: usize,
    expected_seq: Option<u64>,
    timeout: Option<f64>,
    intent: window_turn::Intent,
    cx: &mut AsyncApp,
) -> Result<ByMode, ControlError> {
    let (window, _) = candidates[index].clone();
    let target = window.target;
    let app = window.app.clone();
    let named = NamedWindow {
        target,
        app: window.app.clone(),
        title: window.title.clone(),
    };
    let initial = initial
        .or_else(|| core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime))));
    let (seq, serial, mut answer) = core.update(cx, |c, cx| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        c.wait_for_window(id, named, expected_seq, cx)
            .ok_or_else(|| {
                ControlError::failed(format!(
                    "your request for the {app} window was withdrawn: you asked for another window"
                ))
            })
    })?;
    log::info!(
        "display {id}: window {} ({app}) is in use; waiting in auto",
        target.window_id
    );
    let seconds = timeout.unwrap_or(120.0).clamp(1.0, 600.0);
    let until = Instant::now() + Duration::from_secs_f64(seconds);
    let _waiting = crate::mac::activity::Waiting::start();
    let same_live = |cx: &AsyncApp| {
        core.read_with(cx, |c, _| {
            initial.is_some_and(|(_, lifetime)| c.displays.is_same_live_display(id, lifetime))
        })
    };
    let line = WaitLine {
        core,
        id,
        initial,
        window: &window,
        index,
        seq,
        until,
        intent,
    };
    let mut buffered_answer = None;
    let outcome = loop {
        if !same_live(cx) {
            break Err(ended_during_lifetime(core, id, initial, cx));
        }
        let received = buffered_answer.take().unwrap_or_else(|| answer.try_recv());
        match received {
            Ok(Some(crate::autonomy::WaitAnswer::HandOver)) => break line.on_hand_over(cx).await,
            Ok(Some(crate::autonomy::WaitAnswer::Keep)) => break Err(line.on_keep(cx)),
            Ok(None) => {}
            // Replaced by a newer wait on the display.
            Err(_) => break Err(line.withdrawn()),
        }
        let mut hands = off(cx, crate::mac::activity::hands).await;
        let subject = subjects(core, std::slice::from_ref(&candidates[index]), cx)
            .await
            .remove(0);
        let mode = crate::autonomy::mode();
        hands.unrestricted = crate::autonomy::unrestricted();
        if !same_live(cx) {
            break Err(ended_during_lifetime(core, id, initial, cx));
        }
        if !line.is_current(cx) {
            break Err(line.withdrawn());
        }
        // Re-check for Keep / HandOver / replacement that landed during the
        // off-thread activity reads before letting Auto move the window (#414).
        match answer.try_recv() {
            Ok(None) => {}
            ready => {
                buffered_answer = Some(ready);
                continue;
            }
        }
        match autonomy::decide(mode, autonomy::Crossing::UserWindow, subject, &hands) {
            autonomy::Decision::Go => {
                // Remove the wait synchronously on the main thread before moving.
                // Returns `true` only if `(id, serial)` was still present and
                // unanswered; otherwise a Keep/HandOver answer or replacement
                // already landed and must be handled instead (#414).
                let unclaimed =
                    core.update(cx, |c, cx| c.take_unanswered_window_wait(id, serial, cx));
                if !unclaimed {
                    match answer.try_recv() {
                        Ok(None) => break Err(line.withdrawn()),
                        ready => {
                            buffered_answer = Some(ready);
                            continue;
                        }
                    }
                }
                break take_by_mode(core, id, initial, window.clone(), mode, Some(seq), cx)
                    .await
                    .map(|reply| ByMode::Took(reply, target));
            }
            // Back in Ask, or the window became kept or protected: the
            // card shows.
            autonomy::Decision::AskPath => {
                break Ok(ByMode::Ask {
                    index,
                    why: card_note(mode, autonomy::Crossing::UserWindow, subject, &hands, &app),
                    held: None,
                    seq: Some(seq),
                });
            }
            _ => {}
        }
        if Instant::now() >= until {
            if !same_live(cx) {
                break Err(ended_during_lifetime(core, id, initial, cx));
            }
            break Err(line.in_use_error());
        }
        cx.background_executor()
            .timer(Duration::from_millis(
                agent_screen_model::user_activity::WAITING_SAMPLE_MS,
            ))
            .await;
    };
    core.update(cx, |c, cx| c.end_window_wait(id, serial, cx));
    outcome
}

/// The waiting line of an In Use window, as far as its Hand Over answer.
struct WaitLine<'a> {
    core: &'a Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: &'a windows::Window,
    index: usize,
    seq: u64,
    until: Instant,
    intent: window_turn::Intent,
}

impl WaitLine<'_> {
    fn withdrawn(&self) -> ControlError {
        ControlError::failed(format!(
            "your request for the {} window was withdrawn: you asked for another window",
            self.window.app
        ))
    }

    /// The user kept using the window until the call's timeout.
    fn in_use_error(&self) -> ControlError {
        let app = &self.window.app;
        let ago = crate::mac::activity::unused_ms(self.window.target.window_id)
            .map(|ms| format!(" (last used {} s ago)", ms / 1000))
            .unwrap_or_default();
        ControlError::with_code(
            "window_in_use",
            format!(
                "the user is using this {app} window{ago}. In Auto it moves once they have not used it for 120 s. Work on something else and call place_window again, or ask the user in chat and pass their words as user_instruction"
            ),
        )
    }

    /// The user said Keep: the window stays theirs.
    fn on_keep(&self, cx: &mut AsyncApp) -> ControlError {
        if !self.is_current(cx) {
            return self.withdrawn();
        }
        self.core
            .update(cx, |c, _| c.autonomy.keep(self.window.target.window_id));
        ControlError::failed(format!(
            "the user declined to hand over the {} window; it stays theirs. Work without it, or launch the app yourself with launch_app",
            self.window.app
        ))
    }

    fn is_current(&self, cx: &AsyncApp) -> bool {
        self.core
            .read_with(cx, |c, _| c.is_current_window_request(self.id, self.seq))
    }

    /// The user said Hand Over: move the window, whoever holds it now.
    async fn on_hand_over(&self, cx: &mut AsyncApp) -> Result<ByMode, ControlError> {
        let (core, id, initial, target) = (self.core, self.id, self.initial, self.window.target);
        if !self.is_current(cx) {
            return Err(self.withdrawn());
        }
        let physical_on = off(cx, move || windows::physical_display_of(target)).await;
        if !self.is_current(cx) {
            return Err(self.withdrawn());
        }
        let held_now = core.read_with(cx, |c, _| c.displays.held_by(id, target, physical_on));
        if let Some(other) = held_now {
            return match other.place {
                // The Auto In Use waiting line never named a Review
                // Display holder: route through `ask_from_now` so YOLO
                // moves an eligible Review window directly while Ask /
                // Auto shows a named-holder Window Request card
                // (ADR 0017, #414).
                held::Place::Review => {
                    ask_from_now(
                        Now::Held(other),
                        self.window,
                        id,
                        initial,
                        self.index,
                        self.seq,
                        core,
                        cx,
                    )
                    .await
                }
                held::Place::Display | held::Place::UserScreen => {
                    self.take_from_session(other, cx).await
                }
            };
        }
        match hand_over(
            core,
            id,
            initial,
            self.window.clone(),
            Authority::User,
            None,
            Some(self.seq),
            cx,
        )
        .await
        {
            Ok(reply) => Ok(ByMode::Took(reply, target)),
            Err(e) if e.code == HELD_ELSEWHERE => {
                // Another session or Review Display took the window
                // during Hand Over: resolve its current holder and open
                // the named-holder card per ADR 0017 / ADR 0030 (#414).
                match where_now(core, id, target, cx).await {
                    Now::Held(current) if current.place != held::Place::Review => {
                        self.take_from_session(current, cx).await
                    }
                    now => {
                        ask_from_now(
                            now,
                            self.window,
                            id,
                            initial,
                            self.index,
                            self.seq,
                            core,
                            cx,
                        )
                        .await
                    }
                }
            }
            Err(e) => Err(e),
        }
    }

    /// A live session holds the window: it moves by Window Turn, except a
    /// Protected App's, which needs a named-holder card (ADR 0030).
    async fn take_from_session(
        &self,
        holder: Held,
        cx: &mut AsyncApp,
    ) -> Result<ByMode, ControlError> {
        let (core, id, initial, target) = (self.core, self.id, self.initial, self.window.target);
        let (_, subject, hands) = window_autonomy_state(core, target, false, cx).await;
        if subject.protected && !hands.unrestricted {
            return Ok(ByMode::Ask {
                index: self.index,
                why: Some(crate::autonomy::CardNote::Protected(
                    self.window.app.clone(),
                )),
                held: Some(holder),
                seq: Some(self.seq),
            });
        }
        let remaining = self
            .until
            .saturating_duration_since(Instant::now())
            .as_secs_f64();
        match crate::control::turn::take_turn(
            core,
            id,
            initial,
            self.window.clone(),
            holder,
            Some(self.seq),
            Some(remaining),
            self.intent.clone(),
            cx,
        )
        .await
        {
            Ok(reply) => Ok(ByMode::Took(reply, target)),
            Err(e)
                if e.code == crate::control::turn::PROTECTED
                    || e.code == crate::control::turn::HOLDER_ENDED =>
            {
                let now = where_now(core, id, target, cx).await;
                ask_from_now(
                    now,
                    self.window,
                    id,
                    initial,
                    self.index,
                    self.seq,
                    core,
                    cx,
                )
                .await
            }
            Err(e) => Err(e),
        }
    }
}

/// What stays fixed while a Window Request loops between cards, waits
/// and turns.
struct Requesting<'a> {
    core: &'a Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: &'a windows::Window,
    seq: u64,
    total_seconds: f64,
    deadline: Instant,
    intent: &'a window_turn::Intent,
}

/// What a step of the loop changes in its state.
struct Loop<'a> {
    held: &'a mut Option<Held>,
    moved_holders: &'a mut usize,
    pending_asked: Option<Asked>,
}

impl Requesting<'_> {
    fn app(&self) -> &str {
        &self.window.app
    }

    fn withdrawn(&self) -> ControlError {
        ControlError::failed(format!(
            "your request for the {} window was withdrawn: you asked for another window",
            self.app()
        ))
    }

    fn is_current(&self, cx: &AsyncApp) -> bool {
        self.core
            .read_with(cx, |c, _| c.is_current_window_request(self.id, self.seq))
    }

    fn seconds_left(&self) -> f64 {
        self.deadline
            .saturating_duration_since(Instant::now())
            .as_secs_f64()
    }

    /// The deadline passed while the user was deciding.
    async fn timed_out(&self, held: Option<&Held>, cx: &mut AsyncApp) -> ControlError {
        let review_held = held.is_some_and(|h| h.place == held::Place::Review);
        let crossing = if review_held {
            autonomy::Crossing::ReviewWindow
        } else {
            autonomy::Crossing::UserWindow
        };
        let (mode, subject, hands) =
            window_autonomy_state(self.core, self.window.target, held.is_none(), cx).await;
        let reason = if held.is_some() && !review_held && subject.protected && !hands.unrestricted {
            Some(autonomy::AskReason::ProtectedApp)
        } else {
            autonomy::ask_reason(mode, crossing, subject, &hands)
        };
        ControlError::failed(held::timed_out_message_with(
            self.app(),
            self.total_seconds,
            held,
            mode,
            reason,
        ))
    }

    /// Show `why` on the display's card, while this request still owns it.
    fn note(&self, why: Option<crate::autonomy::CardNote>, cx: &mut AsyncApp) {
        let (id, initial, seq) = (self.id, self.initial, self.seq);
        self.core.update(cx, |c, cx| {
            if initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt))
                && c.is_current_window_request(id, seq)
            {
                match why {
                    Some(note) => c.window_notes.insert(id, note),
                    None => c.window_notes.remove(&id),
                };
                cx.notify();
            }
        });
    }

    /// `Some` ends the request with that reply.
    async fn step(
        &self,
        asked: Asked,
        state: &mut Loop<'_>,
        cx: &mut AsyncApp,
    ) -> Result<Option<Map<String, Value>>, ControlError> {
        let (core, id, initial, target) = (self.core, self.id, self.initial, self.window.target);
        let app = self.app();
        match asked {
            Asked::Done(reply) => return Ok(Some(reply)),
            Asked::Again(now) => {
                *state.moved_holders += 1;
                if *state.moved_holders >= 3 {
                    return Err(ControlError::failed(format!(
                        "the {app} window kept moving between agent sessions while the user decided, so nothing moved. Call place_window again"
                    )));
                }
                log::info!(
                    "display {id}: window {} ({app}) is with {} now; asking the user again",
                    target.window_id,
                    now.label
                );
                *state.held = Some(now);
            }
            Asked::WaitInAuto { remaining } => {
                let bundle = off(cx, move || app::bundle_id(target.pid)).await;
                let candidate = [(self.window.clone(), bundle)];
                match wait_for_window(
                    core,
                    id,
                    initial,
                    &candidate,
                    0,
                    Some(self.seq),
                    Some(remaining),
                    self.intent.clone(),
                    cx,
                )
                .await?
                {
                    ByMode::Took(reply, _) => return Ok(Some(reply)),
                    ByMode::Ask {
                        why,
                        held: next_held,
                        ..
                    } => {
                        *state.held = next_held;
                        if Instant::now() >= self.deadline {
                            return Err(self.timed_out(state.held.as_ref(), cx).await);
                        }
                        self.note(why, cx);
                    }
                }
            }
            Asked::Reask {
                held: next_held,
                why,
            } => {
                *state.held = next_held;
                if !self.is_current(cx) {
                    return Err(self.withdrawn());
                }
                if Instant::now() >= self.deadline {
                    return Err(self.timed_out(state.held.as_ref(), cx).await);
                }
                self.note(why, cx);
            }
            Asked::TakeTurn { remaining } => return self.take_turn(remaining, state, cx).await,
        }
        Ok(None)
    }

    /// The request waits its turn for a live session's window.
    async fn take_turn(
        &self,
        remaining: f64,
        state: &mut Loop<'_>,
        cx: &mut AsyncApp,
    ) -> Result<Option<Map<String, Value>>, ControlError> {
        let (core, id, initial, target) = (self.core, self.id, self.initial, self.window.target);
        let app = self.app();
        if !self.is_current(cx) {
            return Err(self.withdrawn());
        }
        match where_now(core, id, target, cx).await {
            Now::Here => return Ok(Some(Map::new())),
            Now::Held(now) if now.place != held::Place::Review => {
                let (_, subject, hands) = window_autonomy_state(core, target, false, cx).await;
                if subject.protected && !hands.unrestricted {
                    state.pending_asked = Some(Asked::Reask {
                        held: Some(now),
                        why: Some(crate::autonomy::CardNote::Protected(app.to_string())),
                    });
                    return Ok(None);
                }
                match crate::control::turn::take_turn(
                    core,
                    id,
                    initial,
                    self.window.clone(),
                    now.clone(),
                    Some(self.seq),
                    Some(remaining),
                    self.intent.clone(),
                    cx,
                )
                .await
                {
                    Ok(mut reply) => {
                        reply.insert("by".into(), json!("turn"));
                        reply.insert("windowId".into(), json!(target.window_id));
                        return Ok(Some(reply));
                    }
                    Err(e) if e.code == crate::control::turn::PROTECTED => {
                        // `No restrictions` turned back off while
                        // waiting in the Window Turn queue: put the
                        // Protected App card back up (#414).
                        return self.protected_again(state, cx).await;
                    }
                    Err(e) if e.code == crate::control::turn::HOLDER_ENDED => {
                        // The holder ended or lost the window before
                        // waiter registration: re-resolve via `where_now`
                        // so an ended source goes through Review rules
                        // instead of Window Turn (#414).
                        *state.moved_holders += 1;
                        if *state.moved_holders > 3 {
                            return Err(ControlError::failed(format!(
                                "the {app} window moved between displays while waiting; call place_window again"
                            )));
                        }
                        state.pending_asked = Some(Asked::TakeTurn {
                            remaining: self.seconds_left().max(1.0),
                        });
                    }
                    Err(e) => return Err(e),
                }
            }
            Now::Held(now) => {
                *state.held = Some(now);
                state.pending_asked = Some(self.after_grant(cx).await?);
            }
            Now::Users(_) => {
                *state.held = None;
                state.pending_asked = Some(self.after_grant(cx).await?);
            }
            Now::Unheld => {
                return Err(ControlError::failed(format!(
                    "the {app} window moved to another display while the user decided, so nothing moved. Call list_windows on your displays, then place_window again"
                )));
            }
            Now::Gone => {
                return Err(ControlError::failed(format!(
                    "the {app} window closed while the user decided"
                )));
            }
        }
        Ok(None)
    }

    async fn after_grant(&self, cx: &mut AsyncApp) -> Result<Asked, ControlError> {
        after_mode_grant(
            self.core,
            self.id,
            self.initial,
            self.window.target,
            self.app(),
            self.seq,
            self.deadline,
            cx,
        )
        .await
    }

    /// The Window Turn said the app is Protected: ask on a card again.
    async fn protected_again(
        &self,
        state: &mut Loop<'_>,
        cx: &mut AsyncApp,
    ) -> Result<Option<Map<String, Value>>, ControlError> {
        let target = self.window.target;
        let app = self.app();
        let why = Some(crate::autonomy::CardNote::Protected(app.to_string()));
        match where_now(self.core, self.id, target, cx).await {
            Now::Here => return Ok(Some(Map::new())),
            Now::Held(h) => {
                state.pending_asked = Some(Asked::Reask { held: Some(h), why });
            }
            Now::Users(_) => {
                state.pending_asked = Some(Asked::Reask { held: None, why });
            }
            Now::Unheld => {
                return Err(ControlError::failed(format!(
                    "the {app} window moved to another display while waiting, so nothing moved. Call list_windows on your displays, then place_window again"
                )));
            }
            Now::Gone => {
                return Err(ControlError::failed(format!(
                    "the {app} window closed while waiting"
                )));
            }
        }
        Ok(None)
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "window request loop threads display, session, window, and retry inputs"
)]
pub(in crate::control::agent) async fn request_window_loop(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: windows::Window,
    held: &mut Option<Held>,
    seq: u64,
    total_seconds: f64,
    deadline: Instant,
    moved_holders: &mut usize,
    intent: window_turn::Intent,
    initial_asked: Option<Asked>,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    let request = Requesting {
        core,
        id,
        initial,
        window: &window,
        seq,
        total_seconds,
        deadline,
        intent: &intent,
    };
    // The user consents to the holder the card names. When the window has
    // moved to another holder by the time they answer, a new card names
    // that one (ADR 0017). If the user switches Ask -> Auto while the window
    // is In Use, hand off to `wait_for_window` and return here if Auto stops.
    let mut state = Loop {
        held,
        moved_holders,
        pending_asked: initial_asked,
    };
    loop {
        let asked = if let Some(a) = state.pending_asked.take() {
            a
        } else {
            let step_timeout = Some(request.seconds_left().max(1.0));
            ask_window(
                core,
                id,
                initial,
                window.clone(),
                state.held.clone(),
                seq,
                step_timeout,
                cx,
            )
            .await?
        };
        if let Some(reply) = request.step(asked, &mut state, cx).await? {
            return Ok(reply);
        }
    }
}
