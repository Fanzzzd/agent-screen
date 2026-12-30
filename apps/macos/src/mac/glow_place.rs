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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

unsafe extern "C" {
    // Takes only an integer and answers from WindowServer's tables.
    safe fn CGDisplayIsAsleep(display: u32) -> u32;
}

/// Where the glow shows now.
static SHOWN: Mutex<Place> = Mutex::new(Place::Nowhere);

/// Counts how often what was allowed under the glow ended with it.
static ENDED: AtomicU64 = AtomicU64::new(0);

/// The glow shows on every display of `place`, or `Nowhere` when a screen
/// lacks it. Once this returns, nothing that `place` ends is still going
/// out: it waits for the event being posted, and `Pass` refuses the next.
pub(super) fn publish(place: Place) {
    let before = armed_hold::between_posts(|| {
        let mut shown = SHOWN.lock();
        if !shown.goes_on(&place) {
            ENDED.fetch_add(1, Ordering::SeqCst);
        }
        std::mem::replace(&mut *shown, place)
    });
    drop(before);
}

/// `place` is about to get windows of its own: what it ends stops now,
/// while the old windows still show.
pub(super) fn leave_for(place: &Place) {
    if !SHOWN.lock().goes_on(place) {
        publish(Place::Nowhere);
    }
}

/// `place`'s windows replace the ones shown: `remove_old` runs once input
/// is off, or the new windows cover all of `place`.
pub(super) fn replace(place: Option<Place>, remove_old: impl FnOnce()) {
    publish(place.unwrap_or_default());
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

impl Pass {
    /// Whether the glow never left since, and on Agent Displays, no display
    /// changed. Another display change under the user's screens is no reason
    /// to stop.
    pub(crate) fn stands(self) -> bool {
        self.stands_at(cg::display_change_state())
    }

    fn stands_at(self, now: cg::DisplayChangeState) -> bool {
        ENDED.load(Ordering::SeqCst) == self.ended
            && self
                .change
                .is_none_or(|change| !now.reconfiguring && now.generation == change)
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
    let steady = !before.reconfiguring && cg::display_change_state() == before;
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
    publish(Place::Users([1].into()));
    pass().expect("the glow shows")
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
            publish(place.clone());
            let gate = gate_of(&ok, lock_id);
            assert!(gate.post(|| {}));
            // Its last check passed; the glow leaves and comes back the same.
            publish(Place::Nowhere);
            assert!(!gate.post(|| panic!("sent without the glow")));
            publish(place);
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
    fn a_display_change_ends_a_pass_for_agent_displays_only() {
        let _g = TEST_LOCK.lock();
        publish(agents(4));
        let on_agents = pass().expect("the glow shows");
        assert!(on_agents.stands_at(at(4, false)));
        assert!(!on_agents.stands_at(at(4, true)));
        assert!(!on_agents.stands_at(at(5, false)));
        publish(agents(4));
        assert!(on_agents.stands_at(at(4, false)));
        publish(Place::Users([1].into()));
        assert!(!on_agents.stands_at(at(4, false)));

        let on_users = pass().expect("the glow shows");
        publish(Place::Users([1, 2].into()));
        assert!(on_users.stands_at(at(5, true)));
        publish(agents(5));
        assert!(!on_users.stands_at(at(5, false)));
        publish(Place::Nowhere);
        assert!(pass().is_none());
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
            replace(None, || {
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
        let kept = test_pass();
        leave_for(&users());
        replace(Some(users()), || assert!(kept.stands()));
        assert!(kept.stands(), "a rebuild that works doesn't stop input");
        replace(None, || assert!(!kept.stands()));

        let kept = test_pass();
        leave_for(&agents(4));
        assert!(!kept.stands(), "the lid closed: input stops at once");
    }
}
