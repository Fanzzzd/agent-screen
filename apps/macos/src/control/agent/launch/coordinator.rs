//! Bridges `apps/macos` launch execution and late-window watchers to
//! `agent_screen_model::launch::LaunchCoordinator`.

use super::super::displays::lifetime::ended_during_lifetime_in;
use super::super::displays::sync_user_made;
use super::super::windows::strays::undecided;
use super::Launched;
use crate::control::server::ControlError;
use crate::core::{Core, DroppedLaunch};
use crate::mac::catch::MoveGuard;
use crate::mac::windows;
use crate::model::{DisplayId, DisplayKind, WindowId};
use agent_screen_model::launch::{
    BeginError, FailureKind, LateWindowProbe, LateWindowVerdict, LaunchApp, LaunchCoordinator,
    LaunchId, LaunchMode, LaunchOutcome, LaunchOutcomeKind, LaunchSpec, LaunchTransitionError,
    LaunchedKind, PendingReason, ProcessIdentity, TimeoutStage, UnsupportedReason,
    UserIntervention,
};
use gpui::{AsyncApp, Entity};
use parking_lot::Mutex;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// RAII ownership guard for an in-flight launch ticket. If the async launch
/// future drops mid-await (client disconnect or cancellation), `Drop` queues
/// cleanup on `Core::dropped_launches` so bundle slots and paused catches never
/// leak.
pub(super) struct LaunchTicket {
    pub(super) id: LaunchId,
    pub(super) display_id: DisplayId,
    pub(super) display_lifetime: u64,
    dropped: Arc<Mutex<Vec<DroppedLaunch>>>,
    paused_pids: Vec<i32>,
    armed: bool,
}

impl LaunchTicket {
    #[cfg(test)]
    pub(super) fn for_test(
        id: LaunchId,
        display_id: DisplayId,
        display_lifetime: u64,
        dropped: Arc<Mutex<Vec<DroppedLaunch>>>,
    ) -> Self {
        Self {
            id,
            display_id,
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
            let res = c.launches.try_begin(spec.clone(), now_ms);
            if let Ok(launch_id) = res {
                let _ = c.register_launch_auth(launch_id, id, lifetime);
            }
            Ok(res)
        })?;
        match attempt {
            Ok(launch_id) => {
                return Ok(LaunchTicket {
                    id: launch_id,
                    display_id: id,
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

/// Build a thread-safe revocable [`MoveGuard`] for `launch_id` bound to its
/// original `(id, display_lifetime)`. Fails closed if the display ended,
/// entered Takeover, or the launch was revoked.
pub(super) fn launch_move_guard(
    core: &Entity<Core>,
    launch_id: LaunchId,
    id: DisplayId,
    display_lifetime: u64,
    user_since: Option<(i32, Instant)>,
    check_live_process: bool,
    cx: &mut AsyncApp,
) -> MoveGuard {
    let handle = core.update(cx, |c, _| {
        if !c.displays.is_same_live_display(id, display_lifetime)
            || c.displays.get(id).is_none_or(|d| d.takeover)
        {
            return None;
        }
        let req = c.launches.get(launch_id)?;
        if req.display_id != id
            || req.display_lifetime != display_lifetime
            || req.is_late_window_revoked()
        {
            return None;
        }
        let auth = c.launch_auth(launch_id)?;
        Some((auth, c.forwarder(id)))
    });
    match handle {
        Some((auth, forwarder)) => auth.move_guard(forwarder, user_since, check_live_process),
        None => Arc::new(|| false),
    }
}

/// Gate checked before spawning, claiming PIDs, retrying, or moving windows:
/// aborts immediately if `(id, display_lifetime)` ended, entered Takeover, or
/// `launch_id` was interrupted/revoked.
pub(super) fn check_launch_gate(
    core: &Entity<Core>,
    launch_id: LaunchId,
    id: DisplayId,
    display_lifetime: u64,
    was_running: bool,
    cx: &mut AsyncApp,
) -> Result<Option<Launched>, ControlError> {
    core.update(cx, |c, _| {
        if !c.displays.is_same_live_display(id, display_lifetime) {
            let now_ms = c.elapsed_ms();
            let _ = c.launches.note_display_ended(id, display_lifetime, now_ms);
            c.sync_launch_auth(launch_id);
            return Err(ended_during_lifetime_in(
                c,
                id,
                Some((DisplayKind::Virtual, display_lifetime)),
            ));
        }
        if let Some(intervention) = c.launches.user_intervention(launch_id) {
            c.sync_launch_auth(launch_id);
            return Ok(Some(Launched::user_intervened(was_running, intervention)));
        }
        if c.displays.get(id).is_some_and(|d| d.takeover) {
            let now_ms = c.elapsed_ms();
            c.launches
                .note_user_intervened(launch_id, UserIntervention::DisplayTakeover, now_ms);
            c.sync_launch_auth(launch_id);
            return Ok(Some(Launched::user_intervened(
                was_running,
                UserIntervention::DisplayTakeover,
            )));
        }
        if c.launches
            .get(launch_id)
            .is_none_or(|r| r.is_late_window_revoked() || r.is_settled())
        {
            c.sync_launch_auth(launch_id);
            return Err(ControlError::failed(
                "launch was cancelled before completion",
            ));
        }
        Ok(None)
    })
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
        c.sync_launch_auth(launch_id);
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
        c.sync_launch_auth(launch_id);
    });
}

pub(super) struct BoundProcess<'a> {
    pub(super) pid: i32,
    pub(super) bundle_id: Option<String>,
    pub(super) live_identity: Option<ProcessIdentity>,
    pub(super) was_running: bool,
    pub(super) mode: LaunchMode,
    pub(super) document: Option<&'a Path>,
}

/// Bind process metadata and live OS process identity to an active launch
/// ticket once the target pid is known, rejecting any mismatched rebinding.
pub(super) fn bind_launch_process(
    core: &Entity<Core>,
    launch_id: LaunchId,
    process: BoundProcess<'_>,
    cx: &mut AsyncApp,
) -> Result<(), ControlError> {
    let doc = process.document.map(|d| d.to_string_lossy().into_owned());
    core.update(cx, |c, _| {
        let now_ms = c.elapsed_ms();
        let res = c.launches.bind_process_checked(
            launch_id,
            process.pid,
            process.bundle_id,
            process.live_identity,
            process.was_running,
            process.mode,
        );
        if let Err(err) = res {
            if matches!(err, LaunchTransitionError::ProcessRebindMismatch { .. }) {
                let msg = "target app restarted or changed process identity during launch";
                let _ = c
                    .launches
                    .finish_failed(launch_id, FailureKind::ProcessExited, msg, now_ms)
                    .ok();
            }
            c.sync_launch_auth(launch_id);
            return Err(ControlError::failed(
                "target app restarted or changed process identity during launch",
            ));
        }
        if doc.is_some() {
            let _ = c.launches.bind_document(launch_id, doc).ok();
        }
        c.sync_launch_auth(launch_id);
        Ok(())
    })
}

/// Record a coordinator outcome, reconcile the final reply against recorded
/// intervention or display closure, and release the execution/bundle slot and
/// paused catches when `launch` finishes.
pub(super) fn settle_launch_ticket(
    core: &Entity<Core>,
    ticket: &mut LaunchTicket,
    result: Result<Launched, ControlError>,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    let launch_id = ticket.id;
    let display_id = ticket.display_id;
    let display_lifetime = ticket.display_lifetime;
    let pids = ticket.disarm();
    core.update(cx, |c, _| {
        c.pause_kept_catches(&pids, false);
        let now_ms = c.elapsed_ms();
        let display_live = c
            .displays
            .is_same_live_display(display_id, display_lifetime);
        let display_takeover = c
            .displays
            .get(display_id)
            .is_some_and(|d| d.lifetime == display_lifetime && d.takeover);
        let ended_error = ended_during_lifetime_in(
            c,
            display_id,
            Some((DisplayKind::Virtual, display_lifetime)),
        );
        let reconciled = reconcile_launch_result(
            &mut c.launches,
            launch_id,
            display_live,
            display_takeover,
            now_ms,
            ended_error,
            result,
        );
        c.launches.release_execution_slot(launch_id);
        c.sync_launch_auth(launch_id);
        c.prune_launch_auths();
        reconciled
    })
}

/// Reconcile the launch RPC's `result` against the authoritative
/// [`LaunchCoordinator`] state so asynchronous user intervention, Takeover, or
/// display closure during placement or page load can never return a conflicting
/// `launched` reply.
pub(super) fn reconcile_launch_result(
    launches: &mut LaunchCoordinator,
    launch_id: LaunchId,
    display_live: bool,
    display_takeover: bool,
    now_ms: u64,
    ended_error: ControlError,
    mut result: Result<Launched, ControlError>,
) -> Result<Launched, ControlError> {
    match &mut result {
        Ok(launched) => {
            launched.launch_id = Some(launch_id);
            if let Some(intervention) = launches.user_intervention(launch_id) {
                launched.window = None;
                launched.outcome = LaunchOutcomeKind::UserIntervened;
                launched.reason = Some("user_intervened");
                launched.intervention = Some(intervention);
                launched.pending_late_window = false;
                return result;
            }
            if !display_live {
                if launches
                    .get(launch_id)
                    .is_some_and(agent_screen_model::launch::LaunchRequest::is_in_flight)
                {
                    let _ = launches
                        .finish_failed(
                            launch_id,
                            FailureKind::DisplayEnded,
                            "display ended",
                            now_ms,
                        )
                        .ok();
                }
                return Err(ended_error);
            }
            if display_takeover {
                launches.note_user_intervened(launch_id, UserIntervention::DisplayTakeover, now_ms);
                launched.window = None;
                launched.outcome = LaunchOutcomeKind::UserIntervened;
                launched.reason = Some("user_intervened");
                launched.intervention = Some(UserIntervention::DisplayTakeover);
                launched.pending_late_window = false;
                return result;
            }
            sync_ok_outcome(launches, launch_id, launched, now_ms);
            if let Some(req) = launches.get(launch_id)
                && let Some(recorded) = req.outcome_kind()
                && recorded != launched.outcome
            {
                launched.outcome = recorded;
                if recorded != LaunchOutcomeKind::Launched {
                    launched.window = None;
                    launched.pending_late_window = req.is_awaiting_late_window();
                }
            }
            result
        }
        Err(err) => {
            if launches
                .get(launch_id)
                .is_some_and(agent_screen_model::launch::LaunchRequest::is_in_flight)
            {
                let kind = classify_error_kind(err);
                let _ = launches
                    .finish_failed(launch_id, kind, err.message.clone(), now_ms)
                    .ok();
            }
            result
        }
    }
}

fn sync_ok_outcome(
    launches: &mut LaunchCoordinator,
    launch_id: LaunchId,
    launched: &Launched,
    now_ms: u64,
) {
    let is_in_flight = launches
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
            let _ = launches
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
            let _ = launches.finish_unsupported(launch_id, reason, now_ms).ok();
        }
        LaunchOutcomeKind::RequestedPending => {
            let reason = match launched.reason {
                Some("still_opening") => PendingReason::StillOpening,
                Some("just_started") => PendingReason::JustStarted,
                Some("app_busy") => PendingReason::AppBusy,
                Some("undescribed_window") => PendingReason::UndescribedWindow,
                _ => PendingReason::StillStarting,
            };
            let _ = launches.finish_pending(launch_id, reason, None, None).ok();
        }
        LaunchOutcomeKind::TimedOut => {
            let stage = match launched.reason {
                Some("reopen_failed") => TimeoutStage::ReopenExhausted,
                Some("process_start_timeout") => TimeoutStage::ProcessStart,
                Some("launch_slot_timeout") => TimeoutStage::LaunchSlot,
                _ => TimeoutStage::SettleWindow,
            };
            let _ = launches
                .finish_timed_out(launch_id, stage, None, now_ms)
                .ok();
        }
        LaunchOutcomeKind::UserIntervened => {
            let intervention = launched
                .intervention
                .unwrap_or(UserIntervention::UserActedInApp);
            let _ = launches
                .finish_user_intervened(launch_id, intervention, now_ms)
                .ok();
        }
        LaunchOutcomeKind::Failed => {
            let reason = launched.reason.unwrap_or("launch failed");
            let _ = launches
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
        "ended" | "ended_current_session" => FailureKind::DisplayEnded,
        "app_busy" => FailureKind::AppTurnBusy,
        _ => FailureKind::Other,
    }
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

/// Live ADR 0007 activity signals captured off-thread for a late window.
#[derive(Clone, Copy, Default)]
pub(super) struct LateWindowActivity {
    pub(super) user_acted: bool,
    pub(super) other_display_active: bool,
    pub(super) only_on_display: bool,
}

impl LateWindowActivity {
    pub(super) fn from_seen(facts: agent_screen_model::new_window::Seen) -> Self {
        Self {
            user_acted: facts.user,
            other_display_active: !facts.agent && !facts.only_here && !facts.user,
            only_on_display: facts.only_here,
        }
    }

    pub(super) fn from_tuple(
        (user_acted, other_display_active, only_on_display): (bool, bool, bool),
    ) -> Self {
        Self {
            user_acted,
            other_display_active,
            only_on_display,
        }
    }
}

/// Pure OS-free inputs gathered off-thread before querying `Core::launches`
/// for ADR 0007 late-window authorization.
#[derive(Clone)]
pub(super) struct LateWindowCheck {
    pub(super) display_id: DisplayId,
    pub(super) display_lifetime: u64,
    pub(super) pid: i32,
    pub(super) live_process: Option<ProcessIdentity>,
    pub(super) window_id: WindowId,
    pub(super) activity: LateWindowActivity,
    pub(super) document_matches: Option<bool>,
}

/// Evaluate whether a late-arriving window may be adopted by `launch_id`,
/// combining `Core`'s live display / user-window state with ADR 0007 rules and
/// live process identity in `LaunchCoordinator`.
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
        let probe = LateWindowProbe {
            display_id: check.display_id,
            display_lifetime: check.display_lifetime,
            display_live,
            display_takeover,
            pid: check.pid,
            live_process: check.live_process,
            window_id: check.window_id,
            now_ms: c.elapsed_ms(),
            user_acted: check.activity.user_acted,
            other_display_active: check.activity.other_display_active,
            only_on_display: check.activity.only_on_display,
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
        c.sync_launch_auth(launch_id);
    });
}

pub(super) fn expire_pending_on_core(core: &Entity<Core>, launch_id: LaunchId, cx: &mut AsyncApp) {
    core.update(cx, |c, _| {
        let now_ms = c.elapsed_ms();
        c.launches.expire_pending_request(launch_id, now_ms);
        c.sync_launch_auth(launch_id);
        c.prune_launch_auths();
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
        c.sync_launch_auth(launch_id);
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
