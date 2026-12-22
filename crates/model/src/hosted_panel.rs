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
//! 2. It goes to the middle of where its app's window goes, at its size.
//! 3. It returns after all of its app's own windows: a sheet follows its
//!    window by itself, and no panel leaves before its app.
//! 4. It returns only once its app has left the display.
//! 5. One that can't leave opens the Viewer, unless a Viewer is open.

use crate::end_transaction::HandoverReturnState;
use crate::model::{Home, Rect, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;
use crate::remote_view::{Fit, fit};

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

/// Rule 2: the home of a panel of `size` whose app's window goes to `host`.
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

/// Rule 3: `targets` in their order, without `panels`, and each panel after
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

/// Rule 4: whether an app left the ended display, by the return of each of
/// its own windows there. One window gone is enough: the panel stops the
/// app there too. So is none, since the panel is then all that is left.
pub fn host_left<'a>(own: impl IntoIterator<Item = &'a HandoverReturnState>) -> bool {
    let mut any = false;
    for state in own {
        any = true;
        if matches!(
            state,
            HandoverReturnState::Returned
                | HandoverReturnState::Transit { .. }
                // The user's own Take Back, still moving it.
                | HandoverReturnState::Returning {
                    deferred_for_turn: false
                }
        ) {
            return true;
        }
    }
    !any
}

/// Why a panel whose app left stays on the ended display, for the agent.
pub fn stayed(app: &str) -> String {
    let app = if app.is_empty() { "The app" } else { app };
    format!(
        "{app} is waiting on this Open or Save panel, which could not leave the ended display. {app} accepts no input until the user closes the panel in the Viewer."
    )
}

/// Rule 5: whether the Viewer opens on a panel that stayed. An open one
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

    #[test]
    fn a_host_left_once_one_of_its_windows_did() {
        let failed = HandoverReturnState::Failed {
            reason: "stayed".into(),
        };
        let waits = HandoverReturnState::Returning {
            deferred_for_turn: true,
        };
        let moving = HandoverReturnState::Returning {
            deferred_for_turn: false,
        };
        assert!(host_left([&HandoverReturnState::Returned]));
        assert!(host_left([&failed, &HandoverReturnState::Returned]));
        assert!(host_left([&moving]));
        assert!(!host_left([&failed]));
        assert!(!host_left([&failed, &waits]));
        assert!(host_left([]));
    }

    #[test]
    fn says_what_the_app_waits_on() {
        assert_eq!(
            stayed("Preview"),
            "Preview is waiting on this Open or Save panel, which could not leave the ended display. Preview accepts no input until the user closes the panel in the Viewer."
        );
        assert!(stayed("").starts_with("The app is waiting"));
    }

    #[test]
    fn leaves_an_open_viewer_alone() {
        assert!(opens_viewer(false));
        assert!(!opens_viewer(true));
    }
}
