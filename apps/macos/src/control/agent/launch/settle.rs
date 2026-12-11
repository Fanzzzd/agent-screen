//! Finds and places the window that answers a launch.

use super::{LaunchAttempt, PendingWindow, Start};

use super::super::windows::follow::{settle, settle_following};
use super::super::windows::place_lifecycle::REOPEN_USER_TAKEN_MSG;
use super::super::windows::reopen::{
    ReopenStep, promote_reopen_watch, reopen_watch_user_took, reopened_user_took_for,
    restore_reopen_front,
};
use super::super::windows::strays::keep_catch;
use super::plan::PageWindow;
use super::running::{
    finish_key_hold, open_url_in_new_window, shows_document, spawn_url_handback, start_key_hold,
    unclaim_and_already_running, waited_long_enough,
};
use super::watch::{
    UNDESCRIBED_WAIT, Undescribed, adopt_undescribed, find_undescribed, user_acted_in,
    watch_cold_start, watch_late_document,
};
use super::{Launched, held_turn, open_in_background, wait_for_page};
use crate::control::off;
use crate::control::server::ControlError;
use crate::mac::{app, ax, cg, devtools, windows};
use agent_screen_model::new_window::Follow;
use agent_screen_model::window_turn;
use gpui::AsyncApp;
use std::time::{Duration, Instant};

pub(super) async fn settle_window(
    attempt: LaunchAttempt<'_>,
    pending: PendingWindow,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    let LaunchAttempt {
        core,
        id,
        name,
        path,
        target,
        start,
        agents,
        started,
        before,
        all_before,
        instances_before,
        was_running,
        bounds,
        screen,
        is_url,
        asked_for_window,
        document,
        requested_at,
        user_window,
        windowless,
        process_origin,
        single_instance_risk,
        pid,
        launched_at,
    } = attempt;
    let PendingWindow {
        mut catch,
        mut launching,
        mut outcome,
        mut launch_turn,
        mut hold,
        mut reopen_watch,
        mut reopen_cascade,
        pipe_page,
        closed_reopenable,
        stale_reopen,
        mut reopen_refusal,
    } = pending;
    let asked_at = Instant::now();

    // A running app may be the user's: its new window is the one the catch
    // took, never one the user opens meanwhile. A starting app's windows
    // are all Agent Screen's.
    // Off the main thread: reading a window's document asks the app, which
    // may be busy.
    let reopen_only = start.reopen_only;
    let stale_wids: std::collections::HashSet<u32> = stale_reopen.iter().map(|&(_, w)| w).collect();
    let find_ours = |taken: Option<u32>, reopen_watch_id: Option<u64>| {
        let (before, all_before, closed_reopenable, document, page, stale_wids) = (
            before.clone(),
            all_before.clone(),
            closed_reopenable.clone(),
            document.clone(),
            pipe_page.clone(),
            stale_wids.clone(),
        );
        let url = target.filter(|_| is_url).map(String::from);
        async move {
            // The frame of the window that shows the pipe's page now, read
            // beside the system's list so a window being moved still matches.
            let page_frame = page.as_ref().and_then(|(target, _)| {
                devtools::channel(pid, Duration::from_secs(1))?
                    .window_of(target)
                    .map(|(_, frame)| frame)
            });
            let kind = page.as_ref().map(|(_, kind)| *kind);
            // Whether `w` is the window that shows the pipe's page.
            let page_window =
                |w: &windows::Window| match kind? {
                    PageWindow::New | PageWindow::Open => Some(page_frame.is_some_and(|f| {
                        agent_screen_model::agent_browser::same_frame(f, w.bounds)
                    })),
                    // Found by the page it shows, on this display.
                    PageWindow::Frameless => Some(
                        bounds.contains(w.bounds.mid())
                            && url.as_deref().is_none_or(|url| {
                                ax::web_url(w.target).is_some_and(|shown| {
                                    agent_screen_model::launch::same_page(url, &shown)
                                })
                            }),
                    ),
                };
            let in_open_window = matches!(kind, Some(PageWindow::Open | PageWindow::Frameless));
            let all = windows::all();
            if let Some(found) = all.iter().find(|w| {
                w.target.pid == pid
                    && w.layer == 0
                    && reopen_only.is_none_or(|only| only == w.target.window_id)
                    && (in_open_window || !before.contains(&w.target.window_id))
                    && agent_screen_model::launch::answers_launch(
                        was_running,
                        page_window(w),
                        taken == Some(w.target.window_id),
                        // Asked only when nothing else decides: it asks the app.
                        || {
                            document
                                .as_deref()
                                .is_some_and(|d| shows_document(w.target, d))
                        },
                    )
            }) {
                return Some(found.clone());
            }
            // Background reopen fallback (#413): if the app had no open windows
            // and created or ordered front a single main AXWindow without
            // firing `AXWindowCreated`, claim it ONLY when no display owns it,
            // its AXRole is `AXWindow`, the user did not act in the app since
            // the reopen began, and exactly one new or previously off-screen
            // layer-0 window appeared. A window that existed off screen, as
            // WeChat's closed main window, counts once it comes on screen;
            // one a display recorded only as closed (stale) counts too.
            // place_window's reopen of one window takes only that window.
            if let Some(watch_id) = reopen_watch_id
                && taken.is_none()
            {
                let mut candidates = all.into_iter().filter(|w| {
                    w.target.pid == pid
                        && w.layer == 0
                        && reopen_only.is_none_or(|only| only == w.target.window_id)
                        && !before.contains(&w.target.window_id)
                        && (!all_before.contains(&w.target.window_id)
                            || closed_reopenable.contains(&w.target.window_id))
                });
                if let (Some(only), None) = (candidates.next(), candidates.next())
                    && (windows::recorded_owner(only.target.window_id).is_none()
                        || stale_wids.contains(&only.target.window_id))
                    && ax::window_element(only.target).is_some_and(|el| {
                        ax::string_attribute(&el, "AXRole").as_deref() == Some("AXWindow")
                    })
                    && !reopen_watch_user_took(watch_id)
                {
                    return Some(only);
                }
            }
            None
        }
    };
    let mut gave_up = false;
    // A window the busy app still couldn't describe when the launch gave
    // up waiting for it (#270), by its number once known: moved to the
    // display once the app describes it.
    let mut undescribed: Option<Option<u32>> = None;
    // Done with that window: taken, or left where it is.
    let mut passed_undescribed = false;
    // Takes over from `catch` for a file still opening, with no gap between.
    let mut document_catch = None;
    // Every 25 ms for 6 s: the caught window is answered within a tick.
    for tick in 0..240 {
        cx.background_executor()
            .timer(Duration::from_millis(25))
            .await;
        if single_instance_risk && tick % 8 == 0 && off(cx, process_origin.quit_check(pid)).await {
            drop(catch);
            return unclaim_and_already_running(core, id, pid, name, &instances_before, cx).await;
        }
        let mut taken = catch.as_ref().and_then(|c| c.taken());
        // A window the busy app couldn't describe as it showed is the
        // catch's too, once the app says it is a window (#270), unless the
        // user has acted in the app since (ADR 0007).
        if taken.is_none()
            && !passed_undescribed
            && let Some(kept) = catch.as_ref().and_then(|c| c.undescribed())
        {
            let before = all_before.clone();
            match off(cx, move || find_undescribed(pid, kept, &before)).await {
                Undescribed::Busy if asked_at.elapsed() < UNDESCRIBED_WAIT => continue,
                // A busy app lists the window only once it answers.
                Undescribed::Busy => {
                    undescribed = Some(kept);
                    break;
                }
                Undescribed::Unsure => {
                    log::info!(
                        "launch: {name} answered, but no window is surely the one it made; left where it is"
                    );
                    passed_undescribed = true;
                }
                Undescribed::Window { id: window, .. } if user_acted_in(pid, asked_at) => {
                    log::info!(
                        "launch: {name} window {window} came while the user acted in the app; left where it is"
                    );
                    passed_undescribed = true;
                }
                Undescribed::Window {
                    id: window,
                    described: true,
                } => taken = Some(window),
                // Waiting for the app to describe it: the launch doesn't
                // give up meanwhile.
                Undescribed::Window { .. } if asked_at.elapsed() < UNDESCRIBED_WAIT => continue,
                Undescribed::Window { id: window, .. } => {
                    undescribed = Some(Some(window));
                    break;
                }
            }
        }
        let open_failed = outcome.failed();
        // A window already caught is the app's answer; keep it even if
        // `open` reports a failure, so it isn't left unclaimed.
        if open_failed && taken.is_none() {
            return Err(ControlError::failed(format!("could not open {name}")));
        }
        // The user stepped into the app during a reopen: its window stays
        // theirs, and no further reopen step goes to an app they use (#413).
        if let Some(watch_id) = reopen_watch.as_ref().map(|w| w.id)
            && off(cx, move || reopen_watch_user_took(watch_id)).await
        {
            log::info!("launch: the user used {name} during its reopen; no further reopen step");
            return Err(ControlError::failed(
                "the user used the app before its window reached the display; it stays with them",
            ));
        }
        // A running app had its chance: stop taking its windows, which may
        // now be the user's. A reopen gives up on its own time.
        if was_running
            && taken.is_none()
            && reopen_cascade.is_none()
            && waited_long_enough(
                asked_for_window,
                asked_at,
                requested_at,
                outcome.finished.map(|(_, at)| at),
            )
        {
            document_catch = match document.clone() {
                Some(d) => crate::mac::catch::Catch::for_document(pid, id, screen.clone(), d).await,
                None => None,
            };
            log::debug!(
                "launch: {name} file catch armed: {}",
                document_catch.is_some()
            );
            catch = None;
            gave_up = true;
            break;
        }
        if let Some(fresh) = cx
            .background_executor()
            .spawn(find_ours(taken, reopen_watch.as_ref().map(|w| w.id)))
            .await
        {
            let found = started.elapsed().as_millis();
            let detected = Instant::now();
            // A hold that ended before the window came, on a click or its
            // time limit, left the window free to take the user's keys:
            // hold them again until the hand-back.
            if let Some(user) = user_window
                && asked_for_window
                && !hold.as_ref().is_some_and(|h| h.holding())
            {
                if let Some(ended) = hold.take() {
                    ended.detach();
                }
                hold = start_key_hold(user, cx).await;
                log::debug!(
                    "launch: keys held again for the late window: {}",
                    hold.is_some()
                );
            }
            // A running app's new window is its key window from the start,
            // where the user's typing goes until Agent Screen hands focus
            // back (#110): send the URL now, before placing the window, so
            // that comes sooner. The browser opens it in its key window.
            let opened = open_url_in_new_window(
                fresh.target,
                &path,
                target,
                was_running,
                is_url,
                agents.is_some(),
                cx,
            )
            .await;
            // While the window is placed, watch for the URL, and give the
            // user's window its key focus back the moment it shows: placing
            // takes most of a second, all of it with the user typing into
            // the new window (#110). The focus record is refused in the
            // front app, so it goes through accessibility, as a click would.
            let handback = match (opened, target) {
                (Some(true), Some(url)) => Some(spawn_url_handback(
                    fresh.target,
                    url.to_string(),
                    detected,
                    hold.take(),
                    user_window,
                    cx,
                )),
                _ => None,
            };
            let placed = if let Some(watch) = reopen_watch.take() {
                let watch_id = watch.id;
                let fresh_target = fresh.target;
                let promoted = off(cx, move || promote_reopen_watch(watch_id, fresh_target)).await;
                let Some(token) = promoted else {
                    restore_reopen_front(pid, name, reopen_cascade.as_ref(), true, cx).await;
                    return Err(ControlError::failed(
                        "the user used the app before its window reached the display; it stays with them",
                    ));
                };
                let placed = settle_following(
                    core,
                    fresh.target,
                    id,
                    Follow::Exact,
                    None,
                    Some(token),
                    &stale_reopen,
                    cx,
                )
                .await;
                // Whether the user stepped in, by the promoted token while it
                // is still tracked, or by what settling found before it let
                // the token go: a user-taken answer, or a Kept Window.
                let user_took = placed.as_ref().is_err_and(|e| {
                    e.message == REOPEN_USER_TAKEN_MSG
                        || e.message.starts_with("the user activated or interacted")
                }) || off(cx, move || {
                    reopened_user_took_for(fresh_target, Some(token))
                        || windows::is_users(fresh_target.window_id)
                })
                .await;
                // An app that shows its reopened window may activate itself,
                // as WeChat does, whether or not the window reached the
                // display: the user's front app comes back unless the user
                // has acted in this one since (ADR 0001).
                restore_reopen_front(pid, name, reopen_cascade.as_ref(), user_took, cx).await;
                placed?
            } else {
                settle(core, fresh.target, id, cx).await?
            };
            log::debug!(
                "launch: {name} window at {found} ms, placed at {} ms",
                started.elapsed().as_millis()
            );
            // Whether the running app's new window may give its key focus
            // back to the user's window before the call ends: one asked for
            // with nothing to open, or one that shows the agent's URL.
            let mut settled = was_running && target.is_none();
            if let (Some(opened), Some(target)) = (opened, target) {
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
                finish_key_hold(&mut hold, agent_screen_model::key_hold::End::HandedBack, cx).await;
            }
            // A window the agents' instance opens through its pipe shows
            // behind the windows already on the display, such as another
            // Chrome's, which then takes the agent's clicks. Raise it until
            // it is in front at its middle; a raise activates nothing
            // (ADR 0022).
            if windowless || agents.is_some() {
                let target = placed.target;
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
                log::debug!(
                    "launch: the agents' window {target:?}; in front of it before and after raising: {front:?}"
                );
            }
            // An app started in the background drops the first click on its
            // window, which only makes the window key: spend it here.
            if !was_running {
                core.update(cx, |c, _| c.forwarder(id))
                    .wake(placed.target, placed.bounds);
            }
            // The window is caught and placed: the page's load needs no
            // turn.
            drop(launch_turn.take());
            // A page's buttons work only once its scripts have run: an
            // agent clicking straight after would click a dead page.
            if is_url {
                wait_for_page(placed.target, cx).await;
            }
            keep_catch(core, id, catch, cx);
            // A starting app's later windows, such as a main window after a
            // loading one, may come while it is too busy for the catch.
            if !was_running && !start.agents_start {
                let mut seen = before.clone();
                seen.insert(placed.target.window_id);
                watch_cold_start(core, id, pid, seen, true, launched_at, screen.clone(), cx);
            }
            log::debug!(
                "launch: {name} answered at {} ms",
                started.elapsed().as_millis()
            );
            return Ok(Launched {
                window: Some(placed),
                was_running,
                reason: None,
                pid: (!was_running).then_some(pid),
                shared: false,
                turns: None,
                windows_on: Vec::new(),
            });
        }
        // A background reopen goes on to its next step while no window came
        // (#413): `open -g`, then the app's Window menu, then it gives up.
        // Only after `find_ours` looked, so a window that just came is
        // claimed rather than sent another step or given up on.
        if taken.is_none()
            && let Some(cascade) = reopen_cascade.as_mut()
        {
            let mut step = cascade.due();
            // Each fallback step asks again: the app may have become a
            // Protected App, a window it would show again Kept or taken
            // back, or the display ended or entered a Takeover meanwhile.
            if matches!(
                step,
                Some(ReopenStep::OpenInBackground | ReopenStep::WindowMenu)
            ) {
                let bundle = off(cx, move || app::bundle_id(pid)).await;
                let unrestricted = crate::autonomy::unrestricted();
                let reshow = closed_reopenable.clone();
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
                    log::info!(
                        "launch: {name}'s reopen stops before its next step (display live {live}, consented {consented})"
                    );
                    if !consented {
                        reopen_refusal = Some("reopen_needs_consent");
                    }
                    step = Some(ReopenStep::GiveUp);
                }
            }
            // `open -g` acts on the bundle path: once the reopened process
            // has exited it would cold-start a replacement instead.
            if matches!(step, Some(ReopenStep::OpenInBackground)) {
                let bundle_path = path.clone();
                let exited = off(cx, move || !app::is_bundle_pid_running(pid, &bundle_path)).await;
                if exited {
                    log::info!("launch: {name} exited before open -g; its reopen gives up");
                    step = Some(ReopenStep::GiveUp);
                }
            }
            match step {
                Some(ReopenStep::OpenInBackground) => {
                    log::info!(
                        "launch: {name} showed no window for the reopen event; opening it with open -g"
                    );
                    // Its outcome doesn't matter: the next step follows on time.
                    let _ =
                        open_in_background(path.clone(), None, false, &Start::default(), cx).await;
                }
                Some(ReopenStep::WindowMenu) => {
                    let pressed =
                        off(cx, move || ax::press_reopen_item(pid, &app::names(pid))).await;
                    log::info!(
                        "launch: {name} showed no window for open -g; its Window menu item pressed: {pressed}"
                    );
                }
                Some(ReopenStep::GiveUp) => {
                    log::info!("launch: {name} showed no window for any reopen step");
                    let watch_id = reopen_watch.as_ref().map(|w| w.id);
                    let user_took =
                        off(cx, move || watch_id.is_some_and(reopen_watch_user_took)).await;
                    restore_reopen_front(pid, name, reopen_cascade.as_ref(), user_took, cx).await;
                    catch = None;
                    gave_up = true;
                    break;
                }
                None => {}
            }
        }
    }
    drop(launch_turn);
    keep_catch(core, id, catch, cx);
    log::debug!("launch: {name} made no window of Agent Screen's (gave up early: {gave_up})");
    // A locked screen or a stuck lock-screen shield makes Accessibility
    // hide every window, which reads as a busy or still-starting app
    // (#423): say so instead. The watches below still adopt a late window.
    let lock_why = off(cx, ax::lock_shield_error_message).await;
    let lock_error = |why: &str| {
        ControlError::failed(format!("{name} has no window Agent Screen can see: {why}"))
    };
    if let Some(window) = undescribed {
        finish_key_hold(&mut hold, agent_screen_model::key_hold::End::NoWindow, cx).await;
        adopt_undescribed(
            core.clone(),
            id,
            pid,
            path.clone(),
            window,
            all_before.clone(),
            asked_at,
            user_window,
            cx,
        );
        if let Some(why) = lock_why {
            return Err(lock_error(why));
        }
        return Err(ControlError::failed(format!(
            "{name} made a new window but was too busy to say what it is within {} s{}. Agent Screen moves that window onto this display once {name} answers, unless the user acts in {name} first: call list_windows in a few seconds, then act in it",
            UNDESCRIBED_WAIT.as_secs(),
            if target.is_some() && is_url {
                ", so the URL was not opened in it"
            } else {
                ""
            }
        )));
    }
    finish_key_hold(&mut hold, agent_screen_model::key_hold::End::NoWindow, cx).await;
    // A slow launch can open its window after we stop waiting. Keep watching
    // so it does not stay on the user's screen: for an app Agent Screen
    // started, any new window; for a running app, the one showing the file.
    let (shown_already, watching) = watch_late_document(
        core,
        id,
        pid,
        &before,
        document,
        document_catch.take(),
        launching.take(),
        cx,
    )
    .await;
    if !watching && !was_running {
        // The kept catch takes the first window the moment it opens, unless
        // the user is clicking or typing then; the watch is for an app that
        // won't take observers yet. The cold start counts from the launch.
        watch_cold_start(
            core,
            id,
            pid,
            before,
            false,
            launched_at,
            screen.clone(),
            cx,
        );
    }
    if let Some(why) = lock_why {
        return Err(lock_error(why));
    }
    // Another session may have the app's window: name it, as the early
    // stop does, instead of advising the user to quit the app.
    let turns = if was_running {
        held_turn(core, id, pid, cx).await
    } else {
        None
    };
    // The URL waits for the new window, which never came: opening it now
    // would add a tab to whatever window the user has in front.
    if was_running && is_url {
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
        return Err(ControlError::failed(text));
    }
    Ok(Launched {
        window: None,
        was_running,
        pid: (!was_running).then_some(pid),
        shared: false,
        turns,
        windows_on: Vec::new(),
        reason: Some(if !was_running {
            "still_starting"
        } else if reopen_cascade.is_some() {
            // Running with no open window, and the reopen showed none, or
            // stopped as its window came to need the user's word.
            reopen_refusal.unwrap_or("reopen_failed")
        } else if asked_for_window {
            "no_new_window"
        } else if shown_already {
            "existing_window"
        } else {
            "still_opening"
        }),
    })
}
