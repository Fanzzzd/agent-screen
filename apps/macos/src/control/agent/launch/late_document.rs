//! Background document watcher and catch setup for running apps opening files.

use super::super::displays::lifetime::takes_windows;
use super::LaunchAttempt;
use super::coordinator::{
    LateWindowActivity, LateWindowCheck, confirm_late_window_on_core, deadline_from_now,
    evaluate_late_window_on_core, expire_pending_on_core, is_late_watch_cancelled,
    launch_move_guard, note_user_intervened_on_core,
};
use super::first_window::ValidityCheck;
use super::running::{ProcessOrigin, shows_document};
use super::watch::place_logged;
use crate::control::off;
use crate::core::Core;
use crate::mac::{app, ax, catch::MoveGuard, catch::TabGuard, cg, windows};
use crate::model::{DisplayId, WindowTarget};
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
    tabs: TabGuard,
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
    tabs: TabGuard,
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
                match try_adopt_late_document(&w, late.target, cx).await {
                    LateDocOutcome::Placed => placed = true,
                    LateDocOutcome::TabBlocked => tab_blocked = true,
                    LateDocOutcome::Rejected => {}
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

enum LateDocOutcome {
    Placed,
    TabBlocked,
    Rejected,
}

async fn try_adopt_late_document(
    w: &LateDocumentWatch,
    target: WindowTarget,
    cx: &mut AsyncApp,
) -> LateDocOutcome {
    let guard = w.tabs.clone();
    if off(cx, move || guard.blocks(target)).await {
        return LateDocOutcome::TabBlocked;
    }
    let (id, pid, wid, since, bounds) = (
        w.id,
        w.pid,
        target.window_id,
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
        note_user_intervened_on_core(&w.core, w.launch_id, UserIntervention::UserActedInApp, cx);
        return LateDocOutcome::Rejected;
    }
    let verdict = evaluate_late_window_on_core(
        &w.core,
        w.launch_id,
        LateWindowCheck {
            display_id: w.id,
            display_lifetime: w.display_lifetime,
            pid: w.pid,
            live_process,
            window_id: target.window_id,
            activity: LateWindowActivity::from_tuple(activity),
            document_matches: Some(true),
        },
        cx,
    );
    let launch_guard = launch_move_guard(
        &w.core,
        w.launch_id,
        w.id,
        w.display_lifetime,
        Some((w.pid, w.requested_at)),
        true,
        cx,
    );
    if matches!(verdict, LateWindowVerdict::Accept { .. })
        && place_logged(&w.core, target, w.id, w.display_lifetime, launch_guard, cx).await
    {
        confirm_late_window_on_core(&w.core, w.launch_id, target.window_id, cx);
        return LateDocOutcome::Placed;
    }
    LateDocOutcome::Rejected
}

/// Armed initial catch configuration for a launch attempt. Running-document
/// launches always arm a document-scoped catch with ADR 0007 activity checks
/// instead of an unpaused generic catch.
pub(super) struct Catcher {
    pub(super) tabs: TabGuard,
    pub(super) id: DisplayId,
    pub(super) screen: Option<String>,
    pub(super) limit: Option<usize>,
    pub(super) start_paused: bool,
    pub(super) was_running: bool,
    pub(super) asked_for_window: bool,
    pub(super) document: Option<std::path::PathBuf>,
    pub(super) can_move: MoveGuard,
}

impl Catcher {
    pub(super) async fn start(&self, pid: i32) -> Option<crate::mac::catch::Catch> {
        let (id, screen, limit) = (self.id, self.screen.clone(), self.limit);
        if self.was_running && !self.asked_for_window {
            let doc = self.document.as_ref()?.clone();
            return crate::mac::catch::Catch::for_document(
                pid,
                id,
                screen,
                doc,
                self.tabs.clone(),
                std::sync::Arc::clone(&self.can_move),
            )
            .await;
        }
        crate::mac::catch::Catch::for_launch(
            pid,
            id,
            screen,
            limit,
            self.start_paused,
            self.tabs.clone(),
            Some(std::sync::Arc::clone(&self.can_move)),
        )
        .await
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "catch retry context tracks independent launch mode flags"
)]
pub(super) struct Catching<'a> {
    pub(super) catcher: &'a Catcher,
    pub(super) process_origin: &'a ProcessOrigin,
    pub(super) single_instance_risk: bool,
    pub(super) before: &'a std::collections::HashSet<u32>,
    pub(super) hide: bool,
    pub(super) was_running: bool,
    pub(super) asked_for_window: bool,
    pub(super) started: Instant,
    pub(super) bounds: crate::model::Rect,
    pub(super) pid: i32,
    pub(super) still_valid: ValidityCheck,
}

/// Whether the fallback on-screen scan in [`Catching::run`] may claim and move
/// a sighted window. Running-document launches require matching document
/// evidence and clean ADR 0007 activity.
fn fallback_scan_allows(
    was_running: bool,
    asked_for_window: bool,
    document_matches: Option<bool>,
    activity: (bool, bool),
    is_user_window: bool,
) -> bool {
    if asked_for_window || is_user_window {
        return false;
    }
    if !was_running {
        return true;
    }
    document_matches == Some(true) && !activity.0 && !activity.1
}

impl Catching<'_> {
    pub(super) async fn run(
        &self,
        mut catch: Option<crate::mac::catch::Catch>,
        cx: &mut AsyncApp,
    ) -> Option<crate::mac::catch::Catch> {
        if self.was_running && !self.asked_for_window && self.catcher.document.is_none() {
            return catch;
        }
        let (pid, bounds, hide, was_running, asked_for_window, started) = (
            self.pid,
            self.bounds,
            self.hide,
            self.was_running,
            self.asked_for_window,
            self.started,
        );
        let id = self.catcher.id;
        let deadline = Instant::now() + super::first_window::PLACEMENT_BUDGET;
        for _ in 0..100 {
            if catch.is_some()
                || !(self.still_valid)()
                || self.single_instance_risk && off(cx, self.process_origin.quit_check(pid)).await
            {
                break;
            }
            catch = self.catcher.start(pid).await;
            let seen = self.before.clone();
            let tabs = self.catcher.tabs.clone();
            let document = self.catcher.document.clone();
            let check = std::sync::Arc::clone(&self.still_valid);
            cx.background_executor()
                .spawn(async move {
                    if !check() {
                        return;
                    }
                    let _budget = crate::mac::claims::confirm_before(deadline);
                    if hide && !app::is_hidden(pid) {
                        app::hide(pid);
                    }
                    if !asked_for_window {
                        scan_fallback_windows(
                            pid,
                            id,
                            bounds,
                            was_running,
                            started,
                            deadline,
                            &seen,
                            &tabs,
                            document.as_deref(),
                            &check,
                        );
                    }
                })
                .await;
            if catch.is_none() {
                cx.background_executor()
                    .timer(Duration::from_millis(20))
                    .await;
            }
        }
        catch
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "fallback scan checks document evidence, ADR 0007 activity, and revocable validity"
)]
fn scan_fallback_windows(
    pid: i32,
    id: DisplayId,
    bounds: crate::model::Rect,
    was_running: bool,
    started: Instant,
    deadline: Instant,
    seen: &std::collections::HashSet<u32>,
    tabs: &TabGuard,
    document: Option<&std::path::Path>,
    check: &ValidityCheck,
) {
    for window_id in cg::on_screen_ids_where(|p, layer, frame| {
        p == pid && layer == 0 && frame.width > 40.0 && frame.height > 40.0
    }) {
        if !check() || Instant::now() >= deadline {
            break;
        }
        let target = WindowTarget { pid, window_id };
        if seen.contains(&window_id) || tabs.blocks(target) {
            continue;
        }
        let is_user_win = windows::is_users(window_id);
        let (doc_matches, activity) = if was_running {
            let matched = document.map(|doc| shows_document(target, doc));
            let (user_acted, other_active, _) =
                crate::mac::catch::probe_activity(id, pid, bounds, Some(window_id), started);
            (matched, (user_acted, other_active))
        } else {
            (None, (false, false))
        };
        if !fallback_scan_allows(was_running, false, doc_matches, activity, is_user_win) {
            continue;
        }
        let move_check = || {
            check()
                && (!was_running
                    || (!crate::mac::catch::user_acted_since(pid, started)
                        && !crate::mac::catch::others_acted_recently(id, pid)))
        };
        if !move_check() {
            break;
        }
        if crate::mac::claims::claim(window_id, id)
            && let Err(e) = ax::move_into_if(target, bounds, move_check)
        {
            tracing::debug!(
                "launch: couldn't move window {window_id} of pid {pid} into place: {e:?}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fallback_scan_allows;

    #[test]
    fn running_document_fallback_requires_document_match_and_clean_adr_0007_activity() {
        // Running-document launch without document match or with wrong document is rejected.
        assert!(!fallback_scan_allows(
            true,
            false,
            None,
            (false, false),
            false
        ));
        assert!(!fallback_scan_allows(
            true,
            false,
            Some(false),
            (false, false),
            false
        ));
        // Concurrent user activity or another active display rejects even a matching document.
        assert!(!fallback_scan_allows(
            true,
            false,
            Some(true),
            (true, false),
            false
        ));
        assert!(!fallback_scan_allows(
            true,
            false,
            Some(true),
            (false, true),
            false
        ));
        assert!(!fallback_scan_allows(
            true,
            false,
            Some(true),
            (false, false),
            true
        ));
        // Running-app New Window / URL never uses fallback scan.
        assert!(!fallback_scan_allows(
            true,
            true,
            Some(true),
            (false, false),
            false
        ));
        // Matching document with clean ADR 0007 activity is allowed.
        assert!(fallback_scan_allows(
            true,
            false,
            Some(true),
            (false, false),
            false
        ));
        // Cold-start launch allows non-user windows without document evidence.
        assert!(fallback_scan_allows(
            false,
            false,
            None,
            (false, false),
            false
        ));
        assert!(!fallback_scan_allows(
            false,
            false,
            None,
            (false, false),
            true
        ));
    }
}
