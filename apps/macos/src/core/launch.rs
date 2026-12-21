//! Launch Coordinator runtime hooks on `Core` for display lifecycle,
//! Takeover, Take Back, thread-safe revocable catch/recovery authorization,
//! and dropped-future bundle slot recovery.

use super::Core;
use crate::model::{DisplayId, EndReason, WindowId};
use agent_screen_model::launch::{FailureKind, LaunchId, ProcessIdentity, UserIntervention};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

/// A launch ticket whose async future was dropped before normal settlement.
pub(crate) struct DroppedLaunch {
    pub(crate) id: LaunchId,
    pub(crate) paused_pids: Vec<i32>,
}

/// Thread-safe, revocable launch authorization handle synced with
/// `Core::launches`. Checked synchronously on off-thread AX catch callbacks,
/// AeroSpace followers, and hidden-recovery threads without locking GPUI state.
pub(crate) struct LaunchAuth {
    started_at: Instant,
    live_flag: Arc<AtomicBool>,
    revoked: AtomicBool,
    /// Monotonic deadline relative to `started_at` in ms (`0` = none yet).
    deadline_ms: AtomicU64,
    expected_process: Mutex<Option<ProcessIdentity>>,
}

impl LaunchAuth {
    pub(crate) fn new(started_at: Instant, live_flag: Arc<AtomicBool>) -> Self {
        Self {
            started_at,
            live_flag,
            revoked: AtomicBool::new(false),
            deadline_ms: AtomicU64::new(0),
            expected_process: Mutex::new(None),
        }
    }

    pub(crate) fn revoke(&self) {
        self.revoked.store(true, Ordering::Release);
    }

    pub(crate) fn set_deadline_ms(&self, deadline_ms: Option<u64>) {
        self.deadline_ms
            .store(deadline_ms.unwrap_or(0), Ordering::Release);
    }

    pub(crate) fn set_process_identity(&self, identity: Option<ProcessIdentity>) {
        *self.expected_process.lock() = identity;
    }

    /// True only while this launch has not been revoked, its original display
    /// lifetime is still live, and any configured deadline has not passed.
    pub(crate) fn is_valid(&self) -> bool {
        if self.revoked.load(Ordering::Acquire) || !self.live_flag.load(Ordering::Acquire) {
            return false;
        }
        let deadline = self.deadline_ms.load(Ordering::Acquire);
        if deadline > 0 {
            let now_ms = u64::try_from(self.started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
            if now_ms > deadline {
                return false;
            }
        }
        true
    }

    /// Verify live process identity against the captured identity when bound.
    pub(crate) fn matches_live_process(&self, live: Option<&ProcessIdentity>) -> bool {
        let guard = self.expected_process.lock();
        let Some(expected) = guard.as_ref() else {
            return true;
        };
        live.is_some_and(|obs| expected.matches_live(obs))
    }

    /// Build a thread-safe [`crate::mac::catch::MoveGuard`] that checks launch
    /// revocation, original display lifetime, deadline, forwarder stop state,
    /// optional live process identity, and optional user activity since `since`.
    pub(crate) fn move_guard(
        self: &Arc<Self>,
        forwarder: crate::mac::input::Forwarder,
        user_since: Option<(i32, Instant)>,
        check_live_process: bool,
    ) -> crate::mac::catch::MoveGuard {
        let auth = Arc::clone(self);
        Arc::new(move || {
            if !auth.is_valid() || forwarder.agent_stopped() {
                return false;
            }
            if let Some((pid, since)) = user_since
                && crate::mac::catch::user_acted_since(pid, since)
            {
                return false;
            }
            if check_live_process {
                let expected_pid = auth.expected_process.lock().as_ref().map(|p| p.pid);
                if let Some(pid) = expected_pid {
                    let live = crate::mac::app::process_identity(pid);
                    if !auth.matches_live_process(live.as_ref()) {
                        return false;
                    }
                }
            }
            true
        })
    }
}

impl Core {
    /// Register a revocable [`LaunchAuth`] bound to `(display, lifetime)` when
    /// a launch request begins.
    pub(crate) fn register_launch_auth(
        &mut self,
        launch_id: LaunchId,
        display: DisplayId,
        lifetime: u64,
    ) -> Option<Arc<LaunchAuth>> {
        let live_flag = self.live_flag(display, lifetime)?;
        let auth = Arc::new(LaunchAuth::new(self.started_at_instant(), live_flag));
        self.launch_auths.insert(launch_id, Arc::clone(&auth));
        Some(auth)
    }

    pub(crate) fn launch_auth(&self, launch_id: LaunchId) -> Option<Arc<LaunchAuth>> {
        self.launch_auths.get(&launch_id).cloned()
    }

    /// Synchronize one [`LaunchAuth`] with the coordinator's current state.
    pub(crate) fn sync_launch_auth(&mut self, launch_id: LaunchId) {
        let Some(auth) = self.launch_auths.get(&launch_id).cloned() else {
            return;
        };
        let Some(req) = self.launches.get(launch_id) else {
            auth.revoke();
            self.launch_auths.remove(&launch_id);
            return;
        };
        let still_live = self
            .displays
            .is_same_live_display(req.display_id, req.display_lifetime)
            && self
                .displays
                .get(req.display_id)
                .is_some_and(|d| !d.takeover);
        auth.set_deadline_ms(req.late_window_deadline_ms);
        auth.set_process_identity(req.process_identity.clone());
        let allow_late = req.is_in_flight()
            || req.is_awaiting_late_window()
            || (req.late_window_deadline_ms.is_some() && !req.is_late_window_revoked());
        if !still_live || req.is_late_window_revoked() || !allow_late {
            auth.revoke();
            if !self.launches.is_executing(launch_id) && req.is_settled() {
                self.launch_auths.remove(&launch_id);
            }
        }
    }

    /// Synchronize every tracked [`LaunchAuth`] after a display-wide or
    /// app-wide event (Takeover, display end, Take Back).
    pub(crate) fn sync_all_launch_auths(&mut self) {
        let ids: Vec<LaunchId> = self.launch_auths.keys().copied().collect();
        for id in ids {
            self.sync_launch_auth(id);
        }
    }

    /// Pause or resume `kept_catches` for `pids` so a launch's own catch does
    /// not race a kept catch on the same bundle.
    pub(crate) fn pause_kept_catches(&self, pids: &[i32], on: bool) {
        if pids.is_empty() {
            return;
        }
        for (_, kept) in &self.kept_catches {
            if pids.contains(&kept.pid()) {
                kept.pause(on);
            }
        }
    }

    /// Reclaim any bundle serialization slots and resume catches for launch
    /// futures dropped mid-await (client disconnect or task cancellation).
    pub(crate) fn drain_dropped_launches(&mut self) {
        let dropped: Vec<DroppedLaunch> = {
            let mut guard = self.dropped_launches.lock();
            if guard.is_empty() {
                return;
            }
            guard.drain(..).collect()
        };
        let now_ms = self.elapsed_ms();
        for entry in dropped {
            self.pause_kept_catches(&entry.paused_pids, false);
            if self
                .launches
                .get(entry.id)
                .is_some_and(agent_screen_model::launch::LaunchRequest::is_in_flight)
            {
                let _ = self
                    .launches
                    .finish_failed(
                        entry.id,
                        FailureKind::Cancelled,
                        "launch cancelled before completion",
                        now_ms,
                    )
                    .ok();
            }
            self.launches.release_execution_slot(entry.id);
            self.sync_launch_auth(entry.id);
        }
    }

    /// Notify the launch coordinator when the user enters Takeover on `display`.
    pub(crate) fn note_launch_takeover(&mut self, display: DisplayId) {
        self.drain_dropped_launches();
        if let Some(lifetime) = self.displays.get(display).map(|d| d.lifetime) {
            self.launches.note_user_intervened_display(
                display,
                lifetime,
                UserIntervention::DisplayTakeover,
                self.elapsed_ms(),
            );
            self.sync_all_launch_auths();
        }
    }

    /// Notify the launch coordinator when `(display, lifetime)` ends or is removed.
    pub(crate) fn note_launch_display_ended(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        reason: Option<EndReason>,
    ) {
        self.drain_dropped_launches();
        let now_ms = self.elapsed_ms();
        if reason == Some(EndReason::ClosedByUser) {
            self.launches.note_user_intervened_display(
                display,
                lifetime,
                UserIntervention::DisplayClosedByUser,
                now_ms,
            );
        } else {
            self.launches.note_display_ended(display, lifetime, now_ms);
        }
        self.sync_all_launch_auths();
    }

    /// Notify the launch coordinator when the user takes back `window` from a
    /// live display `(display, lifetime)`.
    pub(crate) fn note_launch_window_taken_back(
        &mut self,
        display: DisplayId,
        lifetime: u64,
        window: WindowId,
    ) {
        let pid = self.displays.get(display).and_then(|d| {
            if d.lifetime != lifetime || d.is_ended() {
                return None;
            }
            d.returned_records
                .get(&window)
                .or_else(|| d.records.get(&window))
                .map(|r| r.target.pid)
        });
        if let Some(pid) = pid {
            self.drain_dropped_launches();
            self.launches.note_user_intervened_app(
                display,
                lifetime,
                pid,
                UserIntervention::WindowTakenBack,
                self.elapsed_ms(),
            );
            self.sync_all_launch_auths();
        }
    }
}

/// Pure helper shared by unit tests to simulate `Core` display lifecycle
/// propagation into a [`LaunchCoordinator`].
#[cfg(test)]
fn apply_display_end(
    launches: &mut agent_screen_model::launch::LaunchCoordinator,
    display: DisplayId,
    lifetime: u64,
    reason: Option<EndReason>,
    now_ms: u64,
) -> usize {
    if reason == Some(EndReason::ClosedByUser) {
        launches.note_user_intervened_display(
            display,
            lifetime,
            UserIntervention::DisplayClosedByUser,
            now_ms,
        )
    } else {
        launches.note_display_ended(display, lifetime, now_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::launch::{
        LateWindowProbe, LateWindowRejection, LateWindowVerdict, LaunchApp, LaunchCoordinator,
        LaunchMode, LaunchOutcomeKind, LaunchSpec, PendingReason,
    };

    fn test_spec(display_id: DisplayId, lifetime: u64) -> LaunchSpec {
        LaunchSpec {
            display_id,
            display_lifetime: lifetime,
            session_key: Some("s1".into()),
            app: LaunchApp {
                name: "WeCom".into(),
                path: Some("/Applications/WeCom.app".into()),
                bundle_id: Some("com.tencent.WeWorkMac".into()),
                pid: None,
            },
            target: None,
            mode: LaunchMode::ColdStart,
            requested_args_or_env: false,
        }
    }

    fn probe(display_id: DisplayId, lifetime: u64, pid: i32, now_ms: u64) -> LateWindowProbe {
        LateWindowProbe {
            display_id,
            display_lifetime: lifetime,
            display_live: true,
            display_takeover: false,
            pid,
            live_process: None,
            window_id: 900,
            now_ms,
            user_acted: false,
            other_display_active: false,
            only_on_display: false,
            is_user_window: false,
            document_matches: None,
            was_pre_existing: false,
        }
    }

    #[test]
    fn closed_by_user_marks_user_intervened_while_finished_marks_display_ended() {
        let mut launches = LaunchCoordinator::new();

        let id1 = launches.try_begin(test_spec(7, 1), 100).unwrap();
        launches
            .bind_process(id1, 501, None, false, LaunchMode::ColdStart)
            .unwrap();
        launches
            .finish_pending(id1, PendingReason::StillStarting, Some(30_100), None)
            .unwrap();
        launches.release_execution_slot(id1);
        assert_eq!(
            apply_display_end(&mut launches, 7, 1, Some(EndReason::ClosedByUser), 200),
            1
        );
        assert_eq!(
            launches.get(id1).unwrap().outcome_kind(),
            Some(LaunchOutcomeKind::UserIntervened)
        );
        assert_eq!(
            launches.evaluate_late_window(id1, &probe(7, 1, 501, 300)),
            LateWindowVerdict::Reject(LateWindowRejection::UserIntervened(
                UserIntervention::DisplayClosedByUser
            ))
        );

        let id2 = launches.try_begin(test_spec(8, 1), 400).unwrap();
        launches
            .bind_process(id2, 502, None, false, LaunchMode::ColdStart)
            .unwrap();
        launches
            .finish_pending(id2, PendingReason::StillStarting, Some(30_400), None)
            .unwrap();
        launches.release_execution_slot(id2);
        assert_eq!(
            apply_display_end(&mut launches, 8, 1, Some(EndReason::Finished), 500),
            1
        );
        assert_eq!(
            launches.get(id2).unwrap().outcome_kind(),
            Some(LaunchOutcomeKind::Failed)
        );
        assert_eq!(
            launches.evaluate_late_window(id2, &probe(8, 1, 502, 600)),
            LateWindowVerdict::Reject(LateWindowRejection::DisplayEnded)
        );
    }
}
