//! Background document watcher and catch setup for running apps opening files.

use super::super::displays::lifetime::takes_windows;
use super::LaunchAttempt;
use super::coordinator::{
    LateWindowActivity, LateWindowCheck, confirm_late_window_on_core, deadline_from_now,
    evaluate_late_window_on_core, expire_pending_on_core, is_late_watch_cancelled,
    launch_move_guard, note_user_intervened_on_core,
};
use super::running::shows_document;
use super::watch::place_logged;
use crate::control::off;
use crate::core::Core;
use crate::mac::{app, cg, windows};
use crate::model::DisplayId;
use agent_screen_model::launch::{
    LateWindowVerdict, LaunchId, PendingReason, UnsupportedReason, UserIntervention,
};
use gpui::{AsyncApp, Entity};
use std::time::{Duration, Instant};

pub(super) async fn document_catch(
    a: &LaunchAttempt<'_>,
    cx: &mut AsyncApp,
) -> Option<crate::mac::catch::Catch> {
    let document = a.document.clone()?;
    let can_move = launch_move_guard(
        a.core,
        a.launch_id,
        a.id,
        a.display_lifetime,
        Some((a.pid, a.requested_at)),
        true,
        cx,
    );
    crate::mac::catch::Catch::for_document(
        a.pid,
        a.id,
        a.screen.clone(),
        document,
        a.tabs.clone(),
        can_move,
    )
    .await
}

/// Check whether `document` is already shown in a pre-existing window; if not,
/// watch for a late-arriving document window and place it under ADR 0007 and
/// `LaunchCoordinator` ownership rules.
#[expect(
    clippy::too_many_arguments,
    reason = "late-document watcher threads core, launch ticket, display, app metadata, and baseline window set"
)]
pub(in crate::control::agent) async fn watch_late_document(
    core: &Entity<Core>,
    launch_id: LaunchId,
    display_lifetime: u64,
    id: DisplayId,
    pid: i32,
    requested_at: Instant,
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
    let watching = document.filter(|_| !shown_already).filter(|d| {
        let doc_key = d.to_string_lossy().into_owned();
        core.update(cx, |c, _| {
            let now_ms = c.elapsed_ms();
            if c.launches.is_watching_document(pid, &doc_key, now_ms) {
                return false;
            }
            let deadline = deadline_from_now(c, agent_screen_model::new_window::LAUNCH_MARK_MAX);
            let _ = c.launches.bind_document(launch_id, Some(doc_key)).ok();
            let ok = c
                .launches
                .finish_pending(
                    launch_id,
                    PendingReason::StillOpening,
                    Some(deadline),
                    Some(1),
                )
                .is_ok();
            c.sync_launch_auth(launch_id);
            ok
        })
    });
    let Some(document) = watching else {
        return (shown_already, false);
    };
    spawn_late_document_watcher(
        LateDocumentWatch {
            core: core.clone(),
            launch_id,
            display_lifetime,
            id,
            pid,
            requested_at,
            before: before.clone(),
            tabs,
            document,
            document_catch,
            launching,
        },
        cx,
    );
    (shown_already, true)
}

struct LateDocumentWatch {
    core: Entity<Core>,
    launch_id: LaunchId,
    display_lifetime: u64,
    id: DisplayId,
    pid: i32,
    requested_at: Instant,
    before: std::collections::HashSet<u32>,
    tabs: crate::mac::catch::TabGuard,
    document: std::path::PathBuf,
    document_catch: Option<crate::mac::catch::Catch>,
    launching: Option<crate::mac::catch::Launching>,
}

fn spawn_late_document_watcher(w: LateDocumentWatch, cx: &mut AsyncApp) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        let marked_until = w
            .launching
            .as_ref()
            .and_then(crate::mac::catch::Launching::renew);
        let mut placed = false;
        let mut tab_blocked = false;
        for _ in 0..200 {
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            if marked_until.is_some_and(|until| Instant::now() >= until)
                || is_late_watch_cancelled(&w.core, w.launch_id, w.id, w.display_lifetime, cx)
                || !takes_windows(&w.core, w.id, cx)
            {
                break;
            }
            if w.tabs.blocked().is_some() {
                tab_blocked = true;
                break;
            }
            let taken = w
                .document_catch
                .as_ref()
                .and_then(crate::mac::catch::Catch::taken);
            let (pid, seen, file) = (w.pid, w.before.clone(), w.document.clone());
            let late = cx
                .background_executor()
                .spawn(async move {
                    windows::all().into_iter().find(|win| {
                        win.target.pid == pid
                            && win.layer == 0
                            && !seen.contains(&win.target.window_id)
                            && (taken == Some(win.target.window_id)
                                || shows_document(win.target, &file))
                    })
                })
                .await;
            if let Some(late) = late {
                let guard = w.tabs.clone();
                if off(cx, move || guard.blocks(late.target)).await {
                    tab_blocked = true;
                    break;
                }
                let (id, pid, wid, since, bounds) = (
                    w.id,
                    w.pid,
                    late.target.window_id,
                    w.requested_at,
                    cg::display_bounds(w.id),
                );
                let (live_process, activity) = off(cx, move || {
                    (
                        app::process_identity(pid),
                        crate::mac::catch::probe_activity(id, pid, bounds, Some(wid), since),
                    )
                })
                .await;
                if activity.0 {
                    note_user_intervened_on_core(
                        &w.core,
                        w.launch_id,
                        UserIntervention::UserActedInApp,
                        cx,
                    );
                    break;
                }
                let verdict = evaluate_late_window_on_core(
                    &w.core,
                    w.launch_id,
                    LateWindowCheck {
                        display_id: w.id,
                        display_lifetime: w.display_lifetime,
                        pid: w.pid,
                        live_process,
                        window_id: late.target.window_id,
                        activity: LateWindowActivity::from_tuple(activity),
                        document_matches: Some(true),
                    },
                    cx,
                );
                if matches!(verdict, LateWindowVerdict::Accept { .. })
                    && place_logged(&w.core, late.target, w.id, w.display_lifetime, cx).await
                {
                    confirm_late_window_on_core(&w.core, w.launch_id, late.target.window_id, cx);
                    placed = true;
                }
                break;
            }
        }
        drop(w.document_catch);
        drop(w.launching);
        if !placed {
            if tab_blocked {
                w.core.update(cx, |c, _| {
                    let now_ms = c.elapsed_ms();
                    let _ = c
                        .launches
                        .finish_unsupported(w.launch_id, UnsupportedReason::OpenedAsTab, now_ms)
                        .ok();
                    c.sync_launch_auth(w.launch_id);
                });
            } else {
                expire_pending_on_core(&w.core, w.launch_id, cx);
            }
        }
    })
    .detach();
}
