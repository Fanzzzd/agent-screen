//! Chooses how to request a window under the active Autonomy Mode.

use super::super::displays::lifetime::ended_during_lifetime_in;
use super::ask::Asked;
use super::current_window::{Now, window_autonomy_state};
use super::handover::hand_over;
use super::held::take_review_by_mode;
use super::wait::{request_window_loop, wait_for_window};
use crate::control::off;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::windows;
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::access::Authority;
use agent_screen_model::held::Held;
use agent_screen_model::{autonomy, held, window_turn};
use gpui::{AsyncApp, Entity};
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

/// What the Autonomy Mode made of a `place_window` for the user's windows.
pub(in crate::control::agent) enum ByMode {
    /// It took this one, as a Handover.
    Took(Map<String, Value>, WindowTarget),
    /// Candidate `index` failed with Accessibility `no_such_window` (#694),
    /// allowing `place_window` to try remaining movable candidates.
    NoWindow { index: usize, error: ControlError },
    /// The user answers on a card, for candidate `index`, and why the
    /// mode left it to them.
    Ask {
        index: usize,
        why: Option<crate::autonomy::CardNote>,
        held: Option<Held>,
        seq: Option<u64>,
    },
}

/// Each candidate as the mode's matrix sees it: a Kept Window, a Protected
/// App's, In Use, a button held on it.
pub(in crate::control::agent) async fn subjects(
    core: &Entity<Core>,
    candidates: &[(windows::Window, Option<String>)],
    cx: &mut AsyncApp,
) -> Vec<autonomy::Subject> {
    let ids: Vec<u32> = candidates.iter().map(|(w, _)| w.target.window_id).collect();
    let used: Vec<(bool, bool)> = off(cx, move || {
        ids.into_iter()
            .map(|w| {
                (
                    crate::mac::activity::in_use(w),
                    crate::mac::activity::pressed_on(w),
                )
            })
            .collect()
    })
    .await;
    let marks: Vec<(bool, bool, Option<bool>)> = core.read_with(cx, |c, _| {
        candidates
            .iter()
            .map(|(w, bundle)| {
                (
                    c.autonomy.kept.contains(w.target.window_id),
                    c.autonomy.protected(bundle.as_deref()),
                    transit_in_use(c, w.target.window_id),
                )
            })
            .collect()
    });
    marks
        .into_iter()
        .zip(used)
        .map(
            |((kept, protected, transit), (in_use, pressed))| autonomy::Subject {
                protected,
                kept,
                in_use: transit.unwrap_or(in_use),
                pressed,
            },
        )
        .collect()
}

/// For a window on the Transit Display, whether it is In Use: only for a
/// while after the user's input there in the Viewer, since nothing else
/// reaches it (ADR 0031). None for any other window.
pub(in crate::control::agent) fn transit_in_use(c: &Core, window: u32) -> Option<bool> {
    let transit = &c.displays.transit;
    transit
        .holds(window)
        .then(|| transit.in_use(window, c.elapsed_ms()))
}

pub(in crate::control::agent) fn same_lifetime_in(
    c: &Core,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
) -> bool {
    initial.is_some_and(|(_, lt)| c.displays.get(id).is_some_and(|d| d.lifetime == lt))
}

/// Convert an automatic `take_by_mode` result into `ByMode`: Accessibility
/// `no_such_window` (#694) becomes `ByMode::NoWindow` preserving candidate
/// `index` so `place_window` can try remaining movable candidates; all other
/// errors remain terminal.
pub(in crate::control::agent) fn map_mode_take(
    index: usize,
    target: WindowTarget,
    result: Result<Map<String, Value>, ControlError>,
) -> Result<ByMode, ControlError> {
    match result {
        Ok(reply) => Ok(ByMode::Took(reply, target)),
        Err(error) if error.code == super::handover::NO_SUCH_WINDOW => {
            Ok(ByMode::NoWindow { index, error })
        }
        Err(error) => Err(error),
    }
}

/// The mode decides a Window Request for the user's windows: take the
/// first, front to back, it may take; in Auto, wait for the first In Use
/// to be free; or leave it to the user.
pub(in crate::control::agent) async fn by_mode(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    candidates: &[(windows::Window, Option<String>)],
    timeout: Option<f64>,
    intent: window_turn::Intent,
    cx: &mut AsyncApp,
) -> Result<ByMode, ControlError> {
    let mut hands = off(cx, crate::mac::activity::hands).await;
    let subjects = subjects(core, candidates, cx).await;
    let mode = crate::autonomy::mode();
    hands.unrestricted = crate::autonomy::unrestricted();
    // A window another Agent Session holds is not the user's: it moves by
    // Window Turn, or on the card for a Protected App, never by the mode
    // (ADR 0030).
    let held: Vec<bool> = core.read_with(cx, |c, _| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        Ok(candidates
            .iter()
            .map(|(w, _)| c.displays.owned_elsewhere(id, w.target))
            .collect())
    })?;
    let decisions: Vec<autonomy::Decision> = subjects
        .iter()
        .zip(&held)
        .map(|(s, &held)| {
            if held {
                autonomy::Decision::AskPath
            } else {
                autonomy::decide(mode, autonomy::Crossing::UserWindow, *s, &hands)
            }
        })
        .collect();
    if let Some(i) = decisions.iter().position(|d| *d == autonomy::Decision::Go) {
        let window = candidates[i].0.clone();
        let target = window.target;
        return map_mode_take(
            i,
            target,
            take_by_mode(core, id, initial, window, mode, None, cx).await,
        );
    }
    if let Some(i) = decisions
        .iter()
        .position(|d| *d == autonomy::Decision::WaitWindow)
    {
        return wait_for_window(core, id, initial, candidates, i, None, timeout, intent, cx).await;
    }
    Ok(ByMode::Ask {
        index: 0,
        why: card_note(
            mode,
            autonomy::Crossing::UserWindow,
            subjects[0],
            &hands,
            &candidates[0].0.app,
        ),
        held: None,
        seq: None,
    })
}

pub(in crate::control::agent) fn card_note(
    mode: autonomy::Mode,
    crossing: autonomy::Crossing,
    subject: autonomy::Subject,
    hands: &agent_screen_model::user_activity::Hands,
    app: &str,
) -> Option<crate::autonomy::CardNote> {
    crate::autonomy::CardNote::from_ask_reason(
        autonomy::ask_reason(mode, crossing, subject, hands),
        app,
    )
}

/// Error code returned by `hand_over` when another session or Review Display
/// took the window before handover confirmation (#414).
pub(in crate::control::agent) const HELD_ELSEWHERE: &str = "held_elsewhere";

/// `hand_over`'s internal code when a recovery's window came onto the user's
/// screen before it moved (`windows::NOW_ON_SCREEN`): `recover_onto` sends
/// it through the consent flow, and never returns this code to an agent.
pub(in crate::control::agent) const NOW_ON_SCREEN: &str = "now_on_screen";

/// The mode takes the window, as a Handover that returns to the user.
pub(in crate::control::agent) async fn take_by_mode(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: windows::Window,
    mode: autonomy::Mode,
    request_seq: Option<u64>,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    let target = window.target;
    let app = window.app.clone();
    let unused = crate::mac::activity::unused_ms(target.window_id)
        .map(|ms| format!("unused {} s", ms / 1000))
        .unwrap_or_else(|| "unused".into());
    let reply = hand_over(
        core,
        id,
        initial,
        window,
        Authority::Mode(mode),
        None,
        request_seq,
        cx,
    )
    .await?;
    let line = format!(
        "autonomy: took {app} window {} for display {id} ({}, {unused})",
        target.window_id,
        mode.as_str()
    );
    tracing::info!("{line}");
    crate::lifecycle::line(&line);
    crate::mac::recording::note(
        id,
        json!({ "action": "placeWindow", "by": "mode", "autonomyMode": mode.as_str(), "windowId": target.window_id }),
    );
    Ok(reply)
}

/// Resolve a `where_now` snapshot into a `ByMode` result naming the current
/// holder (or user window) so Auto In Use Hand Over fallbacks never show a
/// stale holder, and honor YOLO/mode directly when the current state is
/// already covered without opening a card (#414).
#[expect(
    clippy::too_many_arguments,
    reason = "window approval evaluation threads live state, window, and session inputs"
)]
pub(in crate::control::agent) async fn ask_from_now(
    now: Now,
    window: &windows::Window,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    index: usize,
    seq: u64,
    core: &Entity<Core>,
    cx: &mut AsyncApp,
) -> Result<ByMode, ControlError> {
    let target = window.target;
    let app = &window.app;
    match now {
        Now::Here => Ok(ByMode::Took(Map::new(), target)),
        Now::Held(current) => {
            if current.place == held::Place::Review {
                let (mode, subject, hands) = window_autonomy_state(core, target, false, cx).await;
                if autonomy::decide(mode, autonomy::Crossing::ReviewWindow, subject, &hands)
                    == autonomy::Decision::Go
                {
                    let reply = take_review_by_mode(
                        core,
                        id,
                        initial,
                        target,
                        app,
                        &current,
                        mode,
                        Some(seq),
                        cx,
                    )
                    .await?;
                    return Ok(ByMode::Took(reply, target));
                }
                return Ok(ByMode::Ask {
                    index,
                    why: card_note(mode, autonomy::Crossing::ReviewWindow, subject, &hands, app),
                    held: Some(current),
                    seq: Some(seq),
                });
            }
            let (_, subject, hands) = window_autonomy_state(core, target, false, cx).await;
            let why = (subject.protected && !hands.unrestricted)
                .then(|| crate::autonomy::CardNote::Protected(app.clone()));
            Ok(ByMode::Ask {
                index,
                why,
                held: Some(current),
                seq: Some(seq),
            })
        }
        Now::Users(_) => {
            let (mode, subject, hands) = window_autonomy_state(core, target, true, cx).await;
            if autonomy::decide(mode, autonomy::Crossing::UserWindow, subject, &hands)
                == autonomy::Decision::Go
            {
                return map_mode_take(
                    index,
                    target,
                    take_by_mode(core, id, initial, window.clone(), mode, Some(seq), cx).await,
                );
            }
            Ok(ByMode::Ask {
                index,
                why: card_note(mode, autonomy::Crossing::UserWindow, subject, &hands, app),
                held: None,
                seq: Some(seq),
            })
        }
        Now::Unheld => Err(ControlError::failed(format!(
            "the {app} window moved to another display while waiting, so nothing moved. Call list_windows on your displays, then place_window again"
        ))),
        Now::Gone => Err(ControlError::failed(format!(
            "the {app} window closed while waiting"
        ))),
    }
}

/// Ask the user for one of their windows with a Window Request, and wait
/// for the answer. Granted, the window goes over as a Handover. `held`:
/// another Agent Session or a Review Display holds it, the card names the
/// holder, and Hand Over moves it from there as a Placement (ADR 0017).
#[expect(
    clippy::too_many_arguments,
    reason = "window request entrypoint threads display, session, window, and request inputs"
)]
pub(in crate::control::agent) async fn request_window(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: windows::Window,
    held: Option<Held>,
    initial_note: Option<crate::autonomy::CardNote>,
    existing_seq: Option<u64>,
    timeout: Option<f64>,
    intent: window_turn::Intent,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    request_window_with(
        core,
        id,
        initial,
        window,
        held,
        initial_note,
        existing_seq,
        timeout,
        intent,
        None,
        cx,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "window request helper threads display, session, window, and optional prompt inputs"
)]
pub(in crate::control::agent) async fn request_window_with(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(crate::model::DisplayKind, u64)>,
    window: windows::Window,
    held: Option<Held>,
    initial_note: Option<crate::autonomy::CardNote>,
    existing_seq: Option<u64>,
    timeout: Option<f64>,
    intent: window_turn::Intent,
    initial_asked: Option<Asked>,
    cx: &mut AsyncApp,
) -> Result<Map<String, Value>, ControlError> {
    let app = window.app.clone();
    let mut held = held;
    let total_seconds = timeout.unwrap_or(120.0).clamp(1.0, 600.0);
    let deadline = Instant::now() + Duration::from_secs_f64(total_seconds);
    let mut moved_holders = 0usize;
    let seq = core.update(cx, |c, cx| {
        if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
            return Err(ended_during_lifetime_in(c, id, initial));
        }
        let seq = match existing_seq {
            Some(seq) if !c.is_current_window_request(id, seq) => {
                return Err(super::withdrawn_error(&app));
            }
            Some(seq) => seq,
            None => c.begin_window_request(id),
        };
        match initial_note {
            Some(note) => c.window_notes.insert(id, note),
            None => c.window_notes.remove(&id),
        };
        cx.notify();
        Ok(seq)
    })?;
    let outcome = request_window_loop(
        core,
        id,
        initial,
        window,
        &mut held,
        seq,
        total_seconds,
        deadline,
        &mut moved_holders,
        intent,
        initial_asked,
        cx,
    )
    .await;
    core.update(cx, |c, _| {
        if same_lifetime_in(c, id, initial) && c.is_current_window_request(id, seq) {
            c.window_notes.remove(&id);
        }
    });
    outcome
}

#[cfg(test)]
mod tests {
    use super::{ByMode, map_mode_take};
    use crate::control::agent::access::handover::NO_SUCH_WINDOW;
    use crate::control::server::ControlError;
    use crate::model::WindowTarget;
    use serde_json::Map;

    #[test]
    fn map_mode_take_converts_no_such_window_preserving_index() {
        let target = WindowTarget {
            pid: 42,
            window_id: 99,
        };
        let err = ControlError::with_code(NO_SUCH_WINDOW, "no such window");
        match map_mode_take(3, target, Err(err)) {
            Ok(ByMode::NoWindow { index, error }) => {
                assert_eq!(index, 3);
                assert_eq!(error.code, NO_SUCH_WINDOW);
            }
            _ => panic!("expected ByMode::NoWindow"),
        }

        let other = ControlError::failed("app rejected the move");
        match map_mode_take(1, target, Err(other)) {
            Err(error) => assert_eq!(error.code, "failed"),
            _ => panic!("expected terminal error"),
        }

        match map_mode_take(0, target, Ok(Map::new())) {
            Ok(ByMode::Took(_, took)) => assert_eq!(took, target),
            _ => panic!("expected ByMode::Took"),
        }
    }
}
