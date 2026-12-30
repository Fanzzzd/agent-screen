//! Where the Red Glow shows, as any thread may ask right before a real
//! event goes out. The rule is `agent_screen_model::glow::place`; the main
//! thread shows the windows and publishes where (`native::show_glow`).
//!
//! `POST_GATE` -> `SHOWN` -> `{}`

use super::{armed_hold, cg};
use crate::model::DisplayId;
use agent_screen_model::glow::place::{self, Alone, Online, Place, Reading};
use agent_screen_model::model::DisplayRole;
use parking_lot::Mutex;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

unsafe extern "C" {
    // Takes only an integer and answers from WindowServer's tables.
    safe fn CGDisplayIsAsleep(display: u32) -> u32;
}

/// Where the glow shows now.
static SHOWN: Mutex<Place> = Mutex::new(Place::Nowhere);

/// Counts how often what was allowed under the glow ended with it.
static ENDED: AtomicU64 = AtomicU64::new(0);

/// The display change after which the glow was last seen on every screen it
/// belongs on, or `NO_CHANGE`.
static COVERED: AtomicU64 = AtomicU64::new(NO_CHANGE);
const NO_CHANGE: u64 = u64::MAX;

/// The display change AppKit last told of the screens after.
static APPKIT_KNOWS: AtomicU64 = AtomicU64::new(NO_CHANGE);

/// How long after a display change AppKit's screens count as current with
/// no word from it: some changes never reach it.
pub(crate) const APPKIT_LAG: Duration = Duration::from_millis(500);

/// How long a loan on the user's screens waits for the glow to cover them
/// again after a display change.
const REGLOW: Duration = Duration::from_millis(1500);

/// The glow shows on every display of `place`, or `Nowhere` when a screen
/// lacks it, as of display change `covered`, None when that isn't known.
/// Once this returns, nothing that `place` ends is still going out: it waits
/// for the event being posted, and `Pass` refuses the next.
fn publish(place: Place, covered: Option<u64>) {
    let before = armed_hold::between_posts(|| {
        let mut shown = SHOWN.lock();
        if !shown.goes_on(&place) {
            ENDED.fetch_add(1, Ordering::SeqCst);
        }
        COVERED.store(covered.unwrap_or(NO_CHANGE), Ordering::SeqCst);
        std::mem::replace(&mut *shown, place)
    });
    drop(before);
}

/// AppKit told of a change to the screens. Main thread, as AppKit does.
pub(super) fn appkit_changed() {
    let now = cg::display_change_state();
    if !now.reconfiguring {
        APPKIT_KNOWS.store(now.generation, Ordering::SeqCst);
    }
}

/// Whether a display changed since the glow was last seen to cover its
/// screens, so it must be shown again before more input goes out.
pub(crate) fn outdated() -> bool {
    let now = cg::display_change_state();
    now.reconfiguring || COVERED.load(Ordering::SeqCst) != now.generation
}

/// The display change `place` covers when AppKit's screens, which it was
/// read from after `since`, are still those connected.
fn covered_change(place: &Place, since: cg::DisplayChangeState) -> Option<u64> {
    let current = APPKIT_KNOWS.load(Ordering::SeqCst) == since.generation
        || !cg::displays_changed_within(APPKIT_LAG);
    let connected = match place {
        Place::Nowhere => return None,
        Place::Users(users) => cg::try_online()?
            .into_iter()
            .collect::<BTreeSet<_>>()
            .is_superset(users),
        Place::Agents(_) => true,
    };
    (current && connected && !since.reconfiguring && cg::display_change_state() == since)
        .then_some(since.generation)
}

/// `place` is about to get windows of its own: what it ends stops now,
/// while the old windows still show.
pub(super) fn leave_for(place: &Place) {
    if !SHOWN.lock().goes_on(place) {
        publish(Place::Nowhere, None);
    }
}

/// `place`'s windows, for the screens read after `since`, replace the ones
/// shown: `remove_old` runs once input is off, or the new windows cover all
/// of `place`.
pub(super) fn replace(
    place: Option<Place>,
    since: cg::DisplayChangeState,
    remove_old: impl FnOnce(),
) {
    let place = place.unwrap_or_default();
    let covered = covered_change(&place, since);
    publish(place, covered);
    remove_old();
}

/// What one loan was allowed under, asked under `POST_GATE` as each of its
/// events goes out. Only reads atomics.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pass {
    ended: u64,
    /// The display change the glow on Agent Displays belongs to.
    change: Option<u64>,
}

/// How a pass stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    /// The glow covers the screens as they are now.
    Stands,
    /// A display changed, and the glow on the user's screens isn't yet known
    /// to cover them all again.
    Outdated,
    Ended,
}

impl Pass {
    /// Whether an event may go out now: the glow never left since, and
    /// covers the screens as of the latest display change. On Agent
    /// Displays any display change ends the pass.
    pub(crate) fn stands(self) -> bool {
        self.standing_at(cg::display_change_state()) == Standing::Stands
    }

    /// Whether only a display change the glow hasn't followed yet stops it.
    fn outdated(self) -> bool {
        self.standing_at(cg::display_change_state()) == Standing::Outdated
    }

    pub(crate) fn ended(self) -> bool {
        self.standing_at(cg::display_change_state()) == Standing::Ended
    }

    fn standing_at(self, now: cg::DisplayChangeState) -> Standing {
        let same = |change| !now.reconfiguring && now.generation == change;
        if ENDED.load(Ordering::SeqCst) != self.ended
            || self.change.is_some_and(|change| !same(change))
        {
            Standing::Ended
        } else if same(COVERED.load(Ordering::SeqCst)) {
            Standing::Stands
        } else {
            Standing::Outdated
        }
    }

    /// Wait for the glow to follow a display change, for up to `REGLOW`
    /// while `go_on`. Never under `POST_GATE`: the caller checks everything
    /// anew after it.
    pub(crate) fn wait(self, go_on: impl Fn() -> bool) {
        let until = Instant::now() + REGLOW;
        while self.outdated() && go_on() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// A pass for a loan that starts under the glow as it shows now, or None
/// with the glow on no screen.
pub(crate) fn pass() -> Option<Pass> {
    let shown = SHOWN.lock();
    let change = match &*shown {
        Place::Nowhere => return None,
        Place::Users(_) => None,
        Place::Agents(alone) => Some(alone.change),
    };
    Some(Pass {
        ended: ENDED.load(Ordering::SeqCst),
        change,
    })
}

/// Whether macOS tells of display changes. Without that the lid could close
/// unseen, so the glow never shows on Agent Displays instead.
static WATCHED: AtomicBool = AtomicBool::new(false);

/// `cg::watch_display_changes`, whose failure this module accounts for.
pub(crate) fn watch_display_changes() {
    let watched = cg::watch_display_changes();
    if !watched {
        tracing::warn!("macOS doesn't report display changes; no real input with the lid closed");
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
    let steady = WATCHED.load(Ordering::SeqCst)
        && !before.reconfiguring
        && cg::display_change_state() == before;
    place::agents_alone(Some(Reading {
        online: &online,
        active: &active,
        change: steady.then_some(before.generation),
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

/// Why real input to `target` must not go now, as far as the glow and the
/// displays go. Read right before each event.
pub(super) fn lapse(target: DisplayId) -> Option<&'static str> {
    let place = SHOWN.lock().clone();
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

/// The glow shows at `place` and covers it as the displays are now.
#[cfg(test)]
fn test_publish(place: Place) {
    publish(place, Some(cg::display_change_state().generation));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac::armed_hold::{LoanGate, LockId, TEST_LOCK, test_start_lock, unlock_id};
    use agent_screen_model::autonomy::Mode;
    use std::sync::mpsc;
    use std::time::Duration;

    fn at(generation: u64, reconfiguring: bool) -> cg::DisplayChangeState {
        cg::DisplayChangeState {
            generation,
            reconfiguring,
        }
    }

    fn agents(change: u64) -> Place {
        Place::Agents(Alone {
            displays: [6, 8].into(),
            change,
        })
    }

    #[test]
    fn a_press_checked_before_the_glow_left_is_not_sent_after() {
        let _g = TEST_LOCK.lock();
        let lock_id = test_start_lock(Mode::Yolo);
        let ok = AtomicBool::new(true);
        let change = cg::display_change_state().generation;
        for place in [Place::Users([1].into()), agents(change)] {
            test_publish(place.clone());
            let gate = gate_of(&ok, lock_id);
            assert!(gate.post(|| {}));
            // Its last check passed; the glow leaves and comes back the same.
            publish(Place::Nowhere, None);
            assert!(!gate.post(|| panic!("sent without the glow")));
            test_publish(place);
            assert!(!gate.post(|| panic!("sent under a glow that left")));
        }
        assert!(gate_of(&ok, lock_id).post(|| {}));
        unlock_id(lock_id);
    }

    fn gate_of(ok: &AtomicBool, lock_id: LockId) -> LoanGate<'_> {
        LoanGate {
            ok,
            lock_id,
            cover: pass().expect("the glow shows"),
        }
    }

    #[test]
    fn a_display_change_ends_a_pass_for_agent_displays() {
        let _g = TEST_LOCK.lock();
        publish(agents(4), Some(4));
        let pass = pass().expect("the glow shows");
        assert_eq!(pass.standing_at(at(4, false)), Standing::Stands);
        assert_eq!(pass.standing_at(at(4, true)), Standing::Ended);
        assert_eq!(pass.standing_at(at(5, false)), Standing::Ended);
        publish(agents(4), Some(4));
        assert_eq!(pass.standing_at(at(4, false)), Standing::Stands);
        publish(Place::Users([1].into()), Some(4));
        assert_eq!(pass.standing_at(at(4, false)), Standing::Ended);
    }

    /// The lid closes after a press's last check: CoreGraphics tells of it
    /// before the glow, shown for the screens before, follows.
    #[test]
    fn a_display_change_holds_a_pass_until_the_glow_covers_the_users_screens_again() {
        let _g = TEST_LOCK.lock();
        let users = |ids: &[u32]| Place::Users(ids.iter().copied().collect());
        publish(users(&[1]), Some(4));
        let pass = pass().expect("the glow shows");
        assert_eq!(pass.standing_at(at(4, false)), Standing::Stands);
        assert_eq!(pass.standing_at(at(5, true)), Standing::Outdated);
        assert_eq!(pass.standing_at(at(6, false)), Standing::Outdated);
        publish(users(&[1]), None);
        assert_eq!(pass.standing_at(at(6, false)), Standing::Outdated);
        publish(users(&[1, 2]), Some(6));
        assert_eq!(pass.standing_at(at(6, false)), Standing::Stands);
        publish(agents(7), Some(7));
        assert_eq!(pass.standing_at(at(7, false)), Standing::Ended);
        publish(Place::Nowhere, None);
        assert!(super::pass().is_none());
    }

    #[test]
    fn input_under_an_outdated_glow_waits_and_then_goes_on_or_stops() {
        let _g = TEST_LOCK.lock();
        let lock_id = test_start_lock(Mode::Yolo);
        let ok = AtomicBool::new(true);
        let users = || Place::Users([1].into());
        publish(users(), None);
        let gate = gate_of(&ok, lock_id);
        assert!(!gate.post(|| panic!("sent under an outdated glow")));
        assert!(gate.cover.outdated());

        let began = Instant::now();
        gate.cover.wait(|| false);
        assert!(began.elapsed() < REGLOW, "a cancelled loan doesn't wait");
        assert!(gate.cover.outdated());

        for (place, goes_on) in [(users(), true), (Place::Nowhere, false)] {
            publish(users(), None);
            let gate = gate_of(&ok, lock_id);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    std::thread::sleep(Duration::from_millis(30));
                    test_publish(place);
                });
                gate.cover.wait(|| gate.valid());
            });
            assert!(!gate.cover.outdated());
            assert_eq!(gate.goes_on(), goes_on);
            assert_eq!(gate.post(|| {}), goes_on);
        }
        unlock_id(lock_id);
    }

    /// AppKit still lists a screen that macOS no longer has online, as right
    /// after the lid closes.
    #[test]
    fn the_glow_covers_no_screen_that_is_gone() {
        let _g = TEST_LOCK.lock();
        let now = cg::display_change_state();
        APPKIT_KNOWS.store(now.generation, Ordering::SeqCst);
        let gone = Place::Users([u32::MAX - 7].into());
        assert_eq!(covered_change(&gone, now), None);
        assert_eq!(covered_change(&Place::Nowhere, now), None);
        assert_eq!(
            covered_change(&agents(now.generation), now),
            Some(now.generation)
        );
        let earlier = at(now.generation.wrapping_sub(1), false);
        assert_eq!(covered_change(&agents(0), earlier), None);
    }

    #[test]
    fn the_glow_leaves_only_after_the_press_on_its_way() {
        let _g = TEST_LOCK.lock();
        let lock_id = test_start_lock(Mode::Yolo);
        let pass = test_pass();
        let (posting, posts) = mpsc::channel();
        let (sent, order) = mpsc::channel();
        std::thread::scope(|scope| {
            let press = sent.clone();
            scope.spawn(move || {
                let ok = AtomicBool::new(true);
                let gate = LoanGate {
                    ok: &ok,
                    lock_id,
                    cover: pass,
                };
                assert!(gate.post(|| {
                    posting.send(()).ok();
                    std::thread::sleep(Duration::from_millis(30));
                    press.send("press").ok();
                }));
            });
            posts.recv().expect("the press starts");
            replace(None, cg::display_change_state(), || {
                sent.send("window removed").ok();
            });
        });
        drop(sent);
        assert_eq!(
            order.iter().collect::<Vec<_>>(),
            ["press", "window removed"]
        );
        unlock_id(lock_id);
    }

    #[test]
    fn old_windows_go_once_input_is_off_or_the_new_ones_cover() {
        let _g = TEST_LOCK.lock();
        let users = || Place::Users([1].into());
        let now = cg::display_change_state();
        let kept = test_pass();
        leave_for(&users());
        replace(Some(users()), now, || {
            assert_ne!(kept.standing_at(now), Standing::Ended);
        });
        test_publish(users());
        assert!(kept.stands(), "a rebuild that works doesn't stop input");
        replace(None, now, || assert!(!kept.stands()));

        let kept = test_pass();
        leave_for(&agents(4));
        assert!(!kept.stands(), "the lid closed: input stops at once");
    }
}
