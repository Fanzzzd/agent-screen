use super::tags::{MENU_TAG, window_tags};
use super::windows::{alpha_of, list_raw, owner_of};
use super::{active_displays, display_bounds, hit_window_at, window_display_role};
use crate::model::Rect;
use crate::num::own_pid;
use objc2_core_graphics::CGWindowListOption;

struct AboveScan<'a> {
    window: u32,
    at: (f64, f64),
    me: i32,
    border_level: i64,
    popup_level: i64,
    agent_screens: &'a [Rect],
    window_tags: fn(u32) -> Option<u64>,
    bounds: Option<Rect>,
    menu: bool,
    /// `(window_id, bounds, is_dock)` for non-desktop, visible, user-screen
    /// windows strictly above `window`.
    above: Vec<(u32, Rect, bool)>,
}

fn rect_intersection(a: Rect, b: Rect) -> Option<Rect> {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    let max_x = a.max_x().min(b.max_x());
    let max_y = a.max_y().min(b.max_y());
    (max_x > x && max_y > y).then(|| Rect::new(x, y, max_x - x, max_y - y))
}

impl<'a> AboveScan<'a> {
    fn new(
        window: u32,
        at: (f64, f64),
        me: i32,
        agent_screens: &'a [Rect],
        window_tags: fn(u32) -> Option<u64>,
    ) -> Self {
        Self {
            window,
            at,
            me,
            border_level: crate::mac::native::BORDER_LEVEL as i64,
            popup_level: crate::mac::native::LEVEL_POP_UP_MENU as i64,
            agent_screens,
            window_tags,
            bounds: None,
            menu: false,
            above: Vec::new(),
        }
    }

    fn visit(
        &mut self,
        pid: i32,
        id: u32,
        layer: i64,
        b: Rect,
        alpha: impl FnOnce() -> f64,
        owner: impl FnOnce() -> String,
    ) {
        if id == self.window {
            self.bounds = Some(b);
            return;
        }
        if layer < 0
            || (pid == self.me && layer == self.border_level)
            || b.width <= 0.0
            || b.height <= 0.0
        {
            return;
        }
        if alpha() <= 0.0 {
            return;
        }
        let on_agent = self.agent_screens.iter().any(|s| s.contains(b.mid()));
        if on_agent {
            return;
        }
        // An app can keep a panel at the menus' level, as OmniWM does its
        // workspace bar. Only an open menu takes a press beside it. When
        // SkyLight cannot say, assume a menu so its dismissal still works.
        if pid != self.me
            && layer == self.popup_level
            && (self.window_tags)(id).is_none_or(|tags| tags & MENU_TAG != 0)
        {
            self.menu = true;
        }
        // Dock keeps a full-screen layer-20 backing window whose non-Dock area
        // is click-through; track it for live hit checks without ever pushing
        // its full-screen rect into `occluders`.
        let is_dock = layer == 20 && owner() == "Dock";
        self.above.push((id, b, is_dock));
    }

    fn point(
        &self,
        mut hit_at: impl FnMut((f64, f64)) -> Option<u32>,
    ) -> Option<(Rect, bool, bool)> {
        let bounds = self.bounds?;
        let covered = self.above.iter().any(|(_, b, _)| b.contains(self.at))
            && match hit_at(self.at) {
                Some(hit) => {
                    hit != 0 && hit != self.window && self.above.iter().any(|&(id, _, _)| id == hit)
                }
                None => self
                    .above
                    .iter()
                    .any(|&(_, b, is_dock)| !is_dock && b.contains(self.at)),
            };
        Some((bounds, covered, self.menu))
    }

    #[cfg(test)]
    fn finish_with_hit(
        self,
        mut hit_at: impl FnMut((f64, f64)) -> Option<u32>,
    ) -> Option<(Rect, bool, bool, Vec<Rect>)> {
        let probe = self.probe(&mut hit_at)?;
        Some((
            probe.bounds,
            probe.covered,
            probe.menu,
            probe.sample(hit_at),
        ))
    }

    fn probe(self, hit_at: impl FnMut((f64, f64)) -> Option<u32>) -> Option<WindowProbe> {
        let (bounds, covered, menu) = self.point(hit_at)?;
        Some(WindowProbe {
            bounds,
            covered,
            menu,
            above: self.above,
        })
    }
}

/// One on-screen window snapshot. Only the live point is evaluated on the
/// input thread. Sampling other regions uses the same snapshot off-thread.
pub(crate) struct WindowProbe {
    pub(crate) bounds: Rect,
    pub(crate) covered: bool,
    pub(crate) menu: bool,
    above: Vec<(u32, Rect, bool)>,
}

impl WindowProbe {
    pub(crate) fn occluders(self) -> Vec<Rect> {
        self.sample(hit_window_at)
    }

    fn sample(self, mut hit_at: impl FnMut((f64, f64)) -> Option<u32>) -> Vec<Rect> {
        let bounds = self.bounds;
        let mut occluders = Vec::new();
        for &(id, b, is_dock) in &self.above {
            if is_dock {
                continue;
            }
            let Some(inter) = rect_intersection(b, bounds) else {
                continue;
            };
            let samples = [
                inter.mid(),
                (inter.x + 2.0, inter.y + 2.0),
                (inter.max_x() - 2.0, inter.y + 2.0),
                (inter.x + 2.0, inter.max_y() - 2.0),
                (inter.max_x() - 2.0, inter.max_y() - 2.0),
            ];
            let clickable = match hit_at(samples[0]) {
                None => true,
                Some(hit) if hit == id => true,
                // macOS shows banners in a full-screen click-through window.
                // Its rect says nothing about where it takes a press, so the
                // live hit check decides at the pointer.
                Some(hit) => {
                    self.above.iter().any(|&(above, _, _)| above == hit)
                        && samples[1..].iter().any(|&p| hit_at(p) == Some(id))
                }
            };
            if clickable {
                occluders.push(b);
            }
        }
        occluders
    }
}

pub(crate) fn above(window: u32, at: (f64, f64)) -> Option<WindowProbe> {
    let agent_screens: Vec<Rect> = active_displays()
        .into_iter()
        .filter(|&id| window_display_role(id) == crate::model::DisplayRole::Agent)
        .map(display_bounds)
        .collect();
    let mut scan = AboveScan::new(window, at, own_pid(), &agent_screens, window_tags);
    list_raw(
        CGWindowListOption::OptionOnScreenAboveWindow | CGWindowListOption::OptionIncludingWindow,
        window,
        |pid, id, layer, b, info| {
            scan.visit(pid, id, layer, b, || alpha_of(info), || owner_of(info));
        },
    );
    scan.probe(hit_window_at)
}

#[cfg(test)]
mod above_tests {
    use super::*;

    /// The tags of an open `NSMenu`, measured on macOS 26.6.2.
    const MENU: u64 = 0x0000_0041_400f_2c80;

    /// The tags of a nonactivating panel an app keeps at the pop-up menu
    /// level, as `OmniWM` does its workspace bar. Measured on macOS 26.6.2.
    const BAR: u64 = 0x0000_2041_000d_2800;

    /// Scan a Viewer (window 77) with one level-101 window (9) of another app
    /// above it and the pointer at the Viewer's middle, over window `hit`.
    fn probe_under(popup: Rect, tags: fn(u32) -> Option<u64>, hit: u32) -> WindowProbe {
        let viewer = Rect::new(100., 100., 400., 300.);
        let mut scan = AboveScan::new(77, viewer.mid(), 500, &[], tags);
        scan.visit(42, 9, scan.popup_level, popup, || 1., String::new);
        scan.visit(500, 77, 3, viewer, || 1., String::new);
        scan.probe(|_| Some(hit)).unwrap()
    }

    const BESIDE: Rect = Rect::new(0., 0., 1280., 32.);
    const OVER: Rect = Rect::new(0., 234., 1280., 32.);

    #[test]
    fn a_persistent_bar_beside_the_viewer_leaves_it_interactive() {
        let probe = probe_under(BESIDE, |_| Some(BAR), 77);
        assert!(!probe.covered && !probe.menu);
    }

    #[test]
    fn a_persistent_bar_over_the_pointer_takes_the_press() {
        let probe = probe_under(OVER, |_| Some(BAR), 9);
        assert!(probe.covered && !probe.menu);
        assert_eq!(probe.sample(|_| Some(9)), [OVER]);
    }

    #[test]
    fn a_notification_banner_blocks_only_itself() {
        let banner = Rect::new(400., 100., 200., 80.);
        let probe = probe_under(Rect::new(0., 0., 1280., 800.), |_| Some(BAR), 77);
        let hit = |at| Some(if banner.contains(at) { 9 } else { 999 });
        assert!(!probe.covered && probe.sample(hit).is_empty());
    }

    #[test]
    fn a_popup_level_window_without_readable_tags_counts_as_a_menu() {
        let probe = probe_under(BESIDE, |_| None, 77);
        assert!(!probe.covered && probe.menu);
    }

    #[test]
    fn only_other_apps_popup_level_windows_are_asked_for_tags() {
        let viewer = Rect::new(100., 100., 400., 300.);
        let agent_screens = [Rect::new(2000., 0., 1280., 800.)];
        let unasked = |id| panic!("asked for the tags of window {id}");
        let mut scan = AboveScan::new(77, viewer.mid(), 500, &agent_screens, unasked);
        let popup = scan.popup_level;
        for (id, layer) in [(1, 0), (2, 3), (3, 25), (4, popup - 1), (5, popup + 1)] {
            scan.visit(42, id, layer, BESIDE, || 1., String::new);
        }
        scan.visit(500, 6, popup, BESIDE, || 1., String::new);
        scan.visit(42, 7, popup, BESIDE, || 0., String::new);
        let on_agent = Rect::new(2100., 100., 150., 150.);
        scan.visit(42, 8, popup, on_agent, || 1., String::new);
        scan.visit(500, 77, 3, viewer, || 1., String::new);
        assert!(!scan.probe(|_| Some(77)).unwrap().menu);
    }

    #[test]
    fn point_probe_does_not_sample_unrelated_windows() {
        let mut scan = AboveScan::new(7, (50., 50.), 1, &[], |_| Some(MENU));
        let viewer = Rect::new(0., 0., 100., 100.);
        scan.visit(2, 3, 0, Rect::new(55., 55., 35., 30.), || 1., String::new);
        scan.visit(1, 7, 0, viewer, || 1., String::new);
        assert_eq!(
            scan.point(|_| panic!("off-point window")),
            Some((viewer, false, false))
        );
        assert_eq!(scan.finish_with_hit(|_| Some(3)).unwrap().3.len(), 1);
    }

    #[test]
    fn clear_window_needs_no_point_queries() {
        let mut scan = AboveScan::new(7, (50., 50.), 1, &[], |_| Some(MENU));
        scan.visit(1, 7, 0, Rect::new(0., 0., 100., 100.), || 1., String::new);
        let (_, covered, menu, occluders) = scan
            .finish_with_hit(|_| panic!("nothing above the Viewer to hit"))
            .unwrap();
        assert!(!covered && !menu && occluders.is_empty());
    }

    #[test]
    fn a_menu_beside_the_viewer_takes_the_next_uncovered_press() {
        let viewer = Rect::new(100., 100., 400., 300.);
        let menu = Rect::new(600., 100., 150., 150.);
        let mut scan = AboveScan::new(77, viewer.mid(), 500, &[], |_| Some(MENU));
        scan.visit(42, 9, scan.popup_level, menu, || 1., String::new);
        scan.visit(500, 77, 3, viewer, || 1., String::new);
        let probe = scan.probe(|_| Some(77)).unwrap();
        assert!(!probe.covered && probe.menu);
    }

    #[test]
    fn high_layer_windows_block_only_when_they_receive_the_hit() {
        let viewer = Rect::new(100., 100., 400., 300.);
        for (pid, offset) in [(42, 0), (500, 1)] {
            let mut scan = AboveScan::new(77, viewer.mid(), 500, &[], |_| Some(MENU));
            scan.visit(
                pid,
                82,
                scan.border_level + offset,
                viewer,
                || 1.,
                String::new,
            );
            scan.visit(500, 77, 3, viewer, || 1., String::new);
            assert!(scan.point(|_| Some(82)).unwrap().1);
            assert!(!scan.point(|_| Some(77)).unwrap().1);
        }
    }

    #[test]
    fn above_scan_filters_clickthrough_dock_and_overlays_via_hit_test() {
        let (viewer_id, me) = (77, 500);
        let viewer = Rect::new(100.0, 100.0, 400.0, 300.0);
        let border = crate::mac::native::BORDER_LEVEL as i64;
        let popup = crate::mac::native::LEVEL_POP_UP_MENU as i64;
        let overlapping = Rect::new(250.0, 150.0, 200.0, 120.0);
        let disjoint = Rect::new(600.0, 100.0, 150.0, 150.0);
        let menu_on_user = Rect::new(120.0, 120.0, 100.0, 80.0);
        let agent_screens = [Rect::new(2000.0, 0.0, 1280.0, 800.0)];

        let mut scan = AboveScan::new(viewer_id, (260.0, 160.0), me, &agent_screens, |_| {
            Some(MENU)
        });
        scan.visit(me, 1, border, viewer, || 1.0, || "Agent Screen".into());
        scan.visit(
            10,
            2,
            -2_147_483_623,
            viewer,
            || 1.0,
            || "Window Server".into(),
        );
        scan.visit(
            10,
            3,
            20,
            Rect::new(0.0, 0.0, 1280.0, 720.0),
            || 1.0,
            || "Dock".into(),
        );
        scan.visit(
            10,
            4,
            24,
            Rect::new(0.0, 0.0, 1280.0, 720.0),
            || 1.0,
            || "Screenshot".into(),
        );
        scan.visit(10, 5, 0, overlapping, || 0.0, || "Hidden".into());
        scan.visit(
            11,
            6,
            0,
            Rect::new(2100.0, 100.0, 300.0, 200.0),
            || 1.0,
            || "AgentApp".into(),
        );
        scan.visit(12, 7, 0, disjoint, || 1.0, || "Other".into());
        scan.visit(13, 8, 4, overlapping, || 1.0, || "Occluder".into());
        scan.visit(14, 9, popup, menu_on_user, || 1.0, || "Menu".into());
        scan.visit(me, 10, popup, disjoint, || 1.0, || "Agent Screen".into());
        scan.visit(me, viewer_id, 3, viewer, || 1.0, || "Agent Screen".into());

        let (bounds, covered, menu, occluders) = scan
            .finish_with_hit(|pt| {
                Some(if overlapping.contains(pt) {
                    8
                } else if menu_on_user.contains(pt) {
                    9
                } else {
                    viewer_id
                })
            })
            .unwrap();
        assert_eq!(
            (bounds, covered, menu, occluders),
            (viewer, true, true, vec![overlapping, menu_on_user])
        );
    }

    #[test]
    fn above_scan_returns_uncovered_when_only_dock_or_own_peek_is_above() {
        let (viewer_id, me) = (77, 500);
        let viewer = Rect::new(100.0, 100.0, 400.0, 300.0);
        let popup = crate::mac::native::LEVEL_POP_UP_MENU as i64;
        let mut scan = AboveScan::new(viewer_id, (200.0, 200.0), me, &[], |_| Some(MENU));
        scan.visit(
            10,
            3,
            20,
            Rect::new(0.0, 0.0, 1280.0, 720.0),
            || 1.0,
            || "Dock".into(),
        );
        scan.visit(
            me,
            10,
            popup,
            Rect::new(800.0, 30.0, 200.0, 160.0),
            || 1.0,
            || "Agent Screen".into(),
        );
        scan.visit(me, viewer_id, 3, viewer, || 1.0, || "Agent Screen".into());
        // Below-Viewer window (999) hit while Viewer ignores mouse is not an occluder.
        assert_eq!(
            scan.finish_with_hit(|_| Some(999)),
            Some((viewer, false, false, Vec::new()))
        );
    }

    #[test]
    fn above_scan_returns_none_when_viewer_is_not_on_screen() {
        let mut scan = AboveScan::new(77, (150.0, 150.0), 500, &[], |_| Some(MENU));
        scan.visit(
            10,
            1,
            0,
            Rect::new(0.0, 0.0, 500.0, 500.0),
            || 1.0,
            || "Finder".into(),
        );
        assert!(scan.finish_with_hit(|_| None).is_none());
    }
}
