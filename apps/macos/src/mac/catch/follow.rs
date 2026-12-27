//! AeroSpace files a new window in the user's focused workspace, whatever
//! its position, and lays it out there a moment later. A follower waits
//! until AeroSpace knows the window and has it on its display again.

use super::MoveGuard;
use super::authority::{Authority, Errand};
use crate::mac::aerospace::{self, AeroSpace};
use crate::mac::{claims, windows};
use crate::model::{DisplayId, WindowTarget};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// How long to wait before each look, 630 ms in all.
const LOOKS: [u64; 6] = [10, 20, 40, 80, 160, 320];

/// Where a window belongs.
pub(super) struct Place {
    pub(super) window: WindowTarget,
    pub(super) display: DisplayId,
    /// The display's screen name.
    pub(super) screen: String,
    /// The app put the window where it is: have AeroSpace file it under the
    /// display, and write no position of our own (#702).
    pub(super) anchored: bool,
}

/// Follow the window on a thread of its own, until `errand` is void or
/// `can_move` says no (#413). None when AeroSpace leaves it alone.
pub(super) fn follow(
    place: Place,
    authority: &Arc<Authority>,
    errand: Errand,
    can_move: Option<MoveGuard>,
) -> Option<JoinHandle<()>> {
    // With ignored-monitors, AeroSpace leaves the window alone.
    if !authority.allows(&errand) || aerospace::ignores_now() {
        return None;
    }
    let aerospace = AeroSpace::current()?;
    let authority = Arc::clone(authority);
    Some(std::thread::spawn(move || {
        let id = place.window.window_id;
        let may =
            || can_move.as_ref().is_none_or(|guard| guard()) && not_elsewhere(id, place.display);
        run(
            &authority,
            &errand,
            &may,
            || {
                let (monitor, _) = aerospace.whereabouts(id).ok()??;
                tracing::debug!("catch: AeroSpace first had window {id} on {monitor}");
                Some(monitor != place.screen)
            },
            |still| {
                let moved = if place.anchored {
                    windows::file_for_agent_if(place.window, &place.screen, still)
                } else {
                    windows::place_for_agent_if(
                        place.window,
                        place.display,
                        Some(&place.screen),
                        still,
                    )
                };
                if let Err(error) = moved {
                    tracing::debug!("catch: moving window {id} after AeroSpace: {error}");
                }
            },
        );
    }))
}

/// Whether no other display has claimed the window since, as when
/// `place_window` took it on to one.
pub(super) fn not_elsewhere(window: u32, display: DisplayId) -> bool {
    claims::display_of(window).is_none_or(|on| on == display)
}

/// `astray` says whether AeroSpace has the window on another monitor, None
/// while it doesn't know it. `bring` checks its guard again right before it
/// moves the window.
fn run(
    authority: &Authority,
    errand: &Errand,
    may: &dyn Fn() -> bool,
    mut astray: impl FnMut() -> Option<bool>,
    bring: impl FnOnce(&dyn Fn() -> bool),
) {
    let still = || authority.allows(errand) && may();
    for wait in LOOKS {
        if !still() {
            return;
        }
        if let Some(astray) = astray() {
            if astray && still() {
                bring(&still);
            }
            return;
        }
        if !authority.wait(errand, Duration::from_millis(wait)) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::authority::tests::{on_first, turn_to_second};
    use super::*;
    use std::cell::Cell;

    /// Follow a window AeroSpace files under the user's monitor by its
    /// third look, with `meanwhile` run at the second. Returns whether the
    /// follower moved it.
    fn moves(onto: DisplayId, meanwhile: impl Fn(&Authority)) -> bool {
        let authority = on_first();
        let (looks, moved) = (Cell::new(0), Cell::new(false));
        run(
            &authority,
            &authority.aim().errand_on(onto),
            &|| true,
            || {
                looks.set(looks.get() + 1);
                if looks.get() == 2 {
                    meanwhile(&authority);
                }
                (looks.get() == 3).then_some(true)
            },
            |still| moved.set(still()),
        );
        moved.get()
    }

    #[test]
    fn a_window_aerospace_took_goes_back_to_its_display() {
        assert!(moves(1, |_| {}));
        assert!(moves(2, |_| {}), "or to the sibling its app opened it on");
    }

    #[test]
    fn a_follower_of_the_display_before_moves_nothing_back() {
        assert!(!moves(1, turn_to_second));
        assert!(!moves(1, Authority::end));
        assert!(!moves(2, Authority::end));
        assert!(moves(2, turn_to_second), "the app came to the sibling");
    }

    /// The app goes on while AeroSpace answers, or as the move begins.
    #[test]
    fn a_retarget_is_seen_right_before_the_move() {
        let authority = on_first();
        let errand = authority.aim().errand();
        let answered = || {
            turn_to_second(&authority);
            Some(true)
        };
        run(&authority, &errand, &|| true, answered, |_| {
            panic!("moved for the display before")
        });
        let errand = authority.aim().errand();
        run(
            &authority,
            &errand,
            &|| true,
            || Some(true),
            |still| {
                assert!(still());
                turn_to_second(&authority);
                assert!(!still());
            },
        );
    }

    #[test]
    fn a_window_aerospace_has_right_is_left_alone() {
        let authority = on_first();
        let errand = authority.aim().errand();
        run(
            &authority,
            &errand,
            &|| true,
            || Some(false),
            |_| panic!("moved a window that was in place"),
        );
    }
}
