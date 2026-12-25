//! Dismissing an Agent Display: every window on it is either returned to the
//! user or closed, then the display goes away.
//!
//! The agent's Disposition decides each window by default. Without one, the
//! windows the agent opened close and everything else returns. A Handover
//! always returns, whatever the agent said. The user sees the plan and can
//! change any window before confirming.

use crate::i18n::t;
use crate::mac::aerospace::AeroSpace;
use crate::mac::{ax, cg, claims, windows};
use crate::model::{Display, Disposition, Fate, Home, Origin, Rect, WindowTarget, default_fate};
use agent_screen_model::claims::WorkspaceReturn;
use agent_screen_model::stranding::{HomePosition, Placement, Return, ReturnFrame, unheld_home};
use std::collections::HashSet;

#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub target: WindowTarget,
    pub app: String,
    pub title: String,
    pub fate: Fate,
    /// A Handover: the user's own window, never closed.
    pub locked: bool,
    pub home: Option<Home>,
    /// Why the default is what it is, shown under the window's name.
    pub reason: String,
}

impl Item {
    /// "Safari · Flights", or just the app when the title adds nothing.
    pub(crate) fn name(&self) -> String {
        if self.title.is_empty() || self.title == self.app {
            self.app.clone()
        } else {
            format!("{} · {}", self.app, self.title)
        }
    }
}

pub(crate) fn plan<H>(display: &Display<H>) -> Vec<Item> {
    if !display.is_virtual() {
        return Vec::new();
    }
    let launched: HashSet<i32> = display
        .records
        .values()
        .filter(|r| r.origin == Origin::Launched)
        .map(|r| r.target.pid)
        .collect();
    windows::on_display(display.id)
        .into_iter()
        .map(|window| {
            let record = display.records.get(&window.target.window_id);
            let origin = record.map(|r| r.origin);
            let disposition = record.and_then(|r| r.disposition);
            let of_launched_app = launched.contains(&window.target.pid);
            Item {
                target: window.target,
                app: window.app,
                title: window.title,
                fate: default_fate(origin, disposition, of_launched_app),
                locked: origin == Some(Origin::HandedOver),
                home: record.and_then(|r| r.home.clone()),
                reason: fate_reason(origin, disposition, of_launched_app, display.agent_name()),
            }
        })
        .collect()
}

/// Why the default is what it is, shown under the window's name.
fn fate_reason(
    origin: Option<Origin>,
    disposition: Option<Disposition>,
    of_launched_app: bool,
    agent: &str,
) -> String {
    match (origin, disposition) {
        (Some(Origin::HandedOver), _) => t("You handed this over", "你交出的窗口").into(),
        (_, Some(Disposition::Keep)) => tf!("{agent} suggests keeping it", "{agent} 建议保留"),
        (_, Some(Disposition::Close)) => tf!("{agent} suggests closing it", "{agent} 建议关闭"),
        (Some(Origin::Launched), None) => tf!(
            "Opened by {agent}, no suggestion",
            "{agent} 打开的，未指定去向"
        ),
        (Some(Origin::Placed | Origin::Found), None) => tf!(
            "Moved here by {agent}, no suggestion",
            "{agent} 移进来的，未指定去向"
        ),
        (None, None) => {
            if of_launched_app {
                tf!("From an app {agent} opened", "{agent} 打开的 app 的窗口")
            } else {
                tf!("Not placed here by {agent}", "不是 {agent} 放进来的")
            }
        }
    }
}

/// Whether to ask before dismissing. An empty display nobody uses just goes.
pub(crate) fn needs_confirmation<H>(items: &[Item], display: &Display<H>) -> bool {
    !items.is_empty() || display.is_live()
}

/// Windows still on the Agent Display after `execute` ran.
#[derive(Clone, Debug, Default)]
pub(crate) struct ExecuteOutcome {
    /// Closed windows still open a moment later (e.g. asking whether to save).
    pub asking: Vec<WindowTarget>,
    /// `GiveBack` windows that couldn't leave the display and stayed claimed.
    pub stayed: Vec<WindowTarget>,
}

/// Close and return windows. Blocking. Returns windows that stayed on the
/// display (either still open after closing, or unable to return to the
/// Dock / user screen): removing the display while they are still there
/// would make macOS move them onto the user's screen.
///
/// `main_name` is the main screen's name, read on the main thread.
pub(crate) fn execute(items: &[Item], main_name: Option<&str>) -> ExecuteOutcome {
    let closing: Vec<WindowTarget> = items
        .iter()
        .filter(|i| i.fate == Fate::Close)
        .map(|i| i.target)
        .filter(|&target| {
            // The agents' browser instance closes its pages through its
            // pipe: Dia's close button takes no accessibility press.
            // A press on one the pipe couldn't close would move it to the
            // user's screen; the instance quits below instead.
            let pressed = crate::mac::devtools::close_agents_window(target)
                || (!crate::mac::devtools::is_agents(target.pid) && ax::close(target).is_ok());
            if !pressed {
                tracing::warn!("window {} has no close button that works", target.window_id);
            }
            pressed
        })
        .collect();
    // An agents' browser window the pipe couldn't close, as Dia's, whose
    // windows Chromium gives no frame: the instance quits when it has no
    // window beyond these, since a window left on a display that goes lands
    // on the user's screen.
    let shut: Vec<WindowTarget> = items
        .iter()
        .filter(|i| i.fate == Fate::Close)
        .map(|i| i.target)
        .collect();
    let mut quit = Vec::new();
    for t in &shut {
        if crate::mac::devtools::is_agents(t.pid)
            && !quit.contains(&t.pid)
            && windows::all().iter().all(|w| {
                w.target.pid != t.pid
                    || w.layer != 0
                    || shut.iter().any(|s| s.window_id == w.target.window_id)
            })
        {
            quit.push(t.pid);
        }
    }
    for pid in quit {
        if windows::all()
            .iter()
            .any(|w| w.target.pid == pid && w.layer == 0)
        {
            crate::mac::devtools::quit_agents(pid);
        }
    }
    let mut stayed = Vec::new();
    for item in items.iter().filter(|i| i.fate == Fate::GiveBack) {
        if !give_back(item.target, item.home.as_ref(), main_name) {
            stayed.push(item.target);
        }
    }
    // Most windows go within a few hundred milliseconds.
    let mut open = closing;
    for _ in 0..15 {
        open.retain(|t| windows::find(t.window_id).is_some());
        if open.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if !open.is_empty() {
        tracing::info!(
            "{} window(s) still open after closing, maybe asking to save",
            open.len()
        );
    }
    if !stayed.is_empty() {
        tracing::warn!(
            "{} window(s) couldn't leave the display during dismissal",
            stayed.len()
        );
    }
    ExecuteOutcome {
        asking: open,
        stayed,
    }
}

/// A window returns to where it came from when we know that and its middle
/// is clear, otherwise centered on a clear display of the user's
/// (`cg::return_to`). True once it is off every Agent
/// Display; a window that isn't stays claimed where it is. Blocking.
pub(crate) fn give_back(
    target: WindowTarget,
    home: Option<&Home>,
    main_name: Option<&str>,
) -> bool {
    if let Some((stage, frame)) = user_stage_home(home) {
        // Debug builds: the claim stays the whole way, and a window that
        // can't go home claimed stays where it is rather than going
        // anywhere AeroSpace or the user's screen could have it.
        if !claims::claim_confirmed(target.window_id, stage) {
            tracing::warn!(
                "window {} not returned: its claim for the user stand-in stage wasn't published",
                target.window_id
            );
            return false;
        }
        if let Err(error) = ax::set_frame(target, frame) {
            tracing::warn!(
                "could not return window {} to the user stand-in stage: {error:?}",
                target.window_id
            );
            return false;
        }
        return true;
    }
    // A window taken from an Agent Display no session holds, such as one
    // the user made with Peek's +, goes back there while it still is one:
    // the user put it there (ADR 0017). Claimed for that display, AeroSpace
    // leaves it there.
    if let Some(home) = home.filter(|h| !h.minimized)
        && let Some((display_id, frame)) = unheld_home(
            home.display,
            home.frame,
            &cg::screens(),
            windows::unheld_lifetime,
        )
    {
        claims::claim(target.window_id, display_id);
        if ax::set_frame(target, frame).is_ok()
            && windows::physically_on_display(display_id, target)
        {
            tracing::info!(
                "window {} went back to display {display_id}, which no session holds",
                target.window_id
            );
            return true;
        }
        tracing::info!(
            "window {} didn't go back to display {display_id}; it goes to the user's screen",
            target.window_id
        );
    }
    // The window stays claimed until it is off every Agent Display.
    // AeroSpace leaves an unclaimed window its app keeps on one where it is,
    // and the user would never see it again. No move from here on claims
    // it, and none puts it on an Agent Display.
    let _returning = claims::returning();
    let window = target.window_id;
    // One the user had minimized goes back to the Dock (#221).
    if let Some(home) = home.filter(|h| h.minimized) {
        let Some(frame) = cg::return_to(home.placement()).return_frame() else {
            return false;
        };
        match windows::put_back(target, frame) {
            // Back in the Dock, put_back released its claim.
            Ok(())
                if claims::display_of(window).is_none()
                    || claims::release_once_off(window, true) =>
            {
                return true;
            }
            Ok(()) => tracing::warn!("window {window} went back to the Dock but stays claimed"),
            Err(windows::PutBackError::FrameNotRestored)
                if matches!(frame, ReturnFrame::Home(_)) =>
            {
                tracing::warn!(
                    "window {window} went back to the Dock, but its old frame couldn't be restored"
                );
                if claims::display_of(window).is_none() || claims::release_once_off(window, true) {
                    return true;
                }
            }
            Err(error) => {
                tracing::warn!("could not put window {window} back in the Dock: {error}");
            }
        }
        // Never on to the user's screen: un-minimized, it would draw
        // there. It stays on the Agent Display, claimed, to try again.
        return false;
    }
    if let Some(home) = home {
        if let Some(workspace) = &home.workspace
            && let Some(aerospace) = AeroSpace::current()
        {
            // AeroSpace files a claimed window back with the claimed ones at
            // its next refresh, so the claim goes for this move and comes
            // back if the window didn't leave. Filed in the workspace, it is
            // AeroSpace's to lay out there, even before its frame follows.
            let WorkspaceReturn::Ready { previous } = claims::withdraw_for_workspace(window) else {
                return false;
            };
            let moved = aerospace.move_window(window, workspace).is_ok();
            let filed = || {
                aerospace.workspace_of(window).ok().flatten().as_deref() == Some(workspace.as_str())
            };
            if claims::is_off_or_filed(window, moved, filed) {
                return true;
            }
            if let Some(display) = previous {
                claims::claim(window, display);
            }
            tracing::info!(
                "window {window} didn't leave its Agent Display for workspace {workspace} (moved: {moved}); moving it directly"
            );
        }
        // Its screen may have gone since, as when a monitor is unplugged,
        // and an Agent Display may sit where it was, as when the lid closed.
        let back = cg::return_to(home.placement());
        // One an agent recovered from another macOS Space, and not
        // AeroSpace's to file, goes back to that Space with its frame
        // (#413), while it is still one of the user's desktops.
        let space = home
            .space
            .and_then(|_| home.space_to_restore(&user_desktops()));
        if let Some((frame, space)) = back.space_target(space) {
            return to_space(target, frame, space);
        }
        if let Return::Home { frame, .. } = back {
            let moved = ax::set_frame(target, frame).is_ok();
            if claims::release_once_off(window, moved) {
                return true;
            }
        } else {
            return to_user_screen(target, main_name, back);
        }
    }
    let centered = Placement::Centered {
        size: ax::return_size(target),
        near: None,
    };
    to_user_screen(target, main_name, cg::return_to(centered))
}

/// A window with no home left to go to: at the frame `back` gives on the
/// user's screen (`cg::return_to`), and released once it is off every
/// Agent Display. AeroSpace, when it has the main display, files the
/// window in that display's workspace and lays it out itself. While no
/// display of the user's is clear it stays where it is. Blocking.
fn to_user_screen(target: WindowTarget, main_name: Option<&str>, back: Return) -> bool {
    let window = target.window_id;
    let main = cg::main_display();
    let Return::Placed { frame, screen } = back else {
        tracing::info!(
            "window {window} not returned yet: no display of the user's is active, and main display {main} is an Agent Display"
        );
        return false;
    };
    // `main_name` names the main display; another screen goes by its frame.
    let name = main_name.filter(|_| screen.id == main);
    match windows::place_returning(target, frame, name) {
        Ok(()) if claims::release_once_off(window, true) => true,
        Ok(()) => {
            tracing::warn!(
                "could not return window {window}: it isn't seen off the Agent Displays"
            );
            false
        }
        Err(error) => {
            tracing::warn!("could not return window {window}: {error}");
            false
        }
    }
}

/// The desktops on the user's active screens, excluding Agent Displays
/// even when they inherited a disconnected monitor's Spaces.
fn user_desktops() -> Vec<u64> {
    let Some(all) = cg::display_spaces() else {
        return Vec::new();
    };
    let active: Vec<_> = cg::physical_displays()
        .into_iter()
        .filter_map(cg::display_uuid)
        .collect();
    agent_screen_model::spaces::user_desktops(&all, &active)
}

/// Before attempting a move, an app can have closed a window but retained
/// its old frame. A failed move itself can temporarily hide a live window.
pub(crate) fn ordered_out(target: WindowTarget) -> bool {
    agent_screen_model::stranding::ordered_out_before_return(
        || cg::space_count(target.window_id),
        || ax::omits_window(target) && !crate::mac::app::is_hidden(target.pid),
        || cg::retained_off_screen(target),
    )
}

/// Reconcile a window its app may have shown during claim publication.
/// Only the same owner can resume a move, and never from another screen.
pub(crate) fn release_ordered_out(display: u32, target: WindowTarget) -> Option<bool> {
    use agent_screen_model::claims::AfterRelease;
    claims::release_if_closed(
        display,
        target.window_id,
        || ordered_out(target),
        || {
            if ordered_out(target)
                || window_gone(target)
                || windows::already_left(display, target, windows::LeftWhen::OffDisplay)
            {
                AfterRelease::GoneOrElsewhere
            } else if cg::window_owners().and_then(|m| m.get(&target.window_id).copied())
                == Some(target.pid)
            {
                AfterRelease::SameWindow
            } else {
                AfterRelease::UnknownOwner
            }
        },
    )
}

/// Whether the window closed: a window on a hidden Space can have no listed
/// frame, and one its app ordered out no Space either. Blocking.
pub(crate) fn window_gone(target: WindowTarget) -> bool {
    agent_screen_model::stranding::window_gone(
        cg::routing_window_bounds(target),
        || cg::window_spaces(target.window_id),
        || cg::window_exists(target.window_id),
    )
}

/// Verify the frame on a user screen before moving to a Space that may
/// hide it. Keep the claim until the Space move is confirmed. Blocking.
fn to_space(target: WindowTarget, destination: ReturnFrame, space: u64) -> bool {
    let window = target.window_id;
    let _moving = claims::moving(window);
    let before = cg::window_bounds(window);
    // Keep the claim across both moves. The normal placement helper
    // releases it as soon as the frame leaves the Agent Display.
    let written = match destination {
        ReturnFrame::Home(frame) => ax::set_frame(target, frame),
        ReturnFrame::Placed(frame) => {
            ax::set_frame_asked_if(target, frame, || destination.may_write(cg::still_clear))
        }
    };
    let layout = cg::display_change_state();
    let unchanged = || !layout.reconfiguring && cg::display_change_state() == layout;
    if !destination.ready_for_space(written.is_ok(), || cg::landed_settled(window)) {
        if window_gone(target) {
            claims::release(window);
            return true;
        }
        tracing::warn!("could not return window {window}: its frame wasn't set: {written:?}");
        return false;
    }
    // The Space may have migrated while waiting for the AX writes.
    let moved =
        user_desktops().contains(&space) && unchanged() && cg::move_window_to_space(window, space);
    let on_space = || {
        let Some(membership) = cg::window_spaces(window) else {
            return false;
        };
        agent_screen_model::stranding::landed_on_space(
            space,
            &membership,
            &user_desktops(),
            cg::routing_window_bounds(target),
            &cg::screens(),
            unchanged(),
        )
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(400);
    let mut landed = moved && on_space();
    while moved && !landed && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
        landed = on_space();
    }
    tracing::info!(
        "window {window} back to Space {space} it came from: moved {moved}, landed {landed}"
    );
    if landed {
        claims::release(window);
        return true;
    }
    if window_gone(target) {
        claims::release(window);
        return true;
    }
    // Not safely home: back where it was on the Agent Display, claimed.
    if let Some(before) = before
        && let Err(error) = ax::set_frame(target, before)
    {
        tracing::warn!(
            "window {window} didn't land on Space {space} and its frame wasn't put back: {error:?}"
        );
    }
    false
}

/// Debug builds: the user stand-in stage and the home when a window's home
/// is on it. The stage is an Agent Display in the claim file, and AeroSpace
/// takes an unclaimed window on one for the user's workspace, onto their
/// real screen; a window going home there stays claimed, as a window on a
/// real screen of the user's stays where it is.
#[cfg(debug_assertions)]
fn user_stage_home(home: Option<&Home>) -> Option<(crate::model::DisplayId, Rect)> {
    let stage = cg::user_stage()?;
    let home = home?;
    home.display?
        .agent_frame(home.frame, &cg::screens())
        .filter(|&(id, _)| id == stage)
}

#[cfg(not(debug_assertions))]
fn user_stage_home(_: Option<&Home>) -> Option<(crate::model::DisplayId, Rect)> {
    None
}

/// Where a window is now, for a Handover: its frame and AeroSpace
/// workspace, and whether it is minimized. Without `frame`, the window
/// list's, which keeps a minimized window's frame from before the Dock.
/// Blocking.
pub(crate) fn home_of(target: WindowTarget, frame: Option<Rect>) -> Option<Home> {
    let frame = frame.or_else(|| windows::find_any(target.window_id).map(|w| w.bounds))?;
    Some(home_at(target, home_position(frame)))
}

pub(crate) fn home_position(frame: Rect) -> HomePosition {
    HomePosition::capture(frame, &cg::screens(), windows::unheld_lifetime)
}

/// Read the remaining metadata at Handover without looking the saved
/// position up in a layout that may have changed since the window moved.
pub(crate) fn home_at(target: WindowTarget, position: HomePosition) -> Home {
    let workspace =
        AeroSpace::current().and_then(|a| a.workspace_of(target.window_id).ok().flatten());
    let minimized = !cg::on_screen_ids().contains(&target.window_id)
        && ax::window_element(target).is_some_and(|w| ax::is_minimized(&w));
    position.home(workspace, minimized)
}

#[cfg(test)]
mod stage_tests {
    use super::*;

    #[test]
    fn a_home_on_the_user_stage_returns_only_to_that_stage() {
        use agent_screen_model::stranding::{Screen, home_display};
        let stage = Screen {
            id: 216,
            serial: 11,
            bounds: Rect::new(4772.0, -1884.0, 1728.0, 1117.0),
            role: crate::model::DisplayRole::Agent,
        };
        let frame = Rect::new(6132.0, -1804.0, 600.0, 332.0);
        let home = home_display(frame, &[stage], |_| None).unwrap();
        assert_eq!(home.agent_frame(frame, &[stage]), Some((216, frame)));
        assert_eq!(
            home.agent_frame(frame, &[Screen { id: 217, ..stage }]),
            None
        );
        assert_eq!(home.agent_frame(frame, &[]), None);
    }
}
