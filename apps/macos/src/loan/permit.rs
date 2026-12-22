//! When a window may go back to its Agent Display after real input.

use super::Stage;
use crate::mac::input::Forwarder;
use crate::mac::real_input::UserStill;
use crate::mac::{activity, real_input};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::Arc;

/// Leave to put a window back after real input: only while the user has
/// touched nothing, no Takeover began or ended, and no newer gesture went to
/// the window since `begin`. Clones share one gesture.
#[derive(Clone)]
pub(crate) struct Permit {
    still: UserStill,
    forwarder: Forwarder,
    takeover_epoch: u64,
    latest: Arc<Latest>,
}

impl Permit {
    /// `still` is captured before the first real input event. Ends the
    /// permit of any earlier gesture on `window`.
    pub(super) fn begin(still: UserStill, stage: &Stage, window: u32, request: u64) -> Self {
        Self {
            still,
            forwarder: stage.forwarder.clone(),
            takeover_epoch: stage.takeover_epoch,
            latest: Arc::new(Latest::begin(window, request)),
        }
    }

    /// Whether the window may move right now. Makes a WindowServer call.
    pub(crate) fn holds(&self) -> bool {
        self.holds_with(|| {
            activity::session_pause().is_none()
                && !real_input::user_button_down()
                && self.still.holds()
        })
    }

    /// The blocking check for the user's touch comes first, so a Takeover or
    /// a newer gesture during it still ends the permit.
    fn holds_with(&self, untouched: impl FnOnce() -> bool) -> bool {
        untouched() && !self.taken_over() && !self.superseded()
    }

    /// Whether a Takeover is on, or one came and went since `begin`.
    pub(crate) fn taken_over(&self) -> bool {
        self.forwarder.agent_stopped() || self.forwarder.takeover_epoch() != self.takeover_epoch
    }

    pub(crate) fn superseded(&self) -> bool {
        !self.latest.holds()
    }
}

/// The newest gesture on each window.
static LATEST: Mutex<BTreeMap<u32, u64>> = Mutex::new(BTreeMap::new());

struct Latest {
    window: u32,
    request: u64,
}

impl Latest {
    fn begin(window: u32, request: u64) -> Self {
        LATEST.lock().insert(window, request);
        Self { window, request }
    }

    fn holds(&self) -> bool {
        LATEST.lock().get(&self.window) == Some(&self.request)
    }
}

impl Drop for Latest {
    fn drop(&mut self) {
        let mut latest = LATEST.lock();
        if latest.get(&self.window) == Some(&self.request) {
            latest.remove(&self.window);
        }
    }
}

#[cfg(test)]
impl Permit {
    pub(crate) fn for_test(forwarder: Forwarder, window: u32, request: u64) -> Self {
        let stage = Stage {
            display: 7,
            lifetime: (crate::model::DisplayKind::Virtual, 1),
            records: Vec::new(),
            takeover_epoch: forwarder.takeover_epoch(),
            forwarder,
        };
        Self::begin(UserStill::capture(), &stage, window, request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::takeover_end::Takeover;

    fn takeover_comes_and_goes(forwarder: &Forwarder) {
        forwarder.takeover(Takeover { on: true, epoch: 1 });
        forwarder.takeover(Takeover {
            on: false,
            epoch: 2,
        });
    }

    #[test]
    fn a_newer_gesture_ends_the_older_permit_and_outlives_its_drop() {
        let forwarder = Forwarder::for_display(701);
        let older = Permit::for_test(forwarder.clone(), 701_001, 1);
        let writing = older.clone();
        let other = Permit::for_test(forwarder.clone(), 701_002, 1);
        assert!(writing.holds_with(|| true));
        let newer = Permit::for_test(forwarder, 701_001, 2);
        assert!(!writing.holds_with(|| true), "the write in flight stops");
        assert!(newer.holds_with(|| true));
        assert!(other.holds_with(|| true));
        drop((older, writing));
        assert!(newer.holds_with(|| true));
        drop(newer);
        assert!(!LATEST.lock().contains_key(&701_001));
    }

    #[test]
    fn a_gesture_that_begins_during_the_touch_check_ends_the_older_permit() {
        let forwarder = Forwarder::for_display(701);
        let older = Permit::for_test(forwarder.clone(), 701_003, 1);
        let mut newer = None;
        assert!(!older.holds_with(|| {
            newer = Some(Permit::for_test(forwarder, 701_003, 2));
            true
        }));
        assert!(newer.is_some_and(|newer| newer.holds_with(|| true)));
    }

    #[test]
    fn a_takeover_that_already_ended_ends_the_permit() {
        let forwarder = Forwarder::for_display(701);
        let permit = Permit::for_test(forwarder.clone(), 701_004, 1);
        assert!(permit.holds_with(|| true));
        takeover_comes_and_goes(&forwarder);
        assert!(!forwarder.agent_stopped(), "the Takeover is over");
        assert!(permit.taken_over());
        assert!(!permit.holds_with(|| true));
        let next = Permit::for_test(forwarder, 701_004, 2);
        assert!(next.holds_with(|| true), "a later gesture starts afresh");
    }

    #[test]
    fn a_takeover_during_the_touch_check_ends_the_permit() {
        let forwarder = Forwarder::for_display(701);
        let permit = Permit::for_test(forwarder.clone(), 701_005, 1);
        assert!(!permit.holds_with(|| {
            takeover_comes_and_goes(&forwarder);
            true
        }));
    }

    #[test]
    fn a_window_never_goes_back_after_real_input_the_observer_did_not_watch() {
        assert_eq!(real_input::observer_token(), None);
        let permit = Permit::for_test(Forwarder::for_display(701), 701_006, 1);
        assert!(!permit.holds());
    }
}
