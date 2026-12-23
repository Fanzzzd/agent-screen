//! Launch Coordinator runtime hooks on `Core` for display lifecycle,
//! Takeover, Take Back, thread-safe revocable catch/recovery authorization,
//! and dropped-future bundle slot recovery.

use super::Core;
use crate::model::{DisplayId, EndReason, WindowId};
use agent_screen_model::launch::{
    FailureKind, LaunchCoordinator, LaunchId, LaunchOutcome, LaunchRequest, ProcessIdentity,
    UserIntervention,
};
use parking_lot::Mutex;
use rustc_hash::FxHashMap;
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

    /// Verify live process identity against the captured identity. Fails closed
    /// when no original [`ProcessIdentity`] was captured.
    pub(crate) fn matches_live_process(&self, live: Option<&ProcessIdentity>) -> bool {
        self.expected_process
            .lock()
            .as_ref()
            .is_some_and(|expected| live.is_some_and(|obs| expected.matches_live(obs)))
    }

    /// Evaluate all launch move-guard invariants (revocation, original display
    /// lifetime, deadline, forwarder stop, user activity, and optional fail-closed
    /// live process identity check).
    pub(crate) fn check_move_guard(
        &self,
        agent_stopped: bool,
        user_acted: bool,
        check_live_process: bool,
        read_live: impl FnOnce(i32) -> Option<ProcessIdentity>,
    ) -> bool {
        if !self.is_valid() || agent_stopped || user_acted {
            return false;
        }
        if check_live_process {
            let expected = self.expected_process.lock().clone();
            let Some(expected) = expected else {
                return false;
            };
            let live = read_live(expected.pid);
            if !live.as_ref().is_some_and(|obs| expected.matches_live(obs)) {
                return false;
            }
        }
        true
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
            let user_acted = user_since
                .is_some_and(|(pid, since)| crate::mac::catch::user_acted_since(pid, since));
            auth.check_move_guard(
                forwarder.agent_stopped(),
                user_acted,
                check_live_process,
                crate::mac::app::process_identity,
            )
        })
    }
}

/// Bounded post-placement AeroSpace watcher window (`guard.rs`: up to 40 x 250 ms).
pub(crate) const POST_PLACEMENT_GUARD_MS: u64 = 10_000;

fn post_placement_guard_deadline(req: &LaunchRequest) -> Option<u64> {
    if req.is_late_window_revoked() {
        return None;
    }
    matches!(
        req.outcome(),
        Some(LaunchOutcome::Launched {
            window_id: Some(_),
            ..
        })
    )
    .then(|| {
        req.settled_at_ms
            .map(|settled| settled.saturating_add(POST_PLACEMENT_GUARD_MS))
    })
    .flatten()
}

fn effective_auth_deadline(req: &LaunchRequest) -> Option<u64> {
    match (
        req.late_window_deadline_ms,
        post_placement_guard_deadline(req),
    ) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

fn auth_allowed_at(req: &LaunchRequest, now_ms: u64) -> bool {
    if req.is_late_window_revoked() {
        return false;
    }
    req.is_in_flight()
        || req.has_live_late_watch(now_ms)
        || (req.is_awaiting_late_window() && req.late_window_deadline_ms.is_none())
        || post_placement_guard_deadline(req).is_some_and(|deadline| now_ms <= deadline)
}

/// Remove and revoke `launch_auths` entries that were evicted from `launches`
/// or whose settled launch/post-placement watch expired or was revoked.
pub(crate) fn prune_launch_auth_map(
    launches: &LaunchCoordinator,
    auths: &mut FxHashMap<LaunchId, Arc<LaunchAuth>>,
    now_ms: u64,
    display_live: impl Fn(DisplayId, u64) -> bool,
) -> usize {
    let before = auths.len();
    auths.retain(|&id, auth| {
        let Some(req) = launches.get(id) else {
            auth.revoke();
            return false;
        };
        let live = display_live(req.display_id, req.display_lifetime);
        let allow_auth = auth_allowed_at(req, now_ms);
        if !live || req.is_late_window_revoked() || (req.is_settled() && !allow_auth) {
            auth.revoke();
            return launches.is_executing(id) || !req.is_settled();
        }
        true
    });
    before.saturating_sub(auths.len())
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
        self.prune_launch_auths();
        let live_flag = self.live_flag(display, lifetime)?;
        let auth = Arc::new(LaunchAuth::new(self.started_at_instant(), live_flag));
        self.launch_auths.insert(launch_id, Arc::clone(&auth));
        Some(auth)
    }

    pub(crate) fn launch_auth(&self, launch_id: LaunchId) -> Option<Arc<LaunchAuth>> {
        self.launch_auths.get(&launch_id).cloned()
    }

    /// Prune expired, revoked, and evicted [`LaunchAuth`] handles during normal
    /// maintenance, registration, and watch expiry.
    pub(crate) fn prune_launch_auths(&mut self) -> usize {
        let now_ms = self.elapsed_ms();
        let displays = &self.displays;
        prune_launch_auth_map(&self.launches, &mut self.launch_auths, now_ms, |id, lt| {
            displays.is_same_live_display(id, lt) && displays.get(id).is_some_and(|d| !d.takeover)
        })
    }

    /// Synchronize one [`LaunchAuth`] with the coordinator's current state.
    pub(crate) fn sync_launch_auth(&mut self, launch_id: LaunchId) {
        let now_ms = self.elapsed_ms();
        self.sync_launch_auth_at(launch_id, now_ms);
    }

    fn sync_launch_auth_at(&mut self, launch_id: LaunchId, now_ms: u64) {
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
        auth.set_deadline_ms(effective_auth_deadline(req));
        auth.set_process_identity(req.process_identity.clone());
        let allow_auth = auth_allowed_at(req, now_ms);
        if !still_live || req.is_late_window_revoked() || (req.is_settled() && !allow_auth) {
            auth.revoke();
            if !self.launches.is_executing(launch_id) && req.is_settled() {
                self.launch_auths.remove(&launch_id);
            }
        }
    }

    /// Synchronize every tracked [`LaunchAuth`] after a display-wide or
    /// app-wide event (Takeover, display end, Take Back).
    pub(crate) fn sync_all_launch_auths(&mut self) {
        let now_ms = self.elapsed_ms();
        let ids: Vec<LaunchId> = self.launch_auths.keys().copied().collect();
        for id in ids {
            self.sync_launch_auth_at(id, now_ms);
        }
        self.prune_launch_auths();
    }

    /// Pause or resume `kept_catches` for `pids` so a launch's own catch does
    /// not race a kept catch on the same bundle.
    pub(crate) fn pause_kept_catches(&self, pids: &[i32], on: bool) {
        for hold in self.kept_catches.authorities(pids) {
            hold.authority().pause(on);
        }
    }

    /// The watches for the late windows of `pid`, which display `from`
    /// started cold, go on on display `to`, whose app it is now (#702).
    /// What `from` still authorized for them ends, such as a move under
    /// way. Each display comes with its lifetime.
    pub(crate) fn hand_on_cold_starts(
        &mut self,
        pid: i32,
        from: (DisplayId, u64),
        to: (DisplayId, u64),
    ) {
        for id in self.launches.hand_on_cold_starts(pid, from, to) {
            if let Some(before) = self.launch_auths.get(&id) {
                before.revoke();
            }
            if self.register_launch_auth(id, to.0, to.1).is_some() {
                self.sync_launch_auth(id);
            }
            tracing::info!("launch {id}: watched on display {} from now on", to.0);
        }
    }

    /// The display, with its lifetime, that launch `id` watches for the late
    /// windows of `pid`, which it started cold. An app that went on to
    /// another display while its launch still ran takes the watch along
    /// here.
    pub(crate) fn cold_start_watched_on(
        &mut self,
        id: LaunchId,
        pid: i32,
    ) -> Option<(DisplayId, u64)> {
        let req = self.launches.get(id)?;
        let at = (req.display_id, req.display_lifetime);
        if let Some(to) = self.displays.starter_of(pid)
            && to != at.0
            && self.displays.same_session(at.0, to)
            && let Some(lifetime) = self.displays.get(to).map(|d| d.lifetime)
        {
            self.hand_on_cold_starts(pid, at, (to, lifetime));
        }
        let req = self.launches.get(id)?;
        Some((req.display_id, req.display_lifetime))
    }

    /// Reclaim any bundle serialization slots and resume catches for launch
    /// futures dropped mid-await (client disconnect or task cancellation), and
    /// prune expired or evicted launch auth handles.
    pub(crate) fn drain_dropped_launches(&mut self) {
        let dropped: Vec<DroppedLaunch> = {
            let mut guard = self.dropped_launches.lock();
            if guard.is_empty() {
                Vec::new()
            } else {
                guard.drain(..).collect()
            }
        };
        if !dropped.is_empty() {
            let now_ms = self.elapsed_ms();
            for entry in dropped {
                self.pause_kept_catches(&entry.paused_pids, false);
                if self
                    .launches
                    .get(entry.id)
                    .is_some_and(LaunchRequest::is_in_flight)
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
                self.sync_launch_auth_at(entry.id, now_ms);
            }
        }
        self.prune_launch_auths();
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
    launches: &mut LaunchCoordinator,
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

    #[test]
    fn launch_auths_pruned_and_revoked_on_watch_expiry_and_history_eviction() {
        use agent_screen_model::launch::{LAUNCH_HISTORY_KEEP, LaunchedKind};

        let mut launches = LaunchCoordinator::new();
        let mut auths: FxHashMap<LaunchId, Arc<LaunchAuth>> = FxHashMap::default();
        let live_flag = Arc::new(AtomicBool::new(true));
        let started_at = Instant::now();

        // 1. Settled cold-start launch with a 30s watch stays while live, then prunes on expiry.
        let cold_id = launches.try_begin(test_spec(7, 1), 1_000).unwrap();
        let cold_auth = Arc::new(LaunchAuth::new(started_at, Arc::clone(&live_flag)));
        auths.insert(cold_id, Arc::clone(&cold_auth));
        launches
            .finish_launched(
                cold_id,
                LaunchedKind::NewWindow,
                Some(101),
                Some(501),
                Some(31_000),
                1_200,
            )
            .unwrap();
        launches.release_execution_slot(cold_id);
        assert_eq!(
            prune_launch_auth_map(&launches, &mut auths, 10_000, |_, _| true),
            0
        );
        assert!(auths.contains_key(&cold_id));
        assert!(cold_auth.is_valid());

        // Past its watch deadline, normal maintenance prunes and revokes it.
        assert_eq!(
            prune_launch_auth_map(&launches, &mut auths, 31_001, |_, _| true),
            1
        );
        assert!(!auths.contains_key(&cold_id));
        assert!(!cold_auth.is_valid());

        // 2. A pending watch that expires via expire_pending_request prunes immediately.
        let pending_id = launches.try_begin(test_spec(8, 1), 2_000).unwrap();
        let pending_auth = Arc::new(LaunchAuth::new(started_at, Arc::clone(&live_flag)));
        auths.insert(pending_id, Arc::clone(&pending_auth));
        launches
            .finish_pending(pending_id, PendingReason::StillStarting, Some(32_000), None)
            .unwrap();
        launches.release_execution_slot(pending_id);
        assert!(launches.expire_pending_request(pending_id, 32_001));
        assert_eq!(
            prune_launch_auth_map(&launches, &mut auths, 32_001, |_, _| true),
            1
        );
        assert!(!auths.contains_key(&pending_id));
        assert!(!pending_auth.is_valid());

        // 3. An entry evicted from settled history is pruned and revoked without display events.
        let evicted_id = launches.try_begin(test_spec(9, 1), 3_000).unwrap();
        let evicted_auth = Arc::new(LaunchAuth::new(started_at, Arc::clone(&live_flag)));
        auths.insert(evicted_id, Arc::clone(&evicted_auth));
        launches
            .finish_launched(
                evicted_id,
                LaunchedKind::NewWindow,
                Some(201),
                Some(601),
                Some(10_000),
                3_100,
            )
            .unwrap();
        launches.release_execution_slot(evicted_id);

        // Also keep one active in-flight launch to ensure active entries are never pruned.
        let active_id = launches.try_begin(test_spec(10, 1), 4_000).unwrap();
        let active_auth = Arc::new(LaunchAuth::new(started_at, Arc::clone(&live_flag)));
        auths.insert(active_id, Arc::clone(&active_auth));

        for i in 0..=(LAUNCH_HISTORY_KEEP + 4) {
            let mut spec = test_spec(11, 1);
            spec.app.path = Some(format!("/Applications/Churn{i}.app"));
            let now = 20_000 + i as u64;
            let id = launches.try_begin(spec, now).unwrap();
            launches
                .finish_launched(id, LaunchedKind::NewWindow, Some(1), Some(2), None, now + 1)
                .unwrap();
            launches.release_execution_slot(id);
        }
        assert!(launches.get(evicted_id).is_none());
        assert_eq!(
            prune_launch_auth_map(&launches, &mut auths, 30_000, |_, _| true),
            1
        );
        assert!(!auths.contains_key(&evicted_id));
        assert!(!evicted_auth.is_valid());
        assert!(auths.contains_key(&active_id));
        assert!(active_auth.is_valid());
    }

    #[test]
    fn running_app_post_placement_guard_stays_valid_until_deadline_or_revocation() {
        use agent_screen_model::launch::LaunchedKind;

        let mut launches = LaunchCoordinator::new();
        let mut auths: FxHashMap<LaunchId, Arc<LaunchAuth>> = FxHashMap::default();
        let live_flag = Arc::new(AtomicBool::new(true));
        let started_at = Instant::now();

        // Running-app launch places window 501 with no late-window deadline.
        let id = launches.try_begin(test_spec(7, 1), 4_000).unwrap();
        let auth = Arc::new(LaunchAuth::new(started_at, Arc::clone(&live_flag)));
        auths.insert(id, Arc::clone(&auth));
        launches
            .bind_process(id, 701, None, true, LaunchMode::RunningApp)
            .unwrap();
        launches
            .finish_launched(
                id,
                LaunchedKind::NewWindow,
                Some(501),
                Some(701),
                None,
                5_000,
            )
            .unwrap();
        launches.release_execution_slot(id);

        // Post-placement guard deadline preserves authorization for the AeroSpace watcher window.
        let req = launches.get(id).unwrap();
        assert_eq!(
            effective_auth_deadline(req),
            Some(5_000 + POST_PLACEMENT_GUARD_MS)
        );
        auth.set_deadline_ms(effective_auth_deadline(req));
        assert_eq!(
            prune_launch_auth_map(&launches, &mut auths, 8_000, |_, _| true),
            0
        );
        assert!(auths.contains_key(&id));
        assert!(auth.is_valid());

        // Past the bounded post-placement watcher window, auth is revoked and pruned.
        assert_eq!(
            prune_launch_auth_map(
                &launches,
                &mut auths,
                5_000 + POST_PLACEMENT_GUARD_MS + 1,
                |_, _| true,
            ),
            1
        );
        assert!(!auths.contains_key(&id));
        assert!(!auth.is_valid());

        // Takeover or Take Back revokes the post-placement guard immediately even inside the window.
        let id2 = launches.try_begin(test_spec(8, 1), 6_000).unwrap();
        let auth2 = Arc::new(LaunchAuth::new(started_at, Arc::clone(&live_flag)));
        auths.insert(id2, Arc::clone(&auth2));
        launches
            .bind_process(id2, 702, None, true, LaunchMode::RunningApp)
            .unwrap();
        launches
            .finish_launched(
                id2,
                LaunchedKind::NewWindow,
                Some(502),
                Some(702),
                None,
                6_500,
            )
            .unwrap();
        launches.release_execution_slot(id2);
        assert_eq!(
            launches.note_user_intervened_app(8, 1, 702, UserIntervention::WindowTakenBack, 7_000),
            1
        );
        assert_eq!(
            prune_launch_auth_map(&launches, &mut auths, 7_000, |_, _| true),
            1
        );
        assert!(!auths.contains_key(&id2));
        assert!(!auth2.is_valid());
    }
}
