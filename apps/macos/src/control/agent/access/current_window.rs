//! Rechecks a requested window's location and Autonomy Mode after a wait.

use super::request::transit_in_use;
use crate::control::off;
use crate::core::Core;
use crate::mac::{app, windows};
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::{autonomy, held::Held};
use gpui::{AsyncApp, Entity};

/// Where a window `place_window` asked for is when the user answers.
pub(in crate::control::agent) enum Now {
    Gone,
    /// On the asking display already.
    Here,
    Held(Held),
    /// On the user's screen, and no other session holds it.
    Users(windows::Window),
    /// On one of the asker's own other displays, or a display no session
    /// uses.
    Unheld,
}

/// Where window `target` is now, as the session of display `id` sees it.
pub(in crate::control::agent) async fn where_now(
    core: &Entity<Core>,
    id: DisplayId,
    target: WindowTarget,
    cx: &mut AsyncApp,
) -> Now {
    // A window on the Transit Display is the user's, as one stuck on a
    // spare is (ADR 0031), as `place_window_action` reads it.
    // So is one on an Agent Display no session holds (ADR 0017).
    let (known, spares): (Vec<DisplayId>, Vec<DisplayId>) = core.read_with(cx, |c, _| {
        let transit = c.displays.transit.display;
        let unheld = c.displays.unheld_ids();
        (
            c.displays
                .virtual_displays()
                .map(|d| d.id)
                .filter(|&d| Some(d) != transit && !unheld.contains(&d))
                .collect(),
            c.spare_ids()
                .into_iter()
                .chain(transit)
                .chain(unheld.iter().copied())
                .collect(),
        )
    });
    let window = target.window_id;
    let (on, found) = off(cx, move || {
        for o in known {
            if let Some(w) = windows::on_display(o)
                .into_iter()
                .find(|w| w.target.window_id == window)
            {
                return (Some(o), Some(w));
            }
        }
        let w = windows::all()
            .into_iter()
            .find(|w| w.target.window_id == window)
            .filter(|w| {
                windows::display_role(w).accepts_window_request()
                    || windows::on_any(&w.bounds, &spares)
            })
            .or_else(|| {
                // Include put-away windows that candidate discovery
                // (`put_away_candidates`) can bring out unseen so Hand Over
                // and mode wakeups bring them out instead of calling them
                // closed (#414, #413).
                windows::put_away(|w| {
                    w.target.window_id == window
                        && w.layer == 0
                        && (windows::display_role(w).accepts_window_request()
                            || windows::on_any(&w.bounds, &spares))
                })
                .into_iter()
                .find(|(_, why)| why.recoverable())
                .map(|(w, _)| w)
            });
        (None, w)
    })
    .await;
    match (on, found) {
        (Some(o), _) if o == id => Now::Here,
        (Some(o), Some(_)) => core
            .read_with(cx, |c, _| {
                c.displays.held_by_at(id, target, Some(o), c.elapsed_ms())
            })
            .map_or(Now::Unheld, Now::Held),
        (None, Some(w)) => core
            .read_with(cx, |c, _| {
                c.displays.held_by_at(id, target, None, c.elapsed_ms())
            })
            .map_or(Now::Users(w), Now::Held),
        _ => Now::Gone,
    }
}

/// Live Autonomy Mode, target subject, and user hands for a window (#414).
pub(in crate::control::agent) async fn window_autonomy_state(
    core: &Entity<Core>,
    target: WindowTarget,
    check_user_activity: bool,
    cx: &mut AsyncApp,
) -> (
    autonomy::Mode,
    autonomy::Subject,
    agent_screen_model::user_activity::Hands,
) {
    let (bundle, mut hands, in_use, pressed) = off(cx, move || {
        let bundle = app::bundle_id(target.pid);
        let hands = crate::mac::activity::hands();
        let (in_use, pressed) = if check_user_activity {
            (
                crate::mac::activity::in_use(target.window_id),
                crate::mac::activity::pressed_on(target.window_id),
            )
        } else {
            (false, false)
        };
        (bundle, hands, in_use, pressed)
    })
    .await;
    // Sample mode and `unrestricted` AFTER awaiting off-thread reads so rapid
    // mode toggles (e.g. Ask -> YOLO -> Ask) never act on a stale mode (#414).
    let mode = crate::autonomy::mode();
    hands.unrestricted = crate::autonomy::unrestricted();
    let subject = core.read_with(cx, |c, _| autonomy::Subject {
        protected: c.autonomy.protected(bundle.as_deref()),
        kept: c.autonomy.kept.contains(target.window_id),
        in_use: if check_user_activity {
            transit_in_use(c, target.window_id).unwrap_or(in_use)
        } else {
            false
        },
        pressed,
    });
    (mode, subject, hands)
}
