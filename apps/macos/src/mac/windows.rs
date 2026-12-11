//! App windows as the agent sees them, and moving them between displays.

use super::aerospace::AeroSpace;
use super::{ax, cg};
use crate::model::{DisplayId, Rect, WindowTarget};
use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct Window {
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

    pub fn json(&self) -> Value {
        json!({
            "windowId": self.target.window_id,
            "app": self.app,
            "title": self.title,
            "x": self.bounds.x as i64,
            "y": self.bounds.y as i64,
            "width": self.bounds.width as i64,
            "height": self.bounds.height as i64,
            "kind": self.kind_str(),
        })
    }

    /// JSON for `listWindows` of a window the display holds that shows
    /// nowhere now, with why (`Presence::off_screen`): no bounds, since it
    /// has none on the display.
    pub fn off_screen_json(&self, why: &str) -> Value {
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
    pub fn display_json(&self, scale: f64) -> Value {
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
                "x": (self.bounds.x * scale).round() as i64,
                "y": (self.bounds.y * scale).round() as i64,
                "width": (self.bounds.width * scale).round() as i64,
                "height": (self.bounds.height * scale).round() as i64,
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
pub struct Grab {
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
    pub fn on_display(id: DisplayId, at: (f64, f64)) -> Option<Grab> {
        let area = cg::display_bounds(id);
        let window = on_display(id)
            .into_iter()
            .map(|w| Window {
                bounds: w.bounds.offset(area.x, area.y),
                ..w
            })
            .find(|w| w.bounds.contains(at))?;
        Grab::title_bar(window.target, window.bounds, at, id)
    }

    /// `target`, at global `bounds` on `display`, if `at` is on its title
    /// bar.
    pub fn title_bar(
        target: WindowTarget,
        bounds: Rect,
        at: (f64, f64),
        display: DisplayId,
    ) -> Option<Grab> {
        let is_sheet = ax::host_window_target(target) != target;
        let min_or_full = ax::is_minimized_or_fullscreen(target);
        Grab::held_checked(target, bounds, at, display, min_or_full, false, is_sheet)
            .filter(|_| ax::on_title_bar(target, bounds, at))
    }

    /// `target`, at global `bounds` belonging to `display`, pressed at `at`
    /// inside `display` wherever that is on the window (including a tall or
    /// wide window hanging past `display`'s edges).
    pub fn held(
        target: WindowTarget,
        bounds: Rect,
        at: (f64, f64),
        display: DisplayId,
    ) -> Option<Grab> {
        let min_or_full = ax::is_minimized_or_fullscreen(target);
        Grab::held_checked(target, bounds, at, display, min_or_full, false, false)
    }

    fn held_checked(
        target: WindowTarget,
        bounds: Rect,
        at: (f64, f64),
        display: DisplayId,
        minimized: bool,
        fullscreen: bool,
        is_sheet: bool,
    ) -> Option<Grab> {
        let area = cg::display_bounds(display);
        let others = other_displays(display);
        agent_screen_model::viewer_press::can_grab_window(
            bounds, at, area, &others, minimized, fullscreen, is_sheet,
        )
        .then_some(Grab {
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
    pub fn left_display(&self) -> bool {
        let (_, _, _, area) = self.rebased(self.from);
        let others = other_displays(self.display);
        cg::window_bounds(self.target.window_id).is_some_and(|bounds| {
            !agent_screen_model::arrangement::window_belongs_to_area(&bounds, &area, &others)
        })
    }

    /// Where it was pressed.
    pub fn from(&self) -> (f64, f64) {
        self.rebased(self.from).1
    }

    /// Whether the pointer has gone far enough from the press to count as
    /// a drag rather than a click.
    pub fn moved(&self, to: (f64, f64)) -> bool {
        let (_, from, to, _) = self.rebased(to);
        (to.0 - from.0).hypot(to.1 - from.1) >= 3.0
    }

    /// Move the window's origin as far as the pointer moved from the press,
    /// without mutating its size. Blocking.
    pub fn drag_to(&self, to: (f64, f64)) -> bool {
        let (frame, from, to, area) = self.rebased(to);
        let (x, y) = agent_screen_model::viewer_press::dragged_window_origin(frame, from, to, area);
        ax::set_window_position(self.target, x, y).is_ok()
    }

    /// Put a window that escaped onto the user's screen back at its dragged
    /// frame on the display, restoring its size as well in case the user's
    /// window manager tiled it (`set_frame_asked` also tolerates Chromium's
    /// spurious AX error codes, #167). Blocking.
    pub fn restore_to(&self, to: (f64, f64)) -> bool {
        let (frame, from, to, area) = self.rebased(to);
        let (x, y) = agent_screen_model::viewer_press::dragged_window_origin(frame, from, to, area);
        let _ = ax::set_frame_asked_if(
            self.target,
            Rect::new(x, y, frame.width, frame.height),
            || true,
        );
        !self.left_display()
    }
}

/// Other apps' windows a user can act on, front to back, global bounds:
/// documents, floating panels such as inspectors, and modal panels and
/// alerts (levels 0 to 8). Menus, the Dock and status items sit higher.
pub fn all() -> Vec<Window> {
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
pub fn give_list(agent_screens: &[Rect]) -> Vec<(Window, give_list::Listing)> {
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
pub fn find_any(window_id: u32) -> Option<Window> {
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

use agent_screen_model::give_list;
use agent_screen_model::placement::{RaiseStep, raise_step};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, LazyLock, RwLock};

use agent_screen_model::bring_out::{self, AppState, OtherWindow, Plan, Refusal, Step, Undo};
use agent_screen_model::placement::PutAway;
use agent_screen_model::presence::{ClosedMarks, Presence};
use objc2_application_services::AXUIElement;

/// Other apps' document windows that exist but aren't on screen, that
/// `keep` takes, with why each is off screen (#221). Global bounds: where
/// each shows when it comes back. Blocking: a few Accessibility reads for
/// each window `keep` takes.
pub fn put_away(mut keep: impl FnMut(&Window) -> bool) -> Vec<(Window, PutAway)> {
    let own = std::process::id() as i32;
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
pub fn why_away(target: WindowTarget) -> PutAway {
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
    log::debug!(
        "window {window_id} off screen: {why:?} (listed {listed}, minimized {minimized}, app hidden {hidden}, on {held} Spaces, {unshown} unshown)"
    );
    why
}

/// The app of `target` as the rules for bringing a window out read it
/// (`agent_screen_model::bring_out`): whether it is hidden or in front,
/// and every other window of it, at any level and size. `leaving`, the
/// bounds of the Agent Display the window is on, when it goes back: a
/// window on screen there is beside it, not on the user's screens.
/// Blocking.
pub fn app_state(target: WindowTarget, leaving: Option<Rect>) -> AppState {
    let pid = target.pid;
    let on = cg::on_screen_ids();
    let listed = ax::windows_minimized(pid);
    let displays: Vec<Rect> = cg::active_displays()
        .into_iter()
        .filter(|d| !cg::is_closet(*d))
        .map(cg::display_bounds)
        .collect();
    let others = cg::windows_of(pid)
        .into_iter()
        .filter(|w| w.target.window_id != target.window_id)
        .map(|w| {
            let id = w.target.window_id;
            let on_screen = on.contains(&id);
            let beside = on_screen && leaving.is_some_and(|d| d.contains(w.bounds.mid()));
            let menu_extra = bring_out::is_menu_extra(w.layer, w.bounds, &displays);
            let minimized = listed.iter().find(|(l, _)| *l == id).map(|(_, m)| *m);
            OtherWindow {
                on_screen,
                listed: minimized.is_some(),
                minimized: minimized.unwrap_or(false),
                // Asked only when nothing else tells.
                spaces: if on_screen || minimized.is_some() {
                    1
                } else {
                    cg::space_count(id)
                },
                beside,
                menu_extra,
            }
        })
        .collect();
    AppState {
        hidden: super::app::is_hidden(pid),
        active: super::app::is_active(pid),
        others,
    }
}

/// Bring a window that isn't on the user's screen onto `display` without
/// drawing it there (`bring_out::plan`, #221, #413). Minimized, of an app in
/// the background with nothing else to see: the app hides, the window leaves
/// the Dock and moves onto the display while hidden, and the app shows
/// again. Minimized beside other windows of a background app: its frame
/// moves onto the display while it is in the Dock, and it comes out there.
/// Of an app the user hid with no other window to show: it leaves the Dock
/// if it is there and moves while the app is hidden, then the app shows,
/// and only that window appears, on the display. Refused, with nothing
/// changed, when the plan refuses; a failure undoes every step, so the
/// window is left as the user left it. The frame it had in the Dock, to put
/// it back there, when it came from the Dock. Stops before any step once
/// `still_valid()` turns false (the display ended or a Takeover started).
/// With `require_off_screen`, a window that came onto the user's screen
/// while it was looked at stays there (`NOW_ON_SCREEN`). Blocking.
pub fn bring_out_if(
    target: WindowTarget,
    display: DisplayId,
    require_off_screen: bool,
    still_valid: &dyn Fn() -> bool,
) -> Result<Option<Rect>, String> {
    if !still_valid() {
        return Err("the display ended".into());
    }
    let bounds = cg::display_bounds(display);
    let pid = target.pid;
    let window = ax::window_element(target).ok_or(
        "its window is on another macOS Space, or closed, where Accessibility can't reach it",
    )?;
    if !still_valid() {
        return Err("the display ended".into());
    }
    let minimized = ax::is_minimized(&window);
    let state = app_state(target, None);
    log::info!(
        "bringing out window {} of pid {pid}: minimized {minimized}, app hidden {}, in front {}, other windows {:?}",
        target.window_id,
        state.hidden,
        state.active,
        state.others
    );
    let plan = bring_out::plan(minimized, &state).map_err(|r| r.reason().to_string())?;
    let home = ax::frame(&window).ok_or("Accessibility doesn't give its frame")?;
    // The last read before the first step: the user may have switched to
    // it, or the display may have ended / entered Takeover.
    if !still_valid() {
        return Err("the display ended".into());
    }
    if minimized && !state.hidden && super::app::is_active(pid) {
        return Err(Refusal::AppInFront.reason().into());
    }
    if require_off_screen
        && cg::on_screen_ids().contains(&target.window_id)
        && !physically_on_display(display, target)
    {
        return Err(NOW_ON_SCREEN.into());
    }
    log::info!("bring_out: window {} by {plan:?}", target.window_id);
    match plan {
        Plan::HideFirst => {
            let mut reached = None;
            let out = bring_out_steps_if(target, &window, bounds, &mut reached, still_valid);
            if let Err(error) = &out {
                log::info!(
                    "bring_out: window {} failed after {reached:?}: {error}; undoing",
                    target.window_id
                );
                // Once shown, it is on the display.
                let leaving = (reached == Some(Step::Shown)).then_some(bounds);
                let undo = bring_out::undo(reached, &app_state(target, leaving));
                run_undo(target, &window, home, &undo, Some(bounds));
            }
            out.map(|()| Some(home))
        }
        Plan::WhileHidden { minimized } => {
            let mut shown = false;
            let out =
                while_hidden_steps_if(target, &window, bounds, minimized, &mut shown, still_valid);
            if let Err(error) = &out {
                log::info!(
                    "bring_out: hidden app's window {} failed (shown {shown}): {error}; undoing",
                    target.window_id
                );
                let undo = bring_out::undo_while_hidden(minimized, shown);
                run_undo(target, &window, home, &undo, Some(bounds));
            }
            out.map(|()| minimized.then_some(home))
        }
        Plan::InPlace => {
            let out = in_place_steps_if(target, &window, bounds, still_valid);
            if let Err(error) = &out {
                log::info!(
                    "bring_out: window {} failed in place: {error}; undoing",
                    target.window_id
                );
                run_undo(
                    target,
                    &window,
                    home,
                    &[Undo::Minimize, Undo::RestoreFrame],
                    Some(bounds),
                );
            }
            out.map(|()| Some(home))
        }
    }
}

/// `Plan::WhileHidden`: the window leaves the Dock if it is there and moves
/// onto the display while its app stays hidden, then the app shows. `shown`
/// turns true once the app was asked to show. Blocking.
fn while_hidden_steps_if(
    target: WindowTarget,
    window: &AXUIElement,
    bounds: Rect,
    minimized: bool,
    shown: &mut bool,
    still_valid: &dyn Fn() -> bool,
) -> Result<(), String> {
    let pid = target.pid;
    if minimized {
        match ax::set_minimized_if(window, false, still_valid) {
            None => return Err("the display ended".into()),
            Some(false) => return Err("the app didn't take it out of the Dock".into()),
            Some(true) => {}
        }
        if !wait_for_if(|| !ax::is_minimized(window), still_valid) {
            if !still_valid() {
                return Err("the display ended".into());
            }
            return Err("the app didn't take it out of the Dock".into());
        }
    }
    if !still_valid() {
        return Err("the display ended".into());
    }
    ax::move_element_into_if(window, bounds, still_valid).map_err(|e| e.to_string())?;
    let frame = ax::frame(window);
    if !frame.is_some_and(|f| bounds.contains(f.mid())) {
        return Err(format!(
            "it didn't move onto the display while its app was hidden; Accessibility says its frame is {frame:?}"
        ));
    }
    if !still_valid() {
        return Err("the display ended".into());
    }
    *shown = true;
    if !super::app::unhide_if(pid, still_valid) {
        return Err("the display ended".into());
    }
    let on_screen = || cg::on_screen_ids().contains(&target.window_id);
    if !wait_for_ms_if(300, on_screen, still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        let _ = ax::perform_if(window, "AXRaise", still_valid);
    }
    if !wait_for_if(on_screen, still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        return Err("it didn't come back on screen".into());
    }
    // An app may put a shown window back where it was: once more onto the
    // display.
    if !ax::frame(window).is_some_and(|f| bounds.contains(f.mid())) {
        ax::move_element_into_if(window, bounds, still_valid).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// `Plan::InPlace`: the window's frame moves onto the display while it is in
/// the Dock, then it comes out there, so the Dock's restore plays toward the
/// Agent Display and the app's other windows stay as they are. Blocking.
fn in_place_steps_if(
    target: WindowTarget,
    window: &AXUIElement,
    bounds: Rect,
    still_valid: &dyn Fn() -> bool,
) -> Result<(), String> {
    // Most apps take a frame for a minimized window, which it gets once
    // out of the Dock; one that doesn't is moved right after.
    let _ = ax::move_element_into_if(window, bounds, still_valid);
    if !still_valid() {
        return Err("the display ended".into());
    }
    match ax::set_minimized_if(window, false, still_valid) {
        None => return Err("the display ended".into()),
        Some(false) => return Err("the app didn't take it out of the Dock".into()),
        Some(true) => {}
    }
    if !wait_for_if(|| !ax::is_minimized(window), still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        return Err("the app didn't take it out of the Dock".into());
    }
    if !ax::frame(window).is_some_and(|f| bounds.contains(f.mid())) {
        ax::move_element_into_if(window, bounds, still_valid).map_err(|e| e.to_string())?;
    }
    let on_screen = || cg::on_screen_ids().contains(&target.window_id);
    // A background app takes the window out of the Dock without ordering
    // it in: a raise orders it in, on the display, and activates nothing.
    if !wait_for_ms_if(400, on_screen, still_valid) && still_valid() {
        let raised = ax::perform(window, "AXRaise");
        log::info!(
            "bring_out: window {} not on screen after leaving the Dock; raised: {raised}",
            target.window_id
        );
    }
    if !wait_for_if(on_screen, still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        return Err("it didn't come out on screen".into());
    }
    Ok(())
}

/// Bring a window on another macOS Space onto `display`'s Space, as the
/// window server's bridged move does, without switching the user's Space
/// (#413), then onto the display. The Space is the one the display shows
/// (`spaces::target_space`): matched by UUID, or the one "Main" entry while
/// the displays share one Space, and never a fullscreen Space or one an app
/// made. A window that doesn't come on screen there is one its app keeps
/// closed, as WeChat's dead login window; it goes back to the Space and
/// frame it had, as does one that can't be moved onto the display or whose
/// display ended meanwhile; its claim goes then too, as the move onto the
/// display claims it before it can fail. With `require_off_screen`, a
/// window that came onto the user's screen while it was looked at stays
/// there (`NOW_ON_SCREEN`). The Space it came from, when it left one, and
/// the frame it had there. Blocking.
pub fn from_other_space_if(
    target: WindowTarget,
    display: DisplayId,
    require_off_screen: bool,
    still_valid: &dyn Fn() -> bool,
) -> Result<(Option<u64>, Option<Rect>), String> {
    let window = target.window_id;
    let uuid = cg::display_uuid(display).ok_or("the display has no Spaces list entry")?;
    let all = cg::display_spaces().ok_or("macOS didn't say which Space the display shows")?;
    let space = agent_screen_model::spaces::target_space(&all, &uuid).ok_or(
        "the display shows a fullscreen Space now, or macOS doesn't list it: the window stays where it is",
    )?;
    let before = cg::window_spaces(window).unwrap_or_default();
    let back = before.first().copied().filter(|&s| s != space);
    let frame_before = cg::window_bounds(window);
    if !still_valid() {
        return Err("the display ended".into());
    }
    if require_off_screen
        && cg::on_screen_ids().contains(&window)
        && !physically_on_display(display, target)
    {
        return Err(NOW_ON_SCREEN.into());
    }
    log::info!(
        "recover: window {window} from Spaces {before:?} to Space {space} of display {display}"
    );
    if !cg::move_window_to_space(window, space) {
        return Err("this macOS can't move another app's window between Spaces".into());
    }
    // Back to the Space and frame it had, after a failed step.
    let roll_back = |moved: bool| {
        if moved
            && let Some(frame) = frame_before
            && let Err(e) = ax::set_frame(target, frame)
        {
            log::info!("recover: window {window}'s frame not restored: {e:?}");
        }
        if let Some(back) = back {
            let ok = cg::move_window_to_space(window, back);
            log::info!("recover: window {window} back to Space {back}: {ok}");
        }
        // The move onto the display claimed it before it could fail: off
        // the Agent Displays again, it is no longer theirs.
        if moved {
            super::claims::release_once_off(window, false);
        }
    };
    let on_screen = || cg::on_screen_ids().contains(&window);
    if !wait_for_ms_if(800, on_screen, still_valid) {
        roll_back(false);
        if !still_valid() {
            return Err("the display ended".into());
        }
        return Err(
            "it didn't come on screen on the display's Space: its app keeps it closed".into(),
        );
    }
    // On the display's Space it stands at its old frame: onto the display
    // at once.
    let bounds = cg::display_bounds(display);
    if let Err(e) = ax::move_into_if(target, bounds, still_valid) {
        roll_back(true);
        return Err(e.to_string());
    }
    if !still_valid() {
        roll_back(true);
        return Err("the display ended".into());
    }
    Ok((back, back.and(frame_before)))
}

/// What `recover_if` changed to bring a window onto a display, so it can
/// be undone, or remembered for the window's way home.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Recovered {
    /// The frame it had in the Dock, when it came from there.
    pub docked: Option<Rect>,
    /// The macOS Space it came from, when it moved from another one.
    pub space: Option<u64>,
    /// The frame it had on that Space.
    pub space_frame: Option<Rect>,
}

impl Recovered {
    /// Put the window back where the recovery found it: into the Dock, or
    /// onto the Space it came from. Blocking.
    pub fn undo(self, target: WindowTarget) {
        if let Some(home) = self.docked
            && let Err(e) = put_back(target, home)
        {
            log::warn!("window {}: {e}", target.window_id);
        }
        if let Some(space) = self.space {
            if let Some(frame) = self.space_frame
                && let Err(e) = ax::set_frame(target, frame)
            {
                log::info!("window {}'s frame not restored: {e:?}", target.window_id);
            }
            let ok = cg::move_window_to_space(target.window_id, space);
            log::info!("window {} back to Space {space}: {ok}", target.window_id);
            // Off the Agent Displays again, it is no longer theirs; one still
            // on one keeps its claim.
            super::claims::release_once_off(target.window_id, false);
        }
    }
}

/// Bring a window that isn't on the user's screen onto `display` for an
/// agent's recovery (ADR 0007): minimized or hidden with its app, it comes
/// out unseen (`bring_out_if`); on another Space, it moves to the display's
/// Space (`from_other_space_if`). With `require_off_screen`, a window that
/// came onto the user's screen meanwhile stays there (`NOW_ON_SCREEN`).
/// What changed, to undo it. Blocking.
pub fn recover_if(
    target: WindowTarget,
    display: DisplayId,
    require_off_screen: bool,
    still_valid: &dyn Fn() -> bool,
) -> Result<Recovered, String> {
    let hidden = super::app::is_hidden(target.pid);
    let minimized = ax::window_element(target).map(|w| ax::is_minimized(&w));
    match minimized {
        Some(minimized) if hidden || minimized => {
            bring_out_if(target, display, require_off_screen, still_valid).map(|docked| Recovered {
                docked,
                ..Recovered::default()
            })
        }
        None if hidden => Err(Refusal::AppHidden.reason().into()),
        _ => from_other_space_if(target, display, require_off_screen, still_valid).map(
            |(space, space_frame)| Recovered {
                docked: None,
                space,
                space_frame,
            },
        ),
    }
}

/// Bring display `display`'s own window back onto it from out of sight
/// (minimized, its app hidden, or on another Space), in the window's lane:
/// not once the user took it back since `seen` (`times_returned`), while
/// it is taken back or Kept, or once `still_valid()` turns false. A
/// recovery that leaves it off the display, or whose display ended
/// meanwhile, is undone. Blocking.
pub fn recover_own_if(
    target: WindowTarget,
    display: DisplayId,
    seen: u64,
    still_valid: impl Fn() -> bool,
) -> Result<Recovered, String> {
    let window = target.window_id;
    LANES.in_lane(window, || {
        if LANES.state().count.get(&window).copied().unwrap_or(0) != seen
            || LANES.taken_back(window)
        {
            return Err("the user took the window back meanwhile".into());
        }
        if crate::autonomy::is_kept_now(window) {
            return Err("the user keeps the window on their screen".into());
        }
        if !still_valid() {
            return Err("the display ended".into());
        }
        let recovered = recover_if(target, display, false, &still_valid)?;
        if !still_valid() {
            recovered.undo(target);
            return Err("the display ended".into());
        }
        if !physically_on_display(display, target) {
            recovered.undo(target);
            return Err("it didn't come onto the display".into());
        }
        Ok(recovered)
    })
}

/// The steps of `bring_out`, each recorded in `reached` before it is
/// tried: an app may apply one after its call failed or timed out. Re-checks
/// `still_valid()` before every OS/AX mutation and during every wait so an
/// ended display or Takeover never moves or raises the window.
fn bring_out_steps_if(
    target: WindowTarget,
    window: &AXUIElement,
    bounds: Rect,
    reached: &mut Option<Step>,
    still_valid: &dyn Fn() -> bool,
) -> Result<(), String> {
    let pid = target.pid;
    if !still_valid() {
        return Err("the display ended".into());
    }
    *reached = Some(Step::HidApp);
    super::app::hide(pid);
    if !wait_for_if(|| super::app::is_hidden(pid), still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        return Err("its app didn't hide, so taking it out of the Dock would show".into());
    }
    if !still_valid() {
        return Err("the display ended".into());
    }
    *reached = Some(Step::LeftDock);
    match ax::set_minimized_if(window, false, still_valid) {
        None => return Err("the display ended".into()),
        Some(false) => return Err("the app didn't take it out of the Dock".into()),
        Some(true) => {}
    }
    if !wait_for_if(|| !ax::is_minimized(window), still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        return Err("the app didn't take it out of the Dock".into());
    }
    if !still_valid() {
        return Err("the display ended".into());
    }
    *reached = Some(Step::Moved);
    ax::move_element_into_if(window, bounds, still_valid).map_err(|e| e.to_string())?;
    if !still_valid() {
        return Err("the display ended".into());
    }
    // The app shows it wherever it is: read it back while hidden.
    let frame = ax::frame(window);
    if !frame.is_some_and(|f| bounds.contains(f.mid())) {
        return Err(format!(
            "it didn't move onto the display; Accessibility says its frame is {frame:?}"
        ));
    }
    if !still_valid() {
        return Err("the display ended".into());
    }
    *reached = Some(Step::Shown);
    if !super::app::unhide_if(pid, still_valid) {
        return Err("the display ended".into());
    }
    let on_screen = || cg::on_screen_ids().contains(&target.window_id);
    if !wait_for_ms_if(300, on_screen, still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        let _ = ax::perform_if(window, "AXRaise", still_valid);
    }
    if !wait_for_if(on_screen, still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        return Err("it didn't come back on screen".into());
    }
    Ok(())
}

/// Why putting a window back into the Dock did not fully succeed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PutBackError {
    /// Accessibility couldn't reach the window.
    Unavailable,
    /// The window did not minimize; it stays on the Agent Display.
    NotMinimized,
    /// The window minimized into the Dock, but restoring its old frame failed.
    FrameNotRestored,
}

impl std::fmt::Display for PutBackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PutBackError::Unavailable => {
                f.write_str("its window is gone, or on a Space Accessibility can't reach")
            }
            PutBackError::NotMinimized => f.write_str("it didn't go back into the Dock"),
            PutBackError::FrameNotRestored => {
                f.write_str("it went back into the Dock, but its old frame couldn't be restored")
            }
        }
    }
}

struct UndoOutcome {
    minimized: bool,
    frame_restored: bool,
}

/// Put a window `bring_out` took out of the Dock back there, at `home`,
/// its frame there: hidden with its app when the app may hide
/// (`bring_out::put_back`). Blocking.
pub fn put_back(target: WindowTarget, home: Rect) -> Result<(), PutBackError> {
    let window = ax::window_element(target).ok_or(PutBackError::Unavailable)?;
    let leaving = super::claims::display_of(target.window_id).map(cg::display_bounds);
    let state = app_state(target, leaving);
    let mut undo = bring_out::put_back(&state);
    // The last read before the app hides: the user may have switched to it.
    if undo.first() == Some(&Undo::HideApp) && super::app::is_active(target.pid) {
        undo = bring_out::put_back(&AppState {
            active: true,
            ..state.clone()
        });
    }
    log::info!(
        "putting window {} back in the Dock: {undo:?}; app hidden {}, in front {}, other windows {:?}",
        target.window_id,
        state.hidden,
        state.active,
        state.others
    );
    let outcome = run_undo(target, &window, home, &undo, leaving);
    if !outcome.minimized {
        return Err(PutBackError::NotMinimized);
    }
    if !outcome.frame_restored {
        return Err(PutBackError::FrameNotRestored);
    }
    Ok(())
}

/// Do each of `undo` in turn. A step that fails doesn't send the rest on
/// blindly: `bring_out::after_failed` says what still runs, so the window
/// is never drawn on the user's screen and a late hide doesn't leave the
/// app hidden. Blocking.
fn run_undo(
    target: WindowTarget,
    window: &AXUIElement,
    home: Rect,
    undo: &[Undo],
    agent_display: Option<Rect>,
) -> UndoOutcome {
    let pid = target.pid;
    let mut plan = undo.to_vec();
    let mut at = 0;
    let mut frame_restored = !plan.contains(&Undo::RestoreFrame);
    let mut hide_timed_out = false;
    while let Some(step) = plan.get(at).copied() {
        let done = match step {
            Undo::HideApp => {
                super::app::hide(pid);
                let ok = wait_for(|| super::app::is_hidden(pid));
                if !ok {
                    hide_timed_out = true;
                }
                ok
            }
            Undo::RestoreFrame => {
                let ok = ax::restore_frame(window, home) || ax::restore_frame(window, home);
                if ok {
                    frame_restored = true;
                }
                ok
            }
            Undo::Minimize => {
                ax::is_minimized(window)
                    || (ax::set_minimized(window, true) && wait_for(|| ax::is_minimized(window)))
            }
            Undo::ShowApp => {
                let mut ok = ensure_unhidden(pid);
                if ok && hide_timed_out {
                    // A hide that timed out earlier can still land right after
                    // the first visible read; settle briefly and unhide again
                    // if the app flips hidden.
                    for _ in 0..4 {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        if super::app::is_hidden(pid) {
                            ok = ensure_unhidden(pid);
                            if !ok {
                                break;
                            }
                        }
                    }
                }
                ok
            }
        };
        if done {
            at += 1;
            continue;
        }
        log::warn!("window {}: {step:?} didn't take", target.window_id);
        let on_agent_display =
            agent_display.is_some_and(|b| ax::frame(window).is_some_and(|f| b.contains(f.mid())));
        plan = bring_out::after_failed(&plan, at, on_agent_display);
        at = 0;
    }
    // In the Dock it is on no display, and the window list gives a
    // minimized window no frame to see it leave by: its claim goes now.
    let minimized = ax::is_minimized(window);
    if minimized && super::claims::display_of(target.window_id).is_some() {
        super::claims::release(target.window_id);
    }
    UndoOutcome {
        minimized,
        frame_restored,
    }
}

/// Ask `pid` to unhide and wait until it reads visible, retrying once.
fn ensure_unhidden(pid: i32) -> bool {
    super::app::unhide(pid);
    wait_for(|| !super::app::is_hidden(pid)) || {
        super::app::unhide(pid);
        wait_for(|| !super::app::is_hidden(pid))
    }
}

/// Whether `done` came true within 2 s, checked every 20 ms. Blocking.
fn wait_for(done: impl FnMut() -> bool) -> bool {
    wait_for_ms(2000, done)
}

/// Whether `done` came true within 2 s while `still_valid()` stays true.
fn wait_for_if(done: impl FnMut() -> bool, still_valid: &dyn Fn() -> bool) -> bool {
    wait_for_ms_if(2000, done, still_valid)
}

/// Whether `done` came true within `ms`, checked every 20 ms. Blocking.
fn wait_for_ms(ms: u64, done: impl FnMut() -> bool) -> bool {
    wait_for_ms_if(ms, done, &|| true)
}

/// Whether `done` came true within `ms` while `still_valid()` stays true.
fn wait_for_ms_if(ms: u64, mut done: impl FnMut() -> bool, still_valid: &dyn Fn() -> bool) -> bool {
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_millis(ms) {
        if !still_valid() {
            return false;
        }
        if done() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    still_valid() && done()
}

/// Active window-to-display ownership snapshot bound directly to
/// `Core::displays` (`Displays::bind_recorded_owners`, L3), so every
/// `windows::on_display`, `counts`, dismissal, spare, and input-routing check
/// resolves ownership with one rule (`effective_agent_display`, ADR 0018).
static RECORDED_OWNERS: LazyLock<Arc<RwLock<BTreeMap<u32, DisplayId>>>> =
    LazyLock::new(|| Arc::new(RwLock::new(BTreeMap::new())));

static SPACE_ELIGIBLE: LazyLock<Arc<RwLock<agent_screen_model::model::SpaceEligibleMap>>> =
    LazyLock::new(|| Arc::new(RwLock::new(BTreeMap::new())));

static RECORDED_SERIALS: LazyLock<Arc<RwLock<agent_screen_model::model::RecordSerialsMap>>> =
    LazyLock::new(|| Arc::new(RwLock::new(BTreeMap::new())));

/// Live Agent Displays no Agent Session holds (`Displays::unheld_ids`), bound
/// to `Core::displays`, for a give-back off the main thread.
static UNHELD: LazyLock<Arc<RwLock<Vec<DisplayId>>>> =
    LazyLock::new(|| Arc::new(RwLock::new(Vec::new())));

pub fn unheld_handle() -> Arc<RwLock<Vec<DisplayId>>> {
    UNHELD.clone()
}

/// Whether display `id` is a live Agent Display no Agent Session holds,
/// such as one the user made with Peek's +.
pub fn is_unheld_display(id: DisplayId) -> bool {
    UNHELD.read().is_ok_and(|g| g.contains(&id))
}

pub fn recorded_owners_handle() -> Arc<RwLock<BTreeMap<u32, DisplayId>>> {
    RECORDED_OWNERS.clone()
}

pub fn space_eligible_handle() -> Arc<RwLock<agent_screen_model::model::SpaceEligibleMap>> {
    SPACE_ELIGIBLE.clone()
}

pub fn record_serials_handle() -> Arc<RwLock<agent_screen_model::model::RecordSerialsMap>> {
    RECORDED_SERIALS.clone()
}

/// Whether `(display, window_id)` still holds an active (not returned, not
/// given away) record on `lifetime` with `record_serial` and exact
/// `handing_over_serial` (`None` when no Hand Over/transfer is in flight) (#413).
pub fn has_record_serial(
    display: DisplayId,
    lifetime: u64,
    window_id: u32,
    record_serial: u64,
    handing_over_serial: Option<u64>,
) -> bool {
    RECORDED_SERIALS
        .read()
        .ok()
        .and_then(|g| g.get(&(display, window_id)).copied())
        == Some((lifetime, record_serial, handing_over_serial))
}

pub fn space_eligible_owner(window_id: u32) -> Option<(DisplayId, i32)> {
    SPACE_ELIGIBLE
        .read()
        .ok()
        .and_then(|g| g.get(&window_id).copied())
}

pub fn recorded_owners_snapshot() -> BTreeMap<u32, DisplayId> {
    RECORDED_OWNERS
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn recorded_owner(window_id: u32) -> Option<DisplayId> {
    RECORDED_OWNERS
        .read()
        .ok()
        .and_then(|g| g.get(&window_id).copied())
}

pub fn online_display_areas() -> Vec<(DisplayId, Rect, bool)> {
    cg::active_displays()
        .into_iter()
        .map(|id| {
            (
                id,
                cg::display_bounds(id),
                cg::window_display_role(id) == crate::model::DisplayRole::Agent,
            )
        })
        .collect()
}

/// Pure ownership filter used by `on_display`, `counts`, and unit tests.
pub fn filter_on_display(
    display: DisplayId,
    windows: &[Window],
    online_displays: &[(DisplayId, Rect, bool)],
    recorded_owners: &BTreeMap<u32, DisplayId>,
) -> Vec<Window> {
    let Some(&(_, area, is_agent)) = online_displays.iter().find(|&&(id, _, _)| id == display)
    else {
        return Vec::new();
    };
    if !is_agent {
        let others: Vec<Rect> = online_displays
            .iter()
            .filter(|&&(id, _, _)| id != display)
            .map(|&(_, r, _)| r)
            .collect();
        return windows
            .iter()
            .filter(|w| belongs(&w.bounds, &area, &others))
            .map(|w| Window {
                bounds: w.bounds.offset(-area.x, -area.y),
                off_display: false,
                ..w.clone()
            })
            .collect();
    }
    windows
        .iter()
        .filter_map(|w| {
            let (owner, _) = agent_screen_model::arrangement::effective_agent_display(
                &w.bounds,
                online_displays,
                recorded_owners.get(&w.target.window_id).copied(),
            )?;
            (owner == display).then(|| Window {
                bounds: w.bounds.offset(-area.x, -area.y),
                off_display: !w.bounds.intersects(&area),
                ..w.clone()
            })
        })
        .collect()
}

/// Pure check returning every display in `ids` whose online bounds are
/// physically covered by any window in `windows` (center on the display or more
/// than half of the window's area on it, `M1`), regardless of recorded
/// ownership (`L4`). Prevents `pick_spare` from handing out a spare covered by
/// another display's unshifted recorded window without flagging narrow edge
/// overhangs from an adjacent display.
pub fn physically_occupied_displays(
    ids: &[DisplayId],
    windows: &[Window],
    online_displays: &[(DisplayId, Rect, bool)],
) -> HashSet<DisplayId> {
    ids.iter()
        .copied()
        .filter(|&id| {
            online_displays
                .iter()
                .find(|&&(oid, _, _)| oid == id)
                .is_some_and(|&(_, area, _)| {
                    windows
                        .iter()
                        .any(|w| agent_screen_model::spares::window_covers_spare(&w.bounds, &area))
                })
        })
        .collect()
}

/// Whether a window with `bounds` is on the display covering `area`: it
/// overlaps it, and no other display holds its center instead.
fn belongs(bounds: &Rect, area: &Rect, others: &[Rect]) -> bool {
    agent_screen_model::arrangement::window_belongs_to_area(bounds, area, others)
}

fn other_displays(display: DisplayId) -> Vec<Rect> {
    cg::active_displays()
        .into_iter()
        .filter(|&d| d != display)
        .map(cg::display_bounds)
        .collect()
}

/// How many windows each display has, plus which displays have any window
/// physically intersecting their viewport (`L4`).
pub fn counts_and_physical(
    displays: &[DisplayId],
) -> (HashMap<DisplayId, usize>, HashSet<DisplayId>) {
    if displays.is_empty() {
        return (HashMap::new(), HashSet::new());
    }
    let windows = all();
    let online = online_display_areas();
    let owners = recorded_owners_snapshot();
    let counts = displays
        .iter()
        .map(|&id| (id, filter_on_display(id, &windows, &online, &owners).len()))
        .collect();
    let physical = physically_occupied_displays(displays, &windows, &online);
    (counts, physical)
}

/// How many windows each display has, from one window list and one display
/// layout snapshot, honoring `RECORDED_OWNERS` (ADR 0018).
pub fn counts(displays: &[DisplayId]) -> HashMap<DisplayId, usize> {
    counts_and_physical(displays).0
}

/// Windows on a display, with display-relative bounds, resolved through
/// `effective_agent_display` and `RECORDED_OWNERS` (ADR 0018).
pub fn on_display(display: DisplayId) -> Vec<Window> {
    let windows = all();
    let online = online_display_areas();
    let owners = recorded_owners_snapshot();
    let on = filter_on_display(display, &windows, &online, &owners);
    note_seen(display, &on);
    on
}

/// Whether `target` is physically located on `display` by on-screen geometry
/// alone, ignoring `RECORDED_OWNERS` (#414).
pub fn physically_on_display(display: DisplayId, target: WindowTarget) -> bool {
    let windows = all();
    let online = online_display_areas();
    let owners = BTreeMap::new();
    filter_on_display(display, &windows, &online, &owners)
        .into_iter()
        .any(|w| w.target == target)
}

/// Which virtual Agent Display `target` physically sits on right now, purely
/// from window and display geometry (ignoring `RECORDED_OWNERS`).
pub fn physical_display_of(target: WindowTarget) -> Option<DisplayId> {
    let window = all().into_iter().find(|w| w.target == target)?;
    let online = online_display_areas();
    agent_screen_model::arrangement::effective_agent_display(&window.bounds, &online, None)
        .map(|(id, _)| id)
}

/// Windows on a physical User Display, including system permission dialogs,
/// alerts and modal panels above layer 8 (excluding the menu bar and status
/// items at layers 24-25).
pub fn on_user_display(display: DisplayId) -> Vec<Window> {
    let windows: Vec<Window> = cg::on_screen_where(|_, layer, bounds| {
        (0..1000).contains(&layer)
            && layer != 24
            && layer != 25
            && bounds.width > 40.0
            && bounds.height > 40.0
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
    .collect();
    let online = online_display_areas();
    let owners = BTreeMap::new();
    filter_on_display(display, &windows, &online, &owners)
}

/// The display each window was last listed on by `on_display`, and the
/// window as listed, so a window that goes out of sight without closing is
/// still that display's to describe (`held_off_screen`), whether or not a
/// record holds it: a window an app opened straight onto the display has
/// none. The window server's lists leave out a hidden or minimized window,
/// so this is where its app and title come from. A window leaves it when
/// it closes, shows elsewhere, or goes home (`forget_seen`).
static LAST_SEEN: LazyLock<std::sync::Mutex<HashMap<u32, (DisplayId, Window)>>> =
    LazyLock::new(Default::default);

/// Recorded windows `held_off_screen` found closed, skipped until they
/// show on screen again.
static CLOSED: LazyLock<std::sync::Mutex<ClosedMarks>> = LazyLock::new(Default::default);

fn note_seen(display: DisplayId, windows: &[Window]) {
    let Ok(mut seen) = LAST_SEEN.lock() else {
        return;
    };
    // Closed windows leave at the next look; this bounds what never does.
    if seen.len() > 4096 {
        seen.clear();
    }
    for w in windows {
        seen.insert(w.target.window_id, (display, w.clone()));
    }
}

/// The window went home or to the user: it is no display's to describe.
pub fn forget_seen(window: u32) {
    if let Ok(mut seen) = LAST_SEEN.lock() {
        seen.remove(&window);
    }
}

/// The window as display `display` last listed it.
pub fn seen_on(display: DisplayId, window: u32) -> Option<Window> {
    LAST_SEEN
        .lock()
        .ok()?
        .get(&window)
        .filter(|(d, _)| *d == display)
        .map(|(_, w)| w.clone())
}

/// Whether `window_id` is currently on `display` (honoring `RECORDED_OWNERS`,
/// ADR 0018) or on screen elsewhere, using one zero-string-allocation
/// WindowServer scan instead of `on_display` + `cg::on_screen_ids`.
pub fn window_presence(display: DisplayId, window_id: u32) -> (bool, bool) {
    let Some((pid, layer, bounds)) = cg::on_screen_window_frame(window_id) else {
        return (false, false);
    };
    let own = std::process::id() as i32;
    let eligible =
        pid != own && (0..=8).contains(&layer) && bounds.width > 40.0 && bounds.height > 40.0;
    if !eligible {
        return (false, true);
    }
    let online = online_display_areas();
    let owners = recorded_owners_snapshot();
    let here = window_belongs_on_display(display, window_id, &bounds, &online, &owners);
    (here, !here)
}

/// Where `target`, a window display `display` holds, is now
/// (`agent_screen_model::presence`). Blocking: one on-screen scan; off
/// screen, one SkyLight call, whose Space count says whether the window
/// still exists (the window server's lists leave out a hidden or
/// minimized window), and for one that does an Accessibility read.
pub fn presence(display: DisplayId, target: WindowTarget) -> Presence {
    let (here, elsewhere) = window_presence(display, target.window_id);
    off_screen_presence(here, elsewhere, target)
}

fn off_screen_presence(here: bool, elsewhere: bool, target: WindowTarget) -> Presence {
    let spaces = std::cell::Cell::new((-1, -1));
    Presence::of(
        here,
        elsewhere,
        || {
            spaces.set(cg::spaces(target.window_id));
            // On no Space it is gone. -1: SkyLight can't say, so
            // Accessibility is asked.
            spaces.get().0 != 0
        },
        || why_away_on(target, spaces.get()),
    )
}

/// The windows display `display` holds, by the records' `recorded` or as
/// it last listed them, other than `shown` and `not_its`, that are open but
/// show nowhere: minimized, of a hidden app, or on a Space no display
/// shows (`agent_screen_model::presence`). Nothing to ask while every one
/// shows; then one id scan, and for each one off screen a SkyLight call,
/// and an Accessibility read for one that still exists. A window found
/// closed is skipped until it shows on screen again (`ClosedMarks`).
/// Blocking.
pub fn held_off_screen(
    display: DisplayId,
    recorded: &[WindowTarget],
    shown: &HashSet<u32>,
    not_its: &HashSet<u32>,
) -> Vec<(Window, Presence)> {
    let mut held: BTreeMap<u32, Option<Window>> =
        recorded.iter().map(|t| (t.window_id, None)).collect();
    if let Ok(seen) = LAST_SEEN.lock() {
        for (w, (d, window)) in seen.iter() {
            if *d == display {
                held.insert(*w, Some(window.clone()));
            }
        }
    }
    held.retain(|w, _| !shown.contains(w) && !not_its.contains(w));
    if held.is_empty() {
        return Vec::new();
    }
    let on = cg::on_screen_ids();
    {
        let mut closed = CLOSED.lock().unwrap_or_else(|e| e.into_inner());
        held.retain(|w, _| !closed.skip(*w, on.contains(w)));
    }
    let looked: Vec<(u32, Option<Window>, WindowTarget, Presence)> = held
        .into_iter()
        .filter_map(|(w, window)| {
            let target = window
                .as_ref()
                .map(|w| w.target)
                .or_else(|| recorded.iter().find(|t| t.window_id == w).copied())?;
            let presence = off_screen_presence(false, on.contains(&w), target);
            Some((w, window, target, presence))
        })
        .collect();
    {
        let mut closed = CLOSED.lock().unwrap_or_else(|e| e.into_inner());
        for (w, _, _, presence) in &looked {
            closed.note(*w, *presence);
        }
    }
    looked
        .into_iter()
        .filter_map(|(w, window, target, presence)| {
            let Some(_) = presence.off_screen() else {
                // On screen elsewhere, or closed: no longer this display's
                // to describe.
                if matches!(presence, Presence::Elsewhere | Presence::Closed) {
                    forget_seen(w);
                }
                return None;
            };
            let window = window.unwrap_or_else(|| Window {
                target,
                app: super::app::name(target.pid).unwrap_or_default(),
                title: String::new(),
                bounds: Rect::new(0.0, 0.0, 0.0, 0.0),
                layer: 0,
                off_display: false,
            });
            Some((window, presence))
        })
        .collect()
}

fn window_belongs_on_display(
    display: DisplayId,
    window_id: u32,
    bounds: &Rect,
    online_displays: &[(DisplayId, Rect, bool)],
    recorded_owners: &BTreeMap<u32, DisplayId>,
) -> bool {
    let Some(&(_, area, is_agent)) = online_displays.iter().find(|&&(id, _, _)| id == display)
    else {
        return false;
    };
    if !is_agent {
        let others: Vec<Rect> = online_displays
            .iter()
            .filter(|&&(id, _, _)| id != display)
            .map(|&(_, r, _)| r)
            .collect();
        return belongs(bounds, &area, &others);
    }
    agent_screen_model::arrangement::effective_agent_display(
        bounds,
        online_displays,
        recorded_owners.get(&window_id).copied(),
    )
    .is_some_and(|(owner, _)| owner == display)
}

/// Pop-ups on a display, open or fading out, front to back: menus at the
/// pop-up menu level (kCGPopUpMenuWindowLevel), as a web page's select
/// shows, and pop-ups an app draws itself, as a chat app's profile card
/// (`agent_screen_model::open_menu::Menu::of`).
pub fn menus_on(display: DisplayId) -> Vec<agent_screen_model::open_menu::Menu> {
    agent_screen_model::open_menu::popups(&cg::on_screen_listed(), cg::display_bounds(display))
}

/// The open menus on `display` after an input, the menus the agent's next
/// input may be meant for. A menu that was open before it (`seen`) and is
/// still opaque may be flashing the item the input chose: look again for
/// a moment, unless `waited`, until it fades out or the moment is over
/// (`agent_screen_model::open_menu`). Blocks for up to 300 ms.
pub fn menus_after_input(display: DisplayId, seen: &[u32], waited: bool) -> Vec<u32> {
    use agent_screen_model::open_menu::{CLOSING_WAIT_MS, LOOK_EVERY_MS, after_input};
    let until = std::time::Instant::now() + std::time::Duration::from_millis(CLOSING_WAIT_MS);
    let mut waited = waited;
    loop {
        if let Some(open) = after_input(seen, &menus_on(display), waited) {
            return open;
        }
        std::thread::sleep(std::time::Duration::from_millis(LOOK_EVERY_MS));
        waited = std::time::Instant::now() >= until;
    }
}

/// Move document windows that grew past the display's edges, such as
/// Calculator switching to Scientific, or under the strip that holds the
/// user's menu bar, as a zoomed window does, back inside. True when one
/// moved.
pub fn keep_inside(display: DisplayId) -> bool {
    let area = cg::display_bounds(display);
    let local = crate::model::usable_area(
        Rect::new(0.0, 0.0, area.width, area.height),
        super::menubar_height(display),
    );
    let mut moved = false;
    for window in on_display(display)
        .into_iter()
        .filter(|w| w.layer == 0 && !w.off_display)
    {
        let kept = window.bounds.kept_inside(&local);
        if kept != window.bounds {
            moved |= ax::set_frame(window.target, kept.offset(area.x, area.y)).is_ok();
        }
    }
    moved
}

/// Pull `target` inside `display`'s usable area if it overflows, serialized on
/// `target`'s move lane and re-checking `still_valid()` before and inside the
/// AX frame write so an ownership change stops the resize (#413). Blocking.
pub fn keep_inside_window_if(
    display: DisplayId,
    target: WindowTarget,
    still_valid: impl Fn() -> bool,
) -> bool {
    LANES.in_lane(target.window_id, || {
        if !still_valid() {
            return false;
        }
        let area = cg::display_bounds(display);
        let local = crate::model::usable_area(
            Rect::new(0.0, 0.0, area.width, area.height),
            super::menubar_height(display),
        );
        let Some(window) = on_display(display)
            .into_iter()
            .find(|w| w.target == target && w.layer == 0 && !w.off_display)
        else {
            return false;
        };
        let kept = window.bounds.kept_inside(&local);
        if kept == window.bounds || !still_valid() {
            return false;
        }
        ax::set_frame_asked_if(target, kept.offset(area.x, area.y), &still_valid).is_ok()
    })
}

/// Positively confirm that `target` (matching both `window_id` and `pid`) is
/// currently visible on-screen on a physical User Display and NOT on any Agent
/// Display, closet display, minimized, or on a hidden Space (#413).
pub fn confirmed_on_user_display(target: WindowTarget) -> bool {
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

pub fn find(window_id: u32) -> Option<Window> {
    all().into_iter().find(|w| w.target.window_id == window_id)
}

/// Whether the window sits on a virtual display of Agent Screen's, any
/// instance's, rather than on one of the user's screens. Blocking.
pub fn on_virtual_display(window_id: u32) -> bool {
    find(window_id).is_some_and(|w| display_role(&w) == crate::model::DisplayRole::Agent)
}

pub fn display_role(window: &Window) -> crate::model::DisplayRole {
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
pub fn on_any(bounds: &Rect, displays: &[DisplayId]) -> bool {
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
pub fn kept_on(displays: &[DisplayId]) -> std::collections::HashSet<u32> {
    let mut on: std::collections::HashSet<u32> = displays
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
pub fn held(target: WindowTarget, display: DisplayId, screen_name: Option<&str>) -> bool {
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

/// What Agent Screen knows of windows the user took back, and a lane per
/// window for the OS calls that move it. A move for the agent, a frame
/// write and a move home of one window take its lane in turn, so one
/// decided before a Take Back can't put the window on the display again
/// after it went home. The state lock is held only to read or change the
/// state, never across an OS call: the main thread reads it, and windows
/// never wait for each other.
#[derive(Default)]
pub struct Lanes {
    state: std::sync::Mutex<Returns>,
    lanes: std::sync::Mutex<std::collections::HashMap<u32, std::sync::Arc<std::sync::Mutex<()>>>>,
}

#[derive(Default)]
struct Returns {
    /// Taken back and not handed over since.
    returned: std::collections::BTreeSet<u32>,
    /// Moves home so far, by window.
    count: std::collections::HashMap<u32, u64>,
}

impl Lanes {
    fn state(&self) -> std::sync::MutexGuard<'_, Returns> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Run `f` in the window's lane, after the window's earlier OS calls.
    fn in_lane<T>(&self, window: u32, f: impl FnOnce() -> T) -> T {
        let lane = self
            .lanes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(window)
            .or_default()
            .clone();
        let held = lane.lock().unwrap_or_else(|e| e.into_inner());
        let out = f();
        drop(held);
        // Nobody else waits on it: let it go.
        let mut lanes = self.lanes.lock().unwrap_or_else(|e| e.into_inner());
        if lanes
            .get(&window)
            .is_some_and(|l| std::sync::Arc::strong_count(l) == 2)
        {
            lanes.remove(&window);
        }
        out
    }

    /// Non-blocking version of `in_lane`: acquires the per-window lane only if
    /// no move is currently holding it, so main-thread model updates can check
    /// live location and commit `keep_reopened_with_user` atomically without
    /// ever blocking or deadlocking (#413).
    fn try_in_lane<T>(&self, window: u32, f: impl FnOnce() -> T) -> Option<T> {
        let lane = self
            .lanes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(window)
            .or_default()
            .clone();
        let held = match lane.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        let out = f();
        drop(held);
        let mut lanes = self.lanes.lock().unwrap_or_else(|e| e.into_inner());
        if lanes
            .get(&window)
            .is_some_and(|l| std::sync::Arc::strong_count(l) == 2)
        {
            lanes.remove(&window);
        }
        Some(out)
    }

    /// Whether the user took the window back and nobody handed it over
    /// since. Never waits for an OS call.
    pub fn taken_back(&self, window: u32) -> bool {
        self.state().returned.contains(&window)
    }

    /// How many times a window went home so far. Never waits for an OS call.
    pub fn times_returned(&self, window: u32) -> u64 {
        self.state().count.get(&window).copied().unwrap_or(0)
    }

    /// Move for the agent, unless the user took the window back.
    pub fn agent_move<T>(
        &self,
        window: u32,
        f: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.in_lane(window, || {
            if self.state().returned.contains(&window) {
                return Err("the user took the window back".into());
            }
            f()
        })
    }

    /// Mark the window as the user's, then send it home with `home`. A
    /// window `home` couldn't move off the display is the agent's to move
    /// again.
    pub fn home(&self, window: u32, home: impl FnOnce() -> bool) -> bool {
        self.in_lane(window, || {
            let was_returned = {
                let mut state = self.state();
                *state.count.entry(window).or_default() += 1;
                !state.returned.insert(window)
            };
            let left = home();
            if !left && !was_returned {
                self.state().returned.remove(&window);
            }
            left
        })
    }

    /// Run `f`, for a hand-over or a frame write decided when the window had
    /// gone home `seen` times, unless it went home again since. With
    /// `handed_over`, the window is the agent's to move from now on.
    pub fn unless_returned_since<T>(
        &self,
        window: u32,
        seen: u64,
        handed_over: bool,
        f: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.in_lane(window, || {
            if self.state().count.get(&window).copied().unwrap_or(0) != seen {
                return Err("the user took the window back meanwhile".into());
            }
            let result = f()?;
            if handed_over {
                self.state().returned.remove(&window);
            }
            Ok(result)
        })
    }
}

static LANES: std::sync::LazyLock<Lanes> = std::sync::LazyLock::new(Lanes::default);

/// Move a window onto a display for the agent, unless the user took it
/// back. Blocking.
pub fn place_for_agent(
    target: WindowTarget,
    display: DisplayId,
    screen_name: Option<&str>,
) -> Result<(), String> {
    place_for_agent_if(target, display, screen_name, || true)
}

/// Move a window onto a display for the agent inside the per-window move lane,
/// aborting before any native move if `still_valid()` turns false (e.g. the
/// display ended or was replaced). Blocking.
pub fn place_for_agent_if(
    target: WindowTarget,
    display: DisplayId,
    screen_name: Option<&str>,
    still_valid: impl Fn() -> bool,
) -> Result<(), String> {
    LANES.agent_move(target.window_id, || {
        if !still_valid() {
            return Err("the display ended".into());
        }
        place_if(target, display, screen_name, &still_valid)
    })
}

/// Move a recorded window from Review Display `from` onto `display` inside
/// the per-window move lane (#414). Verifies `physically_on_display(from)`
/// once before `AXPosition` (never inside `still_valid`, which AX re-checks
/// before `AXSize` after the window has already left `from`), then checks
/// `still_valid()` right after the blocking source lookup and before the
/// native write.
pub fn place_from_review_if(
    target: WindowTarget,
    display: DisplayId,
    screen_name: Option<&str>,
    from: DisplayId,
    still_valid: impl Fn() -> bool,
) -> Result<(), String> {
    LANES.agent_move(target.window_id, || {
        if !physically_on_display(from, target) {
            return Err(format!("display {from} no longer has the window"));
        }
        if !still_valid() {
            return Err("the display ended".into());
        }
        place_if(target, display, screen_name, &still_valid)
    })
}

/// Recover a window physically stranded on an ended Review Display `from`
/// inside the per-window move lane (#414). Runs even if an earlier return
/// left `window` marked in `LANES.returned`, verifies `physically_on_display`
/// first and `still_valid()` right after (atomically in the lane before the
/// native write), and clears `LANES.returned` once the move lands so settling
/// retries succeed.
pub fn place_stranded_on_review_if(
    target: WindowTarget,
    display: DisplayId,
    screen_name: Option<&str>,
    from: DisplayId,
    still_valid: impl Fn() -> bool,
) -> Result<(), String> {
    LANES.in_lane(target.window_id, || {
        if !physically_on_display(from, target) {
            return Err(format!("display {from} no longer has the window"));
        }
        if !still_valid() {
            return Err("the display ended".into());
        }
        let result = place_if(target, display, screen_name, &still_valid);
        if result.is_ok() || physically_on_display(display, target) {
            LANES.state().returned.remove(&target.window_id);
        }
        result
    })
}

/// Put a window that fell off its display back into `bounds` after the
/// displays changed (#291), decided when it had gone home `seen` times,
/// unless it went home since: a Take Back, in the same lane, always wins.
/// Blocking.
pub fn put_back_unless_returned(
    target: WindowTarget,
    bounds: Rect,
    seen: u64,
) -> Result<(), String> {
    put_back_unless_returned_if(target, bounds, seen, || true)
}

/// `put_back_unless_returned`, aborting inside the move lane before any AX
/// lookup, App Turn wait, or native write if `still_valid()` turns false
/// (#413). Blocking.
pub fn put_back_unless_returned_if(
    target: WindowTarget,
    bounds: Rect,
    seen: u64,
    still_valid: impl Fn() -> bool,
) -> Result<(), String> {
    LANES.unless_returned_since(target.window_id, seen, false, || {
        if !still_valid() {
            return Err("cancelled".into());
        }
        ax::move_into_if(target, bounds, &still_valid).map_err(|e| format!("{e:?}"))
    })
}

/// If a partially-placed reopened window landed on `from_display` before
/// `AXSize` cancelled, move it back to the user's main display inside the
/// per-window move lane while `still_ours()` holds (so a newer Hand Over is
/// never disturbed). Returns `true` when `still_ours()` holds and the window
/// is confirmed off `from_display` (#413). Blocking.
/// Run `f` serialized on `window`'s per-window move lane so background frame
/// writes (such as repark shifts) never race Take Back or `keep_reopened_with_user`
/// commits (#413). Blocking.
pub fn in_window_lane<T>(window: u32, f: impl FnOnce() -> T) -> T {
    LANES.in_lane(window, f)
}

/// Non-blocking per-window lane guard for main-thread ownership commits:
/// returns `None` if a background move currently holds `window`'s lane (#413).
pub fn try_in_window_lane<T>(window: u32, f: impl FnOnce() -> T) -> Option<T> {
    LANES.try_in_lane(window, f)
}

/// Whether `window` (belonging to `expected_pid`) is still off `expected_space`
/// according to a fresh SkyLight Space snapshot (#413). Blocking.
pub fn still_stray_on_space(
    window: u32,
    expected_pid: i32,
    display_uuid: &str,
    expected_space: u64,
) -> bool {
    use agent_screen_model::spaces::{self, Candidate};
    if !cg::listed(window).is_some_and(|w| w.pid == expected_pid) {
        return false;
    }
    let Some(displays) = cg::display_spaces() else {
        return false;
    };
    let Some(window_spaces) = cg::window_spaces(window) else {
        return false;
    };
    spaces::stray_moves(
        &displays,
        &[Candidate {
            window,
            display_uuid: display_uuid.to_string(),
            window_spaces,
        }],
    ) == [(window, expected_space)]
}

/// Move a reopened window back off `from_display` to the user's main screen
/// inside the per-window move lane if an aborted placement landed on
/// `from_display`, gated on `still_ours()` before and after the AX write so an
/// in-flight or committed Hand Over is never touched. Returns `true` only when
/// the window is positively confirmed on-screen on a physical User Display (and
/// off `from_display` and every Agent Display) AND `still_ours()` holds right
/// after (#413). Blocking.
pub fn return_reopened_if(
    target: WindowTarget,
    from_display: DisplayId,
    still_ours: impl Fn() -> bool,
) -> bool {
    LANES.in_lane(target.window_id, || {
        if !still_ours() {
            return false;
        }
        if !physically_on_display(from_display, target) {
            return confirmed_on_user_display(target) && still_ours();
        }
        let main = cg::display_bounds(cg::main_display());
        let _ = ax::move_into_if(target, main, &still_ours);
        !physically_on_display(from_display, target)
            && confirmed_on_user_display(target)
            && still_ours()
    })
}

/// Outcome of attempting to move a stray window back to its display's Space
/// inside the per-window move lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpaceMove {
    /// Submitted to SkyLight.
    Moved,
    /// Skipped because Take Back, Takeover, display end, or a Space switch
    /// made the move stale before submission.
    Skipped,
    /// This macOS lacks the bridged Space move operation.
    Unavailable,
}

/// Move a recorded window back to its Agent Display's Space inside the
/// per-window move lane: serialized with Take Back (`seen`), and re-validated
/// against canonical live/non-takeover ownership, the Space-change epoch,
/// `still_valid()`, and a fresh SkyLight Space snapshot immediately before
/// submission (#413). Blocking.
#[allow(clippy::too_many_arguments)]
pub fn move_to_space_unless_returned_if(
    window: u32,
    expected_display: DisplayId,
    expected_pid: i32,
    display_uuid: &str,
    expected_space: u64,
    seen: u64,
    epoch: &std::sync::atomic::AtomicU64,
    expected_epoch: u64,
    still_valid: impl Fn() -> bool,
) -> SpaceMove {
    use agent_screen_model::spaces::{self, Candidate};
    use std::sync::atomic::Ordering;

    match LANES.unless_returned_since(window, seen, false, || {
        if !still_valid()
            || space_eligible_owner(window) != Some((expected_display, expected_pid))
            || !cg::listed(window).is_some_and(|w| w.pid == expected_pid)
        {
            return Ok(SpaceMove::Skipped);
        }
        if epoch.load(Ordering::SeqCst) != expected_epoch {
            return Ok(SpaceMove::Skipped);
        }
        let Some(displays) = cg::display_spaces() else {
            return Ok(SpaceMove::Skipped);
        };
        let Some(window_spaces) = cg::window_spaces(window) else {
            return Ok(SpaceMove::Skipped);
        };
        let still_needed = spaces::stray_moves(
            &displays,
            &[Candidate {
                window,
                display_uuid: display_uuid.to_string(),
                window_spaces,
            }],
        ) == [(window, expected_space)];
        if !still_needed {
            return Ok(SpaceMove::Skipped);
        }
        if !still_valid()
            || space_eligible_owner(window) != Some((expected_display, expected_pid))
            || epoch.load(Ordering::SeqCst) != expected_epoch
        {
            return Ok(SpaceMove::Skipped);
        }
        if cg::move_window_to_space(window, expected_space) {
            Ok(SpaceMove::Moved)
        } else {
            Ok(SpaceMove::Unavailable)
        }
    }) {
        Ok(outcome) => outcome,
        Err(_) => SpaceMove::Skipped,
    }
}

/// Mark a window as the user's, after any move for the agent in flight,
/// then send it home with `home`, before any later one. `home` says whether
/// the window left the display, and so does this. Blocking.
pub fn return_home(window: u32, home: impl FnOnce() -> bool) -> bool {
    LANES.home(window, home)
}

/// How many times a window went home so far: read on the main thread when
/// a move or frame write is decided. Doesn't wait for any OS call.
pub fn times_returned(window: u32) -> u64 {
    LANES.times_returned(window)
}

/// Whether the window is the user's: taken back and not handed over since,
/// or Kept (Take Back or a Keep answer, including `keep_reopened_with_user`).
/// Both are published synchronously before any move home starts, so a
/// background frame write decided earlier, such as a repark shift, checks
/// this right before every AX write (#413). Never waits for an OS call.
pub fn is_users(window: u32) -> bool {
    LANES.taken_back(window) || crate::autonomy::is_kept_now(window)
}

/// place_handed_over_if's error when a recovery's window came onto the
/// user's screen since it was chosen: it needs the user's consent now.
pub const NOW_ON_SCREEN: &str = "the window came onto the user's screen meanwhile";

/// Move a window handed over onto a display, unless it went home again
/// since the hand-over was decided (`seen` from `times_returned`) or
/// `still_valid()` turns false before placement (e.g. the display ended).
/// With `require_off_screen`, a recovery's, a window now on the user's
/// screen stays there (`NOW_ON_SCREEN`). What the recovery of an off-screen
/// window changed, kept for its way home. Blocking.
pub fn place_handed_over_if(
    target: WindowTarget,
    display: DisplayId,
    screen_name: Option<&str>,
    seen: u64,
    require_off_screen: bool,
    still_valid: impl Fn() -> bool,
) -> Result<Recovered, String> {
    LANES.in_lane(target.window_id, || {
        if LANES
            .state()
            .count
            .get(&target.window_id)
            .copied()
            .unwrap_or(0)
            != seen
        {
            return Err("the user took the window back meanwhile".into());
        }
        if !still_valid() {
            return Err("the display ended".into());
        }
        // Off screen: minimized, hidden or on another Space, it comes onto
        // the display (`recover_if`); it goes back where it was if it can't
        // be placed. A recovery's window the user can see now is theirs to
        // give.
        let recovered = if !cg::on_screen_ids().contains(&target.window_id) {
            recover_if(target, display, require_off_screen, &still_valid)?
        } else if require_off_screen && !physically_on_display(display, target) {
            return Err(NOW_ON_SCREEN.into());
        } else {
            Recovered::default()
        };
        if !still_valid() {
            recovered.undo(target);
            return Err("the display ended".into());
        }
        let placed = place_if(target, display, screen_name, &still_valid);
        if let Err(error) = &placed
            && recovered != Recovered::default()
        {
            log::info!(
                "window {} not placed ({error}); back where it was",
                target.window_id
            );
            recovered.undo(target);
        }
        if placed.is_ok() || physically_on_display(display, target) {
            LANES.state().returned.remove(&target.window_id);
        }
        placed.map(|()| recovered)
    })
}

/// Write a window's frame for the agent, unless it went home since `seen`.
/// Blocking.
pub fn write_frame_unless_returned<T>(
    window: u32,
    seen: u64,
    write: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    LANES.unless_returned_since(window, seen, false, write)
}

/// Raise a window the agent placed above its app's other windows on Agent
/// Display `display` (#342), with AXRaise, which orders it front and
/// activates nothing (ADR 0022). In the window's lane, after any Take Back
/// in flight, and not once it went home since `seen` (`times_returned`).
/// The AX element is found first, as that may wait on the app; each raise
/// then follows a fresh read of the display's bounds, the window list and
/// the user's front app, and goes out only on `placement::raise_step`'s
/// `Raise`: never for a window off the display, one whose app is the
/// user's front app or a front app that can't be read. The step it ended
/// at: `Front` once it is in front of its app's windows there. Blocking.
pub fn raise_on_display_if(
    target: WindowTarget,
    display: DisplayId,
    seen: u64,
    still_valid: impl Fn() -> bool,
) -> RaiseStep {
    LANES
        .unless_returned_since(target.window_id, seen, false, || {
            if !still_valid() {
                return Ok(RaiseStep::Returned);
            }
            Ok(raise_in_lane_if(target, display, &still_valid))
        })
        .unwrap_or(RaiseStep::Returned)
}

fn raise_in_lane_if(
    target: WindowTarget,
    display: DisplayId,
    still_valid: &dyn Fn() -> bool,
) -> RaiseStep {
    let step = || {
        if !still_valid() {
            return RaiseStep::Returned;
        }
        if cg::window_display_role(display) != crate::model::DisplayRole::Agent {
            return RaiseStep::NotOnDisplay;
        }
        let area = cg::display_bounds(display);
        let order: Vec<(u32, i32)> = all()
            .into_iter()
            .filter(|w| w.layer == 0 && area.contains(w.bounds.mid()))
            .map(|w| (w.target.window_id, w.target.pid))
            .collect();
        raise_step(
            &order,
            target.window_id,
            target.pid,
            super::app::frontmost_pid(),
        )
    };
    let first = step();
    if first != RaiseStep::Raise {
        return first;
    }
    let Some(element) = ax::window_element(target) else {
        return RaiseStep::NotOnDisplay;
    };
    let mut now = first;
    for _ in 0..3 {
        // Read again right before the raise: the lookup may have waited.
        now = step();
        if now != RaiseStep::Raise {
            return now;
        }
        if ax::perform_if(&element, "AXRaise", still_valid).is_none() && !still_valid() {
            return RaiseStep::Returned;
        }
        for _ in 0..5 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            now = step();
            if now != RaiseStep::Raise {
                return now;
            }
        }
    }
    now
}

pub fn place(
    target: WindowTarget,
    display: DisplayId,
    screen_name: Option<&str>,
) -> Result<(), String> {
    place_if(target, display, screen_name, || true)
}

pub fn place_if(
    target: WindowTarget,
    display: DisplayId,
    screen_name: Option<&str>,
    still_valid: impl Fn() -> bool,
) -> Result<(), String> {
    if !still_valid() {
        return Err("the display ended".into());
    }
    let pid_matches = || cg::listed(target.window_id).is_some_and(|w| w.pid == target.pid);
    if pid_matches()
        && !super::aerospace::ignores_now()
        && let Some(aerospace) = AeroSpace::current()
        && let Some(name) = screen_name
        && let Ok(Some(monitor)) = aerospace.monitor_id(name)
    {
        if !still_valid() {
            return Err("the display ended".into());
        }
        // AeroSpace doesn't manage panels, such as an Open panel, and
        // learns of a new window a moment late: move those directly. Run the
        // CG PID check BEFORE the final `still_valid()` ownership check (#413).
        let aero_valid = || pid_matches() && still_valid();
        let Err(refused) = aerospace.move_to_monitor_if(target.window_id, &monitor, aero_valid)
        else {
            return Ok(());
        };
        if !still_valid() {
            return Err("the display ended".into());
        }
        return ax::move_into_if(target, cg::display_bounds(display), &still_valid)
            .map_err(|e| format!("AeroSpace refused ({refused}) and Accessibility refused ({e})"));
    }
    if !still_valid() {
        return Err("the display ended".into());
    }
    ax::move_into_if(target, cg::display_bounds(display), &still_valid)
        .map_err(|e| format!("Accessibility refused: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn window(pid: i32, window_id: u32) -> Window {
        Window {
            target: WindowTarget { pid, window_id },
            app: String::new(),
            title: String::new(),
            bounds: Rect::default(),
            layer: 0,
            off_display: false,
        }
    }

    #[test]
    fn an_app_is_read_once_for_all_its_windows() {
        let mut reads = Vec::new();
        let away = away_by_app(
            vec![
                window(1, 10),
                window(1, 11),
                window(1, 12),
                window(2, 20),
                window(2, 21),
            ],
            |pid, wanted| {
                let mut ids: Vec<u32> = wanted.iter().copied().collect();
                ids.sort_unstable();
                reads.push((pid, ids));
                let mut map = HashMap::new();
                if pid == 1 {
                    map.insert(10, true);
                    map.insert(11, false);
                } else {
                    map.insert(20, false);
                }
                (map, pid == 2)
            },
            |w| {
                if w.target.window_id == 12 {
                    (1, 0)
                } else {
                    (1, 1)
                }
            },
        );
        assert_eq!(reads, vec![(1, vec![10, 11, 12]), (2, vec![20, 21])]);
        let whys: Vec<_> = away.into_iter().map(|(_, why)| why).collect();
        assert_eq!(whys[0], PutAway::Minimized);
        assert_eq!(whys[1], PutAway::OtherSpace);
        assert_eq!(whys[2], PutAway::Closed);
        assert_eq!(whys[3], PutAway::Hidden);
        assert_eq!(whys[4], PutAway::OtherSpace);
    }

    /// Runs `f` on a thread; whether it finished within 300 ms.
    fn finishes(f: impl FnOnce() + Send + 'static) -> bool {
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            f();
            let _ = done.send(());
        });
        finished.recv_timeout(Duration::from_millis(300)).is_ok()
    }

    #[test]
    fn a_stuck_move_home_blocks_neither_reads_nor_other_windows() {
        let lanes = std::sync::Arc::new(Lanes::default());
        let (release, held) = mpsc::channel::<()>();
        let (entered, inside) = mpsc::channel::<()>();
        let stuck = std::thread::spawn({
            let lanes = lanes.clone();
            move || {
                lanes.home(1, move || {
                    let _ = entered.send(());
                    // An app that doesn't answer Accessibility.
                    let _ = held.recv_timeout(Duration::from_secs(5));
                    true
                })
            }
        });
        inside.recv_timeout(Duration::from_secs(1)).unwrap();
        let read = finishes({
            let lanes = lanes.clone();
            move || {
                lanes.times_returned(1);
            }
        });
        let other_home = finishes({
            let lanes = lanes.clone();
            move || {
                lanes.home(2, || true);
            }
        });
        let other_move = finishes({
            let lanes = lanes.clone();
            move || {
                let _ = lanes.agent_move(3, || Ok(()));
                let _ = lanes.unless_returned_since(4, 0, true, || Ok(()));
            }
        });
        // The same window waits its turn.
        let same = finishes({
            let lanes = lanes.clone();
            move || {
                let _ = lanes.agent_move(1, || Ok(()));
            }
        });
        let _ = release.send(());
        stuck.join().unwrap();
        assert!(read, "the main thread's read waited for an OS call");
        assert!(
            other_home && other_move,
            "another window waited for this one's OS call"
        );
        assert!(!same, "the same window's move ran beside its move home");
        // Once home, the agent's move is refused.
        assert!(lanes.agent_move(1, || Ok(())).is_err());
    }

    #[test]
    fn a_move_decided_before_a_take_back_stays_home() {
        let lanes = Lanes::default();
        let seen = lanes.times_returned(5);
        lanes.home(5, || true);
        let mut moved = false;
        assert!(
            lanes
                .unless_returned_since(5, seen, true, || {
                    moved = true;
                    Ok(())
                })
                .is_err()
        );
        assert!(!moved);
        // Handed over again after it: the agent's to move once more.
        let now = lanes.times_returned(5);
        assert!(lanes.unless_returned_since(5, now, true, || Ok(())).is_ok());
        assert!(lanes.agent_move(5, || Ok(())).is_ok());
    }

    #[test]
    fn a_failed_handover_keeps_the_window_returned() {
        let lanes = Lanes::default();
        lanes.home(6, || true);
        let seen = lanes.times_returned(6);
        assert!(
            lanes
                .unless_returned_since(6, seen, true, || {
                    Err::<(), _>("the app refused the move".into())
                })
                .is_err()
        );
        assert!(lanes.agent_move(6, || Ok(())).is_err());
    }

    #[test]
    fn a_window_that_couldnt_go_home_is_the_agents_to_move_again() {
        let lanes = Lanes::default();
        assert!(!lanes.home(7, || false));
        assert!(lanes.agent_move(7, || Ok(())).is_ok());
        // Still, a move decided before the try doesn't follow it.
        assert!(lanes.unless_returned_since(7, 0, false, || Ok(())).is_err());
        // One the user had taken back before stays theirs.
        assert!(lanes.home(8, || true));
        assert!(!lanes.home(8, || false));
        assert!(lanes.agent_move(8, || Ok(())).is_err());
    }

    #[test]
    fn taken_back_holds_from_home_until_handed_over() {
        let lanes = Lanes::default();
        assert!(!lanes.taken_back(9));
        // Marked before the move home finishes, so a frame write waiting
        // in the lane sees it (#413).
        lanes.home(9, || {
            assert!(lanes.state().returned.contains(&9));
            true
        });
        assert!(lanes.taken_back(9));
        let seen = lanes.times_returned(9);
        assert!(
            lanes
                .unless_returned_since(9, seen, true, || Ok(()))
                .is_ok()
        );
        assert!(!lanes.taken_back(9));
        assert!(!lanes.home(10, || false));
        assert!(!lanes.taken_back(10));
    }

    #[test]
    fn a_frame_write_after_the_window_went_home_doesnt_run() {
        let seen = times_returned(900_003);
        return_home(900_003, || true);
        let mut wrote = false;
        let result = write_frame_unless_returned(900_003, seen, || {
            wrote = true;
            Ok(())
        });
        assert!(!wrote && result.is_err(), "the writer ran after Take Back");
        // Decided after the return, it writes.
        let now = times_returned(900_003);
        assert!(write_frame_unless_returned(900_003, now, || Ok(())).is_ok());
    }

    #[test]
    fn filter_on_display_uses_recorded_owners_on_virtual_displays_and_geometry_on_user_screens() {
        let online = [
            (1, Rect::new(0.0, 0.0, 2560.0, 1440.0), false),
            (7, Rect::new(2560.0, -800.0, 1280.0, 800.0), true),
            (8, Rect::new(3840.0, -800.0, 1280.0, 800.0), true),
        ];
        let win = |window_id, x, y| Window {
            target: WindowTarget { pid: 42, window_id },
            app: "Test".into(),
            title: format!("w{window_id}"),
            bounds: Rect::new(x, y, 400.0, 300.0),
            layer: 0,
            off_display: false,
        };
        let windows = vec![
            // Recorded on 7, transiently sitting on 8 before AX shift finishes.
            win(10, 3940.0, -700.0),
            // Unrecorded sheet sitting on 8.
            win(11, 4000.0, -650.0),
            // Recorded on 7, returned to user screen 1.
            win(12, 200.0, 200.0),
            // Recorded on 7, actually sitting on 7.
            win(13, 2660.0, -700.0),
        ];
        let mut owners = BTreeMap::new();
        owners.insert(10, 7);
        owners.insert(12, 7);
        owners.insert(13, 7);

        let on_7 = filter_on_display(7, &windows, &online, &owners);
        assert_eq!(on_7.len(), 2);
        assert_eq!(on_7[0].target.window_id, 10);
        assert!(on_7[0].off_display);
        assert_eq!(on_7[0].bounds, Rect::new(1380.0, 100.0, 400.0, 300.0));
        let off_json = on_7[0].display_json(1.0);
        assert_eq!(off_json["offDisplay"], json!(true));
        assert!(off_json.get("x").is_none() && off_json.get("y").is_none());

        assert_eq!(on_7[1].target.window_id, 13);
        assert!(!on_7[1].off_display);
        let on_json = on_7[1].display_json(1.0);
        assert!(on_json.get("offDisplay").is_none());
        assert_eq!(on_json["x"], json!(100));
        assert_eq!(on_json["y"], json!(100));

        // Display 8 sees only its own unrecorded window 11 in `filter_on_display`,
        // yet `physically_occupied_displays` STILL flags 8 as occupied if 8 were
        // a spare covered by 7's unshifted window 10 (L4).
        let on_8 = filter_on_display(8, &windows, &online, &owners);
        assert_eq!(on_8.len(), 1);
        assert_eq!(on_8[0].target.window_id, 11);
        let occupied = physically_occupied_displays(&[8], &[windows[0].clone()], &online);
        assert!(occupied.contains(&8));
        // A narrow overhang from a window centered on display 7 does NOT mark 8 occupied (M1).
        let overhang = win(14, 920.0, 100.0);
        assert!(physically_occupied_displays(&[8], &[overhang], &online).is_empty());

        let on_user = filter_on_display(1, &windows, &online, &owners);
        assert_eq!(on_user.len(), 1);
        assert_eq!(on_user[0].target.window_id, 12);

        // `window_belongs_on_display` must match `filter_on_display` for every
        // display/window pair (user display and recorded-owner agent displays).
        for display_id in [1, 7, 8] {
            let expected: HashSet<u32> = filter_on_display(display_id, &windows, &online, &owners)
                .into_iter()
                .map(|w| w.target.window_id)
                .collect();
            for w in &windows {
                assert_eq!(
                    window_belongs_on_display(
                        display_id,
                        w.target.window_id,
                        &w.bounds,
                        &online,
                        &owners
                    ),
                    expected.contains(&w.target.window_id),
                    "mismatch for display {display_id} window {}",
                    w.target.window_id
                );
            }
        }
    }
}
