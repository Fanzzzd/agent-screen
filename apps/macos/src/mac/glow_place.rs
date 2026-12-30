//! Where the Red Glow shows, as any thread may ask right before a real
//! event goes out. The rule is `agent_screen_model::glow::place`; the main
//! thread shows the windows and publishes where (`native::show_glow`).

use super::cg;
use crate::model::DisplayId;
use agent_screen_model::glow::place::{self, Alone, Online, Place, Reading};
use agent_screen_model::model::DisplayRole;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

unsafe extern "C" {
    // Takes only an integer and answers from WindowServer's tables.
    safe fn CGDisplayIsAsleep(display: u32) -> u32;
}

/// Where the glow shows now.
static SHOWN: Mutex<Place> = Mutex::new(Place::Nowhere);

/// The glow shows on every display of `place`. `Nowhere` before any of its
/// windows goes, and when a screen lacks it, though some windows may show.
pub(super) fn publish(place: Place) {
    *SHOWN.lock() = place;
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
