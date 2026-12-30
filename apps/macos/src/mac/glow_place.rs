//! Where the Red Glow shows, as any thread may ask right before a real
//! event goes out. The rule is `agent_screen_model::glow::place`; the main
//! thread shows the windows and publishes where (`native::show_glow`).

use super::cg;
use crate::model::DisplayId;
use agent_screen_model::glow::place::{self, Online, Place};
use agent_screen_model::model::DisplayRole;
use parking_lot::Mutex;
use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

unsafe extern "C" {
    // Takes only an integer and answers from WindowServer's tables.
    safe fn CGDisplayIsAsleep(display: u32) -> u32;
}

/// The glow as it shows now: where, and its windows.
#[derive(Default)]
struct Shown {
    place: Place,
    windows: HashSet<u32>,
}

static SHOWN: Mutex<Option<Shown>> = Mutex::new(None);

/// The glow shows on every display of `place` with `windows`. `Nowhere`
/// when a screen lacks it, though some of its windows may show.
pub(super) fn publish(place: Place, windows: HashSet<u32>) {
    *SHOWN.lock() = Some(Shown { place, windows });
}

/// The glow's windows, which pictures of an Agent Display leave out.
pub(super) fn windows() -> HashSet<u32> {
    SHOWN
        .lock()
        .as_ref()
        .map(|shown| shown.windows.clone())
        .unwrap_or_default()
}

/// The Agent Displays the glow shows on with no screen of the user's
/// connected, read now (`place::agents_alone`).
pub(crate) fn agents_alone() -> BTreeSet<DisplayId> {
    let Some(mut online) = cg::try_online() else {
        return BTreeSet::new();
    };
    if debug_lid_is_closed() {
        online.retain(|&id| cg::is_agent_screen(id));
    }
    let active = cg::active_displays();
    let online: Vec<Online> = online
        .into_iter()
        .map(|id| Online {
            id,
            role: role(id),
            lit: active.contains(&id) && CGDisplayIsAsleep(id) == 0,
        })
        .collect();
    place::agents_alone(Some(&online))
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
    let place = SHOWN
        .lock()
        .as_ref()
        .map(|shown| shown.place.clone())
        .unwrap_or_default();
    place.lapse(target, cg::users_awake, agents_alone)
}

/// Whether a screen that can show the glow is awake, the user's or, with
/// none of theirs connected, an Agent Display.
pub(super) fn awake() -> bool {
    cg::users_awake() || !agents_alone().is_empty()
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
