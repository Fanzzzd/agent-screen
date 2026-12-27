//! What the user sees of an update they asked for, from Check for Updates…
//! to the restart (rule 12).

#[cfg(not(test))]
use crate::prelude::*;

/// Without a size to go by, progress shows again after this many bytes.
const STEP: u64 = 500_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    Checking,
    /// Nothing newer is out.
    UpToDate,
    /// A newer version is out, and the user hasn't answered.
    Available {
        version: String,
    },
    /// `total` is None until its size is known. A download that began by
    /// itself never tells its size or how far it is.
    Downloading {
        version: String,
        received: u64,
        total: Option<u64>,
    },
    /// The download is being unpacked and checked.
    Preparing {
        version: String,
    },
    /// The user pressed Restart to Update.
    Restarting {
        version: String,
    },
    Failed {
        why: String,
    },
}

impl Stage {
    /// How much of the download is here, 0 to 100. None when nobody knows.
    pub fn percent(&self) -> Option<u8> {
        match self {
            Self::Downloading {
                received,
                total: Some(total),
                ..
            } if *total > 0 => {
                let percent = u128::from(*received) * 100 / u128::from(*total);
                Some(u8::try_from(percent.min(100)).unwrap_or(100))
            }
            _ => None,
        }
    }

    /// It says how the check ended, and nothing follows by itself.
    pub fn is_outcome(&self) -> bool {
        matches!(self, Self::UpToDate | Self::Failed { .. })
    }

    /// The name the control socket uses.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Checking => "checking",
            Self::UpToDate => "up-to-date",
            Self::Available { .. } => "available",
            Self::Downloading { .. } => "downloading",
            Self::Preparing { .. } => "preparing",
            Self::Restarting { .. } => "restarting",
            Self::Failed { .. } => "failed",
        }
    }
}

/// The update the user follows. An update that Sparkle finds and downloads
/// by itself isn't followed until the user asks.
#[derive(Clone, Debug, Default)]
pub struct Follow {
    stage: Option<Stage>,
    /// The user closed the card on work that goes on.
    hidden: bool,
}

impl Follow {
    /// Check for Updates…: the card shows. True when a check is to begin,
    /// false when it shows what is already under way.
    pub fn asks(&mut self) -> bool {
        self.hidden = false;
        if self.stage.as_ref().is_none_or(Stage::is_outcome) {
            self.stage = Some(Stage::Checking);
            return true;
        }
        false
    }

    /// Show `stage`, also when the card was closed.
    pub fn shows(&mut self, stage: Stage) {
        self.stage = Some(stage);
        self.hidden = false;
    }

    /// `version` downloads. Nothing changes for a user who didn't ask.
    pub fn downloads(&mut self, version: String) {
        if self.under_way() {
            self.stage = Some(Stage::Downloading {
                version,
                received: 0,
                total: None,
            });
        }
    }

    /// The download is `bytes` long, 0 when the server doesn't say.
    pub fn expects(&mut self, bytes: u64) {
        if let Some(Stage::Downloading { total, .. }) = &mut self.stage {
            *total = (bytes > 0).then_some(bytes);
        }
    }

    /// `bytes` more arrived. True when the card has something new to show.
    pub fn receives(&mut self, bytes: u64) -> bool {
        let before = self.stage.as_ref().and_then(Stage::percent);
        let Some(Stage::Downloading { received, .. }) = &mut self.stage else {
            return false;
        };
        let steps = *received / STEP;
        *received = received.saturating_add(bytes);
        let stepped = *received / STEP != steps;
        let after = self.stage.as_ref().and_then(Stage::percent);
        before != after || (after.is_none() && stepped)
    }

    /// `version` is downloaded and gets ready to install.
    pub fn prepares(&mut self, version: String) {
        if self.under_way() {
            self.stage = Some(Stage::Preparing { version });
        }
    }

    /// `version` is about to install and restart the app, as the user asked.
    pub fn restarts(&mut self, version: String) {
        self.hidden &= self.under_way();
        self.stage = Some(Stage::Restarting { version });
    }

    /// The update is ready to install, which the ready card shows from here
    /// on, also over the outcome of an earlier check. True when the user
    /// followed it, so that card shows even for a version it told before.
    pub fn ready(&mut self) -> bool {
        let followed = self.under_way();
        *self = Self::default();
        followed
    }

    /// The update on the open ready card makes way for a newer one, which
    /// the card goes on to show.
    pub fn superseded(&mut self) {
        if !self.under_way() {
            self.shows(Stage::Checking);
        }
    }

    /// The work the user follows failed. An outcome that shows stays.
    pub fn fails(&mut self, why: String) {
        if self.under_way() {
            self.shows(Stage::Failed { why });
        }
    }

    /// The work ended without an outcome of its own: an outcome that shows
    /// stays until the user closes it.
    pub fn ends(&mut self) {
        if self.under_way() {
            self.stage = None;
            self.hidden = false;
        }
    }

    /// The user closed the card. A download, or a restart, goes on.
    pub fn closes(&mut self) {
        match self.stage {
            Some(
                Stage::Downloading { .. } | Stage::Preparing { .. } | Stage::Restarting { .. },
            ) => self.hidden = true,
            _ => self.stage = None,
        }
    }

    /// The user still waits for an answer that a check gives.
    pub fn wants_check(&self) -> bool {
        matches!(
            self.stage,
            Some(Stage::Checking | Stage::Downloading { .. } | Stage::Preparing { .. })
        )
    }

    pub fn stage(&self) -> Option<&Stage> {
        self.stage.as_ref()
    }

    /// What the card shows, None while it is closed.
    pub fn shown(&self) -> Option<&Stage> {
        self.stage.as_ref().filter(|_| !self.hidden)
    }

    fn under_way(&self) -> bool {
        self.stage.as_ref().is_some_and(|s| !s.is_outcome())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn downloading(received: u64, total: Option<u64>) -> Stage {
        Stage::Downloading {
            version: "0.0.2".into(),
            received,
            total,
        }
    }

    #[test]
    fn the_card_stays_from_the_check_to_the_ready_card() {
        let mut follow = Follow::default();
        assert!(follow.asks());
        assert_eq!(follow.shown(), Some(&Stage::Checking));
        follow.shows(Stage::Available {
            version: "0.0.2".into(),
        });
        follow.downloads("0.0.2".into());
        assert_eq!(follow.shown(), Some(&downloading(0, None)));
        follow.expects(1000);
        assert!(!follow.receives(9), "still 0%");
        assert!(follow.receives(1));
        assert_eq!(follow.shown(), Some(&downloading(10, Some(1000))));
        assert_eq!(follow.stage().and_then(Stage::percent), Some(1));
        follow.prepares("0.0.2".into());
        assert_eq!(follow.shown().map(Stage::as_str), Some("preparing"));
        assert!(follow.ready(), "the user followed it");
        assert_eq!(follow.stage(), None);
    }

    #[test]
    fn a_closed_card_leaves_the_download_and_comes_back() {
        let mut follow = Follow::default();
        follow.asks();
        follow.downloads("0.0.2".into());
        follow.closes();
        assert_eq!(follow.shown(), None);
        follow.receives(10);
        assert!(!follow.asks(), "no second check");
        assert_eq!(follow.shown(), Some(&downloading(10, None)));
        follow.closes();
        assert!(follow.ready(), "the ready card shows all the same");
    }

    #[test]
    fn a_failure_shows_even_on_a_closed_card_and_stays() {
        let mut follow = Follow::default();
        follow.asks();
        follow.downloads("0.0.2".into());
        follow.closes();
        let failed = Stage::Failed {
            why: "offline".into(),
        };
        follow.shows(failed.clone());
        // Sparkle's session ends after its error.
        follow.ends();
        assert_eq!(follow.shown(), Some(&failed));
        follow.fails("later".into());
        assert_eq!(follow.shown(), Some(&failed), "the first reason stays");
        assert!(follow.asks(), "Try Again checks");
        follow.shows(Stage::UpToDate);
        follow.closes();
        assert_eq!(follow.stage(), None);
    }

    #[test]
    fn an_update_that_comes_by_itself_replaces_an_earlier_outcome() {
        let failed = Stage::Failed {
            why: "offline".into(),
        };
        for outcome in [Stage::UpToDate, failed] {
            let mut follow = Follow::default();
            follow.shows(outcome);
            assert!(!follow.ready(), "nobody followed this one");
            assert_eq!(follow.stage(), None, "the ready card shows");
        }
    }

    #[test]
    fn a_newer_update_replaces_the_ready_one_on_the_card() {
        let mut follow = Follow::default();
        follow.asks();
        follow.downloads("0.0.2".into());
        follow.ready();
        follow.superseded();
        assert_eq!(follow.shown(), Some(&Stage::Checking));
        follow.downloads("0.0.3".into());
        follow.superseded();
        assert_eq!(follow.shown().map(Stage::as_str), Some("downloading"));
        assert!(follow.ready(), "its ready card shows too");
    }

    #[test]
    fn work_that_fails_shows_why_to_a_user_who_follows_it() {
        let mut follow = Follow::default();
        follow.fails("stuck".into());
        assert_eq!(follow.stage(), None, "nobody asked");
        follow.restarts("0.0.2".into());
        follow.closes();
        follow.fails("stuck".into());
        assert_eq!(follow.shown().map(Stage::as_str), Some("failed"));
    }

    #[test]
    fn an_update_nobody_asked_for_shows_no_progress() {
        let mut follow = Follow::default();
        follow.downloads("0.0.2".into());
        assert!(!follow.receives(10_000_000));
        follow.prepares("0.0.2".into());
        assert_eq!(follow.stage(), None);
        assert!(!follow.ready());
    }

    #[test]
    fn a_download_without_a_size_shows_its_steps() {
        let mut follow = Follow::default();
        follow.asks();
        follow.downloads("0.0.2".into());
        follow.expects(0);
        assert!(!follow.receives(STEP - 1));
        assert!(follow.receives(1));
        assert_eq!(follow.stage().and_then(Stage::percent), None);
    }

    #[test]
    fn a_restart_shows_and_moves_on_to_a_newer_download() {
        let mut follow = Follow::default();
        follow.restarts("0.0.2".into());
        assert_eq!(follow.shown().map(Stage::as_str), Some("restarting"));
        follow.downloads("0.0.3".into());
        follow.closes();
        follow.restarts("0.0.3".into());
        assert_eq!(follow.shown(), None, "closed on the way");
        assert_eq!(follow.stage().map(Stage::as_str), Some("restarting"));
        follow.ends();
        assert_eq!(follow.stage(), None, "the restart was called off");
    }

    #[test]
    fn closing_an_unanswered_check_ends_it() {
        let mut follow = Follow::default();
        follow.asks();
        assert!(follow.wants_check());
        follow.closes();
        assert!(!follow.wants_check());
    }
}
