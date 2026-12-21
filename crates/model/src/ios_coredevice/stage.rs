//! The `CoreDevice` session: the remount loop guard, the failure model, and
//! the stage machine that says what the session does next.

use crate::ios_coredevice::REMOUNT_GUARD_MAX_REPLACEMENTS;
use crate::ios_coredevice::REMOUNT_GUARD_WINDOW;
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeMap;
use alloc::collections::VecDeque;
use core::time::Duration;

/// Verdict from [`RemountGuard::try_replace`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemountVerdict {
    /// Replacement is permitted (and recorded in the sliding window).
    Allowed,
    /// An older DDI returned too soon after a previous replacement for this UDID
    /// (typically Xcode 26 on this Mac restoring `17F113`); stop with `XcodeLoop`.
    XcodeLoop,
}

/// Per-UDID sliding-window guard that detects an older DDI repeatedly returning
/// after Agent Screen replaces it.
///
/// With the default limits (`max_replacements = 1`, `window = 10 min`), the
/// first replacement inside 10 minutes is allowed; a second replacement attempt
/// for the same UDID inside 10 minutes returns [`RemountVerdict::XcodeLoop`]
/// so Agent Screen never fights Xcode in a remount loop (Fable §2c, Lane B3).
#[derive(Clone, Debug)]
pub struct RemountGuard {
    window: Duration,
    max_replacements: usize,
    history: BTreeMap<String, VecDeque<Duration>>,
}

impl Default for RemountGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl RemountGuard {
    pub fn new() -> Self {
        Self::with_limits(REMOUNT_GUARD_WINDOW, REMOUNT_GUARD_MAX_REPLACEMENTS)
    }

    pub fn with_limits(window: Duration, max_replacements: usize) -> Self {
        Self {
            window,
            max_replacements,
            history: BTreeMap::new(),
        }
    }

    /// Check whether replacing an older DDI on `udid` at monotonic time `now` is allowed.
    /// Records the attempt when allowed; does not record when rejected.
    pub fn try_replace(&mut self, udid: &str, now: Duration) -> RemountVerdict {
        let entries = self.history.entry(udid.to_string()).or_default();
        while let Some(&oldest) = entries.front() {
            if now.saturating_sub(oldest) >= self.window {
                entries.pop_front();
            } else {
                break;
            }
        }
        if entries.len() >= self.max_replacements {
            return RemountVerdict::XcodeLoop;
        }
        entries.push_back(now);
        RemountVerdict::Allowed
    }

    /// Clear history for `udid` (for example after explicit user retry or disconnect reset).
    pub fn clear(&mut self, udid: &str) {
        self.history.remove(udid);
    }

    /// Count of replacements currently inside the sliding window for `udid`.
    pub fn recent_count(&self, udid: &str, now: Duration) -> usize {
        self.history
            .get(udid)
            .map(|q| {
                q.iter()
                    .filter(|&&ts| now.saturating_sub(ts) < self.window)
                    .count()
            })
            .unwrap_or(0)
    }
}

// MARK: - CoreDevice session stage and failure model (Fable §1a)

/// Named failures that each map to a dedicated setup screen in Fable §1a.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CdFailure {
    /// Download failed across all mirror hosts (`ios-ddi-download`).
    DdiDownload { hosts: Vec<String>, detail: String },
    /// Can't read or update the support files on this Mac.
    DdiCache { detail: String },
    /// Downloaded or cached DDI failed size or SHA-384 verification (`ios-ddi-hash`).
    DdiHashMismatch { file: String, detail: String },
    /// Apple TSS (`gs.apple.com`) could not be reached (`ios-ddi-tss-offline`).
    TssOffline { detail: String },
    /// Apple TSS returned a non-success status (`ios-ddi-tss-rejected`).
    TssRejected { status: String, message: String },
    /// `cryptexd` refused installation (`ios-ddi-install`).
    DdiInstall { routine: String, detail: String },
    /// Xcode on this Mac restored an older DDI inside the guard window (`ios-ddi-xcode-loop`).
    XcodeLoop { old_build: String },
    /// Required `CoreDevice` RSD services stayed absent after a successful mount (`ios-no-services`).
    NoServices {
        ios_build: String,
        ddi_build: String,
        missing: Vec<String>,
    },
    /// USB link or usbmuxd device dropped (`ios-usb-lost`).
    UsbLost { detail: String },
}

impl CdFailure {
    /// Setup screen code from Fable §1a (also the `debugShow phone-setup-<code>` suffix).
    pub fn setup_code(&self) -> &'static str {
        match self {
            Self::DdiDownload { .. } => "ios-ddi-download",
            Self::DdiCache { .. } => "ios-ddi-cache",
            Self::DdiHashMismatch { .. } => "ios-ddi-hash",
            Self::TssOffline { .. } => "ios-ddi-tss-offline",
            Self::TssRejected { .. } => "ios-ddi-tss-rejected",
            Self::DdiInstall { .. } => "ios-ddi-install",
            Self::XcodeLoop { .. } => "ios-ddi-xcode-loop",
            Self::NoServices { .. } => "ios-no-services",
            Self::UsbLost { .. } => "ios-usb-lost",
        }
    }

    /// English one-line diagnostic summary for logs, agent errors, and `debugPhones`.
    pub fn summary_en(&self) -> String {
        match self {
            Self::DdiCache { detail } => format!("Cannot access the local DDI cache: {detail}"),
            Self::DdiDownload { hosts, detail } => {
                format!(
                    "couldn't download DDI from [{}]: {detail}",
                    hosts.join(", ")
                )
            }
            Self::DdiHashMismatch { file, detail } => {
                format!("DDI verification failed for {file}: {detail}")
            }
            Self::TssOffline { detail } => {
                format!("couldn't reach Apple TSS to sign DDI: {detail}")
            }
            Self::TssRejected { status, message } => {
                format!("Apple TSS declined to sign DDI (status={status}): {message}")
            }
            Self::DdiInstall { routine, detail } => {
                format!("cryptexd routine `{routine}` refused DDI: {detail}")
            }
            Self::XcodeLoop { old_build } => {
                format!("older DDI ({old_build}) keeps returning; quit Xcode or update to Xcode 27")
            }
            Self::NoServices {
                ios_build,
                ddi_build,
                missing,
            } => format!(
                "CoreDevice services missing after mount (iOS {ios_build}, DDI {ddi_build}): {}",
                missing.join(", ")
            ),
            Self::UsbLost { detail } => format!("USB connection lost: {detail}"),
        }
    }
}

/// Active DDI preparation substage reported while preparing a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DdiProgress {
    Checking,
    Downloading { pct: u8 },
    ReplacingOld { old_build: String },
    Signing,
    Installing,
    Starting,
}

/// User-visible and state-machine stage of an iOS 27+ `CoreDevice` session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CdStage {
    TrustNeeded { denied: bool },
    Locked,
    DeveloperModeOff,
    Checking,
    Downloading { pct: u8 },
    ReplacingOldDdi { old_build: String },
    Signing,
    Installing,
    Starting,
    Ready,
    Failed(CdFailure),
}

impl CdStage {
    /// Setup screen code for this stage, or `None` when the phone is live (`Ready`).
    pub fn setup_code(&self) -> Option<&'static str> {
        match self {
            Self::TrustNeeded { .. } => Some("ios-trust"),
            Self::Locked => Some("ios-locked"),
            Self::DeveloperModeOff => Some("ios-devmode"),
            Self::Checking
            | Self::Downloading { .. }
            | Self::ReplacingOldDdi { .. }
            | Self::Signing
            | Self::Installing
            | Self::Starting => Some("ios-ddi"),
            Self::Ready => None,
            Self::Failed(failure) => Some(failure.setup_code()),
        }
    }

    /// Short machine-readable stage tag for `debugPhones` and `debugIosCd`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TrustNeeded { .. } => "trust",
            Self::Locked => "locked",
            Self::DeveloperModeOff => "devmode",
            Self::Checking => "checking",
            Self::Downloading { .. } => "downloading",
            Self::ReplacingOldDdi { .. } => "replacing",
            Self::Signing => "signing",
            Self::Installing => "installing",
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Failed(_) => "failed",
        }
    }

    /// Normalized progress `[0.0, 1.0]` during `ios-ddi` preparation, `None` otherwise.
    pub fn progress(&self) -> Option<f32> {
        match self {
            Self::Checking => Some(0.10),
            Self::Downloading { pct } => Some(0.15 + 0.40 * (f32::from((*pct).min(100)) / 100.0)),
            Self::ReplacingOldDdi { .. } => Some(0.60),
            Self::Signing => Some(0.72),
            Self::Installing => Some(0.84),
            Self::Starting => Some(0.95),
            _ => None,
        }
    }
}

/// Snapshot of pure facts fed into [`next_stage`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is one independent fact a probe reports"
)]
pub struct CdFacts {
    pub usb_connected: bool,
    pub paired: bool,
    pub trust_denied: bool,
    pub locked: bool,
    /// `None` = not checked yet, `Some(true)` = enabled, `Some(false)` = disabled.
    pub developer_mode: Option<bool>,
    /// True once an acceptable DDI (`>= 27.2.52.0` / `>= 27B52`) is mounted.
    pub ddi_mounted: bool,
    /// In-flight preparation substage, when known.
    pub ddi_progress: Option<DdiProgress>,
    /// True once `displayservice`, `universalhidservice`, and `hid.indigo` are present in RSD.
    pub services_present: bool,
    /// True once the first video frame decoded and HID settled.
    pub stream_ready: bool,
    /// Last unrecovered failure.
    pub failure: Option<CdFailure>,
}

/// Pure transition rule deciding which [`CdStage`] applies for `facts`.
pub fn next_stage(facts: &CdFacts) -> CdStage {
    if !facts.usb_connected {
        return CdStage::Failed(CdFailure::UsbLost {
            detail: "USB iPhone disconnected".into(),
        });
    }
    if facts.locked {
        return CdStage::Locked;
    }
    if !facts.paired {
        return CdStage::TrustNeeded {
            denied: facts.trust_denied,
        };
    }
    if let Some(failure) = &facts.failure {
        return CdStage::Failed(failure.clone());
    }
    if facts.developer_mode == Some(false) {
        return CdStage::DeveloperModeOff;
    }
    if facts.ddi_mounted && facts.services_present && facts.stream_ready {
        return CdStage::Ready;
    }
    if let Some(progress) = &facts.ddi_progress {
        return match progress {
            DdiProgress::Checking => CdStage::Checking,
            DdiProgress::Downloading { pct } => CdStage::Downloading {
                pct: (*pct).min(100),
            },
            DdiProgress::ReplacingOld { old_build } => CdStage::ReplacingOldDdi {
                old_build: old_build.clone(),
            },
            DdiProgress::Signing => CdStage::Signing,
            DdiProgress::Installing => CdStage::Installing,
            DdiProgress::Starting => CdStage::Starting,
        };
    }
    if facts.ddi_mounted && facts.services_present {
        return CdStage::Starting;
    }
    CdStage::Checking
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remount_guard_stops_second_replacement_within_ten_minutes() {
        let mut guard = RemountGuard::new();
        let t0 = Duration::from_secs(100);
        assert_eq!(guard.try_replace("udid-a", t0), RemountVerdict::Allowed);
        assert_eq!(guard.recent_count("udid-a", t0 + Duration::from_secs(1)), 1);

        // Second replacement inside 10 minutes triggers XcodeLoop (Lane B3).
        assert_eq!(
            guard.try_replace("udid-a", t0 + Duration::from_secs(599)),
            RemountVerdict::XcodeLoop
        );

        // Another phone is unaffected.
        assert_eq!(
            guard.try_replace("udid-b", t0 + Duration::from_secs(10)),
            RemountVerdict::Allowed
        );

        // Once 10 minutes elapse, replacement is permitted again.
        assert_eq!(
            guard.try_replace("udid-a", t0 + Duration::from_secs(600)),
            RemountVerdict::Allowed
        );

        // Explicit clear resets that UDID only.
        guard.clear("udid-a");
        assert_eq!(
            guard.try_replace("udid-a", t0 + Duration::from_secs(601)),
            RemountVerdict::Allowed
        );
    }

    #[test]
    fn next_stage_transitions_and_setup_codes() {
        let mut f = CdFacts::default();
        assert_eq!(next_stage(&f).setup_code(), Some("ios-usb-lost"));

        f.usb_connected = true;
        assert_eq!(next_stage(&f), CdStage::TrustNeeded { denied: false });
        assert_eq!(next_stage(&f).setup_code(), Some("ios-trust"));

        f.trust_denied = true;
        assert_eq!(next_stage(&f), CdStage::TrustNeeded { denied: true });

        f.locked = true;
        assert_eq!(next_stage(&f), CdStage::Locked);
        assert_eq!(next_stage(&f).setup_code(), Some("ios-locked"));

        f.locked = false;
        f.paired = true;
        f.developer_mode = Some(false);
        assert_eq!(next_stage(&f), CdStage::DeveloperModeOff);
        assert_eq!(next_stage(&f).setup_code(), Some("ios-devmode"));

        f.developer_mode = Some(true);
        assert_eq!(next_stage(&f), CdStage::Checking);
        assert_eq!(next_stage(&f).setup_code(), Some("ios-ddi"));

        f.ddi_progress = Some(DdiProgress::Downloading { pct: 42 });
        assert_eq!(next_stage(&f), CdStage::Downloading { pct: 42 });
        assert_eq!(next_stage(&f).setup_code(), Some("ios-ddi"));

        f.ddi_progress = Some(DdiProgress::Signing);
        assert_eq!(next_stage(&f), CdStage::Signing);

        f.ddi_progress = None;
        f.ddi_mounted = true;
        f.services_present = true;
        assert_eq!(next_stage(&f), CdStage::Starting);

        f.stream_ready = true;
        assert_eq!(next_stage(&f), CdStage::Ready);
        assert_eq!(next_stage(&f).setup_code(), None);

        // Failure overrides preparation when unlocked & paired.
        f.failure = Some(CdFailure::TssOffline {
            detail: "connection refused".into(),
        });
        assert_eq!(next_stage(&f).setup_code(), Some("ios-ddi-tss-offline"));

        // Every CdFailure maps to its exact Fable §1a setup screen code.
        let failures = [
            (
                CdFailure::DdiDownload {
                    hosts: vec!["raw.githubusercontent.com".into()],
                    detail: "err".into(),
                },
                "ios-ddi-download",
            ),
            (
                CdFailure::DdiHashMismatch {
                    file: "Image.dmg".into(),
                    detail: "mismatch".into(),
                },
                "ios-ddi-hash",
            ),
            (
                CdFailure::TssOffline {
                    detail: "timeout".into(),
                },
                "ios-ddi-tss-offline",
            ),
            (
                CdFailure::TssRejected {
                    status: "94".into(),
                    message: "not eligible".into(),
                },
                "ios-ddi-tss-rejected",
            ),
            (
                CdFailure::DdiCache {
                    detail: "Disk full".into(),
                },
                "ios-ddi-cache",
            ),
            (
                CdFailure::DdiInstall {
                    routine: "install".into(),
                    detail: "EEXIST".into(),
                },
                "ios-ddi-install",
            ),
            (
                CdFailure::XcodeLoop {
                    old_build: "17F113".into(),
                },
                "ios-ddi-xcode-loop",
            ),
            (
                CdFailure::NoServices {
                    ios_build: "27.2".into(),
                    ddi_build: "27B52".into(),
                    missing: vec!["displayservice".into()],
                },
                "ios-no-services",
            ),
            (
                CdFailure::UsbLost {
                    detail: "unplugged".into(),
                },
                "ios-usb-lost",
            ),
        ];
        for (fail, code) in failures {
            assert_eq!(fail.setup_code(), code);
            assert!(!fail.summary_en().is_empty());
        }
    }
}
