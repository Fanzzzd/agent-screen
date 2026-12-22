//! Moving a staged update on to the newest version (rules 9 to 11).

use super::{CHECK_EVERY_SECS, Version};

/// How old the last read of the feed may be when a staged update installs.
pub const PEEK_FRESH_SECS: u64 = 5 * 60;

/// How many checks may follow a dropped update: one resumes its installer
/// and cancels it, and the rest wait for that process to exit.
pub const DISARM_CHECKS: u8 = 6;

/// Who asked for the update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    /// The install watch.
    Watch,
    /// Restart to Update, with the user told that `agents` displays an
    /// agent uses end.
    User { agents: usize },
}

impl By {
    /// How Sparkle checks for them: the user sees its progress.
    pub fn check(self) -> Next {
        match self {
            Self::Watch => Next::CheckSilently,
            Self::User { .. } => Next::CheckVisibly,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    /// The staged installer is being cancelled. `checks` have followed.
    Disarming { by: By, checks: u8 },
    /// The installer is gone, and Sparkle gets the newest version.
    Fetching { by: By },
    /// Sparkle was told to install and restart.
    Installing { by: By },
}

impl Phase {
    /// The name the control socket uses.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Disarming { .. } => "disarming",
            Self::Fetching { .. } => "fetching",
            Self::Installing { .. } => "installing",
        }
    }
}

/// What a read of the feed says about the staged update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Peeked {
    Keep,
    /// Cancel it and fetch this one.
    Supersede(Version),
}

/// The answer to an update Sparkle found or has ready.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// Leave it to Sparkle's window.
    Show,
    Cancel,
    Install,
}

/// What follows a finished Sparkle check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Nothing,
    CheckSilently,
    CheckVisibly,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Refresh {
    /// When the feed was last read, in seconds since 1970, so a Mac's sleep
    /// counts.
    last_peek: Option<u64>,
    /// The version that last superseded a staged one.
    tried: Option<Version>,
    phase: Phase,
}

impl Refresh {
    /// Whether to read the feed for a staged update now: every
    /// `CHECK_EVERY_SECS`, and once more before it installs.
    pub fn due(&self, now: u64, installing: bool) -> bool {
        let every = if installing {
            PEEK_FRESH_SECS
        } else {
            CHECK_EVERY_SECS
        };
        // None too when the clock was set back.
        self.last_peek
            .and_then(|last| now.checked_sub(last))
            .is_none_or(|age| age >= every)
    }

    /// The feed was read while `pending` is staged: `offer` is its newest
    /// version, None when it couldn't be read. Each version supersedes
    /// once, so a feed that goes back and forth can't cancel forever.
    pub fn peeked(&mut self, now: u64, pending: &str, offer: Option<Version>, by: By) -> Peeked {
        self.last_peek = Some(now);
        match (Version::parse(pending), offer) {
            (Some(pending), Some(offer))
                if self.phase == Phase::Idle && offer > pending && Some(offer) > self.tried =>
            {
                self.tried = Some(offer);
                self.phase = Phase::Disarming { by, checks: 0 };
                Peeked::Supersede(offer)
            }
            _ => Peeked::Keep,
        }
    }

    /// The user picked another channel, whose feed nobody read yet.
    pub fn changed_channel(&mut self) {
        self.last_peek = None;
        self.tried = None;
    }

    /// Cancel what Sparkle staged, with nothing newer in mind.
    pub fn disarm(&mut self) {
        self.phase = Phase::Disarming {
            by: By::Watch,
            checks: 0,
        };
    }

    pub fn disarming(&self) -> bool {
        matches!(self.phase, Phase::Disarming { .. })
    }

    /// Sparkle read the feed, which it does only with no staged installer
    /// running.
    pub fn feed_loaded(&mut self) {
        if let Phase::Disarming { by, .. } = self.phase {
            self.phase = Phase::Fetching { by };
        }
    }

    /// Sparkle found an update or has one ready, which the channel allows
    /// or not.
    pub fn found(&mut self, allowed: bool) -> Found {
        match self.phase {
            Phase::Disarming { .. } => Found::Cancel,
            _ if !allowed => {
                self.disarm();
                Found::Cancel
            }
            Phase::Fetching {
                by: By::User { .. },
            } => Found::Install,
            _ => Found::Show,
        }
    }

    /// A Sparkle check finished, whatever it came to.
    pub fn cycle_done(&mut self) -> Next {
        if let Phase::Disarming { by, checks } = self.phase
            && checks < DISARM_CHECKS
        {
            self.phase = Phase::Disarming {
                by,
                checks: checks + 1,
            };
            return by.check();
        }
        self.phase = Phase::Idle;
        Next::Nothing
    }

    /// Whether an error only means that the cancelled installer hasn't
    /// exited yet, and another check follows.
    pub fn hides_errors(&self) -> bool {
        matches!(self.phase, Phase::Disarming { checks, .. } if checks < DISARM_CHECKS)
    }

    /// Whether the user pressed Restart to Update and waits for the newer
    /// version.
    pub fn user_waits(&self) -> bool {
        matches!(self.asked_by(), Some(By::User { .. }))
            && !matches!(self.phase, Phase::Installing { .. })
    }

    /// The staged update installs now.
    pub fn installing(&mut self, by: By) {
        self.phase = Phase::Installing { by };
    }

    /// Whether an install that would end `agents` displays an agent uses
    /// asks the user first: not for those they already agreed to.
    pub fn warns(&self, agents: usize) -> bool {
        let accepted = match self.asked_by() {
            Some(By::User { agents }) => agents,
            _ => 0,
        };
        agents > accepted
    }

    /// Nothing is under way: an update is staged, or none is.
    pub fn reset(&mut self) {
        self.phase = Phase::Idle;
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// The version that last superseded a staged one.
    pub fn target(&self) -> Option<&Version> {
        self.tried.as_ref()
    }

    fn asked_by(&self) -> Option<By> {
        match self.phase {
            Phase::Idle => None,
            Phase::Disarming { by, .. } | Phase::Fetching { by } | Phase::Installing { by } => {
                Some(by)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::CHECK_EVERY_SECS;

    const NOW: u64 = 1_800_000_000;
    const USER: By = By::User { agents: 1 };

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    /// A refresh that found 0.0.3 while 0.0.2 was staged.
    fn superseding(by: By) -> Refresh {
        let mut refresh = Refresh::default();
        let peeked = refresh.peeked(NOW, "0.0.2", Some(v("0.0.3")), by);
        assert_eq!(peeked, Peeked::Supersede(v("0.0.3")));
        refresh
    }

    #[test]
    fn a_waiting_update_reads_the_feed_as_often_as_sparkle_does() {
        let mut refresh = Refresh::default();
        assert!(refresh.due(NOW, false), "never read");
        refresh.peeked(NOW, "0.0.2", None, By::Watch);
        assert!(!refresh.due(NOW + CHECK_EVERY_SECS - 1, false));
        assert!(refresh.due(NOW + CHECK_EVERY_SECS, false));
    }

    #[test]
    fn an_install_wants_a_feed_read_in_the_last_five_minutes() {
        let mut refresh = Refresh::default();
        refresh.peeked(NOW, "0.0.2", None, By::Watch);
        assert!(!refresh.due(NOW + PEEK_FRESH_SECS - 1, true));
        assert!(refresh.due(NOW + PEEK_FRESH_SECS, true));
    }

    #[test]
    fn a_clock_set_back_reads_the_feed_again() {
        let mut refresh = Refresh::default();
        refresh.peeked(NOW, "0.0.2", None, By::Watch);
        assert!(refresh.due(NOW - 1, false));
        assert!(refresh.due(NOW - 1, true));
    }

    #[test]
    fn only_a_newer_version_supersedes() {
        for (pending, offer) in [
            ("0.0.2", None),
            ("0.0.2", Some("0.0.2")),
            ("0.0.2", Some("0.0.1")),
            ("0.0.2-nightly.20261222.2", Some("0.0.2.nightly.20261222.2")),
            ("0.0.2-nightly.20261222.2", Some("0.0.2.nightly.20261222.1")),
            ("dev", Some("0.0.3")),
        ] {
            let mut refresh = Refresh::default();
            assert_eq!(
                refresh.peeked(NOW, pending, offer.map(v), By::Watch),
                Peeked::Keep,
                "{pending} -> {offer:?}"
            );
            assert_eq!(refresh.phase(), Phase::Idle);
        }
    }

    #[test]
    fn a_target_is_tried_once() {
        let mut refresh = superseding(By::Watch);
        refresh.feed_loaded();
        refresh.reset();
        // The feed handed out 0.0.2 again after it had offered 0.0.3.
        let again = refresh.peeked(NOW, "0.0.2", Some(v("0.0.3")), USER);
        assert_eq!(again, Peeked::Keep);
        let newer = refresh.peeked(NOW, "0.0.2", Some(v("0.0.4")), USER);
        assert_eq!(newer, Peeked::Supersede(v("0.0.4")));
        assert_eq!(refresh.target(), Some(&v("0.0.4")));
    }

    #[test]
    fn another_channel_starts_over() {
        let mut refresh = superseding(By::Watch);
        refresh.reset();
        refresh.changed_channel();
        assert!(refresh.due(NOW, true));
        assert_eq!(refresh.target(), None);
        let again = refresh.peeked(NOW, "0.0.2", Some(v("0.0.3")), By::Watch);
        assert_eq!(again, Peeked::Supersede(v("0.0.3")));
    }

    #[test]
    fn the_staged_installer_is_cancelled_before_the_newer_one_is_fetched() {
        for (by, check, found) in [
            (By::Watch, Next::CheckSilently, Found::Show),
            (USER, Next::CheckVisibly, Found::Install),
        ] {
            let mut refresh = superseding(by);
            assert!(refresh.disarming());
            assert_eq!(refresh.cycle_done(), check, "it let go of the installer");
            assert_eq!(refresh.found(true), Found::Cancel, "the installer resumed");
            assert_eq!(refresh.cycle_done(), check);
            refresh.feed_loaded();
            assert!(!refresh.disarming(), "only a gone installer reads the feed");
            assert_eq!(refresh.phase(), Phase::Fetching { by });
            assert_eq!(refresh.found(true), found, "the newer version");
            assert_eq!(refresh.cycle_done(), Next::Nothing);
            assert_eq!(refresh.phase(), Phase::Idle);
        }
    }

    #[test]
    fn an_installer_that_never_exits_is_given_up() {
        let mut refresh = superseding(USER);
        for check in 0..DISARM_CHECKS {
            assert!(refresh.hides_errors(), "{check}");
            assert_eq!(refresh.cycle_done(), Next::CheckVisibly, "{check}");
        }
        assert!(!refresh.hides_errors(), "the last one tells the user");
        assert_eq!(refresh.cycle_done(), Next::Nothing);
        assert_eq!(refresh.phase(), Phase::Idle);
        assert!(!refresh.hides_errors());
    }

    #[test]
    fn a_version_the_channel_refuses_is_cancelled_in_any_phase() {
        let mut refresh = Refresh::default();
        assert_eq!(refresh.found(true), Found::Show);
        assert_eq!(refresh.found(false), Found::Cancel);
        assert!(refresh.disarming(), "until the installer is gone");
        assert_eq!(refresh.cycle_done(), Next::CheckSilently);

        let mut refresh = superseding(USER);
        refresh.feed_loaded();
        assert_eq!(refresh.found(false), Found::Cancel);
        assert!(refresh.disarming());
    }

    #[test]
    fn only_a_waiting_user_skips_sparkles_checking_window() {
        assert!(!Refresh::default().user_waits());
        assert!(!superseding(By::Watch).user_waits());
        let mut refresh = superseding(USER);
        assert!(refresh.user_waits());
        refresh.feed_loaded();
        assert!(refresh.user_waits());
        refresh.cycle_done();
        assert!(!refresh.user_waits());
    }

    #[test]
    fn an_install_warns_only_of_agents_the_user_has_not_accepted() {
        let mut refresh = Refresh::default();
        assert!(refresh.warns(1), "nobody was asked");
        assert!(!refresh.warns(0));
        refresh.installing(By::User { agents: 2 });
        assert!(!refresh.warns(2));
        assert!(refresh.warns(3), "one more since");
        refresh.reset();
        assert!(refresh.warns(1), "an answer holds for one install");
        refresh.installing(By::Watch);
        assert!(refresh.warns(1));

        // The answer carries over to the newer version.
        let mut refresh = superseding(By::User { agents: 2 });
        refresh.feed_loaded();
        assert!(!refresh.warns(2));
        assert!(refresh.warns(3));
    }
}
