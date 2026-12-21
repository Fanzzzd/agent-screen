//! Bridges `apps/macos` launch execution and late-window watchers to
//! `agent_screen_model::launch::LaunchCoordinator`.

use super::super::displays::lifetime::ended_during_lifetime_in;
use super::super::displays::sync_user_made;
use super::super::screenshot::{display_scale, in_shot};
use super::super::windows::strays::undecided;
use super::Launched;
use crate::control::server::ControlError;
use crate::core::{Core, DroppedLaunch};
use crate::mac::windows;
use crate::model::{DisplayId, DisplayKind, WindowId};
use agent_screen_model::launch::{
    BeginError, FailureKind, LateWindowProbe, LateWindowVerdict, LaunchApp, LaunchId, LaunchMode,
    LaunchOutcome, LaunchOutcomeKind, LaunchSpec, LaunchedKind, PendingReason, TimeoutStage,
    UnsupportedReason, UserIntervention,
};
use agent_screen_model::window_turn;
use gpui::{AsyncApp, Entity};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// RAII ownership guard for an in-flight launch ticket. If the async launch
/// future drops mid-await (client disconnect or cancellation), `Drop` queues
/// cleanup on `Core::dropped_launches` so bundle slots and paused catches never
/// leak.
pub(super) struct LaunchTicket {
    pub(super) id: LaunchId,
    pub(super) display_lifetime: u64,
    dropped: Arc<Mutex<Vec<DroppedLaunch>>>,
    paused_pids: Vec<i32>,
    armed: bool,
}

impl LaunchTicket {
    #[cfg(test)]
    pub(super) fn for_test(
        id: LaunchId,
        display_lifetime: u64,
        dropped: Arc<Mutex<Vec<DroppedLaunch>>>,
    ) -> Self {
        Self {
            id,
            display_lifetime,
            dropped,
            paused_pids: Vec::new(),
            armed: true,
        }
    }

    pub(super) fn set_paused_pids(&mut self, pids: Vec<i32>) {
        self.paused_pids = pids;
    }

    pub(super) fn disarm(&mut self) -> Vec<i32> {
        self.armed = false;
        std::mem::take(&mut self.paused_pids)
    }
}

impl Drop for LaunchTicket {
    fn drop(&mut self) {
        if self.armed {
            self.dropped.lock().push(DroppedLaunch {
                id: self.id,
                paused_pids: std::mem::take(&mut self.paused_pids),
            });
        }
    }
}

pub(super) fn duration_ms(span: Duration) -> u64 {
    u64::try_from(span.as_millis()).unwrap_or(u64::MAX)
}

pub(super) fn deadline_from_now(core: &Core, span: Duration) -> u64 {
    core.elapsed_ms().saturating_add(duration_ms(span))
}

pub(super) fn deadline_from_instant(core: &Core, started: Instant, span: Duration) -> u64 {
    let remaining = span.saturating_sub(started.elapsed());
    core.elapsed_ms().saturating_add(duration_ms(remaining))
}

/// Register a launch attempt and claim its bundle serialization slot in
/// `Core::launches`. Aborts immediately if the target display ends or enters
/// Takeover while waiting for another session's launch of the same bundle.
#[expect(
    clippy::too_many_arguments,
    reason = "ticket registration captures display, app bundle metadata, target, and mode flags"
)]
pub(super) async fn claim_launch_ticket(
    core: &Entity<Core>,
    id: DisplayId,
    name: &str,
    path: &Path,
    bundle_id: Option<String>,
    target: Option<&str>,
    requested_args_or_env: bool,
    mode: LaunchMode,
    cx: &mut AsyncApp,
) -> Result<LaunchTicket, ControlError> {
    let (lifetime, session_key, dropped) = core.update(cx, |c, _| {
        c.drain_dropped_launches();
        let Some(d) = c.displays.get(id) else {
            return Err(ended_during_lifetime_in(c, id, None));
        };
        if d.is_ended() {
            return Err(ended_during_lifetime_in(
                c,
                id,
                Some((d.kind, d.lifetime)),
            ));
        }
        if d.takeover {
            return Err(ControlError::takeover(format!(
                "the user is operating display {id}. Call wait_for_control to wait until they hand it back."
            )));
        }
        Ok((
            d.lifetime,
            d.owner.as_ref().map(|o| o.session_key.clone()),
            Arc::clone(&c.dropped_launches),
        ))
    })?;

    let spec = LaunchSpec {
        display_id: id,
        display_lifetime: lifetime,
        session_key,
        app: LaunchApp {
            name: name.into(),
            path: Some(path.to_string_lossy().into_owned()),
            bundle_id,
            pid: None,
        },
        target: target.map(String::from),
        mode,
        requested_args_or_env,
    };

    for _ in 0..450 {
        let attempt = core.update(cx, |c, _| {
            c.drain_dropped_launches();
            if !c.displays.is_same_live_display(id, lifetime) {
                return Err(ended_during_lifetime_in(
                    c,
                    id,
                    Some((DisplayKind::Virtual, lifetime)),
                ));
            }
            if c.displays.get(id).is_some_and(|d| d.takeover) {
                let now_ms = c.elapsed_ms();
                c.launches.record_terminal(
                    spec.clone(),
                    LaunchOutcome::UserIntervened {
                        intervention: UserIntervention::DisplayTakeover,
                    },
                    now_ms,
                );
                return Err(ControlError::takeover(format!(
                    "the user is operating display {id}. Call wait_for_control to wait until they hand it back."
                )));
            }
            let now_ms = c.elapsed_ms();
            Ok(c.launches.try_begin(spec.clone(), now_ms))
        })?;
        match attempt {
            Ok(launch_id) => {
                return Ok(LaunchTicket {
                    id: launch_id,
                    display_lifetime: lifetime,
                    dropped,
                    paused_pids: Vec::new(),
                    armed: true,
                });
            }
            Err(BeginError::SlotBusy { .. }) => {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
            }
        }
    }

    core.update(cx, |c, _| {
        let now_ms = c.elapsed_ms();
        c.launches.record_terminal(
            spec,
            LaunchOutcome::TimedOut {
                stage: TimeoutStage::LaunchSlot,
            },
            now_ms,
        );
    });
    Err(ControlError::failed(format!(
        "another session is still launching {name}; try again shortly"
    )))
}

pub(super) fn record_reservation_refused(
    core: &Entity<Core>,
    launch_id: LaunchId,
    message: &str,
    cx: &mut AsyncApp,
) {
    let reason = message.to_string();
    core.update(cx, |c, _| {
        let now_ms = c.elapsed_ms();
        let _ = c
            .launches
            .finish_failed(launch_id, FailureKind::ReservationRefused, reason, now_ms)
            .ok();
    });
}

pub(super) fn record_pid_start_failure(
    core: &Entity<Core>,
    launch_id: LaunchId,
    locked: bool,
    message: &str,
    cx: &mut AsyncApp,
) {
    let reason = message.to_string();
    core.update(cx, |c, _| {
        let now_ms = c.elapsed_ms();
        if locked {
            let _ = c
                .launches
                .finish_failed(launch_id, FailureKind::ScreenLocked, reason, now_ms)
                .ok();
        } else {
            let _ = c
                .launches
                .finish_timed_out(launch_id, TimeoutStage::ProcessStart, None, now_ms)
                .ok();
        }
    });
}

pub(super) struct BoundProcess<'a> {
    pub(super) pid: i32,
    pub(super) bundle_id: Option<String>,
    pub(super) was_running: bool,
    pub(super) mode: LaunchMode,
    pub(super) document: Option<&'a Path>,
}

/// Bind process metadata to an active launch ticket once the target pid is known.
pub(super) fn bind_launch_process(
    core: &Entity<Core>,
    launch_id: LaunchId,
    process: BoundProcess<'_>,
    cx: &mut AsyncApp,
) {
    let doc = process.document.map(|d| d.to_string_lossy().into_owned());
    core.update(cx, |c, _| {
        let _ = c
            .launches
            .bind_process(
                launch_id,
                process.pid,
                process.bundle_id,
                process.was_running,
                process.mode,
            )
            .ok();
        if doc.is_some() {
            let _ = c.launches.bind_document(launch_id, doc).ok();
        }
    });
}

/// Record a coordinator outcome and release the bundle slot and paused catches
/// when `launch` finishes.
pub(super) fn settle_launch_ticket(
    core: &Entity<Core>,
    ticket: &mut LaunchTicket,
    mut result: Result<Launched, ControlError>,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    let launch_id = ticket.id;
    let pids = ticket.disarm();
    core.update(cx, |c, _| {
        c.pause_kept_catches(&pids, false);
        let now_ms = c.elapsed_ms();
        match &mut result {
            Ok(launched) => {
                launched.launch_id = Some(launch_id);
                // If user intervention happened asynchronously while the RPC
                // returned with no window placed, preserve the coordinator's
                // UserIntervened verdict.
                if launched.window.is_none()
                    && let Some(intervention) = c.launches.user_intervention(launch_id)
                {
                    launched.outcome = LaunchOutcomeKind::UserIntervened;
                    launched.reason = Some("user_intervened");
                    launched.intervention = Some(intervention);
                    launched.pending_late_window = false;
                    return;
                }
                sync_ok_outcome(c, launch_id, launched, now_ms);
            }
            Err(err) => {
                if c.launches
                    .get(launch_id)
                    .is_some_and(agent_screen_model::launch::LaunchRequest::is_in_flight)
                {
                    let kind = classify_error_kind(err);
                    let _ = c
                        .launches
                        .finish_failed(launch_id, kind, err.message.clone(), now_ms)
                        .ok();
                }
            }
        }
    });
    result
}

fn sync_ok_outcome(c: &mut Core, launch_id: LaunchId, launched: &Launched, now_ms: u64) {
    let is_in_flight = c
        .launches
        .get(launch_id)
        .is_some_and(agent_screen_model::launch::LaunchRequest::is_in_flight);
    if !is_in_flight {
        return;
    }
    match launched.outcome {
        LaunchOutcomeKind::Launched => {
            let kind = match launched.reason {
                Some("already_running") => LaunchedKind::AlreadyRunning,
                Some("recovered") => LaunchedKind::Recovered,
                Some("display_window") => LaunchedKind::DisplayWindow,
                _ => LaunchedKind::NewWindow,
            };
            let wid = launched.window.as_ref().map(|w| w.target.window_id);
            let pid = launched
                .pid
                .or_else(|| launched.window.as_ref().map(|w| w.target.pid));
            let _ = c
                .launches
                .finish_launched(launch_id, kind, wid, pid, None, now_ms)
                .ok();
        }
        LaunchOutcomeKind::Unsupported => {
            let reason = match launched.reason {
                Some("no_new_window") => UnsupportedReason::NoNewWindow,
                Some("menus_unreadable") => UnsupportedReason::MenusUnreadable,
                Some("opened_as_tab") => UnsupportedReason::OpenedAsTab,
                Some("existing_window") => UnsupportedReason::ExistingWindow,
                Some("reopen_needs_consent") => UnsupportedReason::ReopenNeedsConsent,
                Some("single_instance_with_args") => UnsupportedReason::SingleInstanceWithArgs,
                Some("agents_instance_with_args") => UnsupportedReason::AgentsInstanceWithArgs,
                other => UnsupportedReason::Other(other.unwrap_or("unsupported").into()),
            };
            let _ = c
                .launches
                .finish_unsupported(launch_id, reason, now_ms)
                .ok();
        }
        LaunchOutcomeKind::RequestedPending => {
            let reason = match launched.reason {
                Some("still_opening") => PendingReason::StillOpening,
                Some("just_started") => PendingReason::JustStarted,
                Some("app_busy") => PendingReason::AppBusy,
                Some("undescribed_window") => PendingReason::UndescribedWindow,
                _ => PendingReason::StillStarting,
            };
            let _ = c
                .launches
                .finish_pending(launch_id, reason, None, None)
                .ok();
        }
        LaunchOutcomeKind::TimedOut => {
            let stage = match launched.reason {
                Some("reopen_failed") => TimeoutStage::ReopenExhausted,
                Some("process_start_timeout") => TimeoutStage::ProcessStart,
                Some("launch_slot_timeout") => TimeoutStage::LaunchSlot,
                _ => TimeoutStage::SettleWindow,
            };
            let _ = c
                .launches
                .finish_timed_out(launch_id, stage, None, now_ms)
                .ok();
        }
        LaunchOutcomeKind::UserIntervened => {
            let intervention = launched
                .intervention
                .unwrap_or(UserIntervention::UserActedInApp);
            let _ = c
                .launches
                .finish_user_intervened(launch_id, intervention, now_ms)
                .ok();
        }
        LaunchOutcomeKind::Failed => {
            let reason = launched.reason.unwrap_or("launch failed");
            let _ = c
                .launches
                .finish_failed(launch_id, FailureKind::Other, reason, now_ms)
                .ok();
        }
    }
}

fn classify_error_kind(err: &ControlError) -> FailureKind {
    match err.code {
        "not_found" => FailureKind::AppNotFound,
        "invalid" => FailureKind::AmbiguousApp,
        "locked" => FailureKind::ScreenLocked,
        "ended" => FailureKind::DisplayEnded,
        "app_busy" => FailureKind::AppTurnBusy,
        _ => FailureKind::Other,
    }
}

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
    let app_note = crate::app_notes::reply_value(bundle);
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
            .map(|(label, holder)| json!({ "display": label, "holder": holder.tag() }))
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

/// Check whether a launch request's late-window watch has been cancelled by
/// user intervention, Takeover, display end, or lifetime change.
pub(super) fn is_late_watch_cancelled(
    core: &Entity<Core>,
    launch_id: LaunchId,
    id: DisplayId,
    lifetime: u64,
    cx: &AsyncApp,
) -> bool {
    core.read_with(cx, |c, _| {
        let Some(d) = c.displays.get(id) else {
            return true;
        };
        if !c.displays.is_same_live_display(id, lifetime) || d.takeover {
            return true;
        }
        c.launches
            .get(launch_id)
            .is_none_or(agent_screen_model::launch::LaunchRequest::is_late_window_revoked)
    })
}

/// Pure OS-free inputs gathered off-thread before querying `Core::launches`
/// for ADR 0007 late-window authorization.
#[derive(Clone, Copy)]
pub(super) struct LateWindowCheck {
    pub(super) display_id: DisplayId,
    pub(super) display_lifetime: u64,
    pub(super) pid: i32,
    pub(super) window_id: WindowId,
    pub(super) seen: Option<agent_screen_model::new_window::Seen>,
    pub(super) document_matches: Option<bool>,
}

/// Evaluate whether a late-arriving window may be adopted by `launch_id`,
/// combining `Core`'s live display / user-window state with ADR 0007 rules in
/// `LaunchCoordinator`.
pub(super) fn evaluate_late_window_on_core(
    core: &Entity<Core>,
    launch_id: LaunchId,
    check: LateWindowCheck,
    cx: &mut AsyncApp,
) -> LateWindowVerdict {
    core.update(cx, |c, _| {
        sync_user_made(c, check.display_id);
        let (display_live, display_takeover, is_user_window) =
            match c.displays.get(check.display_id) {
                Some(d) => {
                    let live = c
                        .displays
                        .is_same_live_display(check.display_id, check.display_lifetime);
                    let user_win = d.user_made.contains(&check.window_id)
                        || d.returned.contains(&check.window_id)
                        || d.released.contains(&check.pid)
                        || c.autonomy.kept.contains(check.window_id)
                        || undecided(c, check.display_id, check.window_id)
                        || windows::is_users(check.window_id);
                    (live, d.takeover, user_win)
                }
                None => (false, false, false),
            };
        let (user_acted, other_display_active, only_on_display) = match check.seen {
            Some(facts) => (
                facts.user,
                !facts.agent && !facts.only_here && !facts.user,
                facts.only_here,
            ),
            None => (false, false, false),
        };
        let probe = LateWindowProbe {
            display_id: check.display_id,
            display_lifetime: check.display_lifetime,
            display_live,
            display_takeover,
            pid: check.pid,
            window_id: check.window_id,
            now_ms: c.elapsed_ms(),
            user_acted,
            other_display_active,
            only_on_display,
            is_user_window,
            document_matches: check.document_matches,
            was_pre_existing: false,
        };
        c.launches.evaluate_late_window(launch_id, &probe)
    })
}

pub(super) fn confirm_late_window_on_core(
    core: &Entity<Core>,
    launch_id: LaunchId,
    window_id: WindowId,
    cx: &mut AsyncApp,
) {
    core.update(cx, |c, _| {
        let now_ms = c.elapsed_ms();
        let _ = c
            .launches
            .confirm_late_window(launch_id, window_id, now_ms)
            .ok();
    });
}

pub(super) fn expire_pending_on_core(core: &Entity<Core>, launch_id: LaunchId, cx: &mut AsyncApp) {
    core.update(cx, |c, _| {
        let now_ms = c.elapsed_ms();
        c.launches.expire_pending_request(launch_id, now_ms);
    });
}

pub(super) fn note_user_intervened_on_core(
    core: &Entity<Core>,
    launch_id: LaunchId,
    intervention: UserIntervention,
    cx: &mut AsyncApp,
) {
    core.update(cx, |c, _| {
        let now_ms = c.elapsed_ms();
        c.launches
            .note_user_intervened(launch_id, intervention, now_ms);
    });
}

/// Detect why a cold-start placement was cancelled (`Placement::Cancelled`):
/// display ended, Takeover, or user interaction in the launching app.
pub(super) fn classify_cancellation(
    core: &Entity<Core>,
    launch_id: LaunchId,
    id: DisplayId,
    lifetime: u64,
    cx: &AsyncApp,
) -> Result<UserIntervention, ControlError> {
    core.read_with(cx, |c, _| {
        if !c.displays.is_same_live_display(id, lifetime) {
            return Err(ended_during_lifetime_in(
                c,
                id,
                Some((DisplayKind::Virtual, lifetime)),
            ));
        }
        if let Some(intervention) = c.launches.user_intervention(launch_id) {
            return Ok(intervention);
        }
        if c.displays.get(id).is_some_and(|d| d.takeover) {
            return Ok(UserIntervention::DisplayTakeover);
        }
        Ok(UserIntervention::UserActedInApp)
    })
}

/// Check if a display already has an active `UserIntervention` recorded on
/// `launch_id` (e.g. Takeover or Take Back during settlement).
pub(super) fn active_user_intervention(
    core: &Entity<Core>,
    launch_id: LaunchId,
    id: DisplayId,
    lifetime: u64,
    cx: &AsyncApp,
) -> Option<UserIntervention> {
    core.read_with(cx, |c, _| {
        if let Some(intervention) = c.launches.user_intervention(launch_id) {
            return Some(intervention);
        }
        if c.displays
            .get(id)
            .is_some_and(|d| d.lifetime == lifetime && d.takeover)
        {
            return Some(UserIntervention::DisplayTakeover);
        }
        None
    })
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
