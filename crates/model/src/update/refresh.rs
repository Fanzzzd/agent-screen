//! Moving a staged update on to the newest version (rules 9 to 11).

use core::time::Duration;

use super::{CHECK_EVERY_SECS, Version};

/// How old the last read of the feed may be when a staged update installs.
pub const PEEK_FRESH_SECS: u64 = 5 * 60;

/// How many checks may follow a dropped update: one resumes its installer
/// and cancels it, and the rest wait for that process to exit.
pub const DISARM_CHECKS: u8 = 6;

/// How long a quit waits for a cancelled installer to exit by itself.
pub const QUIT_WAIT: Duration = Duration::from_secs(3);
/// How long it then waits for the installer's process to be ended.
pub const QUIT_END_WAIT: Duration = Duration::from_millis(500);

/// What a quit does next while a cancelled installer may still run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quit {
    Wait,
    /// End the installer's process: it didn't take the cancellation.
    EndInstaller,
    /// The installer is gone.
    Go,
    /// Don't quit: the installer would install what was cancelled.
    Stay,
}

impl Quit {
    /// The step after `waited`, with the installer's process still
    /// `running`, and `ended` once the quit tried to end it.
    pub fn next(waited: Duration, running: bool, ended: bool) -> Self {
        if !running {
            Self::Go
        } else if waited < QUIT_WAIT {
            Self::Wait
        } else if !ended {
            Self::EndInstaller
        } else if waited < QUIT_WAIT + QUIT_END_WAIT {
            Self::Wait
        } else {
            Self::Stay
        }
    }
}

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
    /// Whether they agreed to end the `agents` displays agents use now.
    fn accepts(self, agents: usize) -> bool {
        match self {
            Self::Watch => agents == 0,
            Self::User { agents: accepted } => agents <= accepted,
        }
    }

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
    /// The staged installer is being cancelled. `checks` have followed. It
    /// lasts until the installer's process is gone, so nothing installs
    /// what was cancelled.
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

    /// Sparkle read the feed, with the installer's process still `running`
    /// or not: Sparkle takes one that doesn't answer for gone.
    pub fn feed_loaded(&mut self, running: bool) {
        if let Phase::Disarming { by, .. } = self.phase
            && !running
        {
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

    /// A Sparkle check finished, whatever it came to, with the installer's
    /// process still `running` or not. One that outlasts the checks stays
    /// cancelled: the next scheduled check, or the quit, tries again.
    pub fn cycle_done(&mut self, running: bool) -> Next {
        match self.phase {
            Phase::Disarming { by, checks } if checks < DISARM_CHECKS => {
                self.phase = Phase::Disarming {
                    by,
                    checks: checks + 1,
                };
                by.check()
            }
            Phase::Disarming { checks, .. } if running => {
                self.phase = Phase::Disarming {
                    by: By::Watch,
                    checks,
                };
                Next::Nothing
            }
            _ => {
                self.phase = Phase::Idle;
                Next::Nothing
            }
        }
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

    /// The staged update installs now for `by`. False when it doesn't: it
    /// would end more of the `agents` displays agents use now than they
    /// agreed to.
    pub fn install(&mut self, by: By, agents: usize) -> bool {
        if !by.accepts(agents) {
            self.phase = Phase::Idle;
            return false;
        }
        self.phase = Phase::Installing { by };
        true
    }

    /// Whether an install that would end `agents` displays an agent uses
    /// asks the user first: not for those they already agreed to.
    pub fn warns(&self, agents: usize) -> bool {
        !self.asked_by().unwrap_or(By::Watch).accepts(agents)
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
        refresh.feed_loaded(false);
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
            assert_eq!(
                refresh.cycle_done(false),
                check,
                "it let go of the installer"
            );
            assert_eq!(refresh.found(true), Found::Cancel, "the installer resumed");
            assert_eq!(refresh.cycle_done(false), check);
            refresh.feed_loaded(false);
            assert!(!refresh.disarming(), "only a gone installer reads the feed");
            assert_eq!(refresh.phase(), Phase::Fetching { by });
            assert_eq!(refresh.found(true), found, "the newer version");
            assert_eq!(refresh.cycle_done(false), Next::Nothing);
            assert_eq!(refresh.phase(), Phase::Idle);
        }
    }

    #[test]
    fn an_installer_that_never_exits_stays_cancelled() {
        let mut refresh = superseding(USER);
        for check in 0..DISARM_CHECKS {
            assert!(refresh.hides_errors(), "{check}");
            assert_eq!(refresh.cycle_done(true), Next::CheckVisibly, "{check}");
        }
        assert!(!refresh.hides_errors(), "the last one tells the user");
        assert_eq!(refresh.cycle_done(true), Next::Nothing, "it stops checking");
        assert!(refresh.disarming(), "but nothing installs what it holds");
        assert!(!refresh.user_waits(), "nobody waits for it any more");
        // Sparkle's next scheduled check resumes the installer.
        assert_eq!(refresh.found(true), Found::Cancel);
        assert_eq!(refresh.cycle_done(true), Next::Nothing);
        assert!(refresh.disarming());
        assert_eq!(refresh.found(true), Found::Cancel);
        assert_eq!(refresh.cycle_done(false), Next::Nothing);
        assert_eq!(refresh.phase(), Phase::Idle, "gone at last");
    }

    #[test]
    fn a_feed_read_past_a_running_installer_fetches_nothing() {
        let mut refresh = superseding(USER);
        refresh.feed_loaded(true);
        assert!(refresh.disarming());
        assert_eq!(refresh.found(true), Found::Cancel);
        refresh.feed_loaded(false);
        assert_eq!(refresh.phase(), Phase::Fetching { by: USER });
    }

    #[test]
    fn a_quit_goes_only_once_the_installer_is_gone() {
        let zero = Duration::ZERO;
        assert_eq!(Quit::next(zero, false, false), Quit::Go);
        assert_eq!(Quit::next(zero, true, false), Quit::Wait);
        assert_eq!(
            Quit::next(Duration::from_millis(2_999), true, false),
            Quit::Wait
        );
        // An unresponsive one is ended, and the quit waits to see it gone.
        assert_eq!(Quit::next(QUIT_WAIT, true, false), Quit::EndInstaller);
        assert_eq!(Quit::next(QUIT_WAIT, true, true), Quit::Wait);
        assert_eq!(Quit::next(QUIT_WAIT, false, true), Quit::Go);
        // One that can't be ended would install once the app is gone.
        let late = QUIT_WAIT + QUIT_END_WAIT;
        assert_eq!(Quit::next(late, true, true), Quit::Stay);
        assert_eq!(Quit::next(late, true, false), Quit::EndInstaller);
        assert_eq!(Quit::next(late, false, true), Quit::Go);
    }

    #[test]
    fn a_version_the_channel_refuses_is_cancelled_in_any_phase() {
        let mut refresh = Refresh::default();
        assert_eq!(refresh.found(true), Found::Show);
        assert_eq!(refresh.found(false), Found::Cancel);
        assert!(refresh.disarming(), "until the installer is gone");
        assert_eq!(refresh.cycle_done(false), Next::CheckSilently);

        let mut refresh = superseding(USER);
        refresh.feed_loaded(false);
        assert_eq!(refresh.found(false), Found::Cancel);
        assert!(refresh.disarming());
    }

    #[test]
    fn only_a_waiting_user_skips_sparkles_checking_window() {
        assert!(!Refresh::default().user_waits());
        assert!(!superseding(By::Watch).user_waits());
        let mut refresh = superseding(USER);
        assert!(refresh.user_waits());
        refresh.feed_loaded(false);
        assert!(refresh.user_waits());
        refresh.cycle_done(false);
        assert!(!refresh.user_waits());
    }

    #[test]
    fn an_install_warns_only_of_agents_the_user_has_not_accepted() {
        let mut refresh = Refresh::default();
        assert!(refresh.warns(1), "nobody was asked");
        assert!(!refresh.warns(0));
        assert!(refresh.install(By::User { agents: 2 }, 2));
        assert!(!refresh.warns(2));
        assert!(refresh.warns(3), "one more since");
        refresh.reset();
        assert!(refresh.warns(1), "an answer holds for one install");
        assert!(refresh.install(By::Watch, 0));
        assert!(refresh.warns(1));

        // The answer carries over to the newer version.
        let mut refresh = superseding(By::User { agents: 2 });
        refresh.feed_loaded(false);
        assert!(!refresh.warns(2));
        assert!(refresh.warns(3));
    }

    #[test]
    fn an_install_waits_when_agents_opened_displays_since_the_answer() {
        for (by, agents, installs) in [
            (By::Watch, 0, true),
            (By::Watch, 1, false),
            (By::User { agents: 0 }, 1, false),
            (By::User { agents: 1 }, 0, true),
            (By::User { agents: 1 }, 1, true),
            (By::User { agents: 1 }, 2, false),
        ] {
            let mut refresh = Refresh::default();
            assert_eq!(refresh.install(by, agents), installs, "{by:?}, {agents}");
            let phase = if installs {
                Phase::Installing { by }
            } else {
                Phase::Idle
            };
            assert_eq!(refresh.phase(), phase);
        }
    }
}
