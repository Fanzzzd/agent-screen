//! The update Sparkle is fetching. Its installer's process starts only once
//! the download is done, so until then the process table doesn't show what
//! a quit would install.

#[cfg(not(test))]
use crate::prelude::*;

use super::{Channel, channel_allows};

/// The installer Sparkle last asked launchd for.
#[derive(Clone, Debug)]
struct Launch {
    version: String,
    /// Sparkle's request has run, so launchd knows the job or never will.
    submitted: bool,
}

/// What Sparkle fetches, and the installer it asked for. Time proves
/// nothing here: launchd may start a job long after Sparkle gave up on it.
#[derive(Clone, Debug, Default)]
pub struct Fetch {
    download: Option<String>,
    launch: Option<Launch>,
}

impl Fetch {
    /// Sparkle downloads `version`, or is about to.
    pub fn downloads(&mut self, version: String) {
        self.download = Some(version);
    }

    /// The download is done and Sparkle asks for the installer, which ends
    /// the one before.
    pub fn launches(&mut self, version: String) {
        self.download = None;
        self.launch = Some(Launch {
            version,
            submitted: false,
        });
    }

    /// Sparkle's request to launchd has run, whatever came of it.
    pub fn submitted(&mut self) {
        if let Some(launch) = &mut self.launch {
            launch.submitted = true;
        }
    }

    /// Sparkle's session is over, and its download with it. The installer
    /// isn't: Sparkle also gives up on one that is only slow to start.
    pub fn session_over(&mut self) {
        self.download = None;
    }

    /// launchd has no job left that starts the installer.
    pub fn withdrawn(&mut self) {
        if self.launch.as_ref().is_some_and(|launch| launch.submitted) {
            self.launch = None;
        }
    }

    /// Whether a download runs for a version `channel` refuses.
    pub fn downloads_refused(&self, channel: Channel) -> bool {
        self.download
            .as_deref()
            .is_some_and(|version| !channel_allows(channel, version))
    }

    /// Whether launchd may hold a job for a version `channel` refuses.
    pub fn submitted_refused(&self, channel: Channel) -> bool {
        self.launch
            .as_ref()
            .is_some_and(|l| l.submitted && !channel_allows(channel, &l.version))
    }

    /// Whether an installer may yet start for a version `channel` refuses.
    pub fn may_stage_refused(&self, channel: Channel) -> bool {
        self.downloads_refused(channel)
            || self
                .launch
                .as_ref()
                .is_some_and(|l| !channel_allows(channel, &l.version))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NIGHTLY: &str = "0.0.3-nightly.20261222.1";

    #[test]
    fn a_refused_download_may_stage_until_its_session_is_over() {
        let mut fetch = Fetch::default();
        assert!(!fetch.may_stage_refused(Channel::Stable));
        fetch.downloads(NIGHTLY.into());
        assert!(!fetch.may_stage_refused(Channel::Nightly), "wanted");
        assert!(fetch.may_stage_refused(Channel::Stable));
        assert!(fetch.downloads_refused(Channel::Stable));
        fetch.session_over();
        assert!(!fetch.may_stage_refused(Channel::Stable));

        fetch.downloads("0.0.2".into());
        assert!(!fetch.may_stage_refused(Channel::Stable), "a release");
    }

    #[test]
    fn a_launch_may_stage_until_launchd_has_no_job() {
        let mut fetch = Fetch::default();
        fetch.downloads(NIGHTLY.into());
        fetch.launches(NIGHTLY.into());
        assert!(!fetch.downloads_refused(Channel::Stable), "it is done");
        fetch.withdrawn();
        assert!(
            fetch.may_stage_refused(Channel::Stable),
            "launchd didn't know the job yet"
        );
        assert!(!fetch.submitted_refused(Channel::Stable));
        fetch.submitted();
        fetch.session_over();
        assert!(fetch.submitted_refused(Channel::Stable), "Sparkle gave up");
        // The next download doesn't take it back either.
        fetch.downloads("0.0.2".into());
        fetch.session_over();
        assert!(fetch.may_stage_refused(Channel::Stable));
        assert!(!fetch.may_stage_refused(Channel::Nightly), "wanted");
        fetch.withdrawn();
        assert!(!fetch.may_stage_refused(Channel::Stable));
    }
}
