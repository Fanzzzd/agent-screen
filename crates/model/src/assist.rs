//! Pure domain state machines for the System Settings permission helper:
//! - `Follow`: tracks System Settings' cold-launch, foreground visibility,
//!   active drag holds, and quit cleanup.
//! - `StuckWatch`: detects a stale or duplicate permission entry from concrete
//!   evidence (duplicate/already-ON rows in System Settings, a failed drag-drop,
//!   or reopening a previously granted permission) without firing on clean
//!   first installs.
//! - `ReturnFocus`: defers bringing Agent Screen back to front while System
//!   Settings is showing a modal sheet (such as "Quit & Reopen / Later"), with
//!   a bounded timeout so a forgotten sheet never yanks focus minutes later.
//!
//! Nothing here touches the OS, so all transitions are tested on every CI host.

/// How long to wait for System Settings to finish cold-launching before
/// deciding it never started.
pub const STARTUP_GRACE_MS: u64 = 10_000;

/// How long of active foreground non-sheet time after a drag-drop onto System
/// Settings with still no grant before concluding the drop hit a stale entry.
pub const STUCK_AFTER_DROP_MS: u64 = 8_000;

/// How long a matching row in System Settings can stay switched ON (while
/// System Settings is frontmost with no modal/auth sheet) and macOS still
/// reports the permission OFF before concluding the entry is stale.
pub const STUCK_ALREADY_ON_MS: u64 = 2_500;

/// Maximum per-tick delta accumulated by `StuckWatch`, so Mac sleep or a
/// stalled run loop never leaps straight into a false stuck verdict.
pub const MAX_TICK_DT_MS: u64 = 2_000;

/// Window after a mid-session Screen Recording grant for macOS to pop its
/// "Quit & Reopen / Later" sheet before Agent Screen activates.
pub const SHEET_GRACE_MS: u64 = 1_500;

/// Upper bound on how long `ReturnFocus` waits for a System Settings modal
/// sheet to clear before cancelling silently.
pub const RETURN_FOCUS_TIMEOUT_MS: u64 = 60_000;

/// Snapshot of matching rows in System Settings' primary Screen Recording list,
/// collected via Accessibility only when Agent Screen already holds
/// Accessibility trust.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListSnapshot {
    /// Rows in the primary list matching this bundle's exact display name.
    pub matching_rows: u32,
    /// Whether any matching row is switched ON while our permission is OFF.
    pub any_on: bool,
}

/// Why `StuckWatch` concluded the waited-for permission is stuck.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StuckReason {
    /// Two or more same-name entries exist in the System Settings list.
    Duplicate,
    /// A matching entry is already switched ON, a drag-drop failed to grant,
    /// or the user reopened Settings for a previously granted permission.
    StillOff,
}

/// What the helper panel should do on a watcher tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TickAction {
    /// Helper is inactive or System Settings quit / never launched.
    Stop,
    /// A drag session is in progress: keep the panel untouched.
    Hold,
    /// Place and show the panel anchored to System Settings.
    Show,
    /// Keep following, but hide the panel while Settings isn't frontmost,
    /// has a modal sheet up, or is still launching.
    HideForNow,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Follow {
    shown: bool,
    seen_running: bool,
    shown_at_ms: u64,
}

impl Follow {
    /// Start (or restart) following System Settings after opening a pane.
    /// Always clears `seen_running` so a cold launch right after quitting
    /// System Settings gets the full startup grace window.
    pub fn start(&mut self, now_ms: u64) {
        self.shown = true;
        self.seen_running = false;
        self.shown_at_ms = now_ms;
    }

    pub fn stop(&mut self) {
        *self = Self::default();
    }

    pub fn is_shown(&self) -> bool {
        self.shown
    }

    pub fn seen_running(&self) -> bool {
        self.seen_running
    }

    #[expect(
        clippy::fn_params_excessive_bools,
        reason = "independent facts the shell reports, each named at the call site"
    )]
    pub fn tick(
        &mut self,
        running: bool,
        has_front_window: bool,
        has_sheet: bool,
        dragging: bool,
        now_ms: u64,
    ) -> TickAction {
        if !self.shown {
            return TickAction::Stop;
        }
        if running {
            self.seen_running = true;
        }
        if dragging {
            return TickAction::Hold;
        }
        if !running {
            let waiting_launch =
                !self.seen_running && now_ms.saturating_sub(self.shown_at_ms) < STARTUP_GRACE_MS;
            if waiting_launch {
                return TickAction::HideForNow;
            }
            self.stop();
            return TickAction::Stop;
        }
        if has_front_window && !has_sheet {
            TickAction::Show
        } else {
            TickAction::HideForNow
        }
    }
}

/// Detects when a user waiting to grant a permission is blocked by a stale,
/// duplicate, or mismatched TCC entry. Never trips passively on clean first
/// installs where the user simply reads slowly or closes System Settings.
#[derive(Clone, Copy, Debug, Default)]
pub struct StuckWatch {
    started_ms: Option<u64>,
    last_tick_ms: Option<u64>,
    drop_ms: Option<u64>,
    post_drop_ms: u64,
    list_on_ms: u64,
    reason: Option<StuckReason>,
}

impl StuckWatch {
    /// Start waiting for a permission.
    pub fn begin(&mut self, now_ms: u64) {
        *self = Self {
            started_ms: Some(now_ms),
            last_tick_ms: Some(now_ms),
            ..Default::default()
        };
    }

    /// User clicked Open Settings Again… for the same permission. Surfaces
    /// Reset right away when this permission was previously granted.
    pub fn reopen(&mut self, previously_granted: bool, now_ms: u64) {
        if self.started_ms.is_none() {
            self.begin(now_ms);
            return;
        }
        self.last_tick_ms = Some(now_ms);
        self.list_on_ms = 0;
        if previously_granted && self.reason.is_none() {
            self.reason = Some(StuckReason::StillOff);
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_stuck(&self) -> bool {
        self.reason.is_some()
    }

    pub fn reason(&self) -> Option<StuckReason> {
        self.reason
    }

    /// Advance the watch while the waited-for permission is still off.
    /// Returns `Some(reason)` on the single tick where `reason` transitions
    /// from `None` to `Some`.
    pub fn tick(
        &mut self,
        running: bool,
        front: bool,
        has_sheet: bool,
        last_drop_ms: Option<u64>,
        list: Option<ListSnapshot>,
        now_ms: u64,
    ) -> Option<StuckReason> {
        let started = self.started_ms?;
        if self.reason.is_some() {
            return None;
        }
        let dt = self
            .last_tick_ms
            .map_or(0, |prev| now_ms.saturating_sub(prev).min(MAX_TICK_DT_MS));
        self.last_tick_ms = Some(now_ms);

        if let Some(dropped) = last_drop_ms
            && dropped >= started
            && self.drop_ms.is_none_or(|prev| dropped > prev)
        {
            self.drop_ms = Some(dropped);
            self.post_drop_ms = 0;
        }
        // Freeze timers while System Settings or macOS auth is showing a modal
        // sheet (Touch ID, password, or "Quit & Reopen").
        if has_sheet {
            return None;
        }
        if !running || !front {
            self.list_on_ms = 0;
            return None;
        }
        if let Some(snap) = list {
            if snap.matching_rows >= 2 {
                self.reason = Some(StuckReason::Duplicate);
                return self.reason;
            }
            if snap.any_on {
                self.list_on_ms = self.list_on_ms.saturating_add(dt);
            } else {
                self.list_on_ms = 0;
            }
        }
        if self.drop_ms.is_some() {
            self.post_drop_ms = self.post_drop_ms.saturating_add(dt);
        }
        if self.list_on_ms >= STUCK_ALREADY_ON_MS
            || (self.drop_ms.is_some() && self.post_drop_ms >= STUCK_AFTER_DROP_MS)
        {
            self.reason = Some(StuckReason::StillOff);
            self.reason
        } else {
            None
        }
    }
}

/// Defers activating Agent Screen's Settings window after a permission flips
/// on until any System Settings modal sheet (like "Quit & Reopen / Later")
/// has appeared and been dismissed. Cancels silently if the user switches to
/// another app or if a sheet stays open past `RETURN_FOCUS_TIMEOUT_MS`.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReturnFocus {
    armed_at_ms: Option<u64>,
    expect_sheet: bool,
    saw_sheet: bool,
}

impl ReturnFocus {
    pub fn arm(&mut self, now_ms: u64, expect_sheet: bool) {
        self.armed_at_ms = Some(now_ms);
        self.expect_sheet = expect_sheet;
        self.saw_sheet = false;
    }

    pub fn cancel(&mut self) {
        *self = Self::default();
    }

    pub fn is_armed(&self) -> bool {
        self.armed_at_ms.is_some()
    }

    /// Returns `true` when it is safe to activate Agent Screen's Settings
    /// window and clears the armed state.
    pub fn tick(
        &mut self,
        settings_running: bool,
        settings_front: bool,
        has_sheet: bool,
        now_ms: u64,
    ) -> bool {
        let Some(armed_at) = self.armed_at_ms else {
            return false;
        };
        if now_ms.saturating_sub(armed_at) >= RETURN_FOCUS_TIMEOUT_MS {
            self.cancel();
            return false;
        }
        if !settings_running {
            self.cancel();
            return true;
        }
        if has_sheet {
            self.saw_sheet = true;
            return false;
        }
        // User intentionally switched to another app while waiting: do not
        // yank focus back from that app.
        if !settings_front {
            self.cancel();
            return false;
        }
        if self.expect_sheet && !self.saw_sheet && now_ms.saturating_sub(armed_at) < SHEET_GRACE_MS
        {
            return false;
        }
        self.cancel();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_survives_cold_launch_hides_for_sheet_and_stops_on_quit() {
        let mut f = Follow::default();
        f.start(1_000);

        assert_eq!(
            f.tick(false, false, false, false, 1_050),
            TickAction::HideForNow
        );
        assert!(f.is_shown());
        assert!(!f.seen_running());

        assert_eq!(f.tick(true, true, false, false, 1_500), TickAction::Show);
        assert!(f.seen_running());

        assert_eq!(
            f.tick(true, true, true, false, 1_800),
            TickAction::HideForNow
        );

        assert_eq!(f.tick(true, false, false, true, 2_000), TickAction::Hold);

        assert_eq!(
            f.tick(true, false, false, false, 3_000),
            TickAction::HideForNow
        );

        assert_eq!(f.tick(false, false, false, false, 4_000), TickAction::Stop);
        assert!(!f.is_shown());
    }

    #[test]
    fn follow_gives_up_if_settings_never_starts() {
        let mut f = Follow::default();
        f.start(1_000);
        assert_eq!(
            f.tick(false, false, false, false, 1_000 + STARTUP_GRACE_MS),
            TickAction::Stop
        );
        assert!(!f.is_shown());
    }

    #[test]
    fn follow_restart_resets_seen_running_for_cold_relaunch() {
        let mut f = Follow::default();
        f.start(1_000);
        assert_eq!(f.tick(true, true, false, false, 1_200), TickAction::Show);
        f.start(1_400);
        assert!(!f.seen_running());
        assert_eq!(
            f.tick(false, false, false, false, 1_500),
            TickAction::HideForNow
        );
        assert!(f.is_shown());
        assert_eq!(f.tick(true, true, false, false, 2_000), TickAction::Show);
    }

    #[test]
    fn stuck_never_fires_passively_on_clean_install() {
        let mut w = StuckWatch::default();
        w.begin(1_000);
        // Sitting in System Settings for two minutes with no drop or list match
        // never suggests Reset Permissions on a clean install.
        for i in 1..=120 {
            assert_eq!(
                w.tick(true, true, false, None, None, 1_000 + i * 1_000),
                None
            );
        }
        // Quitting System Settings empty-handed never trips Reset either.
        assert_eq!(w.tick(false, false, false, None, None, 125_000), None);
        w.reopen(false, 126_000);
        assert!(!w.is_stuck());
    }

    #[test]
    fn stuck_pauses_post_drop_timer_for_sheets_and_background() {
        let mut w = StuckWatch::default();
        w.begin(1_000);
        assert_eq!(w.tick(true, true, false, None, None, 2_000), None);
        // User drops at 3_000 and Touch ID stays open for 12 s: timer stays at 0.
        for t in (3_000..=15_000).step_by(1_000) {
            assert_eq!(w.tick(true, true, true, Some(3_000), None, t), None);
        }
        // Switching away from System Settings also pauses post_drop_ms.
        for t in (16_000..=25_000).step_by(1_000) {
            assert_eq!(w.tick(true, false, false, Some(3_000), None, t), None);
        }
        assert!(!w.is_stuck());
        // Returning to front without sheet gets a full STUCK_AFTER_DROP_MS (8 s).
        for step in 1..=7 {
            assert_eq!(
                w.tick(true, true, false, Some(3_000), None, 25_000 + step * 1_000),
                None
            );
        }
        assert_eq!(
            w.tick(true, true, false, Some(3_000), None, 33_000),
            Some(StuckReason::StillOff)
        );
        assert!(w.is_stuck());
        assert_eq!(w.tick(true, true, false, Some(3_000), None, 35_000), None);
    }

    #[test]
    fn stuck_fast_tracks_reopen_when_previously_granted() {
        let mut w = StuckWatch::default();
        w.begin(1_000);
        w.reopen(true, 2_000);
        assert_eq!(w.reason(), Some(StuckReason::StillOff));
    }

    #[test]
    fn stuck_detects_duplicate_rows_immediately_and_already_on_after_grace() {
        let mut dup = StuckWatch::default();
        dup.begin(1_000);
        assert_eq!(
            dup.tick(
                true,
                true,
                false,
                None,
                Some(ListSnapshot {
                    matching_rows: 2,
                    any_on: false,
                }),
                1_500,
            ),
            Some(StuckReason::Duplicate)
        );
        assert_eq!(dup.reason(), Some(StuckReason::Duplicate));

        // Single already-ON row waits STUCK_ALREADY_ON_MS (2.5 s) of active
        // foreground non-sheet time so a freshly toggled grant never trips.
        let mut on = StuckWatch::default();
        on.begin(1_000);
        let snap_on = Some(ListSnapshot {
            matching_rows: 1,
            any_on: true,
        });
        assert_eq!(on.tick(true, true, false, None, snap_on, 2_000), None);
        assert_eq!(on.tick(true, true, true, None, snap_on, 6_000), None);
        assert_eq!(on.tick(true, true, false, None, snap_on, 7_000), None);
        assert_eq!(
            on.tick(true, true, false, None, snap_on, 7_500),
            Some(StuckReason::StillOff)
        );
    }

    #[test]
    fn return_focus_waits_for_screen_recording_sheet_then_activates() {
        let mut r = ReturnFocus::default();
        r.arm(1_000, true);
        assert!(!r.tick(true, true, false, 1_400));
        assert!(!r.tick(true, true, true, 1_600));
        assert!(!r.tick(true, true, true, 5_000));
        assert!(r.tick(true, true, false, 5_400));
        assert!(!r.is_armed());
    }

    #[test]
    fn return_focus_cancels_on_app_switch_or_timeout() {
        let mut r = ReturnFocus::default();
        r.arm(1_000, true);
        assert!(!r.tick(true, false, false, 1_400));
        assert!(!r.is_armed());

        // A sheet left open past RETURN_FOCUS_TIMEOUT_MS cancels silently so
        // Agent Screen does not yank focus minutes later when it closes.
        r.arm(1_000, true);
        assert!(!r.tick(true, false, true, 2_000));
        assert!(r.is_armed());
        assert!(!r.tick(true, false, true, 1_000 + RETURN_FOCUS_TIMEOUT_MS));
        assert!(!r.is_armed());
    }

    #[test]
    fn return_focus_activates_after_grace_when_no_sheet_appears() {
        let mut r = ReturnFocus::default();
        r.arm(1_000, true);
        assert!(!r.tick(true, true, false, 2_000));
        assert!(r.tick(true, true, false, 1_000 + SHEET_GRACE_MS));
        assert!(!r.is_armed());
    }

    #[test]
    fn return_focus_immediate_for_accessibility_unless_sheet_present() {
        let mut r = ReturnFocus::default();
        r.arm(1_000, false);
        assert!(r.tick(true, true, false, 1_000));

        r.arm(2_000, false);
        assert!(!r.tick(true, true, true, 2_000));
        assert!(r.tick(true, true, false, 2_400));
    }
}
