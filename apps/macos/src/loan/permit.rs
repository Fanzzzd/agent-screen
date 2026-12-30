//! When a window may go back to its Agent Display after real input.

use super::Stage;
use crate::mac::input::Forwarder;
use crate::mac::real_input::UserStill;
use crate::mac::{activity, real_input};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Instant;

/// Leave to put a window back after real input: only while the user has
/// touched nothing, no Takeover began or ended, and no newer gesture went to
/// the window since `begin`, and not past `until`. Clones share one gesture.
#[derive(Clone)]
pub(crate) struct Permit {
    still: UserStill,
    forwarder: Forwarder,
    takeover_epoch: u64,
    gestures: GestureMark,
    until: Option<Instant>,
}

impl Permit {
    /// `still` is captured before the first real input event. Ends the
    /// watch of any earlier gesture on `window` or placement of it.
    pub(super) fn begin(still: UserStill, stage: &Stage, window: u32) -> Self {
        Self {
            still,
            forwarder: stage.forwarder.clone(),
            takeover_epoch: stage.takeover_epoch,
            gestures: GestureMark::begin(window),
            until: None,
        }
    }

    /// The input is out: the window may move until `deadline`, and not
    /// before this call.
    pub(crate) fn until(self, deadline: Instant) -> Self {
        Self {
            until: Some(deadline),
            ..self
        }
    }

    /// Whether the window may move right now. Makes a WindowServer call.
    pub(crate) fn holds(&self) -> bool {
        self.holds_with(|| self.untouched())
    }

    fn holds_with(&self, untouched: impl FnOnce() -> bool) -> bool {
        self.undisturbed_with(untouched) && !self.expired()
    }

    pub(crate) fn expired(&self) -> bool {
        self.until.is_none_or(|deadline| Instant::now() >= deadline)
    }

    /// Whether the user and other gestures have left the window alone, the
    /// deadline aside. Makes a WindowServer call.
    pub(crate) fn undisturbed(&self) -> bool {
        self.undisturbed_with(|| self.untouched())
    }

    fn untouched(&self) -> bool {
        activity::return_pause().is_none() && !real_input::user_button_down() && self.still.holds()
    }

    /// The blocking check for the user's touch comes first, so a Takeover or
    /// a newer gesture during it still ends the permit.
    fn undisturbed_with(&self, untouched: impl FnOnce() -> bool) -> bool {
        untouched() && !self.taken_over() && !self.gestures.superseded()
    }

    /// Whether a Takeover is on, or one came and went since `begin`.
    pub(crate) fn taken_over(&self) -> bool {
        self.forwarder.agent_stopped() || self.forwarder.takeover_epoch() != self.takeover_epoch
    }

    pub(crate) const fn gestures(&self) -> &GestureMark {
        &self.gestures
    }
}

/// How many gestures each watched window has had. A count lives as long as a
/// mark of it, so one that has moved on never returns to an old value.
static COUNTS: Mutex<BTreeMap<u32, Weak<AtomicU64>>> = Mutex::new(BTreeMap::new());

/// A watch's place in the line of real input gestures on its window. A later
/// gesture takes over from every earlier watch, of a placement or a gesture.
#[derive(Clone)]
pub(crate) struct GestureMark {
    count: Arc<AtomicU64>,
    seen: u64,
}

impl GestureMark {
    /// The mark of a watch that no gesture began, such as a placement's.
    pub(crate) fn now(window: u32) -> Self {
        let count = Self::count(window);
        let seen = count.load(Ordering::SeqCst);
        Self { count, seen }
    }

    fn begin(window: u32) -> Self {
        let count = Self::count(window);
        let seen = count.fetch_add(1, Ordering::SeqCst) + 1;
        Self { count, seen }
    }

    fn count(window: u32) -> Arc<AtomicU64> {
        let mut counts = COUNTS.lock();
        counts.retain(|_, count| count.strong_count() > 0);
        if let Some(count) = counts.get(&window).and_then(Weak::upgrade) {
            return count;
        }
        let count = Arc::default();
        counts.insert(window, Arc::downgrade(&count));
        count
    }

    /// Whether a gesture on the window began after this mark.
    pub(crate) fn superseded(&self) -> bool {
        self.count.load(Ordering::SeqCst) != self.seen
    }
}

#[cfg(test)]
impl Permit {
    pub(crate) fn for_test(forwarder: Forwarder, window: u32) -> Self {
        let stage = Stage {
            display: 7,
            lifetime: (crate::model::DisplayKind::Virtual, 1),
            records: Vec::new(),
            own: Vec::new(),
            popup: None,
            takeover_epoch: forwarder.takeover_epoch(),
            forwarder,
        };
        let deadline = Instant::now() + std::time::Duration::from_secs(60);
        Self::begin(UserStill::capture(), &stage, window).until(deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::takeover_end::Takeover;
    use std::time::Duration;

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
        let older = Permit::for_test(forwarder.clone(), 701_001);
        let writing = older.clone();
        let other = Permit::for_test(forwarder.clone(), 701_002);
        assert!(writing.holds_with(|| true));
        let newer = Permit::for_test(forwarder, 701_001);
        assert!(!writing.holds_with(|| true), "the write in flight stops");
        assert!(newer.holds_with(|| true));
        assert!(other.holds_with(|| true));
        drop((older, writing));
        assert!(newer.holds_with(|| true));
        drop(newer);
        drop(GestureMark::now(701_001));
        GestureMark::now(701_002);
        assert!(!COUNTS.lock().contains_key(&701_001));
    }

    #[test]
    fn a_gesture_that_begins_during_the_touch_check_ends_the_older_permit() {
        let forwarder = Forwarder::for_display(701);
        let older = Permit::for_test(forwarder.clone(), 701_003);
        let mut newer = None;
        assert!(!older.holds_with(|| {
            newer = Some(Permit::for_test(forwarder, 701_003));
            true
        }));
        assert!(newer.is_some_and(|newer| newer.holds_with(|| true)));
    }

    #[test]
    fn a_takeover_that_already_ended_ends_the_permit() {
        let forwarder = Forwarder::for_display(701);
        let permit = Permit::for_test(forwarder.clone(), 701_004);
        assert!(permit.holds_with(|| true));
        takeover_comes_and_goes(&forwarder);
        assert!(!forwarder.agent_stopped(), "the Takeover is over");
        assert!(permit.taken_over());
        assert!(!permit.holds_with(|| true));
        let next = Permit::for_test(forwarder, 701_004);
        assert!(next.holds_with(|| true), "a later gesture starts afresh");
    }

    #[test]
    fn a_takeover_during_the_touch_check_ends_the_permit() {
        let forwarder = Forwarder::for_display(701);
        let permit = Permit::for_test(forwarder.clone(), 701_005);
        assert!(!permit.holds_with(|| {
            takeover_comes_and_goes(&forwarder);
            true
        }));
    }

    #[test]
    fn a_window_goes_back_only_within_the_watchs_time() {
        let forwarder = Forwarder::for_display(701);
        let permit = Permit::for_test(forwarder, 701_007);
        assert!(!permit.expired());
        let late = permit.clone().until(Instant::now());
        assert!(late.expired());
        assert!(!late.holds_with(|| true));
        assert!(late.undisturbed_with(|| true), "the user did nothing");
        let slow = permit.until(Instant::now() + Duration::from_millis(20));
        assert!(
            !slow.holds_with(|| {
                std::thread::sleep(Duration::from_millis(30));
                true
            }),
            "time that runs out during the touch check counts"
        );
    }

    #[test]
    fn a_window_never_goes_back_after_real_input_the_observer_did_not_watch() {
        assert_eq!(real_input::observer_token(), None);
        let permit = Permit::for_test(Forwarder::for_display(701), 701_006);
        assert!(!permit.holds());
    }
}
