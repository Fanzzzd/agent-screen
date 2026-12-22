//! The update Sparkle is fetching. Its installer's process starts only once
//! the download is done, so until then the process table doesn't show what
//! a quit would install.

#[cfg(not(test))]
use crate::prelude::*;
use core::time::Duration;

use super::{Channel, channel_allows};

/// How long an installer that Sparkle asked for may take to show up as a
/// process. Sparkle's gives up when it hears nothing for as long
/// (`FIRST_UPDATER_MESSAGE_TIMEOUT` in `AppInstaller.m`, 2.10.1).
pub const LAUNCH_WAIT: Duration = Duration::from_secs(18);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Stage {
    /// Sparkle fetches nothing, or its installer's process says the rest.
    #[default]
    None,
    Downloading,
    /// Sparkle asked for the installer then, on a clock that only goes on.
    Launching(Duration),
}

/// What Sparkle fetches, from the start of the download until its
/// installer's process is there.
#[derive(Clone, Debug, Default)]
pub struct Fetch {
    version: String,
    stage: Stage,
}

impl Fetch {
    pub fn downloads(&mut self, version: String) {
        self.version = version;
        self.stage = Stage::Downloading;
    }

    /// The download is done and Sparkle asks for the installer. Nothing
    /// takes that back, not even the end of the session.
    pub fn launches(&mut self, version: String, now: Duration) {
        self.version = version;
        self.stage = Stage::Launching(now);
    }

    /// An installer's process is there, which started `at`. One from before
    /// Sparkle asked is not the one still to come.
    pub fn launched(&mut self, at: Duration) {
        if matches!(self.stage, Stage::Launching(asked) if at >= asked) {
            self.stage = Stage::None;
        }
    }

    /// Sparkle's session is over, and its download with it.
    pub fn session_over(&mut self) {
        if self.stage == Stage::Downloading {
            self.stage = Stage::None;
        }
    }

    /// Whether a download runs for a version `channel` refuses.
    pub fn downloads_refused(&self, channel: Channel) -> bool {
        self.stage == Stage::Downloading && !channel_allows(channel, &self.version)
    }

    /// Whether an installer may yet start for a version `channel` refuses.
    pub fn may_stage_refused(&self, channel: Channel, now: Duration) -> bool {
        let may_start = match self.stage {
            Stage::None => false,
            Stage::Downloading => true,
            Stage::Launching(since) => now.saturating_sub(since) < LAUNCH_WAIT,
        };
        may_start && !channel_allows(channel, &self.version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NIGHTLY: &str = "0.0.3-nightly.20261222.1";
    const T: Duration = Duration::from_secs(100);

    #[test]
    fn a_refused_download_may_stage_until_its_session_is_over() {
        let mut fetch = Fetch::default();
        assert!(!fetch.may_stage_refused(Channel::Stable, T));
        fetch.downloads(NIGHTLY.into());
        assert!(!fetch.may_stage_refused(Channel::Nightly, T), "wanted");
        assert!(fetch.may_stage_refused(Channel::Stable, T * 100));
        assert!(fetch.downloads_refused(Channel::Stable));
        fetch.launched(T);
        assert!(fetch.downloads_refused(Channel::Stable), "not its process");
        fetch.session_over();
        assert!(!fetch.may_stage_refused(Channel::Stable, T));

        fetch.downloads("0.0.2".into());
        assert!(!fetch.may_stage_refused(Channel::Stable, T), "a release");
    }

    #[test]
    fn a_launch_may_stage_until_its_process_shows() {
        let mut fetch = Fetch::default();
        fetch.downloads(NIGHTLY.into());
        fetch.launches(NIGHTLY.into(), T);
        assert!(
            !fetch.downloads_refused(Channel::Stable),
            "too late to stop"
        );
        fetch.session_over();
        assert!(fetch.may_stage_refused(Channel::Stable, T), "still to come");
        let late = T + LAUNCH_WAIT;
        assert!(fetch.may_stage_refused(Channel::Stable, T.saturating_add(LAUNCH_WAIT / 2)));
        assert!(!fetch.may_stage_refused(Channel::Stable, late), "it failed");
        fetch.launched(T / 2);
        assert!(fetch.may_stage_refused(Channel::Stable, T), "an old one");
        fetch.launched(T);
        assert!(!fetch.may_stage_refused(Channel::Stable, T));
    }
}
