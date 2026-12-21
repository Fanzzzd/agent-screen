//! Launch Coordinator runtime hooks on `Core` for display lifecycle,
//! Takeover, Take Back, and dropped-future bundle slot recovery.

use super::Core;
use crate::model::{DisplayId, EndReason, WindowId};
use agent_screen_model::launch::{FailureKind, LaunchId, UserIntervention};

/// A launch ticket whose async future was dropped before normal settlement.
pub(crate) struct DroppedLaunch {
    pub(crate) id: LaunchId,
    pub(crate) paused_pids: Vec<i32>,
}

impl Core {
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
