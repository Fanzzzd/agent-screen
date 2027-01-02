use super::args::{parse_expect_seconds, parse_user_instruction};
use super::feedback::forget_trees;
use super::queue::add_app_note;
use super::schema::apps::{LaunchAppParams, SetDispositionParams};
use super::schema::displays::CreateDisplayParams;
use super::schema::windows::{
    ListWindowsParams, PlaceWindowParams, WindowAccessActionParam, WindowAccessParams,
};
use super::{Answer, Output, reply_image};
use crate::control::{Control, ControlError, Object};
use crate::protocol::{
    ControlMethod, FollowUpRequest, LaunchAppRequest, ListWindowsRequest, PlaceWindowRequest,
    SetDispositionRequest, WindowAccessRequest,
};
use crate::session::Session;
use serde_json::{Value, json};
use std::fmt::Write as _;
use tokio_util::sync::CancellationToken;

pub(super) async fn list_windows(
    p: ListWindowsParams,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let reply = control
        .call_cancellable(
            ControlMethod::ListWindows,
            &ListWindowsRequest {
                display_id: p.display_id.0,
                strays: p.strays.unwrap_or(false),
            },
            cancel,
        )
        .await?;
    Ok(Output::Object(Value::Object(reply)))
}

pub(super) async fn place_window(
    p: PlaceWindowParams,
    purpose: Option<String>,
    session: &Session,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Answer, ControlError> {
    let asked = [
        ("x", p.x),
        ("y", p.y),
        ("width", p.width),
        ("height", p.height),
    ];
    for (key, value) in &asked[2..] {
        if value.is_some_and(|v| v <= 0.0) {
            return Err(ControlError::invalid(format!("{key} must be above 0")));
        }
    }
    let expect_seconds = parse_expect_seconds(p.expect_seconds.map(|v| v.0))?;
    let reply = control
        .call_cancellable(
            ControlMethod::PlaceWindow,
            &PlaceWindowRequest {
                display_id: p.display_id.0,
                window_id: p.window_id,
                app: p.app,
                timeout_seconds: p.timeout_seconds,
                user_instruction: parse_user_instruction(p.user_instruction)?,
                purpose,
                expect_seconds,
                x: p.x,
                y: p.y,
                width: p.width,
                height: p.height,
            },
            cancel,
        )
        .await?;
    let mut out = place_output(&reply, &asked);
    add_app_note(&mut out, &reply, session, control);
    Ok((Output::Object(out), None))
}

pub(super) async fn launch_app(
    p: LaunchAppParams,
    session: &Session,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let app = p.app.filter(|s| !s.is_empty());
    if app.is_none() && p.display_id.is_none() {
        return Err(ControlError::invalid("app is required"));
    }
    let (display, made) = if let Some(id) = p.display_id {
        (id.0, None)
    } else {
        let made = own_display(session, control, cancel).await?;
        (made.0, Some(made.1))
    };
    // A phone opens a URL in its default app, so app is optional there.
    let phone = u32::try_from(display).is_ok_and(agent_screen_model::phone::is_phone_handle);
    let phone_url = phone && p.open.as_deref().is_some_and(|s| !s.is_empty());
    if app.is_none() && !phone_url {
        return Err(ControlError::invalid("app is required"));
    }
    let reply = control
        .call_cancellable(
            ControlMethod::LaunchApp,
            &LaunchAppRequest {
                display_id: display,
                app,
                open: p.open,
                arguments: p.arguments,
                environment: p.environment,
            },
            cancel,
        )
        .await
        .map_err(|mut error| {
            forget_trees(control, display, &error);
            // An ended or taken-over display says itself what to do next.
            if made.is_some() && !matches!(error.code.as_str(), "ended" | "takeover") {
                write!(
                    error.message,
                    " Display {display} is open for this session: pass its display_id to try again, or call end_display."
                ).ok();
            }
            error
        })?;
    if let Some(pid) = reply.get("pid").and_then(Value::as_i64) {
        control.ledger().started_app(display.cast_unsigned(), pid);
    }
    let mut out = launch_output(&Value::Object(reply.clone()));
    add_app_note(&mut out, &reply, session, control);
    if let Some(made) = made {
        out["display"] = made;
    }
    let shown = !phone && reply.get("window").is_some_and(Value::is_object);
    let mut failed = String::new();
    let shot = if shown {
        let request = FollowUpRequest {
            display_id: display,
            settle: true,
            news: false,
        };
        control
            .call_cancellable(ControlMethod::Screenshot, &request, cancel)
            .await
            .unwrap_or_else(|error| {
                forget_trees(control, display, &error);
                failed = format!(
                    "The app opened, but its screenshot failed: {}",
                    error.message
                );
                Object::new()
            })
    } else {
        Object::new()
    };
    let picture = reply_image(&shot);
    // The app tells of a stray window or a pop-up once, with this screenshot.
    let told = [
        out["note"].as_str().unwrap_or_default(),
        &failed,
        strayed_note(&shot).trim(),
        shot.get("popupNote")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    ]
    .into_iter()
    .filter(|note| !note.is_empty())
    .collect::<Vec<_>>()
    .join(" ");
    if !told.is_empty() {
        out["note"] = json!(told);
    }
    Ok(match picture {
        Some(image) => Output::ObjectWithImage(out, image),
        None => Output::Object(out),
    })
}

/// The session's display, made now if it has none, and what `create_display`
/// says of it.
pub(super) async fn own_display(
    session: &Session,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<(i64, Value), ControlError> {
    let made =
        super::displays::create_display(CreateDisplayParams::default(), session, control, cancel)
            .await?;
    let Output::Object(made) = made else {
        return Err(ControlError::invalid("create_display gave no display"));
    };
    let id = made["display_id"]
        .as_i64()
        .ok_or_else(|| ControlError::invalid("create_display gave no display_id"))?;
    Ok((id, made))
}

pub(super) async fn set_disposition(
    p: SetDispositionParams,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let turn = super::args::ValidatedTurn::parse(p.turn, p.purpose, p.in_seconds, p.at_step_end)?;
    let window = match p.disposition {
        Some(_) => Some(
            p.window_id
                .ok_or_else(|| ControlError::invalid("window_id is required"))?,
        ),
        None if turn.turn.is_some() || turn.purpose.is_some() => p.window_id,
        None => {
            return Err(ControlError::invalid(
                "disposition, turn or purpose is required",
            ));
        }
    };
    let req = SetDispositionRequest {
        display_id: p.display_id.0,
        window_id: window,
        disposition: p.disposition.map(|d| d.as_ref().to_string()),
        turn: turn.turn.map(|t| t.as_ref().to_string()),
        purpose: turn.purpose.clone(),
        in_seconds: turn.in_seconds,
        at_step_end: turn.at_step_end.then_some(true),
    };
    let reply = control
        .call_cancellable(ControlMethod::SetDisposition, &req, cancel)
        .await?;
    let mut out = json!({});
    if let Some(disposition) = p.disposition {
        out["disposition"] = json!(disposition);
    }
    if let Some(t) = turn.turn {
        out["turn"] = json!(t);
    }
    if let Some(purpose) = turn.purpose {
        out["purpose"] = json!(purpose);
    }
    if let Some(in_seconds) = turn.in_seconds {
        out["in_seconds"] = json!(in_seconds);
    }
    if turn.at_step_end {
        out["at_step_end"] = json!(true);
    }
    if reply.get("handedOver") == Some(&Value::Bool(true)) {
        out["note"] = json!("The user handed this window over; it returns to them regardless.");
    }
    Ok(Output::Object(disposition_output(&reply, out)))
}

/// `set_disposition`'s result `out` for its control reply. A turn the
/// display had no say in changed nothing (#542): the turn fields go, and
/// `turn_refused` says why; a disposition written stays.
pub(super) fn disposition_output(reply: &Object, mut out: Value) -> Value {
    if let Some(why) = reply.get("turnRefused").and_then(Value::as_str)
        && let Some(object) = out.as_object_mut()
    {
        for key in ["turn", "purpose", "in_seconds", "at_step_end"] {
            object.remove(key);
        }
        object.insert("turn_refused".into(), json!(why));
    }
    out
}

pub(super) async fn window_access(
    p: WindowAccessParams,
    control: &Control,
    cancel: &CancellationToken,
) -> Result<Output, ControlError> {
    let action = p.action;
    let params = window_access_params(p)?;
    let reply = control
        .call_cancellable(ControlMethod::WindowAccess, &params, cancel)
        .await?;
    Ok(Output::Object(access_output(action.as_ref(), reply)))
}

/// `place_window`'s result: the frame the window ended with, and a note
/// when it isn't the one asked for.
pub(super) fn place_output(reply: &Object, asked: &[(&str, Option<f64>); 4]) -> Value {
    let mut out = json!({ "placed": true });
    if reply.get("handedOver") == Some(&Value::Bool(true)) {
        out["handedOver"] = json!(true);
    }
    // Which of the app's windows came, and whether from the Dock (#221)
    // or reopened from closed (#413). Who took it and under which
    // Autonomy Mode (ADR 0025): `mode` when the mode took it without a
    // Window Request.
    for key in [
        "windowId",
        "title",
        "fromDock",
        "reopened",
        "authority",
        "autonomyMode",
    ] {
        if let Some(value) = reply.get(key) {
            out[key] = value.clone();
        }
    }
    // From another of the session's displays (ADR 0016).
    if let Some(from) = reply.get("movedFrom") {
        out["moved_from"] = from.clone();
    }
    // From another agent session's display, on the user's word (ADR 0017).
    if let Some(from) = reply.get("takenFrom").and_then(Value::as_str) {
        out["taken_from"] = json!(from);
        out["note"] = json!(if reply.get("by").and_then(Value::as_str) == Some("turn") {
            format!(
                "This window came from {from}, the agent session that had it; that session is told. Pass turn: done when you finish with it."
            )
        } else {
            format!(
                "The user gave you this window, which {from} was using; that session is told. It is yours to work in now."
            )
        });
    }
    let Some(window) = reply.get("window") else {
        return out;
    };
    out["window"] = window.clone();
    let missed: Vec<String> = asked
        .iter()
        .filter_map(|(key, value)| {
            let wanted = (*value)?;
            let got = window.get(*key)?.as_f64()?;
            ((got - wanted).abs() > 1.0).then(|| format!("{key} {got} for {wanted}"))
        })
        .collect();
    if !missed.is_empty() {
        out["note"] = json!(format!(
            "The window didn't take the whole frame you asked for: {}. Apps keep to their own minimum and maximum sizes. Agent Screen constrains explicit frames to the display below the reserved menu bar strip; read window for the actual frame. For a window larger than the display, call create_display with new: true and a larger size.",
            missed.join(", ")
        ));
    } else if reply.get("frameConstrained") == Some(&Value::Bool(true)) {
        out["note"] = json!(
            "Agent Screen adjusted the frame to fit below the reserved menu bar strip. This can shrink a dimension you left out; read window for the actual frame."
        );
    }
    out
}

/// `window_access`'s control call, checked here so a mistake costs no
/// round trip: grant and return need the user's words and a target.
pub(super) fn window_access_params(
    p: WindowAccessParams,
) -> Result<WindowAccessRequest, ControlError> {
    let all = p.all.unwrap_or(false);
    let apps = p
        .apps
        .map(|items| {
            items
                .into_iter()
                .map(|s| {
                    let trimmed = s.trim().to_string();
                    if trimmed.is_empty() {
                        Err(ControlError::invalid("apps are non-empty strings"))
                    } else {
                        Ok(trimmed)
                    }
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let words = parse_user_instruction(p.user_instruction)?;
    let needs_words = || {
        ControlError::invalid(format!(
            "{} needs user_instruction: the user's words from this chat that tell you to. Without them, place_window asks the user with a card",
            p.action.as_ref()
        ))
    };
    match p.action {
        WindowAccessActionParam::Grant => {
            words.as_ref().ok_or_else(needs_words)?;
            match (all, apps.as_ref().is_some_and(|a| !a.is_empty())) {
                (true, true) => {
                    return Err(ControlError::invalid("pass apps or all: true, not both"));
                }
                (false, false) => {
                    return Err(ControlError::invalid(
                        "grant needs apps, or all: true when the user allowed every app",
                    ));
                }
                _ => {}
            }
        }
        WindowAccessActionParam::Return => {
            words.as_ref().ok_or_else(needs_words)?;
            if all == p.window_id.is_some() {
                return Err(ControlError::invalid(
                    "return needs window_id or all: true, one of them",
                ));
            }
        }
        WindowAccessActionParam::Revoke if all && apps.as_ref().is_some_and(|a| !a.is_empty()) => {
            return Err(ControlError::invalid(
                "pass apps or nothing, not all with apps",
            ));
        }
        WindowAccessActionParam::Revoke | WindowAccessActionParam::Status => {}
    }
    Ok(WindowAccessRequest {
        display_id: p.display_id.0,
        action: p.action.as_ref().to_string(),
        all,
        apps,
        window_id: p.window_id,
        user_instruction: words,
    })
}

/// `window_access`'s result: the app's status, and a word on what changed.
pub(super) fn access_output(action: &str, reply: Object) -> Value {
    let mut out = Value::Object(reply);
    let changed = out.get("changed") != Some(&Value::Bool(false));
    let stuck = out.get("stuck").is_some();
    let note = match action {
        "return" if stuck => Some(
            "The windows in returned are back where they came from. Those in stuck didn't leave your display and are still Handovers there: tell the user, and call return again if they ask. Window access no longer covers any of them until the user tells you to take them again.",
        ),
        "grant" => Some(
            "Granted on the user's words as you relayed them; Agent Screen didn't check them against the chat. place_window takes covered windows of theirs without a card while you have control.",
        ),
        "revoke" if changed => {
            Some("Revoked. Windows already on your display stay; place_window asks the user again.")
        }
        "revoke" => Some("Nothing to revoke."),
        "return" => Some(
            "Those windows are back where they came from, and window access no longer covers them until the user tells you to take them again.",
        ),
        _ => None,
    };
    if let Some(note) = note {
        out["note"] = json!(note);
    }
    // The app's warning for an older MCP says what the note says.
    if stuck && let Some(out) = out.as_object_mut() {
        out.remove("warning");
    }
    out
}

/// What `launch_app` returns: the window, or why there is none and what to
/// do next. `wasRunning` says whether the app was already running.
/// `launch_app`'s note for a window in the user's own process of a browser
/// that refuses a separate instance for agents (ADR 0022).
const SHARED_BROWSER: &str = "This window opened in the user's own browser process: Agent Screen runs a separate instance for agents only for browsers verified to work that way, such as Google Chrome. While the user works in another window of this browser, your clicks and keys here go through accessibility only, which most web pages ignore, so your work in this window may stop until the user switches to another app. For long unattended web work, launch Google Chrome.";

/// What `launch_app` says when the running app's window is with another
/// agent session, named in `turns`.
const HELD_NOTE: &str = "The app was already running, couldn't open a new window, and its window is with another agent session, named in turns (peer has it; pst is what that session is doing); nothing was created or moved. Call place_window with that window_id to ask for it, or work without it. Don't ask the user to quit the app: that session is using it.";

pub(super) fn launch_output(reply: &Value) -> Value {
    let mut out = launch_reason(reply);
    let has_window = out.get("window").is_some_and(|w| !w.is_null());
    let reason = reply.get("reason").and_then(Value::as_str);
    let outcome = reply
        .get("outcome")
        .and_then(Value::as_str)
        .and_then(agent_screen_model::launch::LaunchOutcomeKind::from_tag)
        .unwrap_or_else(|| {
            agent_screen_model::launch::LaunchOutcomeKind::from_legacy_reply(has_window, reason)
        });
    out["outcome"] = json!(outcome.as_str());
    if let Some(launch_id) = reply.get("launchId").and_then(Value::as_u64) {
        out["launch_id"] = json!(launch_id);
    }
    if reply.get("pendingLateWindow") == Some(&Value::Bool(true)) {
        out["pending_late_window"] = json!(true);
    }
    if let Some(intervention) = reply.get("intervention").and_then(Value::as_str) {
        out["intervention"] = json!(intervention);
    }
    if let Some(turns) = reply
        .get("turns")
        .filter(|t| out["window"].is_null() && t.as_array().is_some_and(|a| !a.is_empty()))
    {
        out["turns"] = turns.clone();
        if out["reason"] != "opened_as_tab" && out["reason"] != "user_intervened" {
            out["note"] = json!(HELD_NOTE);
        }
    }
    if reply.get("shared") == Some(&Value::Bool(true)) {
        out["shared"] = json!(true);
        out["note"] = json!(match out.get("note").and_then(Value::as_str) {
            Some(note) => format!("{note} {SHARED_BROWSER}"),
            None => SHARED_BROWSER.to_string(),
        });
    }
    out
}

/// `launch_app`'s note when the running app opened no window and none of its
/// windows is on the user's screen: they are on the Agent Displays the app
/// lists in `windowsOn`. The plain notes say the window is on the user's
/// screen, which sent an agent to the user for `WeChat` on a display the user
/// had made (2026-12-11).
fn windows_on_note(reason: &str, on: Option<&Value>) -> Option<String> {
    let why = match reason {
        "no_new_window" => {
            "its menus have no command that opens a plain new window, as in Calculator or Notes"
        }
        "menus_unreadable" => "Agent Screen couldn't read or use its menus",
        "app_busy" => "its New Window command is greyed out, as while it shows a dialog",
        _ => return None,
    };
    let on = on?.as_array()?;
    let entries: Vec<(&Value, String)> = on
        .iter()
        .filter_map(|d| {
            let label = d.get("display")?.as_str()?;
            let whose = match d.get("holder").and_then(Value::as_str) {
                Some("unheld") => "an Agent Display no agent session uses",
                Some("review") => "an Agent Display whose session ended, waiting for review",
                Some("mine") => "one of your other displays",
                Some("otherSession") => "another agent session's display",
                _ => "a display this Agent Screen doesn't manage",
            };
            Some((d, format!("{label} ({whose})")))
        })
        .collect();
    if entries.is_empty() {
        return None;
    }
    let places: Vec<&str> = entries.iter().map(|(_, place)| place.as_str()).collect();
    if entries
        .iter()
        .all(|(d, _)| d.get("hostedPanelsOnly") == Some(&Value::Bool(true)))
    {
        let next = hosted_panels_next(&entries);
        return Some(format!(
            "The app was already running, and only open or save panels hosted out of process are on screen on {}; {why}, so nothing was created or moved. {next}",
            places.join(" and ")
        ));
    }
    let next = if entries
        .iter()
        .all(|(d, _)| d.get("holder").and_then(Value::as_str) == Some("other"))
    {
        "Agent Screen can't move a window from a display it doesn't manage: the user can drag it to their screen, then call place_window with the app's name."
    } else {
        "Call place_window with the app's name: Agent Screen moves that window to your display or asks the user for it on a card, as the user's Autonomy Mode allows. It is not closed."
    };
    Some(format!(
        "The app was already running, and its window is not on the user's screen but on {}; {why}, so nothing was created or moved. {next}",
        places.join(" and ")
    ))
}

fn hosted_panels_next(entries: &[(&Value, String)]) -> &'static str {
    fn holder(d: &Value) -> Option<&str> {
        d.get("holder").and_then(Value::as_str)
    }
    let plural_displays = entries.len() > 1;
    let has_other_session = entries
        .iter()
        .any(|(d, _)| holder(d) == Some("otherSession"));
    let all_other_session = entries
        .iter()
        .all(|(d, _)| holder(d) == Some("otherSession"));
    let all_unmanaged = entries
        .iter()
        .all(|(d, _)| matches!(holder(d), Some("other") | None));
    let has_review = entries.iter().any(|(d, _)| holder(d) == Some("review"));
    let has_own = entries
        .iter()
        .any(|(d, _)| matches!(holder(d), Some("unheld" | "mine")));
    let has_unmanaged = entries
        .iter()
        .any(|(d, _)| matches!(holder(d), Some("other") | None));

    if all_other_session {
        "Agent Screen cannot move hosted open or save panels with place_window; wait for the other agent session to finish, or open a regular window of the app."
    } else if all_unmanaged {
        if plural_displays {
            "Agent Screen cannot move hosted open or save panels or windows on displays it doesn't manage; open a regular window of the app or ask the user to dismiss the panels on those displays."
        } else {
            "Agent Screen cannot move hosted open or save panels or windows on displays it doesn't manage; open a regular window of the app or ask the user to dismiss the panels on that display."
        }
    } else if has_other_session {
        match (has_own, has_review) {
            (true, true) => {
                "Agent Screen cannot move hosted open or save panels with place_window; wait for the other agent session to finish on its display, dismiss panels only on your displays, ask the user to review and dismiss panels on ended displays, or open a regular window of the app."
            }
            (true, false) => {
                "Agent Screen cannot move hosted open or save panels with place_window; wait for the other agent session to finish on its display, dismiss panels only on your displays, or open a regular window of the app."
            }
            (false, true) => {
                "Agent Screen cannot move hosted open or save panels with place_window; wait for the other agent session to finish on its display, ask the user to review and dismiss panels on ended displays, or open a regular window of the app."
            }
            (false, false) => {
                "Agent Screen cannot move hosted open or save panels with place_window; wait for the other agent session to finish on its display, ask the user to dismiss panels on unmanaged displays, or open a regular window of the app."
            }
        }
    } else if has_review && has_own {
        "Agent Screen cannot move hosted open or save panels with place_window; dismiss panels on your displays, ask the user to review and dismiss panels on ended displays, or open a regular window of the app."
    } else if has_review {
        if plural_displays {
            "Agent Screen cannot move hosted open or save panels with place_window; ask the user to review and dismiss them on those displays, or open a regular window of the app."
        } else {
            "Agent Screen cannot move hosted open or save panels with place_window; ask the user to review and dismiss them on that display, or open a regular window of the app."
        }
    } else if has_unmanaged {
        "Agent Screen cannot move hosted open or save panels with place_window; dismiss panels on your displays, ask the user to dismiss panels on unmanaged displays, or open a regular window of the app."
    } else if plural_displays {
        "Agent Screen cannot move hosted open or save panels with place_window; dismiss them on those displays, or open a regular window of the app."
    } else {
        "Agent Screen cannot move hosted open or save panels with place_window; dismiss them on that display, or open a regular window of the app."
    }
}

fn launch_reason(reply: &Value) -> Value {
    let was_running = reply
        .get("wasRunning")
        .cloned()
        .unwrap_or(Value::Bool(false));
    match reply.get("window") {
        Some(window) if !window.is_null() => match reply.get("reason").and_then(|r| r.as_str()) {
            Some("already_running") => json!({
                "window": window,
                "wasRunning": true,
                "reason": "already_running",
                "note": "The app was already running on your display and allows only one instance: the new one quit and passed its arguments and environment to the running one. This is the running instance's window; nothing new started.",
            }),
            Some("recovered") => json!({
                "window": window,
                "wasRunning": true,
                "reason": "recovered",
                "note": "The app's window wasn't on the user's screen (closed, minimized, hidden or on another macOS Space), so Agent Screen brought it onto your display without asking. Take a screenshot before you act.",
            }),
            Some("display_window") => json!({
                "window": window,
                "wasRunning": true,
                "reason": "display_window",
                "note": "The app can't open a new window, so the URL opened in its window already on your display. Take a screenshot before you act.",
            }),
            _ => json!({ "window": window, "wasRunning": was_running }),
        },
        _ => {
            let reason =
                reply
                    .get("reason")
                    .and_then(|r| r.as_str())
                    .unwrap_or_else(|| match reply.get("outcome").and_then(Value::as_str) {
                        Some("user_intervened") => "user_intervened",
                        Some("timed_out") => "settle_timeout",
                        Some("unsupported") => "unsupported",
                        Some("failed") => "failed",
                        _ => "still_starting",
                    });
            if reason == "opened_as_tab" {
                let location = match reply.get("tabOnAgentDisplay").and_then(Value::as_bool) {
                    Some(true) => "another Agent Display",
                    Some(false) => "the user's screen",
                    None => "another display",
                };
                let outcome = if reply.get("tabClosed") == Some(&Value::Bool(true)) {
                    "Agent Screen closed only the extra tab. If allowed, call place_window to request the existing window, or tell the user."
                } else {
                    "Agent Screen could not confirm that the extra tab closed. Tell the user before continuing."
                };
                let note = format!(
                    "The app opened the new document as a tab in an existing window on {location}. Nothing was moved. {outcome}"
                );
                return json!({ "window": null, "wasRunning": was_running, "reason": reason, "note": note });
            }
            let note = launch_no_window_note(reason, reply);
            let away = windows_on_note(reason, reply.get("windowsOn"));
            let note = away.as_deref().unwrap_or(note);
            let mut out = json!({ "window": null, "wasRunning": was_running, "reason": reason, "note": note });
            if let Some(on) = reply.get("windowsOn") {
                out["windowsOn"] = on.clone();
            }
            out
        }
    }
}

fn launch_no_window_note(reason: &str, reply: &Value) -> &'static str {
    match reason {
        "existing_window" => {
            "The app was already running and opened the file in a window it already had, which may be the user's; nothing moved. If you need that window, call place_window with its id: Agent Screen moves that window to your display or asks the user for it on a card, as the user's Autonomy Mode allows."
        }
        "just_started" => {
            "The app started moments ago, by the user or another agent, and isn't ready to open a window yet; nothing moved. Wait a few seconds and call launch_app again. Don't ask the user to quit it: its first window may be someone's work."
        }
        "no_new_window" => {
            "The app was already running with a window open on the user's screen, and its menus have no command that opens a plain new window, as in Calculator or Notes; nothing was created or moved. Call place_window with the app's name: Agent Screen moves that window to your display or asks the user for it on a card, as the user's Autonomy Mode allows. If the user told you in this chat to take that window, pass their words as user_instruction: it moves without a card. A closed, minimized, hidden or other-Space window would have come onto your display by itself. Once all its windows are on your display, launch_app with open opens a URL in its window."
        }
        "reopen_failed" => {
            "The app is running with no window open anywhere, and reopening it in the background (the reopen event, open -g, then its Window menu) showed none; nothing moved. Call launch_app again in a few seconds, or launch_app with open to have it open a file or URL in a new window."
        }
        "reopen_needs_consent" => {
            "The app is running with no window open, and its window is a Protected App's or one the user keeps or took back, so Agent Screen didn't reopen it without their word; nothing moved. Ask the user to open it, then call place_window with the app's name: Agent Screen asks them for it."
        }
        "menus_unreadable" => {
            "The app was already running with a window open on the user's screen, and Agent Screen couldn't read or use its menus, so it didn't ask for a window; nothing moved. Call place_window with the app's name: Agent Screen moves that window to your display or asks the user for it on a card, as the user's Autonomy Mode allows. If the user told you in this chat to take that window, pass their words as user_instruction: it moves without a card. Once all its windows are on your display, launch_app with open opens a URL in its window."
        }
        "app_busy" => {
            "The app was already running with a window open on the user's screen, and its New Window command is greyed out, as while it shows a dialog; nothing moved. Call place_window with the app's name: Agent Screen moves that window to your display or asks the user for it on a card, as the user's Autonomy Mode allows. If the user told you in this chat to take that window, pass their words as user_instruction: it moves without a card. Or call launch_app again once the dialog is gone."
        }
        "still_opening" => {
            "The app was already running and hadn't shown the file yet. When a window showing the file opens in the next 30 s, it moves onto your display; call list_windows to check. A window the user opens meanwhile stays theirs. If none comes, ask the user to hand the window over."
        }
        "undescribed_window" => {
            "The app opened a window whose accessibility description was not ready yet. Agent Screen is watching for it to become readable over the next 30 s unless the user intervenes; call list_windows to check."
        }
        "settle_timeout" | "timed_out" => {
            if reply.get("pendingLateWindow") == Some(&Value::Bool(true)) {
                "The app did not show a window before the settle budget elapsed. Agent Screen is still tracking this launch for a late-arriving window over the next 30 s unless the user intervenes or the display ends; call list_windows to check, or list_windows with strays: true to request a window."
            } else {
                "The app did not show a window before the launch timeout elapsed; nothing moved. Call launch_app again or list_windows with strays: true to inspect windows on the user's screen."
            }
        }
        "user_intervened" => match reply.get("intervention").and_then(Value::as_str) {
            Some("display_takeover") => {
                "The user took over this display during launch settlement, so Agent Screen stopped claiming windows for this request. Call wait_for_control before retrying."
            }
            Some("window_taken_back") => {
                "The user took a window back during launch settlement, so Agent Screen stopped claiming late windows for this request. Call place_window if you still need it."
            }
            Some("display_closed_by_user") => {
                "The user closed the display during launch settlement, so this launch ended and no late windows will be claimed."
            }
            _ => {
                "The user intervened in the app during launch settlement, so Agent Screen left any new window on the user's screen and will not claim late windows for this request. Call place_window if you need the user's window."
            }
        },
        "unsupported" => {
            "This launch target or mode is unsupported on this display; nothing was created or moved. Call place_window if the app already has a window you can request."
        }
        "failed" => {
            "The launch failed before a window appeared on your display; nothing moved. Check the app name and display state before retrying."
        }
        _ => {
            "The app is still starting. Its first window in the next 30 s moves onto the display, unless the user opens it themselves or takes the app back; call list_windows to check, and list_windows with strays: true for a window to place_window."
        }
    }
}

/// What a result's `strayed` windows are: new windows of the agent's apps
/// that stayed on the user's screen, because the user was using the app
/// too or nobody had just acted.
pub(super) fn strayed_note(result: &serde_json::Map<String, Value>) -> String {
    let mut note = String::new();
    for w in result
        .get("strayed")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let app = w.get("app").and_then(Value::as_str).unwrap_or("app");
        let id = w.get("windowId").cloned().unwrap_or(Value::Null);
        let next = if w.get("placeable") == Some(&Value::Bool(true)) {
            "If your action opened it, call place_window with that id."
        } else {
            "If you need it, call place_window with that id: Agent Screen moves it or asks the user for it, as the user's Autonomy Mode allows."
        };
        write!(
            note,
            " A new {app} window, {id}, opened on the user's screen and stayed there: the user was using the app too, or it opened long after your last action. {next}"
        )
        .ok();
    }
    note
}
