//! Build comparison is evidence about source metadata, not binary equality.

#[cfg(not(test))]
use crate::prelude::*;
#[derive(Clone)]
pub struct BuildEvidence<'a> {
    pub package_version: &'a str,
    pub revision: Option<&'a str>,
    pub dirty: Option<bool>,
    pub profile: Option<&'a str>,
    pub target: Option<&'a str>,
    pub protocol_version: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Comparison {
    SameSource,
    Different,
    Unknown,
}

pub fn compare(a: &BuildEvidence<'_>, b: &BuildEvidence<'_>) -> Comparison {
    if a.package_version != b.package_version
        || a.protocol_version != b.protocol_version
        || matches!((a.revision, b.revision), (Some(x), Some(y)) if x != y)
        || matches!((a.profile, b.profile), (Some(x), Some(y)) if x != y)
        || matches!((a.target, b.target), (Some(x), Some(y)) if x != y)
    {
        return Comparison::Different;
    }
    if a.package_version.is_empty()
        || a.revision.is_none()
        || b.revision.is_none()
        || a.dirty != Some(false)
        || b.dirty != Some(false)
        || a.profile.is_none()
        || b.profile.is_none()
        || a.target.is_none()
        || b.target.is_none()
    {
        return Comparison::Unknown;
    }
    Comparison::SameSource
}

/// State of macOS's lock-screen shield relative to whether the session is
/// actually locked (#423).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockShieldState {
    /// Session is unlocked and macOS lock-shield notify flags are clear.
    Clear,
    /// Session is currently locked (`CGSSessionScreenIsLocked`).
    ScreenLocked,
    /// Session is unlocked, yet macOS `notifyd` still reports the lock shield
    /// or lock UI as showing (for example after a `WindowServer` restart while
    /// locked), causing `AppKit` Accessibility to refuse window queries/moves.
    StuckShield {
        shield_showing: u64,
        lock_ui_showing: u64,
    },
}

/// Classify macOS lock-shield state from `CGSSessionScreenIsLocked` and the
/// `com.apple.sessionagent.{shieldWindowIsShowing,screenLockUIIsShowing}`
/// notifyd flags (#423).
pub fn classify_lock_shield(
    screen_locked: bool,
    shield_showing: u64,
    lock_ui_showing: u64,
) -> LockShieldState {
    if screen_locked {
        LockShieldState::ScreenLocked
    } else if shield_showing != 0 || lock_ui_showing != 0 {
        LockShieldState::StuckShield {
            shield_showing,
            lock_ui_showing,
        }
    } else {
        LockShieldState::Clear
    }
}

/// One bracketed observation of `CGSSessionScreenIsLocked` before and after
/// reading the `notifyd` lock-shield state flags (#423).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LockShieldSample {
    pub locked_before: bool,
    pub shield_showing: u64,
    pub lock_ui_showing: u64,
    pub locked_after: bool,
}

impl LockShieldSample {
    /// Classify a single bracketed sample: if either session read observed the
    /// screen locked, report `ScreenLocked`; if both session reads observed
    /// unlocked and both notify flags are zero, report `Clear`; otherwise the
    /// sample observed an unlocked session with nonzero shield flags.
    pub fn classify(self) -> LockShieldState {
        classify_lock_shield(
            self.locked_before || self.locked_after,
            self.shield_showing,
            self.lock_ui_showing,
        )
    }
}

/// Confirm whether a sequence of bracketed samples taken over a confirmation
/// window represents a sustained stuck shield rather than a transient lock or
/// unlock transition (#423).
pub fn confirm_lock_shield(samples: &[LockShieldSample]) -> LockShieldState {
    if samples.is_empty() {
        return LockShieldState::Clear;
    }
    let mut last_stuck = None;
    for &sample in samples {
        match sample.classify() {
            LockShieldState::ScreenLocked => return LockShieldState::ScreenLocked,
            LockShieldState::Clear => return LockShieldState::Clear,
            stuck @ LockShieldState::StuckShield { .. } => last_stuck = Some(stuck),
        }
    }
    last_stuck.unwrap_or(LockShieldState::Clear)
}

/// Short printable-ASCII diagnostic line (always <= 160 chars, no UUID) for
/// `get_diagnostics` when Accessibility is blocked by the lock screen or a
/// stuck macOS lock-screen shield (#423).
pub fn lock_shield_diagnostic_line(state: LockShieldState) -> Option<String> {
    match state {
        LockShieldState::Clear => None,
        LockShieldState::ScreenLocked => Some(
            "ax: macOS screen is locked; Accessibility cannot inspect or move windows until unlocked"
                .to_string(),
        ),
        LockShieldState::StuckShield {
            shield_showing,
            lock_ui_showing,
        } => Some(format!(
            "ax: macOS lock shield stuck while unlocked (shield={shield_showing}, lock_ui={lock_ui_showing}); lock and unlock once to restore Accessibility"
        )),
    }
}

/// Insert any lock-shield diagnostic line immediately after the inventory
/// summary line (`lines[0]`) so MCP's 16-line display-diagnostics cap never
/// drops it behind Universal Control peer lines (#423).
pub fn insert_lock_shield_line(lines: &mut Vec<String>, state: LockShieldState) {
    if let Some(line) = lock_shield_diagnostic_line(state) {
        lines.insert(1.min(lines.len()), line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_complete_clean_metadata_can_match() {
        let clean = BuildEvidence {
            package_version: "0.1.17",
            revision: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            dirty: Some(false),
            profile: Some("release"),
            target: Some("aarch64-apple-darwin"),
            protocol_version: 1,
        };
        assert_eq!(compare(&clean, &clean), Comparison::SameSource);
        let mut other = clean.clone();
        other.revision = Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        assert_eq!(compare(&clean, &other), Comparison::Different);
        other = clean.clone();
        other.dirty = Some(true);
        assert_eq!(compare(&other, &other), Comparison::Unknown);
        other = clean.clone();
        other.revision = None;
        assert_eq!(compare(&clean, &other), Comparison::Unknown);
        other = clean.clone();
        other.profile = None;
        assert_eq!(compare(&clean, &other), Comparison::Unknown);
        other = clean.clone();
        other.package_version = "0.1.16";
        assert_eq!(compare(&clean, &other), Comparison::Different);
        other = clean.clone();
        other.protocol_version = 2;
        assert_eq!(compare(&clean, &other), Comparison::Different);
    }

    #[test]
    fn lock_shield_classification_and_diagnostic_line_stay_within_contract() {
        assert_eq!(classify_lock_shield(false, 0, 0), LockShieldState::Clear);
        assert_eq!(lock_shield_diagnostic_line(LockShieldState::Clear), None);

        assert_eq!(
            classify_lock_shield(true, 1, 1),
            LockShieldState::ScreenLocked
        );
        assert_eq!(
            classify_lock_shield(true, 0, 0),
            LockShieldState::ScreenLocked
        );
        let locked_line = lock_shield_diagnostic_line(LockShieldState::ScreenLocked).unwrap();
        assert!(locked_line.len() <= 160);
        assert!(locked_line.bytes().all(|b| (0x20..0x7f).contains(&b)));
        assert!(!crate::uc::uuid_shaped(&locked_line));

        for (shield, lock_ui) in [(1, 0), (0, 1), (1, 1), (u64::MAX, u64::MAX)] {
            let state = classify_lock_shield(false, shield, lock_ui);
            assert_eq!(
                state,
                LockShieldState::StuckShield {
                    shield_showing: shield,
                    lock_ui_showing: lock_ui,
                }
            );
            let line = lock_shield_diagnostic_line(state).unwrap();
            assert!(
                line.len() <= 160,
                "line too long ({} chars): {line}",
                line.len()
            );
            assert!(line.bytes().all(|b| (0x20..0x7f).contains(&b)));
            assert!(!crate::uc::uuid_shaped(&line));
            assert!(line.contains("lock shield stuck"));
        }

        // Transient lock starting mid-sample (even with zero flags) reports ScreenLocked.
        let locking_mid = LockShieldSample {
            locked_before: false,
            shield_showing: 0,
            lock_ui_showing: 0,
            locked_after: true,
        };
        assert_eq!(locking_mid.classify(), LockShieldState::ScreenLocked);

        // Normal unlock clearing flags on a follow-up sample reports Clear, not StuckShield.
        let stuck_sample = LockShieldSample {
            locked_before: false,
            shield_showing: 1,
            lock_ui_showing: 1,
            locked_after: false,
        };
        let clear_sample = LockShieldSample {
            locked_before: false,
            shield_showing: 0,
            lock_ui_showing: 0,
            locked_after: false,
        };
        assert_eq!(
            confirm_lock_shield(&[stuck_sample, clear_sample]),
            LockShieldState::Clear
        );
        // Normal lock finishing on a follow-up sample reports ScreenLocked, not StuckShield.
        assert_eq!(
            confirm_lock_shield(&[stuck_sample, locking_mid]),
            LockShieldState::ScreenLocked
        );
        // Sustained unlocked+nonzero samples report StuckShield.
        assert_eq!(
            confirm_lock_shield(&[stuck_sample, stuck_sample, stuck_sample]),
            LockShieldState::StuckShield {
                shield_showing: 1,
                lock_ui_showing: 1,
            }
        );

        // Diagnostic line inserts right after inventory line (index 1).
        let mut lines = vec!["displays: user 1".to_string(), "uc: peer#1".to_string()];
        insert_lock_shield_line(
            &mut lines,
            LockShieldState::StuckShield {
                shield_showing: 1,
                lock_ui_showing: 1,
            },
        );
        assert_eq!(lines[0], "displays: user 1");
        assert!(lines[1].starts_with("ax: macOS lock shield stuck"));
        assert_eq!(lines[2], "uc: peer#1");
    }
}
