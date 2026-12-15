//! App windows as the agent sees them, and moving them between displays.

mod lanes;
mod placement;
mod presence;
mod recovery;
mod restore;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) use lanes::Lanes;
pub(crate) use lanes::{
    NOW_ON_SCREEN, SpaceMove, in_window_lane, is_users, move_to_space_unless_returned_if,
    place_for_agent, place_for_agent_if, place_from_review_if, place_handed_over_if,
    place_stranded_on_review_if, put_back_unless_returned, put_back_unless_returned_if,
    raise_on_display_if, recover_own_if, return_home, return_reopened_if, still_stray_on_space,
    times_returned, try_in_window_lane, write_frame_unless_returned,
};
pub(crate) use placement::{keep_inside, keep_inside_window_if, place_if, place_returning};
#[cfg(test)]
pub(crate) use presence::physically_occupied_displays;
pub(crate) use presence::{
    counts, counts_and_physical, filter_on_display, forget_seen, has_record_serial,
    held_off_screen, menus_after_input, menus_on, on_display, on_user_display,
    online_display_areas, physical_display_of, physically_on_display, presence,
    record_serials_handle, recorded_owner, recorded_owners_handle, recorded_owners_snapshot,
    seen_on, space_eligible_handle, space_eligible_owner, window_presence,
};
pub(crate) use presence::{is_unheld_display, unheld_handle};
pub(crate) use recovery::{Recovered, app_state, recover_if};
pub(crate) use restore::{PutBackError, put_back};

use super::aerospace::AeroSpace;
use super::{ax, cg};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::placement::PutAway;
use agent_screen_model::{bring_out, give_list};
use presence::other_displays;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug)]
pub(crate) struct Window {
    pub target: WindowTarget,
    pub app: String,
    pub title: String,
    /// Display-relative bounds for windows on a display, global otherwise.
    pub bounds: Rect,
    /// Window level: 0 for documents, 3 for floating panels, 8 for modal
    /// panels and alerts.
    pub layer: i64,
    /// True when the window belongs to an Agent Display via an active record
    /// while its global frame currently sits outside that display's viewport.
    pub off_display: bool,
}

impl Window {
    fn kind_str(&self) -> &'static str {
        match self.layer {
            0 => "window",
            l if l >= 8 => "dialog",
            _ => "panel",
        }
    }

    pub(crate) fn json(&self) -> Value {
        json!({
            "windowId": self.target.window_id,
            "app": self.app,
            "title": self.title,
            "x": crate::num::trunc_i64(self.bounds.x),
            "y": crate::num::trunc_i64(self.bounds.y),
            "width": crate::num::trunc_i64(self.bounds.width),
            "height": crate::num::trunc_i64(self.bounds.height),
            "kind": self.kind_str(),
        })
    }

    /// JSON for `listWindows` of a window the display holds that shows
    /// nowhere now, with why (`Presence::off_screen`): no bounds, since it
    /// has none on the display.
    pub(crate) fn off_screen_json(&self, why: &str) -> Value {
        json!({
            "windowId": self.target.window_id,
            "app": self.app,
            "title": self.title,
            "kind": self.kind_str(),
            "offScreen": why,
        })
    }

    /// JSON serialized for `listWindows` on an Agent Display (`M2`): omits
    /// misleading coordinates and sets `offDisplay: true` when a recorded
    /// window sits outside its display's viewport.
    pub(crate) fn display_json(&self, scale: f64) -> Value {
        if self.off_display {
            json!({
                "windowId": self.target.window_id,
                "app": self.app,
                "title": self.title,
                "kind": self.kind_str(),
                "offDisplay": true,
            })
        } else {
            json!({
                "windowId": self.target.window_id,
                "app": self.app,
                "title": self.title,
                "x": crate::num::trunc_i64((self.bounds.x * scale).round()),
                "y": crate::num::trunc_i64((self.bounds.y * scale).round()),
                "width": crate::num::trunc_i64((self.bounds.width * scale).round()),
                "height": crate::num::trunc_i64((self.bounds.height * scale).round()),
                "kind": self.kind_str(),
            })
        }
    }
}

/// A window held by its title bar: a drag moves it, inside its display.
/// Posted events can't move a window. WindowServer takes a title-bar drag
/// to the real pointer, and while the user's button is down that is on
/// their own screen.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Grab {
    pub target: WindowTarget,
    frame: Rect,
    from: (f64, f64),
    display: DisplayId,
    /// The display's global bounds at the press: refreshed from `display` if
    /// the display moves mid-drag.
    area: Rect,
}

impl Grab {
    /// The window on display `id` whose title bar is at a global point,
    /// held there. A user window that only overhangs the display is never
    /// taken.
    pub(crate) fn on_display(id: DisplayId, at: (f64, f64)) -> Option<Self> {
        let area = cg::display_bounds(id);
        let window = on_display(id)
            .into_iter()
            .map(|w| Window {
                bounds: w.bounds.offset(area.x, area.y),
                ..w
            })
            .find(|w| w.bounds.contains(at))?;
        Self::title_bar(window.target, window.bounds, at, id)
    }

    /// `target`, at global `bounds` on `display`, if `at` is on its title
    /// bar.
    pub(crate) fn title_bar(
        target: WindowTarget,
        bounds: Rect,
        at: (f64, f64),
        display: DisplayId,
    ) -> Option<Self> {
        let is_sheet = ax::host_window_target(target) != target;
        let min_or_full = ax::is_minimized_or_fullscreen(target);
        Self::held_checked(target, bounds, at, display, min_or_full, false, is_sheet)
            .filter(|_| ax::on_title_bar(target, bounds, at))
    }

    /// `target`, at global `bounds` belonging to `display`, pressed at `at`
    /// inside `display` wherever that is on the window (including a tall or
    /// wide window hanging past `display`'s edges).
    pub(crate) fn held(
        target: WindowTarget,
        bounds: Rect,
        at: (f64, f64),
        display: DisplayId,
    ) -> Option<Self> {
        let min_or_full = ax::is_minimized_or_fullscreen(target);
        Self::held_checked(target, bounds, at, display, min_or_full, false, false)
    }

    fn held_checked(
        target: WindowTarget,
        bounds: Rect,
        at: (f64, f64),
        display: DisplayId,
        minimized: bool,
        fullscreen: bool,
        is_sheet: bool,
    ) -> Option<Self> {
        let area = cg::display_bounds(display);
        let others = other_displays(display);
        agent_screen_model::viewer_press::can_grab_window(
            bounds, at, area, &others, minimized, fullscreen, is_sheet,
        )
        .then_some(Self {
            target,
            frame: bounds,
            from: at,
            display,
            area,
        })
    }

    fn rebased(&self, to: (f64, f64)) -> (Rect, (f64, f64), (f64, f64), Rect) {
        agent_screen_model::viewer_press::rebase_grab_for_display(
            self.frame,
            self.from,
            to,
            self.area,
            cg::display_bounds(self.display),
        )
    }

    /// Whether the window has left its display, carried off by something
    /// other than this grab. Uses single-window `cg::window_bounds` instead of
    /// enumerating the global window list (M3). Blocking.
    pub(crate) fn left_display(&self) -> bool {
        let (_, _, _, area) = self.rebased(self.from);
        let others = other_displays(self.display);
        cg::window_bounds(self.target.window_id).is_some_and(|bounds| {
            !agent_screen_model::arrangement::window_belongs_to_area(&bounds, &area, &others)
        })
    }

    /// Where it was pressed.
    pub(crate) fn from(&self) -> (f64, f64) {
        self.rebased(self.from).1
    }

    /// Whether the pointer has gone far enough from the press to count as
    /// a drag rather than a click.
    pub(crate) fn moved(&self, to: (f64, f64)) -> bool {
        let (_, from, to, _) = self.rebased(to);
        (to.0 - from.0).hypot(to.1 - from.1) >= 3.0
    }

    /// Move the window's origin as far as the pointer moved from the press,
    /// without mutating its size. Blocking.
    pub(crate) fn drag_to(&self, to: (f64, f64)) -> bool {
        let (frame, from, to, area) = self.rebased(to);
        let (x, y) = agent_screen_model::viewer_press::dragged_window_origin(frame, from, to, area);
        ax::set_window_position(self.target, x, y).is_ok()
    }

    /// Put a window that escaped onto the user's screen back at its dragged
    /// frame on the display, restoring its size as well in case the user's
    /// window manager tiled it (`set_frame_asked` also tolerates Chromium's
    /// spurious AX error codes, #167). Blocking.
    pub(crate) fn restore_to(&self, to: (f64, f64)) -> bool {
        let (frame, from, to, area) = self.rebased(to);
        let (x, y) = agent_screen_model::viewer_press::dragged_window_origin(frame, from, to, area);
        if let Err(error) = ax::set_frame_asked_if(
            self.target,
            Rect::new(x, y, frame.width, frame.height),
            || true,
        ) {
            tracing::debug!("restore to dragged frame: {error:?}");
        }
        !self.left_display()
    }
}

/// Other apps' windows a user can act on, front to back, global bounds:
/// documents, floating panels such as inspectors, and modal panels and
/// alerts (levels 0 to 8). Menus, the Dock and status items sit higher.
pub(crate) fn all() -> Vec<Window> {
    cg::on_screen_where(|_, layer, bounds| {
        (0..=8).contains(&layer) && bounds.width > 40.0 && bounds.height > 40.0
    })
    .into_iter()
    .map(|w| Window {
        target: w.target,
        app: w.owner_name,
        title: w.title,
        bounds: w.bounds,
        layer: w.layer,
        off_display: false,
    })
    .collect()
}

/// The user's windows the Viewer's Give menu lists, in its order, with how
/// each shows (`agent_screen_model::give_list`): those on screen outside
/// `agent_screens`, front to back, then the document windows they
/// minimized to the Dock. Blocking: a few Accessibility reads for each
/// window off screen.
pub(crate) fn give_list(agent_screens: &[Rect]) -> Vec<(Window, give_list::Listing)> {
    let shown = all().into_iter().filter_map(|w| {
        let on_agent_display = agent_screens.iter().any(|s| s.intersects(&w.bounds));
        give_list::listing(
            give_list::Whereabouts::OnScreen { on_agent_display },
            || Ok(()),
        )
        .map(|listing| (w, listing))
    });
    let mut apps: HashMap<i32, Result<(), bring_out::Refusal>> = HashMap::new();
    let away: Vec<(Window, give_list::Listing)> =
        put_away(|w| w.layer == 0 && display_role(w).accepts_window_request())
            .into_iter()
            .filter_map(|(w, why)| {
                let pid = w.target.pid;
                give_list::listing(give_list::Whereabouts::Away(why), || {
                    *apps.entry(pid).or_insert_with(|| {
                        bring_out::may_bring_out(true, &app_state(w.target, None))
                    })
                })
                .map(|listing| (w, listing))
            })
            .collect();
    let rows: Vec<(Window, give_list::Listing)> = shown.chain(away).collect();
    let keys: Vec<(give_list::Listing, u32)> =
        rows.iter().map(|(w, l)| (*l, w.target.window_id)).collect();
    let mut slots: Vec<Option<(Window, give_list::Listing)>> = rows.into_iter().map(Some).collect();
    give_list::order(&keys)
        .into_iter()
        .filter_map(|i| slots[i].take())
        .collect()
}

/// A window by id, on screen or not: its names for a window handed over
/// from the Dock. Blocking.
pub(crate) fn find_any(window_id: u32) -> Option<Window> {
    find(window_id).or_else(|| {
        cg::all_windows()
            .into_iter()
            .find(|w| w.target.window_id == window_id)
            .map(|w| Window {
                target: w.target,
                app: w.owner_name,
                title: w.title,
                bounds: w.bounds,
                layer: w.layer,
                off_display: false,
            })
    })
}

/// Other apps' document windows that exist but aren't on screen, that
/// `keep` takes, with why each is off screen (#221). Global bounds: where
/// each shows when it comes back. Blocking: a few Accessibility reads for
/// each window `keep` takes.
pub(crate) fn put_away(mut keep: impl FnMut(&Window) -> bool) -> Vec<(Window, PutAway)> {
    let own = crate::num::own_pid();
    let on = cg::on_screen_ids();
    let candidates = cg::all_windows()
        .into_iter()
        .filter(|w| w.target.pid != own && !on.contains(&w.target.window_id))
        .map(|w| Window {
            target: w.target,
            app: w.owner_name,
            title: w.title,
            bounds: w.bounds,
            layer: w.layer,
            off_display: false,
        })
        .filter(|w| keep(w))
        .collect::<Vec<_>>();
    away_by_app(
        candidates,
        |pid, wanted| {
            (
                ax::windows_minimized_for(pid, wanted),
                super::app::is_hidden(pid),
            )
        },
        |w| cg::spaces(w.target.window_id),
    )
}

/// Each window's `PutAway`, reading its app's Accessibility windows and
/// hidden state once per pid, only for the candidate window ids requested.
fn away_by_app(
    candidates: Vec<Window>,
    mut read_app: impl FnMut(i32, &HashSet<u32>) -> (HashMap<u32, bool>, bool),
    mut spaces: impl FnMut(&Window) -> (i32, i32),
) -> Vec<(Window, PutAway)> {
    let mut wanted_by_pid: HashMap<i32, HashSet<u32>> = HashMap::new();
    for w in &candidates {
        wanted_by_pid
            .entry(w.target.pid)
            .or_default()
            .insert(w.target.window_id);
    }
    let mut apps: HashMap<i32, (HashMap<u32, bool>, bool)> = HashMap::new();
    candidates
        .into_iter()
        .map(|w| {
            let (listed, hidden) = apps.entry(w.target.pid).or_insert_with(|| {
                let wanted = &wanted_by_pid[&w.target.pid];
                read_app(w.target.pid, wanted)
            });
            let minimized = listed.get(&w.target.window_id).copied();
            let hidden = *hidden;
            let (held, unshown) = spaces(&w);
            let why = away_why(w.target.window_id, minimized, hidden, (held, unshown));
            (w, why)
        })
        .collect()
}

/// Why a window that exists isn't on screen. Blocking. Only the bench
/// and single-window checks read one window; `put_away` reads per app.
#[cfg(test)]
pub(crate) fn why_away(target: WindowTarget) -> PutAway {
    why_away_on(target, cg::spaces(target.window_id))
}

/// As `why_away`, with `cg::spaces` already read.
fn why_away_on(target: WindowTarget, spaces: (i32, i32)) -> PutAway {
    let element = ax::window_element(target);
    let minimized = element.as_ref().map(|w| ax::is_minimized(w));
    let hidden = super::app::is_hidden(target.pid);
    away_why(target.window_id, minimized, hidden, spaces)
}

/// Why a window that exists isn't on screen, from whether Accessibility
/// lists it and minimized, whether its app is hidden, and `cg::spaces`.
/// Only Spaces no display shows count as another Space: a window its app
/// closed but keeps stays on a Space a display shows. When SkyLight can't
/// say which Spaces show, every Space holding it counts, as before.
/// `minimized` is None when Accessibility doesn't list the window.
fn away_why(
    window_id: u32,
    minimized: Option<bool>,
    hidden: bool,
    (held, unshown): (i32, i32),
) -> PutAway {
    let spaces = if unshown >= 0 { unshown } else { held };
    let listed = minimized.is_some();
    let minimized = minimized.unwrap_or(false);
    let why = PutAway::of(listed, minimized, hidden, spaces);
    tracing::debug!(
        "window {window_id} off screen: {why:?} (listed {listed}, minimized {minimized}, app hidden {hidden}, on {held} Spaces, {unshown} unshown)"
    );
    why
}

/// Positively confirm that `target` (matching both `window_id` and `pid`) is
/// currently visible on-screen on a physical User Display and NOT on any Agent
/// Display, closet display, minimized, or on a hidden Space (#413).
pub(crate) fn confirmed_on_user_display(target: WindowTarget) -> bool {
    // Require a PID-matched ON-SCREEN window entry (excluding minimized and
    // hidden-Space windows whose stale bounds remain in `cg::listed` /
    // `routing_window_bounds`) (#413).
    let Some(bounds) = cg::on_screen_where(|pid, _, _| pid == target.pid)
        .into_iter()
        .find(|w| w.target == target)
        .map(|w| w.bounds)
    else {
        return false;
    };
    let online = online_display_areas();
    if agent_screen_model::arrangement::effective_agent_display(&bounds, &online, None).is_some() {
        return false;
    }
    let users: Vec<Rect> = online
        .iter()
        .filter(|&&(d, _, is_agent)| {
            !is_agent && cg::window_display_role(d) == crate::model::DisplayRole::User
        })
        .map(|&(_, area, _)| area)
        .collect();
    agent_screen_model::regather::place(Some(bounds), Rect::default(), &users)
        == agent_screen_model::regather::Place::Users
}

pub(crate) fn find(window_id: u32) -> Option<Window> {
    all().into_iter().find(|w| w.target.window_id == window_id)
}

/// Whether the window sits on a virtual display of Agent Screen's, any
/// instance's, rather than on one of the user's screens. Blocking.
pub(crate) fn on_virtual_display(window_id: u32) -> bool {
    find(window_id).is_some_and(|w| display_role(&w) == crate::model::DisplayRole::Agent)
}

pub(crate) fn display_role(window: &Window) -> crate::model::DisplayRole {
    // The rule `physical_display_of` uses, so a window whose center is off
    // every screen but which still overlaps a Review Display is that
    // display's, not the user's, when place_window picks candidates (#414).
    let displays: Vec<(DisplayId, Rect)> = cg::active_displays()
        .into_iter()
        .map(|id| (id, cg::display_bounds(id)))
        .collect();
    agent_screen_model::arrangement::display_holding(&window.bounds, &displays)
        .map(cg::window_display_role)
        .unwrap_or(crate::model::DisplayRole::User)
}

/// Whether `bounds`'s center sits on one of `displays`. Blocking.
pub(crate) fn on_any(bounds: &Rect, displays: &[DisplayId]) -> bool {
    let mid = bounds.mid();
    displays
        .iter()
        .any(|&id| cg::display_bounds(id).contains(mid))
}

/// Windows on any of `displays` that AeroSpace leaves there. With
/// `ignored-monitors` it lets go of a window that lands on an Agent Display
/// only once its own list of screens has the display, which comes late
/// after a display appears: a window macOS puts back on a new display that
/// took an old one's place, and AeroSpace still files in the user's
/// workspace, goes back there. A new window it files for a few seconds
/// and then lets go. Blocking.
pub(crate) fn kept_on(displays: &[DisplayId]) -> HashSet<u32> {
    let mut on: HashSet<u32> = displays
        .iter()
        .filter(|&&d| cg::window_display_role(d) == crate::model::DisplayRole::Agent)
        .flat_map(|&d| on_display(d))
        .map(|w| w.target.window_id)
        .collect();
    if super::aerospace::ignores_now()
        && let Some(aerospace) = AeroSpace::current()
        && let Ok(managed) = aerospace.managed_windows()
    {
        on.retain(|w| !managed.contains(w));
    }
    on
}

/// Move a window onto a display in whatever way the user's window manager
/// respects. AeroSpace re-tiles any window moved behind its back, so with
/// AeroSpace running it moves the window to the workspace shown on the
/// display. AeroSpace with `ignored-monitors` doesn't list the display and
/// leaves windows on it alone; then, or without AeroSpace, the Accessibility
/// API moves it.
///
/// Blocking. `screen_name` is the display's localized name, read on the
/// main thread.
/// Whether a window placed on a display stays there. AeroSpace can take a
/// move for a window it hasn't registered yet, then lay the window out in
/// the user's workspace once it does: the window must sit in the workspace
/// AeroSpace shows on the display, not just inside the display's bounds.
/// Whether a window placed on a display physically stays there. Checks actual
/// CG window geometry (never trusting pre-installed logical owner records in
/// `RECORDED_OWNERS`) and, when AeroSpace manages the display, verifies the
/// window sits in the visible workspace shown on that display.
pub(crate) fn held(target: WindowTarget, display: DisplayId, screen_name: Option<&str>) -> bool {
    let windows = all();
    let online = online_display_areas();
    let physical_only = std::collections::BTreeMap::new();
    if !filter_on_display(display, &windows, &online, &physical_only)
        .iter()
        .any(|w| w.target == target)
    {
        return false;
    }
    if super::aerospace::ignores_now() {
        return true;
    }
    let Some(aerospace) = AeroSpace::current() else {
        return true;
    };
    let Some(name) = screen_name else {
        return true;
    };
    match aerospace.whereabouts(target.window_id) {
        Ok(Some((monitor, visible))) => monitor == name && visible,
        // Not managed by AeroSpace, such as a panel: its bounds decide.
        Ok(None) => true,
        Err(_) => false,
    }
}
