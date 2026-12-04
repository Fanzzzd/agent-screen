//! When Agent Screen checks for an update, tells the user about it and
//! installs it by itself (ADR 0012).
//!
//! The rules, one test each below:
//! 1. Sparkle checks at launch and every `CHECK_EVERY_SECS`.
//! 2. The ready card shows once per version, across restarts.
//! 3. A display an agent uses blocks the install, a Phone Display too; so
//!    does one the user made, and one the Viewer shows.
//! 4. A Review Display blocks it as well: restarting would close or hand
//!    back its windows mid-work. The card and the menu ask the user
//!    instead. A spare blocks nothing.
//! 5. The install runs after two idle checks in a row, so a display being
//!    made isn't cut off.
//! 6. Restart to Update warns only while an agent uses a display.

/// How often Sparkle checks the feed while the app runs: every 4 hours.
/// A release then reaches a user who keeps the app running within half a
/// working day, where the daily check took up to a day, and the feed is
/// one small file on GitHub's CDN six times a day. Sparkle allows no
/// interval under an hour.
pub const CHECK_EVERY_SECS: u64 = 4 * 60 * 60;
// Rule 1: Sparkle's minimum.
const _: () = assert!(CHECK_EVERY_SECS >= 3_600);

/// One Agent Display or Phone Display, as the install gate sees it.
/// Spares aren't Agent Displays and never get here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayUse {
    /// An Agent Session uses it: live, Takeover or not.
    pub agent: bool,
    /// The user made it from Peek: it is theirs until they close it.
    pub user_made: bool,
    /// The Viewer shows it now.
    pub viewed: bool,
    /// It waits for review: restarting would close its windows or hand
    /// them back onto the user's screen.
    pub review: bool,
}

impl DisplayUse {
    /// Restarting would end it under someone (rules 3 and 4).
    pub fn in_use(&self) -> bool {
        self.agent || self.user_made || self.viewed || self.review
    }
}

/// Displays restarting would end under someone.
pub fn in_use(displays: &[DisplayUse]) -> usize {
    displays.iter().filter(|d| d.in_use()).count()
}

/// Displays an agent uses: what Restart to Update warns about (rule 6).
pub fn agents_using(displays: &[DisplayUse]) -> usize {
    displays.iter().filter(|d| d.agent).count()
}

/// The install by itself: a downloaded update installs once no display
/// has been in use for two checks in a row (rule 5).
#[derive(Clone, Copy, Debug, Default)]
pub struct Gate {
    idle: u32,
}

impl Gate {
    /// One check, with `in_use` displays in use now. True: install.
    pub fn check(&mut self, in_use: usize) -> bool {
        self.idle = if in_use == 0 { self.idle + 1 } else { 0 };
        self.idle >= 2
    }
}

/// The ready card: which version it shows, and the last version it told
/// the user about, kept across restarts (rule 2).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Notice {
    told: Option<String>,
    showing: Option<String>,
    /// Restart to Update was pressed while agents use displays: the card
    /// says so and asks again.
    warned: bool,
}

impl Notice {
    /// `told`: the version saved last time.
    pub fn new(told: Option<String>) -> Self {
        Self {
            told,
            ..Self::default()
        }
    }

    /// `version` is downloaded and waits. True when the card shows it now,
    /// the first time for this version; the caller saves `told`.
    pub fn ready(&mut self, version: &str) -> bool {
        if self.told.as_deref() == Some(version) {
            return false;
        }
        self.show(version);
        true
    }

    /// Show `version` even if told before: a preview.
    pub fn show(&mut self, version: &str) {
        self.told = Some(version.to_string());
        self.showing = Some(version.to_string());
        self.warned = false;
    }

    /// Later: the card goes. The menu still offers the update.
    pub fn dismiss(&mut self) {
        self.showing = None;
        self.warned = false;
    }

    /// Restart to Update on the card, with `agents` displays an agent
    /// uses. True: install now. With agents, the first press warns and the
    /// second installs (rule 6).
    pub fn restart(&mut self, agents: usize) -> bool {
        if agents == 0 || self.warned {
            self.showing = None;
            self.warned = false;
            return true;
        }
        self.warned = true;
        false
    }

    /// Restart to Update from the menu: the card warns while agents use
    /// displays, and the update installs at once otherwise. True: install.
    pub fn restart_from_menu(&mut self, version: &str, agents: usize) -> bool {
        if agents == 0 {
            self.showing = None;
            self.warned = false;
            return true;
        }
        self.show(version);
        self.warned = true;
        false
    }

    /// No update waits any more: the card goes.
    pub fn clear(&mut self) {
        self.showing = None;
        self.warned = false;
    }

    pub fn showing(&self) -> Option<&str> {
        self.showing.as_deref()
    }

    pub fn told(&self) -> Option<&str> {
        self.told.as_deref()
    }

    pub fn warned(&self) -> bool {
        self.warned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGENT: DisplayUse = DisplayUse {
        agent: true,
        user_made: false,
        viewed: false,
        review: false,
    };
    const REVIEW: DisplayUse = DisplayUse {
        agent: false,
        user_made: false,
        viewed: false,
        review: true,
    };
    const IDLE: DisplayUse = DisplayUse {
        agent: false,
        user_made: false,
        viewed: false,
        review: false,
    };

    #[test]
    fn the_card_shows_once_per_version() {
        let mut notice = Notice::new(None);
        assert!(notice.ready("0.1.50"));
        assert_eq!(notice.showing(), Some("0.1.50"));
        notice.dismiss();
        assert_eq!(notice.showing(), None);
        assert!(!notice.ready("0.1.50"), "Later keeps it told");
        assert!(notice.ready("0.1.51"), "a newer version shows again");
        // After a restart, the saved version is told.
        let mut again = Notice::new(notice.told().map(str::to_string));
        assert!(!again.ready("0.1.51"));
    }

    #[test]
    fn agents_users_and_the_viewer_block() {
        assert!(AGENT.in_use());
        let made = DisplayUse {
            user_made: true,
            ..IDLE
        };
        assert!(made.in_use());
        let viewed = DisplayUse {
            viewed: true,
            ..IDLE
        };
        assert!(viewed.in_use());
        assert_eq!(in_use(&[AGENT, made, viewed]), 3);
    }

    #[test]
    fn review_displays_block_and_spares_do_not() {
        assert!(REVIEW.in_use(), "its windows would close mid-work");
        assert_eq!(in_use(&[REVIEW, IDLE]), 1);
        // Spares never reach the gate: none means nothing blocks.
        assert_eq!(in_use(&[]), 0);
        // Restart to Update still warns only about agents.
        assert_eq!(agents_using(&[REVIEW]), 0);
    }

    #[test]
    fn installs_after_two_idle_checks() {
        let mut gate = Gate::default();
        assert!(!gate.check(0));
        assert!(!gate.check(1), "a display in use starts over");
        assert!(!gate.check(0));
        assert!(gate.check(0));
    }

    #[test]
    fn restart_warns_only_while_agents_use_displays() {
        let mut notice = Notice::new(None);
        notice.ready("1.0");
        assert!(notice.restart(0), "no agent: installs at once");

        let mut notice = Notice::new(None);
        notice.ready("1.0");
        assert!(!notice.restart(2), "first press warns");
        assert!(notice.warned());
        assert_eq!(notice.showing(), Some("1.0"));
        assert!(notice.restart(2), "second press installs");
        assert_eq!(notice.showing(), None);

        // Later resets the warning.
        let mut notice = Notice::new(None);
        notice.ready("1.0");
        notice.restart(1);
        notice.dismiss();
        assert!(!notice.warned());

        // The menu shows the card warning, or installs at once.
        let mut notice = Notice::new(Some("1.0".into()));
        assert!(!notice.restart_from_menu("1.0", 1));
        assert_eq!(notice.showing(), Some("1.0"));
        assert!(notice.warned());
        assert!(notice.restart(1));
        let mut notice = Notice::new(Some("1.0".into()));
        assert!(notice.restart_from_menu("1.0", 0));
        assert_eq!(agents_using(&[AGENT, REVIEW]), 1);
    }
}
