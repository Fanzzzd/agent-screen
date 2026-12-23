//! Watches for late windows from an app that is still opening.

use super::super::windows::follow::settle_exact_for_lifetime;
use super::super::windows::strays::{still_agents, try_catch, users_windows};
use super::coordinator::{
    LateWindowActivity, LateWindowCheck, confirm_late_window_on_core, deadline_from_instant,
    evaluate_late_window_on_core, expire_pending_on_core, is_late_watch_cancelled,
    launch_move_guard, note_user_intervened_on_core,
};
use super::hidden_recovery::{HiddenRecoveryOutcome, recover_hidden_app, show_hidden_if_valid};
pub(in crate::control::agent) use super::late_document::watch_late_document;
use super::running::shows_document;
use crate::control::off;
use crate::core::Core;
use crate::mac::{app, ax, cg, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::launch::{
    FailureKind, LateWindowVerdict, LaunchId, UnsupportedReason, UserIntervention,
};
use agent_screen_model::new_window::{On, Role, Seen, Watch, watch};
use gpui::{AsyncApp, Entity};
use std::time::{Duration, Instant};

/// How long a cold start's windows count as the agent's, and the launch
/// watches for them (ADR 0007).
pub(in crate::control::agent) const LATE_WINDOW_WAIT: Duration =
    agent_screen_model::new_window::COLD_START;

/// How long a running app may take to make the window Agent Screen asked
/// for. A window it makes later may be the user's.
pub(in crate::control::agent) const ASKED_WINDOW_WAIT: Duration = Duration::from_millis(3000);

/// How long a launch waits, from asking, for a busy running app to say
/// what the window it just made is (#270).
pub(in crate::control::agent) const UNDESCRIBED_WAIT: Duration = Duration::from_secs(5);

/// How long after a launch gave up a busy app's window is still moved to
/// the display once the app describes it, as ADR 0007's watch waits.
pub(in crate::control::agent) const UNDESCRIBED_ADOPT: Duration = Duration::from_secs(60);

/// What accessibility says, now, of the window busy app `pid` made for a
/// launch but couldn't describe then (#270): `known` by the number the app
/// gave, or else its one new window not in `before`, as
/// `launch::undescribed_window` picks it. Blocking.
pub(in crate::control::agent) enum Undescribed {
    /// The app doesn't answer yet.
    Busy,
    /// No window is surely the one: gone, held by a display, or one of
    /// several new.
    Unsure,
    Window {
        id: u32,
        described: bool,
    },
}

pub(in crate::control::agent) fn find_undescribed(
    pid: i32,
    known: Option<u32>,
    before: &std::collections::HashSet<u32>,
) -> Undescribed {
    let Some(windows) = ax::windows_quick(pid) else {
        return Undescribed::Busy;
    };
    let listed: Vec<_> = windows
        .iter()
        .map(|w| agent_screen_model::launch::Listed {
            window: w.id,
            before: before.contains(&w.id),
            claimed: crate::mac::claims::display_of(w.id).is_some(),
            on_agent_display: w.frame.is_some_and(crate::mac::input::on_agent_display_at),
        })
        .collect();
    match agent_screen_model::launch::undescribed_window(known, &listed) {
        Some(id) => Undescribed::Window {
            id,
            described: windows.iter().any(|w| w.id == id && w.described),
        },
        None => Undescribed::Unsure,
    }
}

/// Whether the user pressed something in app `pid` since the launch asked
/// at `asked_at`, or acted towards it just now (ADR 0007): then a window
/// it made is left where it is, as it may be theirs.
pub(in crate::control::agent) fn user_acted_in(pid: i32, asked_at: Instant) -> bool {
    crate::mac::catch::user_acted_since(pid, asked_at)
        || crate::mac::catch::user_acted_recently(pid)
}

/// Move the window app `pid` made that it couldn't describe before the
/// launch gave up onto display `id` once the app says it is a window,
/// within `UNDESCRIBED_ADOPT`. `window` by its number, or else found on the
/// first tick the app answers while no launch of it runs, as the one new
/// window not in `before`, which holds all the app had when the launch
/// asked at `asked_at`, on screen or not. Not if the user has acted in the
/// app since, nor once it is gone or isn't surely the one: then it stays
/// where it is (ADR 0007). Once it is placed, `user_window` gets its key
/// focus back.
#[expect(
    clippy::too_many_arguments,
    reason = "background window adoption threads core, launch ticket, display, app metadata, and pre-launch snapshot"
)]
pub(in crate::control::agent) fn adopt_undescribed(
    core: Entity<Core>,
    launch_id: LaunchId,
    display_lifetime: u64,
    id: DisplayId,
    pid: i32,
    path: &std::path::Path,
    document: Option<std::path::PathBuf>,
    window: Option<u32>,
    before: std::collections::HashSet<u32>,
    tabs: crate::mac::catch::TabGuard,
    asked_at: Instant,
    user_window: Option<WindowTarget>,
    cx: &mut AsyncApp,
) {
    let path_key = path.to_string_lossy().into_owned();
    cx.spawn(async move |cx: &mut AsyncApp| {
        let started = Instant::now();
        let mut window = window;
        while started.elapsed() < UNDESCRIBED_ADOPT {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            if is_late_watch_cancelled(&core, launch_id, id, display_lifetime, cx) {
                return;
            }
            if user_acted_in(pid, asked_at) {
                note_user_intervened_on_core(&core, launch_id, UserIntervention::UserActedInApp, cx);
                tracing::info!(
                    "launch: the user acted in pid {pid} before its window {window:?} could be described; left where it is"
                );
                return;
            }
            // Another launch's window could pass for the new one.
            if window.is_none()
                && core.update(cx, |c, _| {
                    c.drain_dropped_launches();
                    c.launches.has_in_flight_for_path(&path_key)
                })
            {
                continue;
            }
            let (before_scan, known) = (before.clone(), window);
            match off(cx, move || find_undescribed(pid, known, &before_scan)).await {
                Undescribed::Busy => {}
                Undescribed::Unsure => {
                    core.update(cx, |c, _| {
                        let now_ms = c.elapsed_ms();
                        let _ = c
                            .launches
                            .finish_failed(
                                launch_id,
                                FailureKind::Other,
                                "undescribed window could not be matched uniquely",
                                now_ms,
                            )
                            .ok();
                        c.sync_launch_auth(launch_id);
                    });
                    tracing::info!(
                        "launch: no window of pid {pid} is surely the one it made, {window:?}; left where it is"
                    );
                    return;
                }
                Undescribed::Window { id: found, described } => {
                    window = Some(found);
                    if !described {
                        continue;
                    }
                    finish_late_undescribed(
                        &core,
                        LateUndescribed {
                            launch_id,
                            display_lifetime,
                            id,
                            pid,
                            found,
                            document,
                            asked_at,
                            user_window,
                        },
                        &tabs,
                        cx,
                    )
                    .await;
                    return;
                }
            }
        }
        expire_pending_on_core(&core, launch_id, cx);
        tracing::info!(
            "launch: window {window:?} of pid {pid} still undescribed after {} s; left where it is",
            UNDESCRIBED_ADOPT.as_secs()
        );
    })
    .detach();
}

struct LateUndescribed {
    launch_id: LaunchId,
    display_lifetime: u64,
    id: DisplayId,
    pid: i32,
    found: u32,
    document: Option<std::path::PathBuf>,
    asked_at: Instant,
    user_window: Option<WindowTarget>,
}

async fn finish_late_undescribed(
    core: &Entity<Core>,
    u: LateUndescribed,
    tabs: &crate::mac::catch::TabGuard,
    cx: &mut AsyncApp,
) {
    if user_acted_in(u.pid, u.asked_at) {
        note_user_intervened_on_core(core, u.launch_id, UserIntervention::UserActedInApp, cx);
        tracing::info!(
            "launch: the user acted in pid {} as its window {} was described; left where it is",
            u.pid,
            u.found
        );
        return;
    }
    let target = WindowTarget {
        pid: u.pid,
        window_id: u.found,
    };
    let guard = tabs.clone();
    if off(cx, move || guard.blocks(target)).await {
        core.update(cx, |c, _| {
            let now_ms = c.elapsed_ms();
            let _ = c
                .launches
                .finish_unsupported(u.launch_id, UnsupportedReason::OpenedAsTab, now_ms)
                .ok();
            c.sync_launch_auth(u.launch_id);
        });
        return;
    }
    let (bounds, pid, id, found, asked_at, document) = (
        cg::display_bounds(u.id),
        u.pid,
        u.id,
        u.found,
        u.asked_at,
        u.document,
    );
    let (live_process, activity, document_matches) = off(cx, move || {
        (
            app::process_identity(pid),
            crate::mac::catch::probe_activity(id, pid, bounds, Some(found), asked_at),
            document.map(|doc| shows_document(target, &doc)),
        )
    })
    .await;
    if activity.0 {
        note_user_intervened_on_core(core, u.launch_id, UserIntervention::UserActedInApp, cx);
        return;
    }
    let verdict = evaluate_late_window_on_core(
        core,
        u.launch_id,
        LateWindowCheck {
            display_id: u.id,
            display_lifetime: u.display_lifetime,
            pid: u.pid,
            live_process,
            window_id: u.found,
            activity: LateWindowActivity::from_tuple(activity),
            document_matches,
        },
        cx,
    );
    if let LateWindowVerdict::Reject(why) = verdict {
        tracing::info!(
            "launch {}: rejecting late undescribed window {} of pid {}: {why:?}",
            u.launch_id,
            u.found,
            u.pid
        );
        return;
    }
    let launch_guard = launch_move_guard(
        core,
        u.launch_id,
        u.id,
        u.display_lifetime,
        Some((u.pid, u.asked_at)),
        true,
        cx,
    );
    let placed = settle_exact_for_lifetime(
        core,
        target,
        u.id,
        u.display_lifetime,
        Some(launch_guard),
        cx,
    )
    .await;
    if placed.is_ok() {
        confirm_late_window_on_core(core, u.launch_id, u.found, cx);
        let forwarder = core.update(cx, |c, _| c.forwarder(u.id));
        if let Some(user) = u.user_window {
            forwarder.remember_window(user).await;
        }
        forwarder.keys_done().await;
    } else {
        expire_pending_on_core(core, u.launch_id, cx);
    }
    tracing::info!(
        "launch: window {} of pid {}, described late, moved onto display {}: {}",
        u.found,
        u.pid,
        u.id,
        placed.is_ok()
    );
}

/// For 30 s after a cold start, decide each new window of the app that the
/// catch didn't, by ADR 0007's rule (`new_window::watch`): one the app made
/// before it took observers, or while too busy to answer Accessibility, as
/// WeCom's main window, 3.4 s after its loading window, was. Without a kept
/// catch yet, it tries for one again. A window the app can't describe yet
/// waits, up to 60 s from the launch. At either deadline a hidden app with
/// no confirmed placement, or a window it still can't describe, makes one
/// recovery attempt: place its hidden windows on this display, then show it
/// only after the frames are confirmed. A failed attempt leaves its windows
/// marked for `list_windows` and `place_window`. `shown`: `launch_app`
/// answered with a window of the app. `launched_at`: when the cold start
/// began. An app that goes on to another display of the session (#702)
/// takes the watch along, with its deadlines and the windows it waits for.
#[expect(
    clippy::too_many_arguments,
    reason = "cold-start watcher threads core, launch ticket, display, app metadata, and launch timing"
)]
pub(in crate::control::agent) fn watch_cold_start(
    core: &Entity<Core>,
    launch_id: LaunchId,
    id: DisplayId,
    pid: i32,
    mut seen: std::collections::HashSet<u32>,
    mut shown: bool,
    launched_at: Instant,
    cx: &mut AsyncApp,
) {
    use agent_screen_model::new_window::{RESOLVE_BY, Step, Tick, retries_catch, step};
    let core = core.clone();
    if core.read_with(cx, |c, _| {
        let lt = c.launches.get(launch_id).map(|r| r.display_lifetime);
        !lt.is_some_and(|lt| c.displays.is_same_live_display(id, lt))
    }) {
        return;
    }
    cx.spawn(async move |cx: &mut AsyncApp| {
        let mut first_seen: std::collections::HashMap<u32, (Seen, Instant)> =
            std::collections::HashMap::default();
        for tick in 0u32.. {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let Some((id, lifetime)) = watched_on(&core, launch_id, pid, cx) else {
                return;
            };
            let bounds = cg::display_bounds(id);
            if is_late_watch_cancelled(&core, launch_id, id, lifetime, cx) {
                return;
            }
            let started = core.read_with(cx, |c, _| {
                c.displays.is_same_live_display(id, lifetime)
                    && c.displays.get(id).is_some_and(|d| d.started.contains(&pid))
            });
            let hidden = off(cx, move || app::is_hidden(pid)).await;
            let theirs = hidden && hidden_is_users(&core, id, pid, launched_at, cx).await;
            if theirs {
                note_user_intervened_on_core(
                    &core,
                    launch_id,
                    UserIntervention::UserActedInApp,
                    cx,
                );
            }
            let now = step(Tick {
                elapsed: launched_at.elapsed(),
                started,
                hidden,
                shown,
                theirs,
                waiting: !first_seen.is_empty(),
            });
            match now {
                Step::Stop => {
                    expire_pending_on_core(&core, launch_id, cx);
                    return;
                }
                Step::Recover => {
                    let ours = seen.clone();
                    run_cold_recovery(&core, launch_id, id, lifetime, pid, launched_at, ours, cx)
                        .await;
                    if watched_on(&core, launch_id, pid, cx).is_none_or(|on| on == (id, lifetime)) {
                        return;
                    }
                    // The app went on meanwhile, which ended the recovery.
                    continue;
                }
                Step::GiveUp => {
                    give_up_cold_start(&core, launch_id, id, pid, &first_seen, cx);
                    return;
                }
                Step::ShowHidden => {
                    show_hidden_if_valid(
                        &core,
                        launch_id,
                        id,
                        lifetime,
                        pid,
                        bounds,
                        launched_at,
                        cx,
                    )
                    .await;
                    continue;
                }
                Step::Skip => continue,
                Step::Look | Step::Resolve => {}
            }
            if now == Step::Look && retries_catch(tick) {
                try_catch(&core, id, pid, cx).await;
            }
            let others: Vec<Rect> = core.read_with(cx, |c, _| {
                c.displays
                    .virtual_displays()
                    .filter(|d| d.id != id)
                    .map(|d| cg::display_bounds(d.id))
                    .collect()
            });
            let (listed, known, only_waiting) =
                (seen.clone(), first_seen.clone(), now == Step::Resolve);
            let late = off(cx, move || {
                late_windows(pid, id, bounds, &others, &listed, &known, only_waiting)
            })
            .await;
            shown |= !late.is_empty();
            let cold = ColdStart {
                core: &core,
                launch_id,
                lifetime,
                id,
                pid,
                launched_at,
                resolve_by: RESOLVE_BY,
            };
            cold.judge_all(late, &mut seen, &mut first_seen, cx).await;
        }
    })
    .detach();
}

/// The display, with its lifetime, the cold start is watched on now
/// (`Core::cold_start_watched_on`).
fn watched_on(
    core: &Entity<Core>,
    launch_id: LaunchId,
    pid: i32,
    cx: &mut AsyncApp,
) -> Option<(DisplayId, u64)> {
    core.update(cx, |c, _| c.cold_start_watched_on(launch_id, pid))
}

/// `window` was judged for a display its app has left since: the next look
/// judges it for the one that has the app now, by the facts from when it
/// was first seen (`waited`).
fn judge_again(
    window: u32,
    waited: Option<(Seen, Instant)>,
    seen: &mut std::collections::HashSet<u32>,
    first_seen: &mut std::collections::HashMap<u32, (Seen, Instant)>,
) {
    seen.remove(&window);
    if let Some(facts) = waited {
        first_seen.insert(window, facts);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "cold-start recovery threads launch ticket, display lifetime, pid, start time, and baseline windows"
)]
async fn run_cold_recovery(
    core: &Entity<Core>,
    launch_id: LaunchId,
    id: DisplayId,
    lifetime: u64,
    pid: i32,
    launched_at: Instant,
    seen: std::collections::HashSet<u32>,
    cx: &mut AsyncApp,
) {
    let recovered =
        recover_hidden_app(core, launch_id, id, lifetime, pid, launched_at, seen, cx).await;
    if matches!(
        recovered,
        HiddenRecoveryOutcome::Pending | HiddenRecoveryOutcome::NoWindows
    ) {
        expire_pending_on_core(core, launch_id, cx);
    }
}

async fn hidden_is_users(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    launched_at: Instant,
    cx: &mut AsyncApp,
) -> bool {
    let users = core.update(cx, |c, _| users_windows(c, id));
    off(cx, move || {
        crate::mac::catch::user_acted_since(pid, launched_at)
            || ax::elements_attribute(&ax::application(pid), "AXWindows")
                .iter()
                .any(|w| ax::window_id(w).is_some_and(|w| users.contains(&w)))
    })
    .await
}

fn give_up_cold_start(
    core: &Entity<Core>,
    launch_id: LaunchId,
    id: DisplayId,
    pid: i32,
    first_seen: &std::collections::HashMap<u32, (Seen, Instant)>,
    cx: &mut AsyncApp,
) {
    for window in first_seen.keys() {
        tracing::info!("launch: pid {pid} never said what window {window} is; left where it is");
    }
    core.update(cx, |c, _| {
        c.left_alone
            .extend(first_seen.keys().map(|window| (id, *window)));
        let now_ms = c.elapsed_ms();
        c.launches.expire_pending_request(launch_id, now_ms);
        c.sync_launch_auth(launch_id);
        c.prune_launch_auths();
    });
}

pub(super) async fn place_logged(
    core: &Entity<Core>,
    target: WindowTarget,
    id: DisplayId,
    display_lifetime: u64,
    launch_guard: crate::mac::catch::MoveGuard,
    cx: &mut AsyncApp,
) -> bool {
    match settle_exact_for_lifetime(core, target, id, display_lifetime, Some(launch_guard), cx)
        .await
    {
        Ok(_) => true,
        Err(e) => {
            tracing::debug!(
                "launch: window {} was not placed: {}",
                target.window_id,
                e.message
            );
            false
        }
    }
}

fn late_windows(
    pid: i32,
    id: DisplayId,
    bounds: Rect,
    others: &[Rect],
    listed: &std::collections::HashSet<u32>,
    known: &std::collections::HashMap<u32, (Seen, Instant)>,
    only_waiting: bool,
) -> Vec<(windows::Window, On, Seen, Instant, Role)> {
    #[expect(
        clippy::needless_collect,
        reason = "every window's facts are read before any role, which asks a busy app"
    )]
    let found: Vec<(windows::Window, On, Seen, Instant)> = windows::all()
        .into_iter()
        .filter(|w| {
            let window = w.target.window_id;
            w.target.pid == pid
                && w.layer == 0
                && !listed.contains(&window)
                && (!only_waiting || known.contains_key(&window))
        })
        .map(|w| {
            let mid = w.bounds.mid();
            let on = if bounds.contains(mid) {
                On::ThisDisplay
            } else if others.iter().any(|d| d.contains(mid)) {
                On::OtherDisplay
            } else {
                On::Elsewhere
            };
            let window = w.target.window_id;
            let (facts, sighted) = known.get(&window).copied().unwrap_or_else(|| {
                (
                    crate::mac::catch::seen(id, pid, bounds, Some(window)),
                    Instant::now(),
                )
            });
            (w, on, facts, sighted)
        })
        .collect();
    found
        .into_iter()
        .map(|(w, on, facts, sighted)| {
            let role = crate::mac::catch::role(w.target);
            (w, on, facts, sighted, role)
        })
        .collect()
}

struct ColdStart<'a> {
    core: &'a Entity<Core>,
    launch_id: LaunchId,
    lifetime: u64,
    id: DisplayId,
    pid: i32,
    launched_at: Instant,
    resolve_by: Duration,
}

impl ColdStart<'_> {
    /// Judge each window, until the app goes on to another display.
    async fn judge_all(
        &self,
        late: Vec<(windows::Window, On, Seen, Instant, Role)>,
        seen: &mut std::collections::HashSet<u32>,
        first_seen: &mut std::collections::HashMap<u32, (Seen, Instant)>,
        cx: &mut AsyncApp,
    ) {
        for window in late {
            let number = window.0.target.window_id;
            let waited = first_seen.get(&number).copied();
            self.judge(window, seen, first_seen, cx).await;
            if watched_on(self.core, self.launch_id, self.pid, cx)
                .is_some_and(|on| on != (self.id, self.lifetime))
            {
                judge_again(number, waited, seen, first_seen);
                return;
            }
        }
    }

    async fn judge(
        &self,
        late: (windows::Window, On, Seen, Instant, Role),
        seen: &mut std::collections::HashSet<u32>,
        first_seen: &mut std::collections::HashMap<u32, (Seen, Instant)>,
        cx: &mut AsyncApp,
    ) {
        let (core, launch_id, lifetime, id, pid) =
            (self.core, self.launch_id, self.lifetime, self.id, self.pid);
        let (window, on, facts, sighted, role) = late;
        let target = window.target;
        let user_since = off(cx, move || {
            crate::mac::catch::user_acted_since(pid, sighted)
        })
        .await;
        let facts = facts.with_user_now(user_since);
        let decided = !still_agents(core, id, target, cx);
        let verdict = watch(on, decided, role, facts);
        if verdict == Watch::Later {
            first_seen.insert(target.window_id, (facts, sighted));
            core.update(cx, |c, _| {
                let resolve_deadline = deadline_from_instant(c, self.launched_at, self.resolve_by);
                let _ = c
                    .launches
                    .extend_late_window_deadline(launch_id, resolve_deadline)
                    .ok();
                c.sync_launch_auth(launch_id);
            });
            return;
        }
        seen.insert(target.window_id);
        first_seen.remove(&target.window_id);
        if !decided && facts.ends_cold_start() {
            crate::mac::catch::end_cold_start(id, pid);
            note_user_intervened_on_core(core, launch_id, UserIntervention::UserActedInApp, cx);
        }
        match verdict {
            Watch::Leave | Watch::Later => {}
            Watch::Record | Watch::Place => {
                let live_process = off(cx, move || app::process_identity(pid)).await;
                let decision = evaluate_late_window_on_core(
                    core,
                    launch_id,
                    LateWindowCheck {
                        display_id: id,
                        display_lifetime: lifetime,
                        pid,
                        live_process,
                        window_id: target.window_id,
                        activity: LateWindowActivity::from_seen(facts),
                        document_matches: None,
                    },
                    cx,
                );
                if let LateWindowVerdict::Reject(why) = decision {
                    tracing::info!(
                        "launch {launch_id}: rejecting cold-start late window {} of pid {pid}: {why:?}",
                        target.window_id
                    );
                    return;
                }
                if verdict == Watch::Place {
                    tracing::info!(
                        "launch: pid {pid} made window {} past its catch; the agent's ({facts:?})",
                        target.window_id
                    );
                }
                let launch_guard = launch_move_guard(
                    core,
                    launch_id,
                    id,
                    lifetime,
                    Some((pid, sighted)),
                    true,
                    cx,
                );
                if place_logged(core, target, id, lifetime, launch_guard, cx).await {
                    confirm_late_window_on_core(core, launch_id, target.window_id, cx);
                }
            }
            Watch::Theirs => {
                note_user_intervened_on_core(core, launch_id, UserIntervention::UserActedInApp, cx);
                tracing::info!(
                    "launch: pid {pid} made window {} past its catch while the user acted on it; theirs",
                    target.window_id
                );
                core.update(cx, |c, _| {
                    if let Some(d) = c.displays.get_mut(id) {
                        d.user_made.insert(target.window_id);
                    }
                });
            }
            Watch::Undecided => {
                tracing::info!(
                    "launch: pid {pid} made window {} past its catch ({facts:?}, {role:?}); left where it is",
                    target.window_id
                );
                core.update(cx, |c, _| c.left_alone.push((id, target.window_id)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_judged_for_the_display_before_is_judged_again() {
        let facts = (Seen::from(true, false, false, || true), Instant::now());
        // The judge marks a window it decided, and stops waiting for it.
        let mut seen = std::collections::HashSet::from([1, 2, 3]);
        let mut first_seen = std::collections::HashMap::new();
        judge_again(2, None, &mut seen, &mut first_seen);
        judge_again(3, Some(facts), &mut seen, &mut first_seen);
        assert_eq!(seen, [1].into());
        assert_eq!(first_seen.get(&3).map(|(_, at)| *at), Some(facts.1));
        assert!(!first_seen.contains_key(&2));
    }
}
