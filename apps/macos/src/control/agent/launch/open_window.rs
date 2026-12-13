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
use crate::core::Core;
use crate::mac::{app, windows};
use crate::model::DisplayId;
use agent_screen_model::app_turn::What;
use agent_screen_model::window_turn;
use gpui::{AsyncApp, Entity};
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
        target,
        start,
        was_running: _,
        bounds,
        is_url,
        asked_for_window,
        user_window,
        pid,
        ..
    } = attempt;
    let agents = attempt.agents.clone();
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
    let mut state = ReopenState::default();
    if asked_for_window {
        launching = Some(note_launching(id, pid));
        let catch_pause = catch.as_ref().map(crate::mac::catch::Catch::pause_handle);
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
                let reopened = match stop {
                    RunningWindowStop::Missing(reason)
                        if target.is_none()
                            && agents.is_none()
                            && agent_screen_model::launch::REOPEN_REASONS.contains(&reason) =>
                    {
                        reopen_windowless(&mut attempt, reason, &mut state, &mut catch, cx).await?
                    }
                    _ => Reopened::NotHandled,
                };
                match reopened {
                    Reopened::Launched(launched) => return Ok(*launched),
                    Reopened::Handled => {}
                    Reopened::NotHandled => {
                        return no_window_reply(&attempt, stop, state.refusal, catch, cx).await;
                    }
                }
            }
        }
    }
    settle_window(
        attempt,
        PendingWindow {
            reopen_cascade: state.cascade,
            reopen_watch: state.watch,
            hold,
            launch_turn,
            outcome,
            launching,
            catch,
            pipe_page,
            closed_reopenable: state.closed_reopenable,
            stale_reopen: state.stale_reopen,
            reopen_refusal: state.refusal,
        },
        cx,
    )
    .await
}

/// What the reopen of a windowless app left to settle.
#[derive(Default)]
struct ReopenState {
    watch: Option<ReopenWatchGuard>,
    cascade: Option<ReopenCascade>,
    closed_reopenable: std::collections::HashSet<u32>,
    /// Records of the closed windows a reopen may show again, by display:
    /// left as they are until the reopened window is claimed (#413).
    stale_reopen: Vec<(DisplayId, u32)>,
    /// Why a windowless app wasn't reopened, when it needed the user's word
    /// or the window asked for can't come back that way.
    refusal: Option<&'static str>,
}

/// How a reopen of a windowless app went.
enum Reopened {
    /// A window of it came onto the display.
    Launched(Box<Launched>),
    /// The reopen event went out.
    Handled,
    /// No reopen: another way to answer.
    NotHandled,
}

/// An app that opened no new window may have none at all: bring a window
/// it put away onto the display, or reopen it.
async fn reopen_windowless(
    attempt: &mut LaunchAttempt<'_>,
    reason: &'static str,
    state: &mut ReopenState,
    catch: &mut Option<crate::mac::catch::Catch>,
    cx: &mut AsyncApp,
) -> Result<Reopened, ControlError> {
    let LaunchAttempt {
        core,
        id,
        name,
        target,
        start,
        ref agents,
        was_running,
        pid,
        ref mut before,
        ref mut all_before,
        ..
    } = *attempt;
    let mut handled = false;
    // Disarm and await full observer + AeroSpace-follower
    // teardown BEFORE probing eligibility and BEFORE any
    // reopen step, so nothing from `catch` can move a window
    // before or after teardown (#413).
    let caught_already = catch
        .as_ref()
        .and_then(crate::mac::catch::Catch::taken)
        .is_some();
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
        let protected = core.read_with(cx, |c, _| c.autonomy.protected(bundle.as_deref()))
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
            match recover_put_away(core, id, name, (pid, recover, bundle.clone()), cx).await? {
                Recovered::Launched(launched) => return Ok(Reopened::Launched(launched)),
                Recovered::NeedsConsent => needs_consent = true,
                Recovered::Nothing => {}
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
        let Records {
            still_live,
            vetoed,
            users,
            recorded_after,
            stale,
        } = read_records(core, id, pid, &reshow, &on_screen_now, cx);
        let stale_wids: std::collections::HashSet<u32> = stale.iter().map(|&(_, w)| w).collect();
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
        if !reopen && windowless.may_reopen && (protected || users || needs_consent) {
            log::info!(
                "launch: {name} has no open window, but its window needs the user's word (protected {protected}, the user's {users}, consent {needs_consent}); not reopened"
            );
            state.refusal = Some("reopen_needs_consent");
        } else if !reopen && reopen_only.is_some() {
            state.refusal = Some("reopen_failed");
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
            state.watch = Some(watch);
            state.cascade = Some(ReopenCascade::new(front_before));
            state.closed_reopenable = windowless.reshow;
            state.stale_reopen = stale;
            handled = true;
        }
    }
    Ok(if handled {
        Reopened::Handled
    } else {
        Reopened::NotHandled
    })
}

/// Another window of the app on this display takes the URL, as the app
/// has no new window to give.
async fn open_url_in_window(
    attempt: &LaunchAttempt<'_>,
    window: windows::Window,
    catch: Option<crate::mac::catch::Catch>,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    let LaunchAttempt {
        name,
        ref path,
        target,
        ..
    } = *attempt;
    let url = target.expect("a URL to open");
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
    Ok(Launched {
        window: Some(window),
        was_running: true,
        reason: Some("display_window"),
        pid: None,
        shared: false,
        turns: None,
        windows_on: Vec::new(),
    })
}

/// The answer for an app that opened no window and was not reopened: the
/// URL goes to its window on the display, or the reason, with who holds it.
async fn no_window_reply(
    attempt: &LaunchAttempt<'_>,
    stop: RunningWindowStop,
    refusal: Option<&'static str>,
    mut catch: Option<crate::mac::catch::Catch>,
    cx: &mut AsyncApp,
) -> Result<Launched, ControlError> {
    let LaunchAttempt {
        core,
        id,
        name,
        target,
        ref agents,
        was_running,
        is_url,
        pid,
        ..
    } = *attempt;
    if let RunningWindowStop::Missing("no_new_window" | "menus_unreadable") = stop
        && is_url
        && agents.is_none()
        && target.is_some()
        && let Some(window) = held_url_window(core, id, pid, cx).await
    {
        return open_url_in_window(attempt, window, catch, cx).await;
    }
    if let Some(active_catch) = catch.take() {
        active_catch.stop().await;
    }
    // Another session has the app's window: name it, so the
    // agent asks for that window instead of the user to quit.
    let turns = match stop {
        RunningWindowStop::Missing("no_new_window" | "menus_unreadable" | "app_busy") => {
            held_turn(core, id, pid, cx).await
        }
        _ => None,
    };
    match stop {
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
                reason: Some(refusal.unwrap_or(reason)),
                pid: None,
                shared: false,
                turns,
                windows_on,
            })
        }
    }
}

/// How bringing a put-away window onto the display went.
enum Recovered {
    Launched(Box<Launched>),
    /// The window needs the user's word.
    NeedsConsent,
    Nothing,
}

/// A window of the app put away where the user can't see it, minimized,
/// hidden or on another Space, comes onto the display itself, with no
/// Window Request (ADR 0007). `put_away` is the app's pid, its windows to
/// recover and its bundle id.
async fn recover_put_away(
    core: &Entity<Core>,
    id: DisplayId,
    name: &str,
    put_away: (i32, Vec<u32>, Option<String>),
    cx: &mut AsyncApp,
) -> Result<Recovered, ControlError> {
    let (pid, recover, bundle) = put_away;
    let initial = core.read_with(cx, |c, _| c.displays.get(id).map(|d| (d.kind, d.lifetime)));
    let bundle = bundle.clone();
    let candidates: Vec<(windows::Window, Option<String>)> = off(cx, move || {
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
                return Ok(Recovered::Launched(Box::new(Launched {
                    window: Some(window),
                    was_running: true,
                    reason: Some("recovered"),
                    pid: None,
                    shared: false,
                    turns: None,
                    windows_on: Vec::new(),
                })));
            }
        }
        Recovery::NeedsConsent(..) => {
            log::info!(
                "launch: {name}'s put-away window needs the user's word (Protected App, Kept Window, taken back or on their screen now)"
            );
            return Ok(Recovered::NeedsConsent);
        }
        Recovery::Failed(err) => {
            log::info!("launch: {name}'s put-away windows didn't come onto the display: {err:?}");
        }
    }
    Ok(Recovered::Nothing)
}

/// What the displays' records say about reopening an app's windows.
struct Records {
    still_live: bool,
    vetoed: bool,
    users: bool,
    recorded_after: std::collections::HashSet<u32>,
    stale: Vec<(DisplayId, u32)>,
}

/// Display records, read only: a live display's record of a window on
/// screen, or a hand-over in flight, stops the reopen. Any other record of
/// a window the reopen may show again is stale (WeChat never destroys its
/// closed main window): it stays as it is until the reopened window is
/// claimed, which carries its Origin and Home over. A Kept Window or one
/// the user took back that the reopen would show again needs the user's
/// word.
fn read_records(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    reshow: &std::collections::HashSet<u32>,
    on_screen_now: &std::collections::HashSet<u32>,
    cx: &AsyncApp,
) -> Records {
    core.read_with(cx, |c, _| {
        let live = c
            .displays
            .get(id)
            .is_some_and(agent_screen_model::model::Display::is_live);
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
        Records {
            still_live: live,
            vetoed,
            users,
            recorded_after,
            stale,
        }
    })
}
