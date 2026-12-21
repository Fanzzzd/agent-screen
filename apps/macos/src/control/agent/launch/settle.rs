//! Finds and places the window that answers a launch.

use super::{LaunchAttempt, PendingWindow, Start};

use super::super::windows::follow::{settle_following, settle_for_lifetime};
use super::super::windows::place_lifecycle::REOPEN_USER_TAKEN_MSG;
use super::super::windows::reopen::{
    ReopenCascade, ReopenStep, promote_reopen_watch, reopen_watch_user_took,
    reopened_user_took_for, restore_reopen_front,
};
use super::super::windows::strays::keep_catch;
use super::coordinator::{
    active_user_intervention, check_launch_gate, deadline_from_instant, deadline_from_now,
    note_user_intervened_on_core,
};
use super::find_ours::FindOurs;
use super::late_document::document_catch;
use super::reply::{classify_no_window_outcome, too_busy_to_describe, url_not_opened};
use super::running::{
    finish_key_hold, open_url_in_new_window, spawn_url_handback, start_key_hold,
    unclaim_and_already_running, waited_long_enough,
};
use super::watch::{
    LATE_WINDOW_WAIT, UNDESCRIBED_ADOPT, UNDESCRIBED_WAIT, adopt_undescribed, find_undescribed,
    user_acted_in, watch_cold_start, watch_late_document,
};
use super::{Launched, held_turn, open_in_background, wait_for_page};
use crate::control::off;
use crate::control::server::ControlError;
use crate::mac::{app, ax, cg, windows};
use agent_screen_model::launch::{LaunchedKind, PendingReason, TimeoutStage, UserIntervention};
use agent_screen_model::new_window::Follow;
use gpui::AsyncApp;
use std::time::{Duration, Instant};

pub(super) async fn settle_window(
    attempt: LaunchAttempt<'_>,
    mut pending: PendingWindow,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    let a = &attempt;
    let asked_at = Instant::now();
    let finder = FindOurs::new(a, &pending);
    let mut waiting = Waiting::default();
    // Every 25 ms for 6 s: the caught window is answered within a tick.
    for tick in 0..240 {
        cx.background_executor()
            .timer(Duration::from_millis(25))
            .await;
        if a.single_instance_risk
            && tick % 8 == 0
            && off(cx, a.process_origin.quit_check(a.pid)).await
        {
            drop(pending.catch.take());
            return unclaim_and_already_running(
                a.core,
                a.id,
                a.pid,
                a.name,
                &a.instances_before,
                cx,
            )
            .await;
        }
        if a.tabs.blocked().is_some() {
            break;
        }
        let mut taken = pending
            .catch
            .as_ref()
            .and_then(crate::mac::catch::Catch::taken);
        // A window the busy app couldn't describe as it showed is the
        // catch's too, once the app says it is a window (#270), unless the
        // user has acted in the app since (ADR 0007).
        if taken.is_none()
            && !waiting.passed_undescribed
            && let Some(kept) = pending
                .catch
                .as_ref()
                .and_then(crate::mac::catch::Catch::undescribed)
        {
            match undescribed_step(a, kept.window_id(), asked_at, cx).await {
                UndescribedStep::Wait => continue,
                UndescribedStep::GaveUp(window) => {
                    waiting.gave_up_on_undescribed = true;
                    waiting.undescribed_window = window;
                    break;
                }
                UndescribedStep::Passed => waiting.passed_undescribed = true,
                UndescribedStep::Taken(window) => taken = Some(window),
            }
        }
        let open_failed = pending.outcome.failed();
        // A window already caught is the app's answer; keep it even if
        // `open` reports a failure, so it isn't left unclaimed.
        if open_failed && taken.is_none() {
            return Err(ControlError::failed(format!("could not open {}", a.name)));
        }
        if let Some(intervened) = check_settle_intervention(a, &mut pending, cx).await {
            return Ok(intervened);
        }
        // A running app had its chance: stop taking its windows, which may
        // now be the user's. A reopen gives up on its own time.
        if a.was_running
            && taken.is_none()
            && pending.reopen_cascade.is_none()
            && waited_long_enough(
                a.asked_for_window,
                asked_at,
                a.requested_at,
                pending.outcome.finished.map(|(_, at)| at),
            )
        {
            waiting.document_catch = document_catch(a, cx).await;
            tracing::debug!(
                "launch: {} file catch armed: {}",
                a.name,
                waiting.document_catch.is_some()
            );
            pending.catch = None;
            waiting.gave_up = true;
            break;
        }
        let watch_id = pending.reopen_watch.as_ref().map(|w| w.id);
        let finder = finder.clone();
        let tabs = a.tabs.clone();
        if let Some(fresh) = cx
            .background_executor()
            .spawn(async move {
                finder
                    .find(taken, watch_id)
                    .filter(|w| !tabs.blocks(w.target))
            })
            .await
        {
            return place_found(a, &mut pending, fresh, cx).await;
        }
        // A background reopen goes on to its next step while no window came
        // (#413): `open -g`, then the app's Window menu, then it gives up.
        // Only after `find_ours` looked, so a window that just came is
        // claimed rather than sent another step or given up on.
        if taken.is_none()
            && pending.reopen_cascade.is_some()
            && next_reopen_step(a, &mut pending, cx).await
        {
            waiting.gave_up = true;
            break;
        }
    }
    let tabs = a.tabs.clone();
    if let Some(tab) = off(cx, move || tabs.finish_check()).await {
        return Ok(tab_reply(a, &mut pending, tab, cx).await);
    }
    drop(pending.launch_turn.take());
    keep_catch(a.core, a.id, pending.catch.take(), cx);
    no_window(attempt, pending, waiting, asked_at, cx).await
}

async fn check_settle_intervention(
    a: &LaunchAttempt<'_>,
    pending: &mut PendingWindow,
    cx: &mut AsyncApp,
) -> Option<Launched> {
    if let Some(intervention) =
        active_user_intervention(a.core, a.launch_id, a.id, a.display_lifetime, cx)
    {
        drop(pending.catch.take());
        finish_key_hold(
            &mut pending.hold,
            agent_screen_model::key_hold::End::NoWindow,
            cx,
        )
        .await;
        restore_reopen_front(a.pid, a.name, pending.reopen_cascade.as_ref(), true, cx).await;
        note_user_intervened_on_core(a.core, a.launch_id, intervention, cx);
        return Some(Launched::user_intervened(a.was_running, intervention));
    }
    if let Some(watch_id) = pending.reopen_watch.as_ref().map(|w| w.id)
        && off(cx, move || reopen_watch_user_took(watch_id)).await
    {
        tracing::info!(
            "launch: the user used {} during its reopen; stopping",
            a.name
        );
        drop(pending.catch.take());
        note_user_intervened_on_core(a.core, a.launch_id, UserIntervention::UserActedInApp, cx);
        return Some(Launched::user_intervened(
            a.was_running,
            UserIntervention::UserActedInApp,
        ));
    }
    None
}

async fn tab_reply(
    a: &LaunchAttempt<'_>,
    pending: &mut PendingWindow,
    tab: crate::mac::catch::BlockedTab,
    cx: &mut AsyncApp,
) -> Launched {
    finish_key_hold(
        &mut pending.hold,
        agent_screen_model::key_hold::End::NoWindow,
        cx,
    )
    .await;
    let turns = a.core.read_with(cx, |c, _| {
        let now = c.elapsed_ms();
        let held = c.displays.held_by_at(a.id, tab.host, tab.display, now)?;
        c.displays
            .turn_entry(&held, tab.host.window_id, a.name, now)
    });
    Launched {
        tab: Some(tab),
        turns,
        ..Launched::without_window(true, "opened_as_tab")
    }
}

#[derive(Default)]
struct Waiting {
    /// A window the busy app still couldn't describe when the launch gave
    /// up waiting for it (#270): moved to the display once the app
    /// describes it.
    gave_up_on_undescribed: bool,
    /// That window's number, once known.
    undescribed_window: Option<u32>,
    /// Done with that window: taken, or left where it is.
    passed_undescribed: bool,
    /// Takes over from `catch` for a file still opening, with no gap between.
    document_catch: Option<crate::mac::catch::Catch>,
    gave_up: bool,
}

enum UndescribedStep {
    /// The launch doesn't give up meanwhile.
    Wait,
    /// Waited long enough: the window, once known.
    GaveUp(Option<u32>),
    /// Left where it is.
    Passed,
    Taken(u32),
}

async fn undescribed_step(
    a: &LaunchAttempt<'_>,
    kept: Option<u32>,
    asked_at: Instant,
    cx: &mut AsyncApp,
) -> UndescribedStep {
    let (pid, name) = (a.pid, a.name);
    let before = a.all_before.clone();
    match off(cx, move || find_undescribed(pid, kept, &before)).await {
        super::watch::Undescribed::Busy if asked_at.elapsed() < UNDESCRIBED_WAIT => {
            UndescribedStep::Wait
        }
        // A busy app lists the window only once it answers.
        super::watch::Undescribed::Busy => UndescribedStep::GaveUp(kept),
        super::watch::Undescribed::Unsure => {
            tracing::info!(
                "launch: {name} answered, but no window is surely the one it made; left where it is"
            );
            UndescribedStep::Passed
        }
        super::watch::Undescribed::Window { id: window, .. } if user_acted_in(pid, asked_at) => {
            tracing::info!(
                "launch: {name} window {window} came while the user acted in the app; left where it is"
            );
            UndescribedStep::Passed
        }
        super::watch::Undescribed::Window {
            id: window,
            described: true,
        } => UndescribedStep::Taken(window),
        // Waiting for the app to describe it: the launch doesn't
        // give up meanwhile.
        super::watch::Undescribed::Window { .. } if asked_at.elapsed() < UNDESCRIBED_WAIT => {
            UndescribedStep::Wait
        }
        super::watch::Undescribed::Window { id: window, .. } => {
            UndescribedStep::GaveUp(Some(window))
        }
    }
}

async fn place_found(
    a: &LaunchAttempt<'_>,
    pending: &mut PendingWindow,
    fresh: windows::Window,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    let (core, id, name, pid) = (a.core, a.id, a.name, a.pid);
    let found = a.started.elapsed().as_millis();
    let detected = Instant::now();
    hold_keys_again(a, pending, cx).await;
    // A running app's new window is its key window from the start,
    // where the user's typing goes until Agent Screen hands focus
    // back (#110): send the URL now, before placing the window, so
    // that comes sooner. The browser opens it in its key window.
    let opened = open_url_in_new_window(
        fresh.target,
        &a.path,
        a.target,
        a.was_running,
        a.is_url,
        a.agents.is_some(),
        cx,
    )
    .await;
    // While the window is placed, watch for the URL, and give the
    // user's window its key focus back the moment it shows: placing
    // takes most of a second, all of it with the user typing into
    // the new window (#110). The focus record is refused in the
    // front app, so it goes through accessibility, as a click would.
    let handback = match (opened, a.target) {
        (Some(true), Some(url)) => Some(spawn_url_handback(
            fresh.target,
            url.to_string(),
            detected,
            pending.hold.take(),
            a.user_window,
            cx,
        )),
        _ => None,
    };
    let placed = place_on_display(a, pending, fresh.target, cx).await?;
    tracing::debug!(
        "launch: {name} window at {found} ms, placed at {} ms",
        a.started.elapsed().as_millis()
    );
    // Whether the running app's new window may give its key focus
    // back to the user's window before the call ends: one asked for
    // with nothing to open, or one that shows the agent's URL.
    let mut settled = a.was_running && a.target.is_none();
    if let (Some(opened), Some(target)) = (opened, a.target) {
        if !opened {
            return Err(ControlError::failed(format!(
                "{name} opened a window on the display but not {target}; open it there yourself"
            )));
        }
        // `open` returns once the URL is sent, not handled; the
        // hand-back comes within 2 s whether the page does or not.
        if let Some(task) = handback {
            task.await;
            settled = true;
        }
    }
    // The new window took the app's key focus from the user's
    // window, where they may be typing, as in a browser they use
    // (#110): hand it back now rather than after the page loads.
    // Otherwise the call's end hands it back, as after any input.
    if settled {
        core.update(cx, |c, _| c.forwarder(id)).keys_done().await;
        finish_key_hold(
            &mut pending.hold,
            agent_screen_model::key_hold::End::HandedBack,
            cx,
        )
        .await;
    }
    // A window the agents' instance opens through its pipe shows
    // behind the windows already on the display, such as another
    // Chrome's, which then takes the agent's clicks. Raise it until
    // it is in front at its middle; a raise activates nothing
    // (ADR 0022).
    if a.windowless || a.agents.is_some() {
        raise_agents_window(placed.target, cx).await;
    }
    // An app started in the background drops the first click on its
    // window, which only makes the window key: spend it here.
    if !a.was_running {
        core.update(cx, |c, _| c.forwarder(id))
            .wake(placed.target, placed.bounds);
    }
    // The window is caught and placed: the page's load needs no
    // turn.
    drop(pending.launch_turn.take());
    // A page's buttons work only once its scripts have run: an
    // agent clicking straight after would click a dead page.
    if a.is_url {
        wait_for_page(placed.target, cx).await;
    }
    keep_catch(core, id, pending.catch.take(), cx);
    // A starting app's later windows, such as a main window after a
    // loading one, may come while it is too busy for the catch.
    let cold_watch = !a.was_running && !a.start.shared_instance;
    let should_cold_watch = core.update(cx, |c, _| {
        let now_ms = c.elapsed_ms();
        let cold_deadline =
            cold_watch.then(|| deadline_from_instant(c, a.launched_at, LATE_WINDOW_WAIT));
        let _ = c
            .launches
            .finish_launched(
                a.launch_id,
                LaunchedKind::NewWindow,
                Some(placed.target.window_id),
                Some(pid),
                cold_deadline,
                now_ms,
            )
            .ok();
        c.sync_launch_auth(a.launch_id);
        cold_watch
            && c.launches
                .get(a.launch_id)
                .is_some_and(|r| !r.is_late_window_revoked())
    });
    if should_cold_watch {
        let mut seen = a.before.clone();
        seen.insert(placed.target.window_id);
        watch_cold_start(
            core,
            a.launch_id,
            id,
            pid,
            seen,
            true,
            a.launched_at,
            a.screen.clone(),
            cx,
        );
    }
    tracing::debug!(
        "launch: {name} answered at {} ms",
        a.started.elapsed().as_millis()
    );
    Ok(Launched::placed(
        placed,
        a.was_running,
        None,
        (!a.was_running).then_some(pid),
    ))
}

async fn hold_keys_again(a: &LaunchAttempt<'_>, pending: &mut PendingWindow, cx: &mut AsyncApp) {
    if let Some(user) = a.user_window
        && a.asked_for_window
        && !pending
            .hold
            .as_ref()
            .is_some_and(crate::mac::key_hold::Hold::holding)
    {
        if let Some(ended) = pending.hold.take() {
            ended.detach();
        }
        pending.hold = start_key_hold(user, cx).await;
        tracing::debug!(
            "launch: keys held again for the late window: {}",
            pending.hold.is_some()
        );
    }
}

async fn place_on_display(
    a: &LaunchAttempt<'_>,
    pending: &mut PendingWindow,
    target: crate::model::WindowTarget,
    cx: &mut AsyncApp,
) -> Result<windows::Window, ControlError> {
    let (core, id, name, pid) = (a.core, a.id, a.name, a.pid);
    if check_launch_gate(core, a.launch_id, id, a.display_lifetime, a.was_running, cx)?.is_some() {
        return Err(ControlError::failed(
            "the user intervened before the window reached the display",
        ));
    }
    let Some(watch) = pending.reopen_watch.take() else {
        return settle_for_lifetime(core, target, id, a.display_lifetime, cx).await;
    };
    let watch_id = watch.id;
    let promoted = off(cx, move || promote_reopen_watch(watch_id, target)).await;
    let Some(token) = promoted else {
        note_user_intervened_on_core(core, a.launch_id, UserIntervention::UserActedInApp, cx);
        restore_reopen_front(pid, name, pending.reopen_cascade.as_ref(), true, cx).await;
        return Err(ControlError::failed(
            "the user used the app before its window reached the display; it stays with them",
        ));
    };
    let placed = settle_following(
        core,
        target,
        id,
        Follow::Exact,
        None,
        Some(token),
        &pending.stale_reopen,
        cx,
    )
    .await;
    // Whether the user stepped in, by the promoted token while it
    // is still tracked, or by what settling found before it let
    // the token go: a user-taken answer, or a Kept Window.
    let user_took = placed
        .as_ref()
        .is_err_and(|e| e.message == REOPEN_USER_TAKEN_MSG)
        || off(cx, move || {
            reopened_user_took_for(target, Some(token)) || windows::is_users(target.window_id)
        })
        .await;
    // An app that shows its reopened window may activate itself,
    // as WeChat does, whether or not the window reached the
    // display: the user's front app comes back unless the user
    // has acted in this one since (ADR 0001).
    if user_took {
        note_user_intervened_on_core(core, a.launch_id, UserIntervention::UserActedInApp, cx);
    }
    restore_reopen_front(pid, name, pending.reopen_cascade.as_ref(), user_took, cx).await;
    placed
}

async fn raise_agents_window(target: crate::model::WindowTarget, cx: &mut AsyncApp) {
    let front = off(cx, move || {
        // `placed.bounds` is relative to the display.
        let mid = cg::window_bounds(target.window_id)?.mid();
        let mut front = crate::mac::input::window_at(mid).map(|(w, _)| w);
        let before = front;
        for _ in 0..5 {
            if front == Some(target) {
                break;
            }
            if let Some(w) = ax::window_element(target) {
                ax::perform(&w, "AXRaise");
            }
            std::thread::sleep(Duration::from_millis(100));
            front = crate::mac::input::window_at(mid).map(|(w, _)| w);
        }
        Some((before, front))
    })
    .await;
    tracing::debug!(
        "launch: the agents' window {target:?}; in front of it before and after raising: {front:?}"
    );
}

async fn next_reopen_step(
    a: &LaunchAttempt<'_>,
    pending: &mut PendingWindow,
    cx: &mut AsyncApp,
) -> bool {
    let (core, id, name, pid) = (a.core, a.id, a.name, a.pid);
    let Some(mut step) = pending.reopen_cascade.as_mut().and_then(ReopenCascade::due) else {
        return false;
    };
    // Each fallback step asks again: the app may have become a
    // Protected App, a window it would show again Kept or taken
    // back, or the display ended or entered a Takeover meanwhile.
    if matches!(step, ReopenStep::OpenInBackground | ReopenStep::WindowMenu) {
        let bundle = off(cx, move || app::bundle_id(pid)).await;
        let unrestricted = crate::autonomy::unrestricted();
        let reshow = pending.closed_reopenable.clone();
        let (live, consented) = core.read_with(cx, |c, _| {
            let live = c
                .displays
                .get(id)
                .is_some_and(|d| d.is_live() && !d.takeover);
            let consented = (unrestricted || !c.autonomy.protected(bundle.as_deref()))
                && !reshow.iter().any(|&w| {
                    c.autonomy.kept.contains(w)
                        || c.displays.list.iter().any(|d| d.returned.contains(&w))
                        || windows::is_users(w)
                });
            (live, consented)
        });
        if !live || !consented {
            tracing::info!(
                "launch: {name}'s reopen stops before its next step (display live {live}, consented {consented})"
            );
            if !consented {
                pending.reopen_refusal = Some("reopen_needs_consent");
            }
            step = ReopenStep::GiveUp;
        }
    }
    // `open -g` acts on the bundle path: once the reopened process
    // has exited it would cold-start a replacement instead.
    if matches!(step, ReopenStep::OpenInBackground) {
        let bundle_path = a.path.clone();
        let exited = off(cx, move || !app::is_bundle_pid_running(pid, &bundle_path)).await;
        if exited {
            tracing::info!("launch: {name} exited before open -g; its reopen gives up");
            step = ReopenStep::GiveUp;
        }
    }
    match step {
        ReopenStep::OpenInBackground => {
            tracing::info!(
                "launch: {name} showed no window for the reopen event; opening it with open -g"
            );
            // Its outcome doesn't matter: the next step follows on time.
            let _ = open_in_background(a.path.clone(), None, false, &Start::default(), cx).await;
            false
        }
        ReopenStep::WindowMenu => {
            let pressed = off(cx, move || ax::press_reopen_item(pid, &app::names(pid))).await;
            tracing::info!(
                "launch: {name} showed no window for open -g; its Window menu item pressed: {pressed}"
            );
            false
        }
        ReopenStep::GiveUp => {
            tracing::info!("launch: {name} showed no window for any reopen step");
            let watch_id = pending.reopen_watch.as_ref().map(|w| w.id);
            let user_took = off(cx, move || watch_id.is_some_and(reopen_watch_user_took)).await;
            restore_reopen_front(pid, name, pending.reopen_cascade.as_ref(), user_took, cx).await;
            pending.catch = None;
            true
        }
    }
}

async fn no_window(
    attempt: LaunchAttempt<'_>,
    mut pending: PendingWindow,
    mut waiting: Waiting,
    asked_at: Instant,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    tracing::debug!(
        "launch: {} made no window of Agent Screen's (gave up early: {})",
        attempt.name,
        waiting.gave_up
    );
    // A locked screen or a stuck lock-screen shield makes Accessibility
    // hide every window, which reads as a busy or still-starting app
    // (#423): say so instead. The watches below still adopt a late window.
    let lock_why = off(cx, ax::lock_shield_error_message).await;
    if waiting.gave_up_on_undescribed {
        return finish_undescribed(
            &attempt,
            &mut pending,
            waiting.undescribed_window,
            asked_at,
            lock_why,
            cx,
        )
        .await;
    }
    let LaunchAttempt {
        core,
        launch_id,
        display_lifetime,
        id,
        name,
        tabs,
        before,
        was_running,
        screen,
        is_url,
        asked_for_window,
        document,
        pid,
        launched_at,
        ..
    } = attempt;
    finish_key_hold(
        &mut pending.hold,
        agent_screen_model::key_hold::End::NoWindow,
        cx,
    )
    .await;
    // A slow launch can open its window after we stop waiting. Keep watching
    // so it does not stay on the user's screen: for an app Agent Screen
    // started, any new window; for a running app, the one showing the file.
    let (shown_already, watching) = watch_late_document(
        core,
        launch_id,
        display_lifetime,
        id,
        pid,
        attempt.requested_at,
        &before,
        tabs,
        document,
        waiting.document_catch.take(),
        pending.launching.take(),
        cx,
    )
    .await;
    let cold_watching = !watching && !was_running;
    if cold_watching {
        core.update(cx, |c, _| {
            let deadline = deadline_from_instant(c, launched_at, LATE_WINDOW_WAIT);
            let _ = c
                .launches
                .finish_pending(
                    launch_id,
                    PendingReason::StillStarting,
                    Some(deadline),
                    None,
                )
                .ok();
            c.sync_launch_auth(launch_id);
        });
        watch_cold_start(
            core,
            launch_id,
            id,
            pid,
            before,
            false,
            launched_at,
            screen,
            cx,
        );
    }
    if let Some(why) = lock_why {
        return Err(ControlError::failed(format!(
            "{name} has no window Agent Screen can see: {why}"
        )));
    }
    let turns = if was_running {
        held_turn(core, id, pid, cx).await
    } else {
        None
    };
    if was_running && is_url {
        core.update(cx, |c, _| {
            let now_ms = c.elapsed_ms();
            let _ = c
                .launches
                .finish_timed_out(launch_id, TimeoutStage::SettleWindow, None, now_ms)
                .ok();
            c.sync_launch_auth(launch_id);
        });
        return Err(url_not_opened(name, turns));
    }
    let (outcome, reason, pending_late_window) = classify_no_window_outcome(
        was_running,
        cold_watching,
        pending.reopen_cascade.is_some(),
        pending.reopen_refusal,
        asked_for_window,
        shown_already,
        watching,
    );
    Ok(Launched {
        pid: (!was_running).then_some(pid),
        turns,
        pending_late_window,
        ..Launched::with_outcome(was_running, outcome, Some(reason))
    })
}

async fn finish_undescribed(
    a: &LaunchAttempt<'_>,
    pending: &mut PendingWindow,
    window: Option<u32>,
    asked_at: Instant,
    lock_why: Option<&'static str>,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    finish_key_hold(
        &mut pending.hold,
        agent_screen_model::key_hold::End::NoWindow,
        cx,
    )
    .await;
    a.core.update(cx, |c, _| {
        let deadline = deadline_from_now(c, UNDESCRIBED_ADOPT);
        let _ = c
            .launches
            .finish_pending(
                a.launch_id,
                PendingReason::UndescribedWindow,
                Some(deadline),
                Some(1),
            )
            .ok();
        c.sync_launch_auth(a.launch_id);
    });
    adopt_undescribed(
        a.core.clone(),
        a.launch_id,
        a.display_lifetime,
        a.id,
        a.pid,
        &a.path,
        a.document.clone(),
        window,
        a.all_before.clone(),
        a.tabs.clone(),
        asked_at,
        a.user_window,
        cx,
    );
    if let Some(why) = lock_why {
        return Err(ControlError::failed(format!(
            "{} has no window Agent Screen can see: {why}",
            a.name
        )));
    }
    Err(too_busy_to_describe(a.name, a.target.is_some() && a.is_url))
}
