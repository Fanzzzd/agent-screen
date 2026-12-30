//! Where the Red Glow shows, as any thread may ask right before a real
//! event goes out. The rule is `agent_screen_model::glow::place`; the main
//! thread shows the windows and publishes where (`native::show_glow`).
//!
//! `POST_GATE` -> `SHOWN` -> `{}`

use super::{armed_hold, cg};
use crate::model::{DisplayId, Rect};
use agent_screen_model::glow::place::{self, Alone, Drawn, Online, Place, Reading};
use agent_screen_model::model::DisplayRole;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

unsafe extern "C" {
    // Takes only an integer and answers from WindowServer's tables.
    safe fn CGDisplayIsAsleep(display: u32) -> u32;
}

struct Shown {
    place: Place,
    /// The display change after which the glow covered every screen of
    /// `place`, None while that isn't proven.
    covered: Option<u64>,
}

/// Where the glow shows now.
static SHOWN: Mutex<Shown> = Mutex::new(Shown {
    place: Place::Nowhere,
    covered: None,
});

/// Counts how often what was allowed under the glow ended with it.
static ENDED: AtomicU64 = AtomicU64::new(0);

/// The glow shows at `shown`, `Nowhere` when a screen lacks it. That ends
/// what ran unless its place goes on and is proven covered. Once this
/// returns, nothing it ends is still going out: it waits for the event being
/// posted, and `Pass` refuses the next.
fn publish(shown: Shown) {
    let before = armed_hold::between_posts(|| {
        let mut now = SHOWN.lock();
        if shown.covered.is_none() || !now.place.goes_on(&shown.place) {
            ENDED.fetch_add(1, Ordering::SeqCst);
        }
        std::mem::replace(&mut *now, shown)
    });
    drop(before);
}

/// The display change `place` is covered as of, when glow windows with
/// these global `frames` cover every screen macOS draws on there now.
pub(super) fn covered_change(place: &Place, frames: &[Rect]) -> Option<u64> {
    let before = cg::display_change_state();
    let active = cg::try_active().map(|ids| {
        ids.into_iter()
            .map(|id| Drawn {
                role: role(id),
                bounds: cg::display_bounds(id),
            })
            .collect::<Vec<_>>()
    });
    steady_since(before)
        .filter(|_| !debug_is_unproven() && place.covered_by(active.as_deref(), frames))
}

static DEBUG_UNPROVEN: AtomicBool = AtomicBool::new(false);

/// `debugAutonomy glowUnproven`, e2e instance only: read as with a screen
/// macOS draws on that AppKit doesn't list yet, so the glow lacks it.
pub(crate) fn debug_unproven(on: bool) {
    DEBUG_UNPROVEN.store(on, Ordering::Relaxed);
}

pub(crate) fn debug_is_unproven() -> bool {
    DEBUG_UNPROVEN.load(Ordering::Relaxed)
}

/// The display change everything read since `before` belongs to. None when
/// one was under way or came meanwhile, or while macOS doesn't tell of them.
fn steady_since(before: cg::DisplayChangeState) -> Option<u64> {
    (watched() && !before.reconfiguring && cg::display_change_state() == before)
        .then_some(before.generation)
}

/// `place` is about to get windows of its own: what it ends stops now,
/// while the old windows still show.
pub(super) fn leave_for(place: &Place) {
    if !SHOWN.lock().place.goes_on(place) {
        publish(Shown {
            place: Place::Nowhere,
            covered: None,
        });
    }
}

/// `place`'s windows replace the ones shown, and cover its screens as of
/// `covered`: `remove_old` runs once input is off, or the new windows show
/// everywhere on `place`.
pub(super) fn replace(place: Option<Place>, covered: Option<u64>, remove_old: impl FnOnce()) {
    let place = place.unwrap_or_default();
    publish(Shown { place, covered });
    remove_old();
}

/// What one loan was allowed under, asked under `POST_GATE` as each of its
/// events goes out. Only reads atomics.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pass {
    ended: u64,
    /// The display change everything the loan reads belongs to.
    change: u64,
}

impl Pass {
    /// Whether the glow never left since, and no display changed. What the
    /// loan found before a change says nothing about the screens after it,
    /// even with the glow back on all of them.
    pub(crate) fn stands(self) -> bool {
        self.stands_at(cg::display_change_state())
    }

    fn stands_at(self, now: cg::DisplayChangeState) -> bool {
        ENDED.load(Ordering::SeqCst) == self.ended
            && !now.reconfiguring
            && now.generation == self.change
    }
}

/// A pass for a loan that starts under the glow as it shows now, or None
/// unless it covers the screens as they are now.
pub(crate) fn pass() -> Option<Pass> {
    let shown = SHOWN.lock();
    let pass = Pass {
        ended: ENDED.load(Ordering::SeqCst),
        change: shown.covered?,
    };
    pass.stands().then_some(pass)
}

/// Whether macOS tells of display changes. Without that a screen could come
/// or move unseen, so nothing proves that the glow covers them.
static WATCHED: AtomicBool = AtomicBool::new(false);

pub(super) fn watched() -> bool {
    WATCHED.load(Ordering::SeqCst)
}

/// `cg::watch_display_changes`, whose failure this module accounts for.
pub(crate) fn watch_display_changes() {
    let watched = cg::watch_display_changes();
    if !watched {
        tracing::warn!("macOS doesn't report display changes; no real input");
    }
    WATCHED.store(watched, Ordering::SeqCst);
}

/// The Agent Displays the glow shows on with no screen of the user's
/// connected, read now (`place::agents_alone`).
pub(crate) fn agents_alone() -> Option<Alone> {
    let before = cg::display_change_state();
    let mut online = cg::try_online()?;
    let mut active = cg::try_active()?;
    if debug_lid_is_closed() {
        online.retain(|&id| cg::is_agent_screen(id));
        active.retain(|&id| cg::is_agent_screen(id));
    }
    let online: Vec<Online> = online
        .into_iter()
        .map(|id| Online {
            id,
            role: role(id),
            asleep: CGDisplayIsAsleep(id) != 0,
        })
        .collect();
    place::agents_alone(Some(Reading {
        online: &online,
        active: &active,
        change: steady_since(before),
    }))
}

fn role(id: DisplayId) -> DisplayRole {
    if cg::is_closet(id) {
        DisplayRole::Closet
    } else if cg::is_agent_screen(id) {
        DisplayRole::Agent
    } else {
        DisplayRole::User
    }
}

/// Whether the glow shows on Agent Displays, in place of the user's screens.
pub(crate) fn on_agent_displays() -> bool {
    matches!(SHOWN.lock().place, Place::Agents(_))
}

/// Why real input to `target` must not go now, as far as the glow and the
/// displays go. Read right before each event.
pub(super) fn lapse(target: DisplayId) -> Option<&'static str> {
    let place = SHOWN.lock().place.clone();
    place.lapse(target, cg::users_awake, agents_alone)
}

/// Whether a screen that can show the glow is awake, the user's or, with
/// none of theirs connected, an Agent Display.
pub(super) fn awake() -> bool {
    cg::users_awake() || agents_alone().is_some()
}

static DEBUG_LID_CLOSED: AtomicBool = AtomicBool::new(false);

/// `debugAutonomy lidClosed`, e2e instance only: read as with the user's
/// screens gone from macOS's list. The glow still shows on them too, since
/// they are on.
pub(crate) fn debug_lid_closed(on: bool) {
    DEBUG_LID_CLOSED.store(on, Ordering::Relaxed);
}

pub(crate) fn debug_lid_is_closed() -> bool {
    DEBUG_LID_CLOSED.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn test_pass() -> Pass {
    test_publish(Place::Users([1].into()));
    pass().expect("the glow shows")
}

/// The glow shows on Agent Displays alone.
#[cfg(test)]
pub(crate) fn test_agents_alone() {
    test_publish(Place::Agents(Alone {
        displays: [6, 8].into(),
        change: cg::display_change_state().generation,
    }));
}

/// The glow shows at `place` and covers it as the displays are now.
#[cfg(test)]
fn test_publish(place: Place) {
    let covered = Some(cg::display_change_state().generation);
    publish(Shown { place, covered });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac::armed_hold::{LoanGate, LockId, TEST_LOCK, test_start_lock, unlock_id};
    use agent_screen_model::autonomy::Mode;
    use agent_screen_model::glow::place::SCREENS_CHANGED;
    use std::sync::mpsc;
    use std::time::Duration;

    fn users() -> Place {
        Place::Users([1].into())
    }

    fn agents(change: u64) -> Place {
        Place::Agents(Alone {
            displays: [6, 8].into(),
            change,
        })
    }

    fn gate_of(ok: &AtomicBool, lock_id: LockId) -> LoanGate<'_> {
        LoanGate {
            ok,
            lock_id,
            cover: pass().expect("the glow shows"),
        }
    }

    #[test]
    fn a_press_checked_before_the_glow_left_is_not_sent_after() {
        let _g = TEST_LOCK.lock();
        let lock_id = test_start_lock(Mode::Yolo);
        let ok = AtomicBool::new(true);
        let change = cg::display_change_state().generation;
        for place in [users(), agents(change)] {
            test_publish(place.clone());
            let gate = gate_of(&ok, lock_id);
            assert!(gate.post(|| {}));
            // Its last check passed; the glow leaves and comes back the same.
            replace(None, None, || {});
            assert!(!gate.post(|| panic!("sent without the glow")));
            test_publish(place);
            assert!(!gate.post(|| panic!("sent under a glow that left")));
        }
        assert!(gate_of(&ok, lock_id).post(|| {}));
        unlock_id(lock_id);
    }

    /// A press or a drag's next move found its target, then Accessibility
    /// hung while the displays changed and the glow came back on all of them.
    #[test]
    fn input_checked_before_a_display_change_is_not_sent_under_the_glow_after_it() {
        let _g = TEST_LOCK.lock();
        let lock_id = test_start_lock(Mode::Yolo);
        let ok = AtomicBool::new(true);
        for place in [|_| users(), agents] {
            test_publish(place(cg::display_change_state().generation));
            let gate = gate_of(&ok, lock_id);
            assert!(gate.post(|| {}));

            cg::test_display_change(true);
            assert!(!gate.post(|| panic!("sent while a display changes")));
            assert!(pass().is_none(), "no loan starts meanwhile");
            cg::test_display_change(false);
            assert!(!gate.post(|| panic!("sent before the glow followed")));
            assert!(pass().is_none(), "nor before the glow follows");

            test_publish(place(cg::display_change_state().generation));
            assert!(!gate.post(|| panic!("sent to where its target was")));
            assert!(gate_of(&ok, lock_id).post(|| {}), "the next loan runs");
        }
        unlock_id(lock_id);
    }

    #[test]
    fn a_cancelled_loan_moves_the_pointer_only_while_it_holds_the_input() {
        let _g = TEST_LOCK.lock();
        let lock_id = test_start_lock(Mode::Yolo);
        test_publish(users());
        let cancelled = AtomicBool::new(false);
        let gate = gate_of(&cancelled, lock_id);
        assert!(!gate.post(|| panic!("the loan is over")));
        assert!(gate.post_cancelled(|| {}), "off what it would drop on");

        cg::test_display_change(true);
        cg::test_display_change(false);
        test_publish(users());
        assert!(!gate.post_cancelled(|| panic!("where that was")));

        let gate = gate_of(&cancelled, lock_id);
        unlock_id(lock_id);
        assert!(!gate.post_cancelled(|| panic!("the pointer is the user's")));
    }

    #[test]
    fn a_glow_not_proven_to_cover_its_screens_starts_no_loan() {
        let _g = TEST_LOCK.lock();
        replace(Some(users()), None, || {});
        assert!(pass().is_none());
    }

    #[test]
    fn with_display_changes_unreported_nothing_is_proven_covered() {
        let _g = TEST_LOCK.lock();
        let now = cg::display_change_state();
        WATCHED.store(false, Ordering::SeqCst);
        assert_eq!(steady_since(now), None);
        WATCHED.store(true, Ordering::SeqCst);
        assert_eq!(steady_since(now), Some(now.generation));
        cg::test_display_change(true);
        assert_eq!(steady_since(cg::display_change_state()), None);
        cg::test_display_change(false);
        assert_eq!(steady_since(now), None, "a change came between");
        WATCHED.store(false, Ordering::SeqCst);
    }

    #[test]
    fn the_glow_leaves_only_after_the_press_on_its_way() {
        let _g = TEST_LOCK.lock();
        let lock_id = test_start_lock(Mode::Yolo);
        let ok = AtomicBool::new(true);
        test_pass();
        let gate = gate_of(&ok, lock_id);
        assert_eq!(gate.live(), Ok(()));
        let (posting, posts) = mpsc::channel();
        let (sent, order) = mpsc::channel();
        std::thread::scope(|scope| {
            let press = sent.clone();
            scope.spawn(move || {
                assert!(gate.post(|| {
                    posting.send(()).ok();
                    std::thread::sleep(Duration::from_millis(30));
                    press.send("press").ok();
                }));
            });
            posts.recv().expect("the press starts");
            replace(None, None, || {
                sent.send("window removed").ok();
            });
        });
        drop(sent);
        assert_eq!(
            order.iter().collect::<Vec<_>>(),
            ["press", "window removed"]
        );
        assert_eq!(gate.live(), Err(SCREENS_CHANGED), "nor any app activated");
        unlock_id(lock_id);
    }

    #[test]
    fn old_windows_go_once_input_is_off_or_the_new_ones_cover() {
        let _g = TEST_LOCK.lock();
        let kept = test_pass();
        leave_for(&users());
        test_publish(users());
        assert!(kept.stands(), "a rebuild that works doesn't stop input");
        replace(Some(users()), None, || assert!(!kept.stands()));

        let kept = test_pass();
        replace(None, None, || assert!(!kept.stands()));

        let kept = test_pass();
        leave_for(&agents(4));
        assert!(!kept.stands(), "the lid closed: input stops at once");
    }
}
