//! Watches for late windows from an app that is still opening.

use super::super::displays::lifetime::takes_windows;
use super::super::windows::follow::settle;
use super::super::windows::strays::{keep_catch, still_agents, users_windows};
use super::running::shows_document;
use crate::control::off;
use crate::core::Core;
use crate::mac::{app, ax, cg, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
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
const UNDESCRIBED_ADOPT: Duration = Duration::from_secs(60);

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
    reason = "background window adoption threads core, display, app metadata, and pre-launch snapshot"
)]
pub(in crate::control::agent) fn adopt_undescribed(
    core: Entity<Core>,
    id: DisplayId,
    pid: i32,
    path: std::path::PathBuf,
    window: Option<u32>,
    before: std::collections::HashSet<u32>,
    tabs: crate::mac::catch::TabGuard,
    asked_at: Instant,
    user_window: Option<WindowTarget>,
    cx: &mut AsyncApp,
) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        let started = Instant::now();
        let mut window = window;
        while started.elapsed() < UNDESCRIBED_ADOPT {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            if user_acted_in(pid, asked_at) {
                tracing::info!(
                    "launch: the user acted in pid {pid} before its window {window:?} could be described; left where it is"
                );
                return;
            }
            // Another launch's window could pass for the new one.
            if window.is_none() && core.update(cx, |c, _| c.launching.contains(&path)) {
                continue;
            }
            let before = before.clone();
            let known = window;
            match off(cx, move || find_undescribed(pid, known, &before)).await {
                Undescribed::Busy => {}
                Undescribed::Unsure => {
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
                    // The look may have waited on the app.
                    if user_acted_in(pid, asked_at) {
                        tracing::info!(
                            "launch: the user acted in pid {pid} as its window {found} was described; left where it is"
                        );
                        return;
                    }
                    let target = WindowTarget {
                        pid,
                        window_id: found,
                    };
                    let guard = tabs.clone();
                    if off(cx, move || guard.blocks(target)).await {
                        return;
                    }
                    let placed = settle(&core, target, id, cx).await;
                    if placed.is_ok() {
                        // Placing it made it key; the user's window gets
                        // its key focus back.
                        // The agent's keys since the launch used up the
                        // note of it.
                        let forwarder = core.update(cx, |c, _| c.forwarder(id));
                        if let Some(user) = user_window {
                            forwarder.remember_window(user).await;
                        }
                        forwarder.keys_done().await;
                    }
                    tracing::info!(
                        "launch: window {found} of pid {pid}, described late, moved onto display {id}: {}",
                        placed.is_ok()
                    );
                    return;
                }
            }
        }
        tracing::info!(
            "launch: window {window:?} of pid {pid} still undescribed after {} s; left where it is",
            UNDESCRIBED_ADOPT.as_secs()
        );
    })
    .detach();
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
/// began.
#[expect(
    clippy::too_many_arguments,
    reason = "cold-start watcher threads core, display, app metadata, and launch timing"
)]
pub(in crate::control::agent) fn watch_cold_start(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    mut seen: std::collections::HashSet<u32>,
    mut shown: bool,
    launched_at: Instant,
    screen: Option<String>,
    cx: &mut AsyncApp,
) {
    use agent_screen_model::new_window::{Step, Tick, retries_catch, step};
    let core = core.clone();
    let Some(lifetime) = core.read_with(cx, |c, _| c.displays.live_generation(id)) else {
        return;
    };
    let bounds = cg::display_bounds(id);
    cx.spawn(async move |cx: &mut AsyncApp| {
        // Each window the app didn't describe yet: what was known as it
        // first showed, and when, so the user's input since counts.
        let mut first_seen: std::collections::HashMap<u32, (Seen, Instant)> =
            std::collections::HashMap::default();
        for tick in 0u32.. {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let started = core.read_with(cx, |c, _| {
                c.displays.is_same_live_display(id, lifetime)
                    && c.displays.get(id).is_some_and(|d| d.started.contains(&pid))
            });
            let hidden = off(cx, move || app::is_hidden(pid)).await;
            // Only asked when it would move the hidden app's windows. A real
            // user action since the launch also makes its hidden state theirs.
            let theirs = hidden && {
                let users = core.update(cx, |c, _| users_windows(c, id));
                off(cx, move || {
                    crate::mac::catch::user_acted_since(pid, launched_at)
                        || ax::elements_attribute(&ax::application(pid), "AXWindows")
                            .iter()
                            .any(|w| ax::window_id(w).is_some_and(|w| users.contains(&w)))
                })
                .await
            };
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
                    tracing::debug!(
                        "launch: cold-start watch stopped for pid {pid} at {} ms: started {started}, hidden {hidden}, shown {shown}, theirs {theirs}, waiting {}",
                        launched_at.elapsed().as_millis(),
                        !first_seen.is_empty()
                    );
                    return;
                }
                Step::Recover => {
                    recover_hidden_app(&core, id, lifetime, pid, launched_at, seen.clone(), cx)
                        .await;
                    return;
                }
                Step::GiveUp => {
                    for window in first_seen.keys() {
                        tracing::info!(
                            "launch: pid {pid} never said what window {window} is; left where it is"
                        );
                    }
                    core.update(cx, |c, _| {
                        c.left_alone
                            .extend(first_seen.keys().map(|window| (id, *window)));
                    });
                    return;
                }
                // Its windows are listed nowhere: move them in, then show.
                Step::ShowHidden => {
                    show_hidden_if_valid(&core, id, lifetime, pid, bounds, launched_at, cx).await;
                    continue;
                }
                Step::Skip => continue,
                Step::Look | Step::Resolve => {}
            }
            // No catch yet, as for an app that took no observers while it
            // started: try for one again now and then.
            let caught = |c: &Core| c.kept_catches.iter().any(|(_, k)| k.pid() == pid);
            if now == Step::Look && retries_catch(tick) && !core.read_with(cx, |c, _| caught(c)) {
                let catch = crate::mac::catch::Catch::start(pid, id, screen.clone(), None);
                keep_catch(&core, id, catch.await, cx);
            }
            let others: Vec<Rect> = core.read_with(cx, |c, _| {
                c.displays
                    .virtual_displays()
                    .filter(|d| d.id != id)
                    .map(|d| cg::display_bounds(d.id))
                    .collect()
            });
            let listed = seen.clone();
            let known = first_seen.clone();
            // Past the cold start, only the windows seen in it.
            let only_waiting = now == Step::Resolve;
            // Every window's facts first, then what each is: asking a busy
            // app takes up to 1 s a window.
            let late = off(cx, move || {
                late_windows(pid, id, bounds, &others, &listed, &known, only_waiting)
            })
            .await;
            shown |= !late.is_empty();
            let cold = ColdStart {
                core: &core,
                id,
                pid,
            };
            for window in late {
                cold.judge(window, &mut seen, &mut first_seen, cx).await;
            }
        }
    })
    .detach();
}

fn select_hidden_recovery_windows(
    mut hidden: Vec<u32>,
    ax_status: Option<&ax::QuickWindows>,
) -> Vec<u32> {
    if let Some(status) = ax_status
        && !status.incomplete
    {
        let recoverable: std::collections::HashSet<u32> = status
            .windows
            .iter()
            .filter(|w| w.role != ax::QuickRole::Other)
            .map(|w| w.id)
            .collect();
        hidden.retain(|id| recoverable.contains(id));
    }
    hidden.sort_unstable();
    hidden
}

fn hidden_recovery_windows(pid: i32) -> Vec<u32> {
    let on_screen = cg::on_screen_ids();
    let hidden: Vec<u32> = cg::windows_of(pid)
        .into_iter()
        .filter(|w| w.layer == 0 && w.bounds.width > 40.0 && w.bounds.height > 40.0)
        .map(|w| w.target.window_id)
        .filter(|id| !on_screen.contains(id))
        .collect();
    let ax_status = ax::windows_quick_status(pid);
    select_hidden_recovery_windows(hidden, ax_status.as_ref())
}

async fn show_hidden_if_valid(
    core: &Entity<Core>,
    id: DisplayId,
    lifetime: u64,
    pid: i32,
    bounds: Rect,
    launched_at: Instant,
    cx: &mut AsyncApp,
) {
    let Some(still_valid) = recovery_validity(core, id, lifetime, pid, launched_at, cx) else {
        return;
    };
    let deadline = Instant::now() + super::first_window::RECOVERY_PLACEMENT_BUDGET;
    off(cx, move || {
        if !still_valid() {
            return;
        }
        let _budget = crate::mac::claims::confirm_before(deadline);
        let outcome = ax::move_all_into_if(pid, bounds, &*still_valid);
        // AX reports its write before WindowServer lists the new frame. Show
        // the app only once every eligible window moved onto the display and
        // ownership still holds.
        if outcome.is_complete() && cg::ax_windows_in(pid, bounds, &outcome.moved) && still_valid()
        {
            app::unhide(pid);
        }
    })
    .await;
}

fn recovery_validity(
    core: &Entity<Core>,
    id: DisplayId,
    lifetime: u64,
    pid: i32,
    launched_at: Instant,
    cx: &mut AsyncApp,
) -> Option<super::first_window::ValidityCheck> {
    let (live_flag, forwarder) = core.update(cx, |c, _| {
        let d = c.displays.get(id)?;
        if !c.displays.is_same_live_display(id, lifetime) || d.takeover || !d.started.contains(&pid)
        {
            return None;
        }
        Some((c.live_flag(id, lifetime)?, c.forwarder(id)))
    })?;
    if forwarder.agent_stopped() {
        return None;
    }
    Some(std::sync::Arc::new(move || {
        live_flag.load(std::sync::atomic::Ordering::Acquire)
            && !forwarder.agent_stopped()
            && !crate::mac::catch::user_acted_since(pid, launched_at)
    }))
}

async fn recover_hidden_app(
    core: &Entity<Core>,
    id: DisplayId,
    lifetime: u64,
    pid: i32,
    launched_at: Instant,
    seen: std::collections::HashSet<u32>,
    cx: &mut AsyncApp,
) {
    if recovery_validity(core, id, lifetime, pid, launched_at, cx).is_none() {
        return;
    }
    let ids = off(cx, move || hidden_recovery_windows(pid)).await;
    if ids.is_empty() {
        tracing::info!("launch: pid {pid} is hidden with no recoverable window");
        return;
    }
    let targets: Vec<WindowTarget> = ids
        .into_iter()
        .map(|window_id| WindowTarget { pid, window_id })
        .collect();
    let all_targets: Vec<WindowTarget> = off(cx, move || {
        cg::windows_of(pid)
            .into_iter()
            .filter(|w| w.layer == 0 && w.bounds.width > 40.0 && w.bounds.height > 40.0)
            .map(|w| WindowTarget {
                pid,
                window_id: w.target.window_id,
            })
            .collect()
    })
    .await;
    for target in &all_targets {
        if windows::is_users(target.window_id) || !still_agents(core, id, *target, cx) {
            tracing::info!(
                "launch: pid {pid} is hidden, but at least one window is the user's; left alone"
            );
            return;
        }
    }
    let Some(still_valid) = recovery_validity(core, id, lifetime, pid, launched_at, cx) else {
        return;
    };
    if !off(cx, move || app::is_hidden(pid)).await
        || off(cx, move || {
            crate::mac::catch::user_acted_since(pid, launched_at)
        })
        .await
    {
        return;
    }
    tracing::info!(
        "launch: pid {pid} is hidden at its placement deadline; placing windows {targets:?}"
    );
    let placed = super::first_window::show_on_display(
        super::first_window::ShowOnDisplay {
            pid,
            bounds: cg::display_bounds(id),
            display: id,
            before: seen,
            tabs: crate::mac::catch::TabGuard::default(),
            attempts: super::first_window::RECOVERY_PLACEMENT_ATTEMPTS,
            budget: super::first_window::RECOVERY_PLACEMENT_BUDGET,
        },
        None,
        still_valid,
        cx,
    )
    .await;
    if placed == super::first_window::Placement::Cancelled {
        return;
    }
    let pending = matches!(placed, super::first_window::Placement::Incomplete { .. });
    core.update(cx, |c, _| {
        if !c.displays.is_same_live_display(id, lifetime)
            || c.displays
                .get(id)
                .is_none_or(|d| d.takeover || !d.started.contains(&pid))
        {
            return;
        }
        let origin = c.displays.adopted_origin(id, pid);
        for target in &targets {
            let recorded = c
                .displays
                .get(id)
                .is_some_and(|d| d.records.contains_key(&target.window_id));
            if !recorded {
                _ = c.displays.claim_on(id, *target, origin, None);
            }
            if let Some(d) = c.displays.get_mut(id) {
                _ = d.set_pending_recovery(target.window_id, pending);
            }
        }
    });
}

/// Check whether `document` is already shown in a pre-existing window; if not,
/// watch for a late window showing it so it does not stay on the user's screen.
/// `launching`, the launch's mark (`note_launching`), lasts as long as the
/// watch, up to 30 s from the watch's start.
/// Returns `(shown_already, watching_started)`.
#[expect(
    clippy::too_many_arguments,
    reason = "late-document watcher threads core, display, app metadata, and baseline window set"
)]
pub(in crate::control::agent) async fn watch_late_document(
    core: &Entity<Core>,
    id: DisplayId,
    pid: i32,
    before: &std::collections::HashSet<u32>,
    tabs: crate::mac::catch::TabGuard,
    document: Option<std::path::PathBuf>,
    document_catch: Option<crate::mac::catch::Catch>,
    launching: Option<crate::mac::catch::Launching>,
    cx: &mut AsyncApp,
) -> (bool, bool) {
    let shown_already = match document.clone() {
        Some(d) => {
            let before = before.clone();
            cx.background_executor()
                .spawn(async move {
                    windows::all().iter().any(|w| {
                        w.target.pid == pid
                            && before.contains(&w.target.window_id)
                            && shows_document(w.target, &d)
                    })
                })
                .await
        }
        None => false,
    };
    let watching = document
        .filter(|_| !shown_already)
        .filter(|d| core.update(cx, |c, _| c.watching.insert((pid, d.clone()))));
    let Some(document) = watching else {
        return (shown_already, false);
    };
    // A catch for the file's window moves it as it appears; the poll
    // covers an app that names the document only after.
    let core = core.clone();
    let before = before.clone();
    cx.spawn(async move |cx: &mut AsyncApp| {
        // The mark counts from here, past the launch call's own wait, and
        // the watch ends with it.
        let marked_until = launching
            .as_ref()
            .and_then(crate::mac::catch::Launching::renew);
        for _ in 0..200 {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            if marked_until.is_some_and(|until| Instant::now() >= until) {
                break;
            }
            if tabs.blocked().is_some() {
                break;
            }
            let taken = document_catch
                .as_ref()
                .and_then(crate::mac::catch::Catch::taken);
            let (seen, file) = (before.clone(), document.clone());
            let late = cx
                .background_executor()
                .spawn(async move {
                    windows::all().into_iter().find(|w| {
                        w.target.pid == pid
                            && w.layer == 0
                            && !seen.contains(&w.target.window_id)
                            && (taken == Some(w.target.window_id)
                                || shows_document(w.target, &file))
                    })
                })
                .await;
            if let Some(late) = late {
                let guard = tabs.clone();
                if !off(cx, move || guard.blocks(late.target)).await {
                    place_logged(&core, late.target, id, cx).await;
                }
                break;
            }
            if !takes_windows(&core, id, cx) {
                break;
            }
        }
        drop(document_catch);
        drop(launching);
        core.update(cx, |c, _| c.watching.remove(&(pid, document)));
    })
    .detach();
    (shown_already, true)
}

async fn place_logged(core: &Entity<Core>, target: WindowTarget, id: DisplayId, cx: &mut AsyncApp) {
    if let Err(e) = settle(core, target, id, cx).await {
        tracing::debug!(
            "launch: window {} was not placed: {}",
            target.window_id,
            e.message
        );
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
    id: DisplayId,
    pid: i32,
}

impl ColdStart<'_> {
    async fn judge(
        &self,
        late: (windows::Window, On, Seen, Instant, Role),
        seen: &mut std::collections::HashSet<u32>,
        first_seen: &mut std::collections::HashMap<u32, (Seen, Instant)>,
        cx: &mut AsyncApp,
    ) {
        let (core, id, pid) = (self.core, self.id, self.pid);
        let (window, on, facts, sighted, role) = late;
        let target = window.target;
        // Read right before deciding, as reading roles and settling
        // other windows take seconds: a window the user clicked
        // into since it showed isn't the agent's, and a taken-back
        // app is the user's.
        let user_since = off(cx, move || {
            crate::mac::catch::user_acted_since(pid, sighted)
        })
        .await;
        let facts = facts.with_user_now(user_since);
        let decided = !still_agents(core, id, target, cx);
        let verdict = watch(on, decided, role, facts);
        if verdict == Watch::Later {
            first_seen.insert(target.window_id, (facts, sighted));
            return;
        }
        seen.insert(target.window_id);
        first_seen.remove(&target.window_id);
        if !decided && facts.ends_cold_start() {
            crate::mac::catch::end_cold_start(id, pid);
        }
        match verdict {
            Watch::Leave | Watch::Later => {}
            // As the catch left it: placed and recorded the way
            // launch_app places its window.
            Watch::Record => {
                place_logged(core, target, id, cx).await;
            }
            Watch::Place => {
                tracing::info!(
                    "launch: pid {pid} made window {} past its catch; the agent's ({facts:?})",
                    target.window_id
                );
                place_logged(core, target, id, cx).await;
            }
            Watch::Theirs => {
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

    fn quick(id: u32, role: ax::QuickRole) -> ax::QuickWindow {
        ax::QuickWindow {
            id,
            frame: None,
            described: role == ax::QuickRole::Window,
            role,
        }
    }

    #[test]
    fn hidden_recovery_keeps_undescribed_and_incomplete_ax_windows() {
        // Responsive app whose hidden window failed AXRole lookup must stay recoverable
        // so recover_hidden_app keeps pendingRecovery marked instead of returning silently.
        let undescribed = ax::QuickWindows {
            windows: vec![quick(11, ax::QuickRole::Undescribed)],
            incomplete: false,
        };
        assert_eq!(
            select_hidden_recovery_windows(vec![11, 99], Some(&undescribed)),
            vec![11]
        );

        // Partial AX enumeration (element missing window_id) preserves all hidden CG windows.
        let incomplete = ax::QuickWindows {
            windows: Vec::new(),
            incomplete: true,
        };
        assert_eq!(
            select_hidden_recovery_windows(vec![22, 11], Some(&incomplete)),
            vec![11, 22]
        );

        // Busy app (AXWindows timed out) preserves all hidden CG windows.
        assert_eq!(
            select_hidden_recovery_windows(vec![22, 11], None),
            vec![11, 22]
        );

        // Explicitly non-window roles and non-AX helper windows are still excluded.
        let mixed = ax::QuickWindows {
            windows: vec![
                quick(10, ax::QuickRole::Window),
                quick(20, ax::QuickRole::Other),
            ],
            incomplete: false,
        };
        assert_eq!(
            select_hidden_recovery_windows(vec![30, 20, 10], Some(&mixed)),
            vec![10]
        );
    }
}
