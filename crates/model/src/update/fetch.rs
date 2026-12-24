//! The update Sparkle is fetching. Its installer's process starts only once
//! the download is done, so until then the process table doesn't show what
//! a quit would install.

#[cfg(not(test))]
use crate::prelude::*;

use super::{Channel, channel_allows};

/// Which launch it is, counted from the first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Launch(u64);

/// An installer Sparkle asked launchd for.
#[derive(Clone, Debug)]
struct Installer {
    launch: Launch,
    version: String,
    /// Sparkle's request has run, so launchd knows the job or never will.
    submitted: bool,
}

/// What Sparkle fetches, and the installers it asked for. Time proves
/// nothing here: launchd may start a job long after Sparkle gave up on it.
#[derive(Clone, Debug, Default)]
pub struct Fetch {
    download: Option<String>,
    launches: u64,
    /// Those that may be with launchd, the oldest first.
    installers: Vec<Installer>,
}

impl Fetch {
    /// Sparkle downloads `version`, or is about to.
    pub fn downloads(&mut self, version: String) {
        self.download = Some(version);
    }

    /// The download is done and Sparkle asks for the installer. The one
    /// before stays until `replaced`, since the request may fail.
    pub fn launches(&mut self, version: String) -> Launch {
        self.download = None;
        self.launches += 1;
        let launch = Launch(self.launches);
        self.installers.push(Installer {
            launch,
            version,
            submitted: false,
        });
        launch
    }

    /// Sparkle's request for `launch` has run, whatever came of it.
    pub fn submitted(&mut self, launch: Launch) {
        for installer in &mut self.installers {
            installer.submitted |= installer.launch == launch;
        }
    }

    /// launchd took the job for `version`, and with it dropped those before.
    /// Sparkle names no launch, but has one at a time, so this counts for the
    /// last one, and for none while its request hasn't run or its version is
    /// another.
    pub fn replaced(&mut self, version: &str) {
        let took = |last: &mut Installer| last.submitted && last.version == version;
        if let Some(last) = self.installers.pop_if(took) {
            self.installers = vec![last];
        }
    }

    /// Sparkle's session is over, and its download with it. The installer
    /// isn't: Sparkle also gives up on one that is only slow to start.
    pub fn session_over(&mut self) {
        self.download = None;
    }

    /// launchd has no job for `launch`, nor for one submitted before it.
    pub fn gone(&mut self, launch: Launch) {
        self.installers
            .retain(|i| !i.submitted || i.launch > launch);
    }

    /// The version that downloads now.
    pub fn downloading(&self) -> Option<&str> {
        self.download.as_deref()
    }

    /// Whether a download runs for a version `channel` refuses.
    pub fn downloads_refused(&self, channel: Channel) -> bool {
        self.download
            .as_deref()
            .is_some_and(|version| !channel_allows(channel, version))
    }

    /// The last launch launchd may have a job for, of a version `channel`
    /// refuses.
    pub fn submitted_refused(&self, channel: Channel) -> Option<Launch> {
        self.refused(channel)
            .filter(|i| i.submitted)
            .map(|i| i.launch)
            .last()
    }

    /// Whether an installer may yet start for a version `channel` refuses.
    pub fn may_stage_refused(&self, channel: Channel) -> bool {
        self.downloads_refused(channel) || self.refused(channel).next().is_some()
    }

    fn refused(&self, channel: Channel) -> impl Iterator<Item = &Installer> {
        self.installers
            .iter()
            .filter(move |i| !channel_allows(channel, &i.version))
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
        let launch = fetch.launches(NIGHTLY.into());
        assert!(!fetch.downloads_refused(Channel::Stable), "it is done");
        fetch.gone(launch);
        assert!(
            fetch.may_stage_refused(Channel::Stable),
            "launchd didn't know the job yet"
        );
        assert_eq!(fetch.submitted_refused(Channel::Stable), None);
        fetch.submitted(launch);
        fetch.session_over();
        assert_eq!(fetch.submitted_refused(Channel::Stable), Some(launch));
        assert_eq!(fetch.submitted_refused(Channel::Nightly), None, "wanted");
        // The next download doesn't take it back either.
        fetch.downloads("0.0.2".into());
        fetch.session_over();
        assert!(fetch.may_stage_refused(Channel::Stable));
        fetch.gone(launch);
        assert!(!fetch.may_stage_refused(Channel::Stable));
    }

    #[test]
    fn a_refused_launch_is_kept_until_another_replaced_it() {
        let mut fetch = Fetch::default();
        let nightly = fetch.launches(NIGHTLY.into());
        fetch.submitted(nightly);
        let release = fetch.launches("0.0.2".into());
        assert!(fetch.may_stage_refused(Channel::Stable), "only asked for");
        fetch.replaced("0.0.2");
        assert!(fetch.may_stage_refused(Channel::Stable), "before it ran");
        // The request fails, and Sparkle ends its session.
        fetch.submitted(release);
        fetch.session_over();
        assert_eq!(fetch.submitted_refused(Channel::Stable), Some(nightly));

        // The next one succeeds.
        let release = fetch.launches("0.0.2".into());
        fetch.submitted(release);
        fetch.replaced("0.0.2");
        assert!(!fetch.may_stage_refused(Channel::Stable));
    }

    #[test]
    fn a_release_that_starts_on_a_later_try_replaces_all_before_it() {
        let mut fetch = Fetch::default();
        // The release fails, then a nightly does.
        for version in ["0.0.2", NIGHTLY] {
            let launch = fetch.launches(version.into());
            fetch.submitted(launch);
            fetch.session_over();
        }
        let retry = fetch.launches("0.0.2".into());
        fetch.replaced("0.0.2");
        assert!(
            fetch.may_stage_refused(Channel::Stable),
            "the retry hasn't run, so this isn't about it"
        );
        fetch.submitted(retry);
        fetch.replaced("0.0.2");
        assert!(!fetch.may_stage_refused(Channel::Stable));
        assert_eq!(fetch.submitted_refused(Channel::Stable), None);
    }

    #[test]
    fn a_late_callback_counts_for_its_own_launch_only() {
        let mut fetch = Fetch::default();
        let first = fetch.launches(NIGHTLY.into());
        let second = fetch.launches("0.0.4-nightly.20261223.1".into());
        fetch.submitted(first);
        fetch.replaced(NIGHTLY);
        assert_eq!(fetch.submitted_refused(Channel::Stable), Some(first));
        fetch.gone(first);
        assert!(fetch.may_stage_refused(Channel::Stable), "the second one");
        assert_eq!(fetch.submitted_refused(Channel::Stable), None);
        fetch.submitted(second);
        fetch.gone(first);
        assert_eq!(fetch.submitted_refused(Channel::Stable), Some(second));
    }
}
