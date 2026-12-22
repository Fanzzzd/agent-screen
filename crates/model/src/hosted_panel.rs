//! Open and Save panels going home with the app that shows them (#700).
//! Another process draws such a Hosted Panel at the frame of an empty window
//! of the app's. While it is open the app takes no input, so a Handover that
//! returned without its panel is a window the user can't use, waiting on a
//! panel they can't see.
//!
//! The rules, one test each below:
//! 1. A panel is a window of a returning app that a view of another process
//!    draws at the same frame and layer. A popover's inset content, another
//!    app's panel and a document under a panel are none.
//! 2. It goes home with its hosts: the returning window it is a sheet of, or
//!    all of its app's when it stands alone, since it stops the whole app. A
//!    sheet of a window that stays for review stays with it, and so does one
//!    that may belong to such a window, in sight or not.
//! 3. It goes to the middle of where its host goes, at its size.
//! 4. It returns after all of its app's own windows: a sheet follows its
//!    window by itself, and no panel leaves before its app.
//! 5. It waits until every host has settled, as for the user's own Take Back,
//!    and returns if one left the display. When macOS doesn't say which
//!    window is its parent, all that may be must have left, by what shows on
//!    the display too. If one stayed, the panel is left as the end found it,
//!    also one that was a Handover before.
//! 6. It left only on evidence: on screen on another display, on another
//!    display's Space, or closed, when the window server has no such window.
//!    One its app only ordered out may show again. Without evidence it stays
//!    recorded.
//! 7. One that can't leave opens the Viewer, unless a Viewer is open.

use crate::end_transaction::HandoverReturnState;
use crate::model::{Home, Rect, WindowId, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;
use crate::remote_view::{Fit, fit};
use crate::stranding::usable_frame;

/// A window as the window server lists it, in global points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Listed {
    pub target: WindowTarget,
    pub frame: Rect,
    pub layer: i64,
}

/// An Open or Save panel of a returning app, by the app's own window.
#[derive(Clone, Debug, PartialEq)]
pub struct HostedPanel {
    pub target: WindowTarget,
    pub app: String,
    pub size: (f64, f64),
    pub attached: Attached,
    /// The app's other windows it may belong to, without its panels: on the
    /// display, recorded there, minimized or hidden.
    pub beside: Vec<WindowId>,
}

/// What a panel is a sheet of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attached {
    /// No window: it stops the whole app.
    Alone,
    To(WindowId),
    /// macOS names no parent, or more than one window may be it.
    Unknown,
}

/// A sheet Accessibility shows on window `on`, with its own window and its
/// global frame when it gives them. An empty frame is none.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sheet {
    pub on: WindowId,
    pub window: Option<WindowId>,
    pub frame: Option<Rect>,
}

impl Sheet {
    /// For a window whose sheets couldn't be read: it may have any.
    pub fn unread(on: WindowId) -> Self {
        Self {
            on,
            window: None,
            frame: None,
        }
    }
}

/// Rule 1: the windows of `shown`, by index, that are panels of the apps
/// `hosts`. `shown` holds every app's windows, front to back, and `views`
/// the windows that draw for another app. Each view draws only the front
/// window it fits, whichever app that is of.
pub fn pair(shown: &[Listed], views: &[Listed], hosts: &[i32]) -> Vec<usize> {
    let mut panels: Vec<usize> = views
        .iter()
        .filter_map(|view| {
            shown.iter().position(|w| {
                w.target.pid != view.target.pid
                    && fit(w.frame, w.layer, view.frame, view.layer, false) == Some(Fit::Exact)
            })
        })
        .filter(|&i| hosts.contains(&shown[i].target.pid))
        .collect();
    panels.sort_unstable();
    panels.dedup();
    panels
}

/// The window a panel at global `frame` is a sheet of. `ancestors` holds its
/// parent windows by the window server, nearest first (None when it doesn't
/// say), `beside` the app's windows, and `sheets` those Accessibility shows
/// on them, without the ones known to be other panels. They tell when the
/// window server names no parent, and only if one window alone can have this
/// panel: by the sheet's own window, or by its frame.
pub fn attached(
    (panel, frame): (WindowId, Rect),
    ancestors: Option<&[WindowId]>,
    beside: &[WindowId],
    sheets: &[Sheet],
) -> Attached {
    if let Some(parents @ [nearest, ..]) = ancestors {
        let own = parents.iter().find(|w| beside.contains(w));
        return Attached::To(*own.unwrap_or(nearest));
    }
    if sheets.is_empty() {
        return match ancestors {
            Some(_) => Attached::Alone,
            None => Attached::Unknown,
        };
    }
    let is_panel = |s: &&Sheet| s.window == Some(panel);
    let placed = |s: &Sheet| s.frame.and_then(usable_frame);
    let fits =
        |s: &&Sheet| placed(s).is_some_and(|f| fit(frame, 0, f, 0, false) == Some(Fit::Exact));
    let mut parents: Vec<WindowId> = sheets.iter().filter(is_panel).map(|s| s.on).collect();
    if parents.is_empty() && sheets.iter().any(|s| fits(&s)) {
        parents = sheets
            .iter()
            .filter(|s| placed(s).is_none() || fits(s))
            .map(|s| s.on)
            .collect();
    }
    parents.sort_unstable();
    parents.dedup();
    match parents[..] {
        [parent] => Attached::To(parent),
        _ => Attached::Unknown,
    }
}

/// The Handovers a panel goes home with.
#[derive(Clone, Debug, PartialEq)]
pub enum Hosts {
    /// The panel goes if one of these left, once all have settled: its
    /// parent, or the windows of an app it stops wherever they are.
    Any(Vec<WindowTarget>),
    /// Each may be its parent: the panel goes once all of these left.
    Every(Vec<WindowTarget>),
}

impl Hosts {
    pub fn windows(&self) -> &[WindowTarget] {
        match self {
            Self::Any(windows) | Self::Every(windows) => windows,
        }
    }
}

/// Rule 2: the windows of `returning` that `panel` goes home with, or None
/// when it stays with a window that isn't returning. A panel macOS names no
/// parent for goes only when every window of its app does. An empty list is
/// a panel that returns as the last of its app.
pub fn hosts(panel: &HostedPanel, returning: &[WindowTarget]) -> Option<Hosts> {
    let own: Vec<WindowTarget> = returning
        .iter()
        .copied()
        .filter(|t| t.pid == panel.target.pid && *t != panel.target)
        .collect();
    let returns = |w: &WindowId| own.iter().any(|t| t.window_id == *w);
    let hosts = match panel.attached {
        Attached::To(parent) => {
            let parent = own.into_iter().find(|t| t.window_id == parent)?;
            return Some(Hosts::Any(vec![parent]));
        }
        Attached::Unknown if !panel.beside.iter().all(returns) => return None,
        Attached::Unknown => Hosts::Every(own),
        Attached::Alone => Hosts::Any(own),
    };
    let last_of_its_app = panel.beside.is_empty() && returning.contains(&panel.target);
    (!hosts.windows().is_empty() || last_of_its_app).then_some(hosts)
}

/// Rule 3: the home of a panel of `size` whose app's window goes to `host`.
/// `AeroSpace` manages no panel, and none goes into the Dock.
pub fn home(host: &Home, (width, height): (f64, f64)) -> Home {
    let (x, y) = host.frame.mid();
    Home {
        display: host.display,
        frame: Rect::new(x - width / 2.0, y - height / 2.0, width, height),
        workspace: None,
        minimized: false,
        space: host.space,
    }
}

/// Rule 4: `targets` in their order, without `panels`, and each panel after
/// the last window of its app. A panel whose app has no window in `targets`
/// goes last.
pub fn return_order(targets: &[WindowTarget], panels: &[WindowTarget]) -> Vec<WindowTarget> {
    let own: Vec<WindowTarget> = targets
        .iter()
        .copied()
        .filter(|t| !panels.contains(t))
        .collect();
    let mut order = Vec::with_capacity(own.len() + panels.len());
    for (i, &window) in own.iter().enumerate() {
        order.push(window);
        if !own[i + 1..].iter().any(|t| t.pid == window.pid) {
            order.extend(panels.iter().filter(|p| p.pid == window.pid));
        }
    }
    order.extend(
        panels
            .iter()
            .filter(|p| !own.iter().any(|t| t.pid == p.pid)),
    );
    order
}

/// Whether a panel's hosts left the ended display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostOutcome {
    Left,
    /// A host still moves, and none that stayed decides without it.
    Pending,
    Stayed,
}

/// Rule 5: what became of a panel's hosts, by the return of each; None for
/// one that went to another agent. No host counts as left, since the panel
/// is then all that is left of its app.
pub fn host_outcome<'a>(
    hosts: &Hosts,
    state: impl Fn(WindowId) -> Option<&'a HandoverReturnState>,
) -> HostOutcome {
    let outcomes: Vec<HostOutcome> = hosts
        .windows()
        .iter()
        .map(|t| match state(t.window_id) {
            Some(HandoverReturnState::Returned | HandoverReturnState::Transit { .. }) => {
                HostOutcome::Left
            }
            Some(HandoverReturnState::Returning { .. }) => HostOutcome::Pending,
            Some(HandoverReturnState::Failed { .. }) | None => HostOutcome::Stayed,
        })
        .collect();
    let decisive = match hosts {
        Hosts::Any(_) => [HostOutcome::Pending, HostOutcome::Left, HostOutcome::Stayed],
        Hosts::Every(_) => [HostOutcome::Stayed, HostOutcome::Pending, HostOutcome::Left],
    };
    decisive
        .into_iter()
        .find(|o| outcomes.contains(o))
        .unwrap_or(HostOutcome::Left)
}

/// Rule 5 for hosts whose returns settled as `outcome`: a window counts as
/// returned once `AeroSpace` filed it, though it may still show on the ended
/// display until the next layout. `shows_here` tells whether one of them
/// does. Only a window on screen there can have the panel that is.
pub fn confirmed(
    hosts: &Hosts,
    outcome: HostOutcome,
    shows_here: impl FnOnce(&[WindowTarget]) -> bool,
) -> HostOutcome {
    match hosts {
        Hosts::Every(windows) if outcome == HostOutcome::Left && shows_here(windows) => {
            HostOutcome::Stayed
        }
        _ => outcome,
    }
}

/// Where a panel is, by one look at the window server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Departure {
    /// On screen on the ended display.
    Here,
    /// On another display, or closed.
    Left,
    /// Listed nowhere, or on no display macOS lists.
    Unknown,
}

/// Rule 6 for a window that shows on no screen, by whether the window server
/// has it and the Spaces that hold it (each None when macOS doesn't say),
/// and whether another display has a Space.
pub fn departed_off_screen(
    exists: Option<bool>,
    spaces: Option<&[u64]>,
    elsewhere: impl Fn(u64) -> bool,
) -> Departure {
    let moved =
        spaces.is_some_and(|spaces| !spaces.is_empty() && spaces.iter().all(|&s| elsewhere(s)));
    if moved || exists == Some(false) {
        Departure::Left
    } else {
        Departure::Unknown
    }
}

/// How long a panel gets to follow its window off the display before Agent
/// Screen moves it.
pub const FOLLOW_MS: u64 = 500;

/// How long to look for a panel macOS doesn't place.
pub const CONFIRM_MS: u64 = 2000;

/// What to go by after `waited_ms` of looking, or None to look again.
pub fn settled(seen: Departure, waited_ms: u64) -> Option<Departure> {
    let enough = match seen {
        Departure::Left => 0,
        Departure::Here => FOLLOW_MS,
        Departure::Unknown => CONFIRM_MS,
    };
    (waited_ms >= enough).then_some(seen)
}

/// Why a panel whose app left stays on the ended display, for the agent.
pub fn stayed(app: &str) -> String {
    let app = if app.is_empty() { "The app" } else { app };
    format!(
        "{app} is waiting on this Open or Save panel, which could not leave the ended display. {app} accepts no input until the user closes the panel in the Viewer."
    )
}

/// Why a panel Agent Screen lost sight of stays recorded, for the agent.
pub fn unconfirmed(app: &str) -> String {
    let app = if app.is_empty() { "the app" } else { app };
    format!(
        "Agent Screen could not confirm that the Open or Save panel of {app} left the ended display."
    )
}

/// Rule 7: whether the Viewer opens on a panel that stayed. An open one
/// shows what the user is looking at, or working in, and is left alone.
pub fn opens_viewer(viewer_open: bool) -> bool {
    !viewer_open
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: i32 = 10;
    const OTHER: i32 = 20;
    const SERVICE: i32 = 90;
    const PANEL: Rect = Rect::new(2000.0, 100.0, 800.0, 450.0);

    fn target(pid: i32, window_id: u32) -> WindowTarget {
        WindowTarget { pid, window_id }
    }

    fn listed(pid: i32, window_id: u32, frame: Rect, layer: i64) -> Listed {
        Listed {
            target: target(pid, window_id),
            frame,
            layer,
        }
    }

    #[test]
    fn pairs_the_empty_window_in_front_of_an_exact_view() {
        let document = Rect::new(1900.0, 40.0, 1000.0, 700.0);
        let shown = [
            listed(APP, 2, PANEL, 8),
            listed(APP, 1, document, 0),
            listed(OTHER, 3, document, 0),
        ];
        let views = [listed(SERVICE, 50, PANEL.offset(0.5, 0.0), 8)];
        assert_eq!(pair(&shown, &views, &[APP]), vec![0]);
        assert!(pair(&shown, &[], &[APP]).is_empty());
    }

    #[test]
    fn never_pairs_another_apps_panel() {
        let shown = [listed(OTHER, 3, PANEL, 8), listed(APP, 1, PANEL, 8)];
        let views = [listed(SERVICE, 50, PANEL, 8)];
        // The view draws the other app's panel, in front: the returning
        // app's window under it at the same frame isn't one.
        assert!(pair(&shown, &views, &[APP]).is_empty());
        assert_eq!(pair(&shown, &views, &[APP, OTHER]), vec![0]);
    }

    #[test]
    fn never_pairs_a_popover_another_layer_or_a_document_under_the_panel() {
        let shown = [listed(APP, 2, PANEL, 0), listed(APP, 1, PANEL, 0)];
        let inset = listed(SERVICE, 50, PANEL.inset(13.0, 13.0), 0);
        assert!(pair(&shown, &[inset], &[APP]).is_empty());
        let above = listed(SERVICE, 50, PANEL, 8);
        assert!(pair(&shown, &[above], &[APP]).is_empty());
        let drawn = listed(SERVICE, 50, PANEL, 0);
        assert_eq!(pair(&shown, &[drawn, drawn], &[APP]), vec![0]);
        // A view of the app's own process draws no panel for it.
        assert!(pair(&shown, &[listed(APP, 50, PANEL, 0)], &[APP]).is_empty());
    }

    #[test]
    fn a_panel_goes_to_the_middle_of_its_apps_home() {
        let host = Home {
            display: None,
            frame: Rect::new(100.0, 200.0, 1000.0, 600.0),
            workspace: Some("3".into()),
            minimized: true,
            space: Some(7),
        };
        assert_eq!(
            home(&host, (800.0, 450.0)),
            Home {
                display: None,
                frame: Rect::new(200.0, 275.0, 800.0, 450.0),
                workspace: None,
                minimized: false,
                space: Some(7),
            }
        );
    }

    #[test]
    fn an_apps_own_windows_return_before_its_panels() {
        let (a1, a2, a_panel) = (target(APP, 1), target(APP, 5), target(APP, 2));
        let (b1, b_panel) = (target(OTHER, 3), target(OTHER, 4));
        // A panel may already be a Handover among the targets.
        assert_eq!(
            return_order(&[a1, a_panel, b1, a2], &[a_panel, b_panel]),
            vec![a1, b1, b_panel, a2, a_panel]
        );
        assert_eq!(return_order(&[a_panel, b1], &[a_panel]), vec![b1, a_panel]);
        assert_eq!(return_order(&[a1, b1], &[]), vec![a1, b1]);
    }

    fn panel(attached: Attached, beside: Vec<WindowId>) -> HostedPanel {
        HostedPanel {
            target: target(APP, 2),
            app: "Preview".into(),
            size: (800.0, 450.0),
            attached,
            beside,
        }
    }

    #[test]
    fn a_sheet_goes_only_with_the_window_it_is_on() {
        let (handover, review) = (target(APP, 1), 5);
        let returning = [handover, target(APP, 6), target(OTHER, 3)];
        let on = |window| panel(Attached::To(window), vec![1, 6, review]);
        assert_eq!(hosts(&on(1), &returning), Some(Hosts::Any(vec![handover])));
        assert_eq!(hosts(&on(review), &returning), None);
        // Its own record as a Handover changes nothing.
        assert_eq!(hosts(&on(review), &[handover, target(APP, 2)]), None);
    }

    #[test]
    fn a_panel_on_its_own_goes_with_its_whole_app() {
        let returning = [target(APP, 1), target(OTHER, 3), target(APP, 6)];
        let app = Some(Hosts::Any(vec![target(APP, 1), target(APP, 6)]));
        let alone = panel(Attached::Alone, vec![1, 6, 5]);
        assert_eq!(hosts(&alone, &returning), app);
        assert_eq!(hosts(&alone, &[target(OTHER, 3)]), None);
        // The last of its app, already a Handover.
        let last = panel(Attached::Alone, vec![]);
        assert_eq!(hosts(&last, &[target(APP, 2)]), Some(Hosts::Any(vec![])));
        assert_eq!(hosts(&last, &[target(OTHER, 3)]), None);
        // An app with a window that stays for review stays too.
        assert_eq!(hosts(&alone, &[target(APP, 2)]), None);
    }

    #[test]
    fn a_panel_of_unknown_parent_goes_only_when_no_window_stays() {
        let returning = [target(APP, 1)];
        let unknown = |beside| panel(Attached::Unknown, beside);
        assert_eq!(
            hosts(&unknown(vec![1]), &returning),
            Some(Hosts::Every(vec![target(APP, 1)]))
        );
        assert_eq!(hosts(&unknown(vec![1, 5]), &returning), None);
    }

    fn sheet(on: WindowId, window: Option<WindowId>, frame: Option<Rect>) -> Sheet {
        Sheet { on, window, frame }
    }

    #[test]
    fn the_window_server_names_the_parent_first() {
        let on = |parents: Option<&[WindowId]>, sheets: &[Sheet]| {
            attached((2, PANEL), parents, &[1, 5], sheets)
        };
        let elsewhere = [sheet(5, Some(2), Some(PANEL))];
        assert_eq!(on(Some(&[1]), &elsewhere), Attached::To(1));
        // The nearest one the user knows as a window of the app.
        assert_eq!(on(Some(&[8, 5, 1]), &[]), Attached::To(5));
        assert_eq!(on(Some(&[8]), &[]), Attached::To(8));
        assert_eq!(on(Some(&[]), &[]), Attached::Alone);
        assert_eq!(on(None, &[]), Attached::Unknown);
        assert_eq!(on(Some(&[]), &elsewhere), Attached::To(5));
    }

    #[test]
    fn a_sheet_names_a_parent_only_when_it_is_this_panel_alone() {
        let on = |sheets: &[Sheet]| attached((2, PANEL), None, &[1, 5], sheets);
        let away = Some(PANEL.offset(300.0, 0.0));
        let here = Some(PANEL);
        // Two documents, each with a sheet: its window tells, or its frame.
        assert_eq!(
            on(&[sheet(1, Some(3), here), sheet(5, Some(2), away)]),
            Attached::To(5)
        );
        assert_eq!(
            on(&[sheet(1, None, here), sheet(5, None, away)]),
            Attached::To(1)
        );
        for unclear in [
            [sheet(1, None, here), sheet(5, None, here)],
            [sheet(1, None, here), sheet(5, None, None)],
            [sheet(1, None, away), sheet(5, None, away)],
            [sheet(1, None, None), sheet(5, None, None)],
            [sheet(1, Some(2), here), sheet(5, Some(2), here)],
        ] {
            assert_eq!(on(&unclear), Attached::Unknown, "{unclear:?}");
        }
        // One sheet that is another one, or doesn't say.
        assert_eq!(on(&[sheet(1, None, away)]), Attached::Unknown);
        assert_eq!(on(&[sheet(1, None, None)]), Attached::Unknown);
    }

    #[test]
    fn a_sheet_without_a_real_frame_may_be_this_panel() {
        let on = |sheets: &[Sheet]| attached((2, PANEL), Some(&[]), &[1, 5], sheets);
        let Rect { x, y, .. } = PANEL;
        for frame in [
            None,
            Some(Rect::new(0.0, 0.0, 0.0, 0.0)),
            Some(Rect::new(x, y, 800.0, 0.0)),
            Some(Rect::new(x, y, -800.0, 450.0)),
            Some(Rect::new(x, y, f64::NAN, 450.0)),
            Some(Rect::new(f64::INFINITY, y, 800.0, 450.0)),
        ] {
            let (matching, vague) = (sheet(1, None, Some(PANEL)), sheet(5, None, frame));
            for both in [[matching, vague], [vague, matching]] {
                assert_eq!(on(&both), Attached::Unknown, "{frame:?}");
            }
            assert_eq!(on(&[vague]), Attached::Unknown, "{frame:?}");
            // The sheet's own window needs no frame.
            let named = sheet(5, Some(2), frame);
            assert_eq!(on(&[sheet(1, None, None), named]), Attached::To(5));
        }
    }

    #[test]
    fn a_window_whose_sheets_cannot_be_read_may_have_this_panel() {
        let on = |parents: Option<&[WindowId]>, sheets: &[Sheet]| {
            attached((2, PANEL), parents, &[1, 5], sheets)
        };
        let unread = Sheet::unread(5);
        assert_eq!(on(Some(&[]), &[]), Attached::Alone);
        assert_eq!(on(Some(&[]), &[unread]), Attached::Unknown);
        let by_frame = sheet(1, None, Some(PANEL));
        assert_eq!(on(Some(&[]), &[by_frame, unread]), Attached::Unknown);
        let by_window = sheet(1, Some(2), None);
        assert_eq!(on(Some(&[]), &[by_window, unread]), Attached::To(1));
        assert_eq!(on(Some(&[1]), &[unread]), Attached::To(1));
    }

    #[test]
    fn a_panel_waits_for_a_host_that_still_moves() {
        let failed = HandoverReturnState::Failed {
            reason: "stayed".into(),
        };
        let turn = HandoverReturnState::Returning {
            deferred_for_turn: true,
        };
        let take_back = HandoverReturnState::Returning {
            deferred_for_turn: false,
        };
        let returned = HandoverReturnState::Returned;
        let transit = HandoverReturnState::Transit { display: 9 };
        // What an app that is stopped, and one whose parent isn't known, do.
        let outcomes = |states: &[Option<&HandoverReturnState>]| {
            let windows: Vec<WindowTarget> = (0u32..)
                .zip(states)
                .map(|(window, _)| target(APP, window))
                .collect();
            let state = |w: WindowId| states[w as usize];
            (
                host_outcome(&Hosts::Any(windows.clone()), state),
                host_outcome(&Hosts::Every(windows), state),
            )
        };
        let (left, pending, stayed) =
            (HostOutcome::Left, HostOutcome::Pending, HostOutcome::Stayed);
        assert_eq!(outcomes(&[]), (left, left));
        for gone in [&returned, &transit] {
            assert_eq!(outcomes(&[Some(gone)]), (left, left));
            for behind in [Some(&failed), None] {
                assert_eq!(outcomes(&[Some(gone), behind]), (left, stayed));
                assert_eq!(outcomes(&[behind, Some(gone)]), (left, stayed));
            }
        }
        for moving in [&turn, &take_back] {
            assert_eq!(outcomes(&[Some(moving)]), (pending, pending));
            assert_eq!(
                outcomes(&[Some(&returned), Some(moving)]),
                (pending, pending)
            );
            assert_eq!(outcomes(&[Some(&failed), Some(moving)]), (pending, stayed));
        }
        assert_eq!(outcomes(&[Some(&failed)]), (stayed, stayed));
        assert_eq!(outcomes(&[None]), (stayed, stayed));
    }

    #[test]
    fn a_possible_parent_left_only_once_it_shows_elsewhere() {
        let every = Hosts::Every(vec![target(APP, 1), target(APP, 5)]);
        let (left, stayed) = (HostOutcome::Left, HostOutcome::Stayed);
        let filed_only = |shown: &[WindowTarget]| shown.contains(&target(APP, 5));
        assert_eq!(confirmed(&every, left, filed_only), stayed);
        assert_eq!(confirmed(&every, left, |_| false), left);
        for settled in [HostOutcome::Pending, stayed] {
            assert_eq!(confirmed(&every, settled, |_| unreachable!()), settled);
        }
        // Its parent is known, or it stops every window.
        let any = Hosts::Any(vec![target(APP, 5)]);
        assert_eq!(confirmed(&any, left, |_| unreachable!()), left);
    }

    #[test]
    fn a_panel_out_of_sight_left_only_by_its_spaces_or_closed() {
        let at = |exists, spaces: Option<&[u64]>| {
            departed_off_screen(exists, spaces, |space| space == 1)
        };
        for exists in [None, Some(true)] {
            assert_eq!(at(exists, Some(&[1])), Departure::Left);
            assert_eq!(at(exists, Some(&[1, 7])), Departure::Unknown);
            // Ordered out: on no Space, and its app still has it.
            assert_eq!(at(exists, Some(&[])), Departure::Unknown);
            assert_eq!(at(exists, None), Departure::Unknown);
        }
        assert_eq!(at(Some(false), Some(&[])), Departure::Left);
        assert_eq!(at(Some(false), None), Departure::Left);
    }

    #[test]
    fn looks_again_until_a_panel_is_placed() {
        assert_eq!(settled(Departure::Left, 0), Some(Departure::Left));
        assert_eq!(settled(Departure::Here, FOLLOW_MS - 1), None);
        assert_eq!(settled(Departure::Here, FOLLOW_MS), Some(Departure::Here));
        assert_eq!(settled(Departure::Unknown, CONFIRM_MS - 1), None);
        assert_eq!(
            settled(Departure::Unknown, CONFIRM_MS),
            Some(Departure::Unknown)
        );
    }

    #[test]
    fn says_what_the_app_waits_on() {
        assert_eq!(
            stayed("Preview"),
            "Preview is waiting on this Open or Save panel, which could not leave the ended display. Preview accepts no input until the user closes the panel in the Viewer."
        );
        assert!(stayed("").starts_with("The app is waiting"));
        assert_eq!(
            unconfirmed("Preview"),
            "Agent Screen could not confirm that the Open or Save panel of Preview left the ended display."
        );
    }

    #[test]
    fn leaves_an_open_viewer_alone() {
        assert!(opens_viewer(false));
        assert!(!opens_viewer(true));
    }
}
