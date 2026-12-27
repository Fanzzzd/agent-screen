//! Control-socket reply formatting and user-facing launch error builders.

use super::super::screenshot::{display_scale, in_shot};
use super::Launched;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::model::DisplayId;
use agent_screen_model::launch::LaunchOutcomeKind;
use agent_screen_model::window_turn;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};

/// Build the ADR 0005 control-socket JSON reply for `launch_app`, preserving
/// all legacy fields while surfacing structured typed Launch Coordinator state.
pub(super) fn build_launch_reply(
    core: &Entity<Core>,
    id: DisplayId,
    launched: Launched,
    bundle: Option<&str>,
    cx: &mut AsyncApp,
) -> Value {
    let scale = display_scale(core, id, cx);
    let started_pid = launched.pid.filter(|pid| {
        core.read_with(cx, |c, _| {
            c.displays.get(id).is_some_and(|d| d.started.contains(pid))
        })
    });
    let app_note = bundle
        .and_then(|id| crate::state::store().app_note(id))
        .map(|n| n.to_json());
    build_launch_reply_value(launched, scale, bundle, app_note, started_pid)
}

pub(super) fn build_launch_reply_value(
    launched: Launched,
    scale: f64,
    bundle: Option<&str>,
    app_note: Option<Value>,
    started_pid: Option<i32>,
) -> Value {
    let mut reply = match launched.window {
        Some(w) => json!({
            "window": in_shot(w.json(), scale),
            "wasRunning": launched.was_running,
            "reason": launched.reason,
            "outcome": launched.outcome.as_str(),
        }),
        None => json!({
            "wasRunning": launched.was_running,
            "reason": launched.reason,
            "outcome": launched.outcome.as_str(),
        }),
    };
    if let Some(launch_id) = launched.launch_id {
        reply["launchId"] = json!(launch_id.get());
    }
    if launched.pending_late_window {
        reply["pendingLateWindow"] = json!(true);
    }
    if let Some(intervention) = launched.intervention {
        reply["intervention"] = json!(intervention.as_str());
    }
    if let Some(tab) = launched.tab {
        reply["tabClosed"] = json!(tab.closed);
        reply["tabOnAgentDisplay"] = json!(tab.display.is_some());
    }
    if launched.shared {
        reply["shared"] = json!(true);
    }
    if !launched.windows_on.is_empty() {
        reply["windowsOn"] = launched
            .windows_on
            .iter()
            .map(|d| {
                let mut entry = json!({
                    "display": d.label,
                    "holder": d.holder.tag(),
                });
                if d.hosted_panels_only {
                    entry["hostedPanelsOnly"] = json!(true);
                }
                entry
            })
            .collect();
    }
    if let Some(bundle) = bundle {
        reply["bundleId"] = json!(bundle);
    }
    if let Some(note) = app_note {
        reply["appNote"] = note;
    }
    if let Some(turn) = &launched.turns {
        reply["turns"] = window_turn::value(std::slice::from_ref(turn));
    }
    if let Some(pid) = started_pid {
        reply["pid"] = json!(pid);
    }
    reply
}

pub(super) fn url_not_opened(name: &str, turns: Option<window_turn::Entry>) -> ControlError {
    let mut text = match &turns {
        Some(turn) => format!(
            "{name} opened no new window, so the URL was not opened. Another agent session has its window {}: call place_window with that window_id to ask for it, then call launch_app again with the same open. Don't ask the user to quit {name}.",
            turn.w
        ),
        None => format!(
            "{name} opened no new window, so the URL was not opened. Call place_window with app {name} to bring its window onto the display, then call launch_app again with the same open. Don't ask the user to quit {name}."
        ),
    };
    if let Some(turn) = turns {
        text.push('\n');
        text.push_str(&window_turn::line(&[turn]));
    }
    ControlError::failed(text)
}

pub(super) fn too_busy_to_describe(name: &str, url_waits: bool) -> ControlError {
    ControlError::failed(format!(
        "{name} made a new window but was too busy to say what it is within {} s{}. Agent Screen moves that window onto this display once {name} answers, unless the user acts in {name} first: call list_windows in a few seconds, then act in it",
        super::watch::UNDESCRIBED_WAIT.as_secs(),
        if url_waits {
            ", so the URL was not opened in it"
        } else {
            ""
        }
    ))
}

#[expect(
    clippy::fn_params_excessive_bools,
    reason = "maps settle outcome flags directly to LaunchOutcomeKind and legacy reason"
)]
pub(super) fn classify_no_window_outcome(
    was_running: bool,
    cold_watching: bool,
    had_reopen: bool,
    reopen_refusal: Option<&'static str>,
    asked_for_window: bool,
    shown_already: bool,
    watching: bool,
) -> (LaunchOutcomeKind, &'static str, bool) {
    if !was_running {
        (
            LaunchOutcomeKind::RequestedPending,
            "still_starting",
            cold_watching,
        )
    } else if had_reopen {
        let r = reopen_refusal.unwrap_or("reopen_failed");
        (
            LaunchOutcomeKind::from_legacy_reply(false, Some(r)),
            r,
            false,
        )
    } else if asked_for_window {
        (LaunchOutcomeKind::TimedOut, "settle_timeout", false)
    } else if shown_already {
        (LaunchOutcomeKind::Unsupported, "existing_window", false)
    } else {
        (
            LaunchOutcomeKind::RequestedPending,
            "still_opening",
            watching,
        )
    }
}
