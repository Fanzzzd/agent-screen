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
//! 5. It returns only once a host has left the display. While a host still
//!    moves, as in the user's own Take Back, the panel waits.
//! 6. It left only on evidence: on screen on another display, on another
//!    display's Space, or closed. One its app only ordered out may show
//!    again. Without evidence it stays recorded.
//! 7. One that can't leave opens the Viewer, unless a Viewer is open.

use crate::end_transaction::HandoverReturnState;
use crate::model::{Home, Rect, WindowId, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;
use crate::remote_view::{Fit, fit};
use crate::stranding::window_gone;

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
    /// The windows it is a sheet of, nearest first: empty when it stands
    /// alone, None when macOS doesn't say.
    pub attached: Option<Vec<WindowId>>,
    /// The app's other windows it may belong to, without its panels: on the
    /// display, recorded there, minimized or hidden.
    pub beside: Vec<WindowId>,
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

/// The windows a panel is a sheet of. `ancestors` holds its parent windows
/// by the window server, and `sheeted` the app's windows Accessibility shows
/// a sheet on, which tell when the window server names no parent.
pub fn attached(ancestors: Option<Vec<WindowId>>, sheeted: Vec<WindowId>) -> Option<Vec<WindowId>> {
    match ancestors {
        Some(parents) if !parents.is_empty() => Some(parents),
        alone_or_unknown if sheeted.is_empty() => alone_or_unknown,
        _ => Some(sheeted),
    }
}

/// Rule 2: the windows of `returning` that `panel` goes home with, or None
/// when it stays with a window that isn't returning. A panel macOS names no
/// parent for goes only when every window of its app does. An empty list is
/// a panel that returns as the last of its app.
pub fn hosts(panel: &HostedPanel, returning: &[WindowTarget]) -> Option<Vec<WindowTarget>> {
    let own: Vec<WindowTarget> = returning
        .iter()
        .copied()
        .filter(|t| t.pid == panel.target.pid && *t != panel.target)
        .collect();
    let returns = |w: &WindowId| own.iter().any(|t| t.window_id == *w);
    let hosts = match &panel.attached {
        Some(parents) if !parents.is_empty() => own
            .iter()
            .copied()
            .filter(|t| parents.contains(&t.window_id))
            .collect(),
        None if !panel.beside.iter().all(returns) => Vec::new(),
        _ => own,
    };
    let last_of_its_app = panel.beside.is_empty()
        && panel.attached.as_ref().is_none_or(Vec::is_empty)
        && returning.contains(&panel.target);
    (!hosts.is_empty() || last_of_its_app).then_some(hosts)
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
    /// One still moves, and none has left.
    Pending,
    Stayed,
}

/// Rule 5: what became of a panel's hosts, by the return of each; None for
/// one that went to another agent. One host gone is enough: the panel stops
/// the app there too. So is no host, since the panel is then all that is
/// left.
pub fn host_outcome<'a>(
    hosts: impl IntoIterator<Item = Option<&'a HandoverReturnState>>,
) -> HostOutcome {
    let mut outcome = None;
    for state in hosts {
        match state {
            Some(HandoverReturnState::Returned | HandoverReturnState::Transit { .. }) => {
                return HostOutcome::Left;
            }
            Some(HandoverReturnState::Returning { .. }) => outcome = Some(HostOutcome::Pending),
            Some(HandoverReturnState::Failed { .. }) | None => {
                outcome = outcome.or(Some(HostOutcome::Stayed));
            }
        }
    }
    outcome.unwrap_or(HostOutcome::Left)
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

/// Rule 6 for a window that shows on no screen, by the frame the window
/// server still lists for it, the Spaces that hold it (None when macOS
/// doesn't say) and whether another display has a Space.
pub fn departed_off_screen(
    frame: Option<Rect>,
    spaces: Option<Vec<u64>>,
    elsewhere: impl Fn(u64) -> bool,
) -> Departure {
    let moved = spaces
        .as_ref()
        .is_some_and(|spaces| !spaces.is_empty() && spaces.iter().all(|&s| elsewhere(s)));
    if moved || window_gone(frame, || spaces) {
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

    fn panel(attached: Option<Vec<WindowId>>, beside: Vec<WindowId>) -> HostedPanel {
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
        let on = |window| panel(Some(vec![window]), vec![1, 6, review]);
        assert_eq!(hosts(&on(1), &returning), Some(vec![handover]));
        assert_eq!(hosts(&on(review), &returning), None);
        // Its own record as a Handover changes nothing.
        assert_eq!(hosts(&on(review), &[handover, target(APP, 2)]), None);
    }

    #[test]
    fn a_panel_on_its_own_goes_with_its_whole_app() {
        let returning = [target(APP, 1), target(OTHER, 3), target(APP, 6)];
        let app = Some(vec![target(APP, 1), target(APP, 6)]);
        let alone = panel(Some(vec![]), vec![1, 6, 5]);
        assert_eq!(hosts(&alone, &returning), app);
        assert_eq!(hosts(&alone, &[target(OTHER, 3)]), None);
        // The last of its app, already a Handover.
        let last = panel(Some(vec![]), vec![]);
        assert_eq!(hosts(&last, &[target(APP, 2)]), Some(vec![]));
        assert_eq!(hosts(&last, &[target(OTHER, 3)]), None);
        // An app with a window that stays for review stays too.
        assert_eq!(hosts(&alone, &[target(APP, 2)]), None);
    }

    #[test]
    fn a_panel_of_unknown_parent_goes_only_when_no_window_stays() {
        let returning = [target(APP, 1)];
        assert_eq!(
            hosts(&panel(None, vec![1]), &returning),
            Some(vec![target(APP, 1)])
        );
        assert_eq!(hosts(&panel(None, vec![1, 5]), &returning), None);
    }

    #[test]
    fn accessibility_names_the_parent_the_window_server_does_not() {
        assert_eq!(attached(Some(vec![1]), vec![5]), Some(vec![1]));
        assert_eq!(attached(Some(vec![]), vec![5]), Some(vec![5]));
        assert_eq!(attached(None, vec![5]), Some(vec![5]));
        assert_eq!(attached(Some(vec![]), vec![]), Some(vec![]));
        assert_eq!(attached(None, vec![]), None);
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
        assert_eq!(host_outcome([Some(&returned)]), HostOutcome::Left);
        assert_eq!(
            host_outcome([Some(&take_back), Some(&failed), Some(&returned)]),
            HostOutcome::Left
        );
        for moving in [&turn, &take_back] {
            assert_eq!(host_outcome([Some(moving)]), HostOutcome::Pending);
            assert_eq!(
                host_outcome([Some(&failed), Some(moving), None]),
                HostOutcome::Pending
            );
        }
        assert_eq!(host_outcome([Some(&failed)]), HostOutcome::Stayed);
        assert_eq!(host_outcome([None]), HostOutcome::Stayed);
        assert_eq!(host_outcome([]), HostOutcome::Left);
    }

    #[test]
    fn a_panel_out_of_sight_left_only_by_its_spaces() {
        let elsewhere = |space| space == 1;
        let at = |frame, spaces: Option<&[u64]>| {
            departed_off_screen(frame, spaces.map(<[u64]>::to_vec), elsewhere)
        };
        for frame in [None, Some(PANEL)] {
            assert_eq!(at(frame, Some(&[1])), Departure::Left);
            assert_eq!(at(frame, Some(&[1, 7])), Departure::Unknown);
            assert_eq!(at(frame, None), Departure::Unknown);
        }
        // Closed, or ordered out by its app, which still has it.
        assert_eq!(at(None, Some(&[])), Departure::Left);
        assert_eq!(at(Some(PANEL), Some(&[])), Departure::Unknown);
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
