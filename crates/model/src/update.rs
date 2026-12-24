//! When Agent Screen checks for an update, tells the user about it and
//! installs it by itself (ADR 0012).
//!
//! The rules, one test each below:
//! 1. Sparkle checks at launch and every `CHECK_EVERY_SECS`.
//! 2. The ready card shows once per version, across restarts.
//! 3. A display an agent uses blocks the install, a Phone Display too; so
//!    does one the user made, and one the Viewer shows.
//! 4. A Review Display blocks it as well: its windows are mid-work. The
//!    card and the menu ask the user instead. A spare blocks nothing.
//! 5. The install runs after two idle checks in a row, so a display being
//!    made isn't cut off.
//! 6. Agent Displays outlive the restart. Restart to Update warns only
//!    while an agent uses what doesn't: a phone or the user's own screen.
//! 7. The user picks a channel: Stable, the default, reads the latest
//!    release's feed, and Nightly the rolling `nightly` pre-release's.
//!    A value this version doesn't know reads as Stable.
//! 8. A nightly build of the next patch ranks above the current release
//!    and below that patch's release, and later nightlies rank above
//!    earlier ones, as Sparkle compares them.
//! 9. A downloaded update that waits is replaced once the channel offers a
//!    newer one this Mac can run: the feed is read every
//!    `CHECK_EVERY_SECS`, and again before an install when the last read is
//!    older than `PEEK_FRESH_SECS`. A feed that can't be read changes
//!    nothing, and a version replaces a waiting one only once.
//! 10. The waiting update's installer is cancelled before the newer one is
//!     fetched, and leaving Nightly cancels a nightly the same way. After
//!     Restart to Update the newer one installs without another question.
//!     It counts as cancelled only once its process is gone: a quit waits
//!     `QUIT_WAIT` for that, then ends the process, and doesn't go ahead
//!     while it runs or may run, or may yet start for a download the
//!     channel refuses. From its start a quit lets no update begin
//!     to move on, so that nothing calls it off once displays are dismissed.
//! 11. The displays the user agreed to end don't warn a second time. Any
//!     other does, also when an agent opens it while the feed is read, or
//!     in place of one that closed.
//! 12. An update the user asked for shows on the Update card from the check
//!     to the restart. Only the user closes the card; a download goes on
//!     without it, and the ready card or a failure shows again. An update
//!     that comes by itself shows only once it is ready.

#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeSet;

mod feed;
mod fetch;
mod follow;
mod refresh;

pub use feed::{Build, Version, newest_offer};
pub use fetch::Fetch;
pub use follow::{Follow, Stage};
pub use refresh::{
    By, DISARM_CHECKS, Found, Next, PEEK_FRESH_SECS, Peeked, Phase, QUIT_END_WAIT, QUIT_WAIT, Quit,
    Refresh,
};

/// How often Sparkle checks the feed while the app runs: every 4 hours.
/// A release then reaches a user who keeps the app running within half a
/// working day, where the daily check took up to a day, and the feed is
/// one small file on GitHub's CDN six times a day. Sparkle allows no
/// interval under an hour.
pub const CHECK_EVERY_SECS: u64 = 4 * 60 * 60;
// Rule 1: Sparkle's minimum.
const _: () = assert!(CHECK_EVERY_SECS >= 3_600);

/// The GitHub repository releases and their feeds come from.
pub const REPO: &str = "Fanzzzd/agent-screen";

/// The tag of the rolling pre-release Nightly builds go up as.
pub const NIGHTLY_TAG: &str = "nightly";

/// Which feed Sparkle reads (rule 7). Kept per instance in the
/// `update-channel` record of the store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Channel {
    /// Releases: the latest GitHub release's `appcast.xml`.
    #[default]
    Stable,
    /// Builds of `main` before the next release: the `nightly`
    /// pre-release's `appcast.xml`, which also names the latest release.
    Nightly,
}

impl Channel {
    pub const ALL: [Self; 2] = [Self::Stable, Self::Nightly];

    /// The name the setting's file and the control socket use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Nightly => "nightly",
        }
    }

    /// A channel from `as_str`'s names. None for anything else, such as a
    /// value a later version writes; the caller reads that as Stable.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "stable" => Some(Self::Stable),
            "nightly" => Some(Self::Nightly),
            _ => None,
        }
    }

    /// The feed Sparkle reads on this channel, for `repo` ("owner/name").
    pub fn feed_url(self, repo: &str) -> String {
        match self {
            Self::Stable => {
                format!("https://github.com/{repo}/releases/latest/download/appcast.xml")
            }
            Self::Nightly => {
                format!("https://github.com/{repo}/releases/download/{NIGHTLY_TAG}/appcast.xml")
            }
        }
    }

    /// The `sparkle:channel` names Sparkle offers it on top of the items
    /// that name none, which every channel gets.
    pub fn sparkle_channels(self) -> &'static [&'static str] {
        match self {
            Self::Stable => &[],
            Self::Nightly => &[NIGHTLY_TAG],
        }
    }
}

/// The page that says what changed in `version`.
pub fn release_url(version: &str) -> String {
    let tag = if is_nightly_version(version) {
        NIGHTLY_TAG.to_string()
    } else {
        format!("v{version}")
    };
    format!("https://github.com/{REPO}/releases/tag/{tag}")
}

/// The version of a Nightly build (rule 8): the next patch of the crate's
/// `X.Y.Z`, the UTC date and the workflow's run number, as
/// `X.Y.(Z+1)-nightly.YYYYMMDD.N`. Users see it; Sparkle reads
/// `sparkle_version` of it. `.github/scripts/nightly-version.sh` computes
/// the same in the workflow.
pub fn nightly_version(
    current_cargo_version: &str,
    date_yyyymmdd: &str,
    run_number: u64,
) -> Result<String, String> {
    let (major, minor, patch) = feed::parse_base(current_cargo_version.trim())
        .ok_or_else(|| format!("{current_cargo_version:?} is not X.Y.Z"))?;
    let date = feed::parse_date(date_yyyymmdd.trim())
        .ok_or_else(|| format!("{date_yyyymmdd:?} is not a YYYYMMDD date"))?;
    if run_number == 0 {
        return Err("the run number starts at 1".into());
    }
    let version = Version {
        base: (major, minor, patch + 1),
        build: Build::Nightly {
            date,
            run: run_number,
        },
    };
    Ok(version.to_string())
}

/// Whether `version` is a Nightly build's, in either form.
pub fn is_nightly_version(version: &str) -> bool {
    version.contains("-nightly.") || version.contains(".nightly.")
}

/// Whether `channel` may accept and install `version`. Stable never
/// installs a Nightly build, even one that finished downloading after the
/// user left Nightly.
pub fn channel_allows(channel: Channel, version: &str) -> bool {
    channel == Channel::Nightly || !is_nightly_version(version)
}

/// The version Sparkle compares: `CFBundleVersion` and the feed's
/// `sparkle:version`. Sparkle 2's `SUStandardVersionComparator` ignores
/// everything from a `-` on, so `0.1.50-nightly.20261204.1` ranks equal to
/// `0.1.50` and to every other nightly of it, and no nightly would ever
/// update to the next. With dots it ranks as rule 8 wants, as checked
/// against Sparkle 2.10.1 (`apps/macos/scripts/check-sparkle-order.sh`):
///
/// `0.1.49 < 0.1.50.nightly.20261204.1 < 0.1.50.nightly.20261204.2
///  < 0.1.50.nightly.20261205.1 < 0.1.50`
///
/// A release's version stays as it is.
pub fn sparkle_version(version: &str) -> String {
    version.replacen("-nightly.", ".nightly.", 1)
}

/// An Agent Session's hold on one display or phone, numbered as it began
/// and never again. macOS gives the display id of a closed display to a new
/// one, so an id doesn't say which display the user agreed to end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Agent {
    /// An Agent Display, which outlives an update's restart.
    Display(u64),
    /// The user's own screen.
    Screen(u64),
    Phone(u64),
}

/// What an update's restart ends under agents.
pub type Agents = BTreeSet<Agent>;

/// One Agent Display or Phone Display, as the install gate sees it.
/// Spares aren't Agent Displays and never get here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayUse {
    /// The Agent Session's hold on it while one uses it, Takeover or not.
    pub agent: Option<Agent>,
    /// The user made it from Peek: it is theirs until they close it.
    pub user_made: bool,
    /// The Viewer shows it now.
    pub viewed: bool,
    /// It waits for review.
    pub review: bool,
}

impl DisplayUse {
    /// Restarting would interrupt someone (rules 3 and 4).
    pub fn in_use(&self) -> bool {
        self.agent.is_some() || self.user_made || self.viewed || self.review
    }
}

/// Displays whose use restarting would interrupt.
pub fn in_use(displays: &[DisplayUse]) -> usize {
    displays.iter().filter(|d| d.in_use()).count()
}

/// What agents use and lose: Restart to Update warns about it (rule 6).
pub fn agents_lose(displays: &[DisplayUse]) -> Agents {
    let agents = displays.iter().filter_map(|d| d.agent);
    agents.filter(|a| !matches!(a, Agent::Display(_))).collect()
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

    /// No agent uses a display now: what the card warned of is over, so the
    /// next agent's display warns again.
    pub fn agents_left(&mut self) {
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
        agent: Some(Agent::Phone(1)),
        user_made: false,
        viewed: false,
        review: false,
    };
    const REVIEW: DisplayUse = DisplayUse {
        agent: None,
        user_made: false,
        viewed: false,
        review: true,
    };
    const IDLE: DisplayUse = DisplayUse {
        agent: None,
        user_made: false,
        viewed: false,
        review: false,
    };

    #[test]
    fn a_warning_ends_with_the_agents_it_named() {
        let mut notice = Notice::new(None);
        notice.show("0.2.0");
        assert!(!notice.restart(1), "it warns");
        notice.agents_left();
        assert_eq!(notice.showing(), Some("0.2.0"), "the card stays");
        assert!(!notice.restart(1), "another agent's display warns again");
        assert!(notice.restart(1), "and the second press installs");
    }

    #[test]
    fn each_version_has_its_release_page() {
        assert_eq!(
            release_url("0.1.62"),
            "https://github.com/Fanzzzd/agent-screen/releases/tag/v0.1.62"
        );
        assert_eq!(
            release_url("0.1.63-nightly.20261223.270"),
            "https://github.com/Fanzzzd/agent-screen/releases/tag/nightly"
        );
    }

    #[test]
    fn channels_name_themselves_and_their_feeds() {
        for channel in Channel::ALL {
            assert_eq!(Channel::parse(channel.as_str()), Some(channel));
        }
        assert_eq!(Channel::default(), Channel::Stable);
        // A later version's value, or a broken file, reads as Stable.
        for unknown in ["beta", "", "Nightly ", "NIGHTLY"] {
            assert_eq!(Channel::parse(unknown).unwrap_or_default(), Channel::Stable);
        }
        assert_eq!(
            Channel::Stable.feed_url(REPO),
            "https://github.com/Fanzzzd/agent-screen/releases/latest/download/appcast.xml"
        );
        assert_eq!(
            Channel::Nightly.feed_url(REPO),
            "https://github.com/Fanzzzd/agent-screen/releases/download/nightly/appcast.xml"
        );
    }

    #[test]
    fn nightly_versions_name_the_next_patch() {
        assert_eq!(
            nightly_version("0.1.49", "20261204", 1).as_deref(),
            Ok("0.1.50-nightly.20261204.1")
        );
        assert_eq!(
            nightly_version("1.9.9", "20270101", 42).as_deref(),
            Ok("1.9.10-nightly.20270101.42")
        );
        for bad in [
            "0.1",
            "0.1.49.1",
            "0.1.x",
            "v0.1.49",
            "0.1.49-rc1",
            "01.1.49",
            "",
        ] {
            assert!(nightly_version(bad, "20261204", 1).is_err(), "{bad}");
        }
        for bad in ["2026124", "2026-12-04", "20261304", "20261200", "abcdefgh"] {
            assert!(nightly_version("0.1.49", bad, 1).is_err(), "{bad}");
        }
        assert!(nightly_version("0.1.49", "20261204", 0).is_err());
    }

    #[test]
    fn only_nightly_takes_nightly_builds() {
        let v = nightly_version("0.1.49", "20261204", 1).unwrap();
        assert!(is_nightly_version(&v));
        assert!(is_nightly_version(&sparkle_version(&v)));
        assert!(!is_nightly_version("0.1.50"));
        assert!(!channel_allows(Channel::Stable, &v));
        assert!(!channel_allows(Channel::Stable, &sparkle_version(&v)));
        assert!(channel_allows(Channel::Stable, "0.1.50"));
        assert!(channel_allows(Channel::Nightly, &v));
        assert!(channel_allows(Channel::Nightly, "0.1.50"));
        assert_eq!(sparkle_version(&v), "0.1.50.nightly.20261204.1");
        assert_eq!(
            sparkle_version("0.1.50"),
            "0.1.50",
            "a release keeps its own"
        );
        // Sparkle drops everything from a '-': no dash may reach it.
        assert!(!sparkle_version(&v).contains('-'));
    }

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
        assert_eq!(agents_lose(&[REVIEW]), Agents::new());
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
        assert_eq!(agents_lose(&[AGENT, REVIEW]).len(), 1);
        let kept = DisplayUse {
            agent: Some(Agent::Display(1)),
            ..IDLE
        };
        assert_eq!(agents_lose(&[kept]), Agents::new());
        assert!(kept.in_use(), "but no update installs by itself");
    }
}
