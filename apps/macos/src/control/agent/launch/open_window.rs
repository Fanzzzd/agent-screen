//! Opens a window in a running app, including background reopen.

use super::{LaunchAttempt, PendingWindow, Start, execute::OpenOutcome};

use super::super::input::keyboard::app_turn;
use super::super::windows::recovery::{Recovery, probe_windowless, recover_onto};
use super::super::windows::reopen::{ReopenCascade, ReopenWatchGuard, begin_reopen_watch};
use super::plan::PageWindow;
use super::running::{
    RunningWindowStop, finish_key_hold, held_url_window, note_launching, request_running_window,
    start_key_hold,
};
use super::settle::settle_window;
use super::{Launched, held_turn, open_in_background, windows_away};
use crate::control::off;
use crate::control::server::ControlError;
use crate::mac::{app, windows};
use crate::model::DisplayId;
use agent_screen_model::app_turn::What;
use agent_screen_model::window_turn;
use gpui::AsyncApp;
use std::time::Duration;

pub(super) async fn open_window(
    mut attempt: LaunchAttempt<'_>,
    open_outcome: OpenOutcome,
    launch_mark: Option<crate::mac::catch::Launching>,
    catching: Option<crate::mac::catch::Catch>,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    let LaunchAttempt {
        core,
        id,
        name,
        ref path,
        target,
        start,
        ref agents,
        was_running,
        bounds,
        is_url,
        asked_for_window,
        user_window,
        pid,
        ref mut before,
        ref mut all_before,
        ..
    } = attempt;
    let mut catch = catching;
    let mut launching = launch_mark;
    let outcome = open_outcome;
    // From the New Window press until its window is caught and placed, the
    // app is this display's turn (ADR 0030): another session's keys or
    // click can't make its own window key in between. Taken before the
    // user's keys are held, so they are never held during the wait.
    let mut launch_turn = None;
    if asked_for_window {
        launch_turn = match app_turn(core, id, pid, What::Launch, cx).await {
            Ok(turn) => Some(turn),
            Err(busy) => {
                drop(catch);
                return Err(busy);
            }
        };
    }
    // The new window takes the app's key focus from the user's window, in
    // their front app, until Agent Screen hands it back: hold their keys
    // meanwhile and send them on to their window after (#110).
    let mut hold = match user_window {
        Some(user) if asked_for_window => start_key_hold(user, cx).await,
        _ => None,
    };
    // The page the agents' instance's pipe opened for this launch, and
    // whether it went into a window on the display that was open already.
    let mut pipe_page: Option<(String, PageWindow)> = None;
    let mut reopen_watch: Option<ReopenWatchGuard> = None;
    let mut reopen_cascade: Option<ReopenCascade> = None;
    let mut closed_reopenable: std::collections::HashSet<u32> = std::collections::HashSet::new();
    // Records of the closed windows a reopen may show again, by display:
    // left as they are until the reopened window is claimed (#413).
    let mut stale_reopen: Vec<(DisplayId, u32)> = Vec::new();
    // Why a windowless app wasn't reopened, when it needed the user's word
    // or the window asked for can't come back that way.
    let mut reopen_refusal: Option<&'static str> = None;
    if asked_for_window {
        launching = Some(note_launching(id, pid));
        let catch_pause = catch.as_ref().map(|c| c.pause_handle());
        // place_window's reopen of one window never presses New Window,
        // which would make another window than the one asked for (#413).
        let requested = if start.reopen_only.is_some() && target.is_none() && agents.is_none() {
            Err(RunningWindowStop::Missing("no_new_window"))
        } else {
            request_running_window(
                core,
                id,
                pid,
                name,
                bounds,
                target,
                is_url,
                agents.as_ref(),
                catch_pause,
                cx,
            )
            .await
        };
        match requested {
            Ok(page) => pipe_page = page,
            Err(stop) => {
                // No window will take the user's focus: what was held goes to
                // their window, which still has it.
                finish_key_hold(&mut hold, agent_screen_model::key_hold::End::NoWindow, cx).await;
                let mut handled_reopen = false;
                if let RunningWindowStop::Missing(reason) = stop
                    && target.is_none()
                    && agents.is_none()
                    && agent_screen_model::launch::REOPEN_REASONS.contains(&reason)
                {
                    // Disarm and await full observer + AeroSpace-follower
                    // teardown BEFORE probing eligibility and BEFORE any
                    // reopen step, so nothing from `catch` can move a window
                    // before or after teardown (#413).
                    let caught_already = catch.as_ref().and_then(|c| c.taken()).is_some();
                    if let Some(active_catch) = catch.take() {
                        active_catch.stop().await;
                    }
                    if !caught_already {
                        let (windowless, fresh_on_screen, fresh_all_ids) =
                            off(cx, move || probe_windowless(pid)).await;
                        log::info!("launch: {name} has no new window ({reason}); {windowless:?}");
                        let reopen_only = start.reopen_only;
                        let bundle = off(cx, move || app::bundle_id(pid)).await;
                        // A Protected App's window comes only with the
                        // user's word, unless No restrictions is on.
                        let protected = core
                            .read_with(cx, |c, _| c.autonomy.protected(bundle.as_deref()))
                            && !crate::autonomy::unrestricted();
                        let mut needs_consent = false;
                        // A window of it put away where the user can't see
                        // it, minimized, hidden or on another Space, comes
                        // onto the display itself, with no Window Request
                        // (ADR 0007). place_window's reopen of one window
                        // brings only that one.
                        let recover: Vec<u32> = windowless
                            .recover
                            .iter()
                            .copied()
                            .filter(|&w| reopen_only.is_none_or(|only| only == w))
                            .collect();
                        if !windowless.open && !recover.is_empty() {
                            let initial = core.read_with(cx, |c, _| {
                                c.displays.get(id).map(|d| (d.kind, d.lifetime))
                            });
                            let bundle = bundle.clone();
                            let candidates: Vec<(windows::Window, Option<String>)> =
                                off(cx, move || {
                                    recover
                                        .iter()
                                        .filter_map(|&w| windows::find_any(w))
                                        .filter(|w| w.target.pid == pid)
                                        .map(|w| (w, bundle.clone()))
                                        .collect()
                                })
                                .await;
                            match recover_onto(core, id, initial, &candidates, cx).await? {
                                Recovery::Placed(_, target) => {
                                    let placed = off(cx, move || windows::find(target.window_id))
                                        .await
                                        .filter(|w| w.target == target);
                                    if let Some(window) = placed {
                                        log::info!(
                                            "launch: {name}'s window {} was off the user's screen; brought it onto display {id}",
                                            target.window_id
                                        );
                                        return Ok(Launched {
                                            window: Some(window),
                                            was_running: true,
                                            reason: Some("recovered"),
                                            pid: None,
                                            shared: false,
                                            turns: None,
                                            windows_on: Vec::new(),
                                        });
                                    }
                                }
                                Recovery::NeedsConsent(..) => {
                                    log::info!(
                                        "launch: {name}'s put-away window needs the user's word (Protected App, Kept Window, taken back or on their screen now)"
                                    );
                                    needs_consent = true;
                                }
                                Recovery::Failed(err) => {
                                    log::info!(
                                        "launch: {name}'s put-away windows didn't come onto the display: {err:?}"
                                    );
                                }
                            }
                        }
                        // Display records, read only: a live display's record
                        // of a window on screen, or a hand-over in flight,
                        // stops the reopen. Any other record of a window the
                        // reopen may show again is stale (WeChat never
                        // destroys its closed main window): it stays as it is
                        // until the reopened window is claimed, which carries
                        // its Origin and Home over. A Kept Window or one the
                        // user took back that the reopen would show again
                        // needs the user's word.
                        let reshow = windowless.reshow.clone();
                        let on_screen_now: std::collections::HashSet<u32> =
                            fresh_on_screen.iter().copied().collect();
                        let (still_live, vetoed, users, recorded_after, stale) =
                            core.read_with(cx, |c, _| {
                                let live = c.displays.get(id).is_some_and(|d| d.is_live());
                                let mut vetoed = false;
                                let mut stale = Vec::new();
                                for d in &c.displays.list {
                                    for r in d.records.values().filter(|r| r.target.pid == pid) {
                                        let wid = r.target.window_id;
                                        if agent_screen_model::launch::record_vetoes_reopen(
                                            d.is_live(),
                                            on_screen_now.contains(&wid),
                                        ) || d.is_handing_over(wid)
                                        {
                                            vetoed = true;
                                        } else if reshow.contains(&wid) {
                                            stale.push((d.id, wid));
                                        }
                                    }
                                }
                                let users = reshow.iter().any(|&w| {
                                    c.autonomy.kept.contains(w)
                                        || c.displays.list.iter().any(|d| d.returned.contains(&w))
                                        || windows::is_users(w)
                                });
                                let recorded_after: std::collections::HashSet<u32> = c
                                    .displays
                                    .list
                                    .iter()
                                    .flat_map(|d| d.records.keys().copied())
                                    .collect();
                                (live, vetoed, users, recorded_after, stale)
                            });
                        let stale_wids: std::collections::HashSet<u32> =
                            stale.iter().map(|&(_, w)| w).collect();
                        // place_window's reopen answers only for the window it
                        // asked for: one the reopen may show again.
                        let only_reshown = reopen_only.is_none_or(|w| reshow.contains(&w));
                        let may_reopen = windowless.may_reopen
                            && !vetoed
                            && still_live
                            && !protected
                            && !users
                            && !needs_consent
                            && only_reshown;
                        let reopen = agent_screen_model::launch::should_reopen_windowless(
                            was_running,
                            target.is_some(),
                            agents.is_some(),
                            reason,
                            may_reopen,
                        );
                        if reopen {
                            // A stale record's window may come back as the
                            // reopened one; every other record is an old one.
                            before.retain(|w| !stale_wids.contains(w));
                            before.extend(recorded_after.difference(&stale_wids).copied());
                        } else {
                            before.extend(recorded_after);
                        }
                        before.extend(fresh_on_screen);
                        all_before.extend(fresh_all_ids);
                        if !reopen && windowless.may_reopen && (protected || users || needs_consent)
                        {
                            log::info!(
                                "launch: {name} has no open window, but its window needs the user's word (protected {protected}, the user's {users}, consent {needs_consent}); not reopened"
                            );
                            reopen_refusal = Some("reopen_needs_consent");
                        } else if !reopen && reopen_only.is_some() {
                            reopen_refusal = Some("reopen_failed");
                        }
                        if reopen {
                            // Register the sticky user-input watch BEFORE the
                            // first reopen step so even early user input is
                            // permanently latched (#413).
                            let watch = begin_reopen_watch(pid);
                            let front_before = off(cx, app::frontmost_pid).await;
                            let sent = off(cx, move || app::send_reopen_event(pid)).await;
                            log::info!(
                                "launch: {name} is running with no open windows; sent the reopen event: {sent:?}"
                            );
                            reopen_watch = Some(watch);
                            reopen_cascade = Some(ReopenCascade::new(front_before));
                            closed_reopenable = windowless.reshow;
                            stale_reopen = stale;
                            handled_reopen = true;
                        }
                    }
                }
                if !handled_reopen {
                    if let RunningWindowStop::Missing("no_new_window" | "menus_unreadable") = stop
                        && is_url
                        && agents.is_none()
                        && let Some(url) = target
                        && let Some(window) = held_url_window(core, id, pid, cx).await
                    {
                        if let Some(c) = catch.as_ref() {
                            c.pause(false);
                        }
                        let opened = match open_in_background(
                            path.clone(),
                            Some(url.to_string()),
                            false,
                            &Start::default(),
                            cx,
                        )
                        .await
                        {
                            Some(outcome) => {
                                cx.background_executor()
                                    .spawn(async move {
                                        outcome
                                            .recv_timeout(Duration::from_secs(10))
                                            .unwrap_or(false)
                                    })
                                    .await
                            }
                            None => false,
                        };
                        // Give the catch time to place a new window the URL opens.
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                        drop(catch);
                        if !opened {
                            return Err(ControlError::failed(format!(
                                "{name} could not open the URL in its window on this display"
                            )));
                        }
                        log::info!(
                            "launch: {name} has no new window; opened the URL in its window {} on this display",
                            window.target.window_id
                        );
                        return Ok(Launched {
                            window: Some(window),
                            was_running: true,
                            reason: Some("display_window"),
                            pid: None,
                            shared: false,
                            turns: None,
                            windows_on: Vec::new(),
                        });
                    }
                    if let Some(active_catch) = catch.take() {
                        active_catch.stop().await;
                    }
                    // Another session has the app's window: name it, so the
                    // agent asks for that window instead of the user to quit.
                    let turns = match stop {
                        RunningWindowStop::Missing(
                            "no_new_window" | "menus_unreadable" | "app_busy",
                        ) => held_turn(core, id, pid, cx).await,
                        _ => None,
                    };
                    return match stop {
                        RunningWindowStop::Failed(err) => Err(err),
                        RunningWindowStop::Missing(reason) if is_url => {
                            let next = match (reason, &turns) {
                                ("just_started" | "still_starting", _) => {
                                    "Wait a few seconds and call launch_app again".to_string()
                                }
                                (_, Some(turn)) => format!(
                                    "Another agent session has its window {}: call place_window with that window_id to ask for it, then call launch_app again with the same open to open the URL in that window. Don't ask the user to quit {name}",
                                    turn.w
                                ),
                                ("app_busy", None) => format!(
                                    "{name} shows a dialog or sheet that blocks a new window: call place_window with app {name} to bring that window onto the display and finish it there, then call launch_app again"
                                ),
                                _ => format!(
                                    "Call place_window with app {name} to bring its window onto the display, then call launch_app again with the same open to open the URL in that window. Don't ask the user to quit {name}"
                                ),
                            };
                            let mut text = format!(
                                "{name} is running and can't open a new window now ({reason}), so the URL was not opened. {next}."
                            );
                            if let Some(turn) = turns {
                                text.push('\n');
                                text.push_str(&window_turn::line(&[turn]));
                            }
                            Err(ControlError::failed(text))
                        }
                        RunningWindowStop::Missing(reason) => {
                            let windows_on = match (reason, &turns) {
                                ("no_new_window" | "menus_unreadable" | "app_busy", None) => {
                                    windows_away(core, id, pid, cx).await
                                }
                                _ => Vec::new(),
                            };
                            if !windows_on.is_empty() {
                                log::info!(
                                    "launch: {name} opened no window ({reason}); its windows are on {windows_on:?}, none on the user's screen"
                                );
                            }
                            Ok(Launched {
                                window: None,
                                was_running,
                                reason: Some(reopen_refusal.unwrap_or(reason)),
                                pid: None,
                                shared: false,
                                turns,
                                windows_on,
                            })
                        }
                    };
                }
            }
        }
    }
    settle_window(
        attempt,
        PendingWindow {
            reopen_cascade,
            reopen_watch,
            hold,
            launch_turn,
            outcome,
            launching,
            catch,
            pipe_page,
            closed_reopenable,
            stale_reopen,
            reopen_refusal,
        },
        cx,
    )
    .await
}
