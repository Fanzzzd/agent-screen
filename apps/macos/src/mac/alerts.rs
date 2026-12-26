//! macOS's own prompts, such as a keychain password request, an Apple
//! Account sign-in alert or an app's web sign-in consent, belong to the
//! user. macOS can put one on an Agent Display, where the user doesn't see
//! it, Viewer clicks may not reach it, and an agent could answer it, or on
//! AeroSpace's closet, where no one sees it. `send_home` moves them to the
//! user's main display; `prompt_at` finds one under an agent's click. The
//! hosts are `agent_screen_model::alerts`.

use super::cg;
use crate::model::{DisplayId, Rect};
use agent_screen_model::stranding::{Placement, Return};
use std::collections::BTreeSet;

/// AeroSpace's closet displays online now.
pub(crate) fn closets() -> Vec<DisplayId> {
    cg::online()
        .into_iter()
        .filter(|&d| cg::is_closet(d))
        .collect()
}

/// Whether a window of process `pid`, listed as `owner`, is a prompt.
fn is_prompt(pid: i32, owner: &str) -> bool {
    agent_screen_model::alerts::is_prompt(super::app::bundle_id(pid).as_deref(), owner)
}

/// Prompt windows on screen, brought back from where a window manager parked
/// them (`alerts::sends_home`). `send_home` holds it while it moves windows.
static UNPARKED: parking_lot::Mutex<BTreeSet<u32>> = parking_lot::Mutex::new(BTreeSet::new());

/// Move prompts off `displays` and AeroSpace's closet to the middle of the
/// main display, or another of the user's while an Agent Display is main.
/// While agents may answer prompts, one a window manager parked past a
/// screen's edge comes back too. The ones moved, as "owner window" for the
/// log. Blocking.
pub(crate) fn send_home(displays: &[DisplayId]) -> Vec<String> {
    let agents: Vec<Rect> = displays.iter().copied().map(cg::display_bounds).collect();
    let closet: Vec<Rect> = closets().into_iter().map(cg::display_bounds).collect();
    let in_view = crate::autonomy::agents_answer_prompts().then(super::activity::displays_in_view);
    if agents.is_empty() && closet.is_empty() && in_view.is_none() {
        return Vec::new();
    }
    let mut moved = Vec::new();
    let mut unparked = UNPARKED.lock();
    let windows = cg::on_screen_windows();
    unparked.retain(|&id| windows.iter().any(|w| w.target.window_id == id));
    for window in windows {
        let mid = window.bounds.mid();
        let parked = closet.iter().any(|a| a.contains(mid))
            || in_view
                .as_ref()
                .is_some_and(|displays| past_an_edge(&window, displays));
        if !parked && !agents.iter().any(|a| a.contains(mid)) {
            continue;
        }
        let id = window.target.window_id;
        let before = parked && unparked.contains(&id);
        if !agent_screen_model::alerts::sends_home(parked, before) {
            continue;
        }
        if !is_prompt(window.target.pid, &window.owner_name) {
            continue;
        }
        let Some(element) = super::ax::window_element(window.target) else {
            tracing::warn!(
                "{} window {} is on an agent display or the closet and accessibility can't reach it",
                window.owner_name,
                window.target.window_id
            );
            continue;
        };
        // Centered, its title bar clear of the menu bar, where its middle is
        // clear. An Agent Display made main, as with the lid closed, is no
        // home: the prompt waits.
        let placement = Placement::BelowTop {
            size: (window.bounds.width, window.bounds.height),
            inset: 40.0,
        };
        let Return::Placed { frame, .. } = cg::return_to(placement) else {
            continue;
        };
        let moving = super::claims::moving(id);
        let placed = super::ax::set_position(&element, frame.x, frame.y);
        drop(moving);
        if placed {
            if parked {
                unparked.insert(id);
            }
            moved.push(format!("{} {}", window.owner_name, window.target.window_id));
        }
    }
    moved
}

/// Whether a window large enough to use is out of view of `displays`.
fn past_an_edge(window: &cg::WindowInfo, displays: &[Rect]) -> bool {
    use agent_screen_model::regather::{MIN_VISIBLE_HEIGHT, MIN_VISIBLE_WIDTH, stranded};
    let frame = window.bounds;
    (0..1000).contains(&window.layer)
        && frame.width >= MIN_VISIBLE_WIDTH
        && frame.height >= MIN_VISIBLE_HEIGHT
        && stranded(frame, displays)
}

/// Whether `target` is a macOS prompt's window, as "owner window".
pub(crate) fn prompt_window(target: crate::model::WindowTarget) -> Option<String> {
    let w = cg::on_screen_where(|pid, _, _| pid == target.pid)
        .into_iter()
        .find(|w| w.target.window_id == target.window_id)?;
    is_prompt(w.target.pid, &w.owner_name)
        .then(|| format!("{} {}", w.owner_name, w.target.window_id))
}

/// The prompt that is the top window at global point `at`, as "owner
/// window", if one is: a press there would answer it.
pub(crate) fn prompt_at(at: (f64, f64)) -> Option<String> {
    // Only the windows at the point are described, as on every click.
    let top =
        cg::on_screen_where(|_, layer, bounds| (0..1000).contains(&layer) && bounds.contains(at))
            .into_iter()
            .next()?;
    is_prompt(top.target.pid, &top.owner_name)
        .then(|| format!("{} {}", top.owner_name, top.target.window_id))
}
