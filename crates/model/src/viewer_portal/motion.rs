use super::{
    ABSOLUTE_TOLERANCE, ActivePortal, MotionMode, POST_WARP_ABS_GAP_SQ, Point, Rect, close_pt,
    dist_sq, project_to_screen,
};

#[derive(Clone, Copy, Debug)]
pub(super) enum Origin {
    Entry(Point),
    Warped(Point),
    Quartz(Point),
    Reposted { old: Point, at: Point },
    Device,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct WindowDrag {
    frame: Rect,
    from: Point,
    pub(super) device: Option<Point>,
}

impl WindowDrag {
    pub(super) fn new(frame: Rect, from: Point, active: &ActivePortal) -> Self {
        Self {
            frame,
            from,
            device: (active.motion_mode == MotionMode::Absolute).then_some(active.virtual_pos),
        }
    }
}

impl super::ViewerPortal {
    /// `AppKit` can change the grab offset when a native window snaps to a
    /// screen edge. Only a settled same-size frame can establish a new one.
    pub fn settle_window(&mut self, frame: Rect) {
        let Some(active) = &mut self.active else {
            return;
        };
        let Some(drag) = &mut active.window_drag else {
            return;
        };
        let at = active.last_target;
        let expected = drag.frame.offset(at.0 - drag.from.0, at.1 - drag.from.1);
        if frame.contains(at)
            && (frame.width - expected.width).abs() < 1.
            && (frame.height - expected.height).abs() < 1.
            && !close_pt((expected.x, expected.y), (frame.x, frame.y), 2.)
        {
            drag.frame = frame;
            drag.from = at;
        }
    }
}

impl ActivePortal {
    pub(super) fn user_screen(&mut self, users: &[Rect]) -> Option<Rect> {
        let screen = users
            .iter()
            .find(|r| r.contains(self.virtual_pos))
            .or_else(|| users.iter().find(|r| r.contains(self.geometry.entry.mid())))
            .copied()
            .or(self.origin_screen);
        if screen.is_some() {
            self.origin_screen = screen;
        }
        screen
    }

    pub(super) fn constrain_drag(
        &mut self,
        kind: super::PortalEventKind,
        at: Point,
        absolute: bool,
    ) -> Point {
        use super::PortalEventKind::{Down, Drag};
        if kind == Down(0) {
            self.window_drag = None;
        }
        let Some(drag) = &mut self.window_drag else {
            return at;
        };
        if kind == Drag(0) {
            drag.device = absolute.then_some(at);
        }
        if let Some(start) = self.pending_click {
            if dist_sq(at, start) < super::CLICK_SLOP_SQ {
                return at;
            }
            self.pending_click = None;
        }
        constrain_window(self.geometry, drag.frame, drag.from, at)
    }

    fn offset(&self, delta: Point) -> Point {
        (self.virtual_pos.0 + delta.0, self.virtual_pos.1 + delta.1)
    }

    pub(super) fn crossed_seam(&self, raw: Point, delta: Point) -> bool {
        self.motion_mode == MotionMode::Relative
            && delta != (0., 0.)
            && close_pt(
                (raw.0 - delta.0, raw.1 - delta.1),
                self.last_target,
                ABSOLUTE_TOLERANCE,
            )
    }

    pub(super) fn advance_on_agent(
        &mut self,
        input: super::PortalInput,
        delta: Point,
        users: &[Rect],
        device: bool,
    ) -> Point {
        use Origin::{Device, Entry, Quartz, Reposted, Warped};
        if !matches!(
            input.kind,
            super::PortalEventKind::Move | super::PortalEventKind::Drag(_)
        ) {
            return self.virtual_pos;
        }
        let raw = input.raw;
        let previous =
            core::mem::replace(&mut self.origin, if device { Device } else { Quartz(raw) });
        let warp = match previous {
            Entry(target) => target,
            _ => self.last_target,
        };
        // A stationary Quartz repost at the routed cursor resets the physical
        // origin. The next delta can still include the previous raw offset.
        if !device && self.motion_mode == MotionMode::Relative {
            match previous {
                Quartz(old) | Warped(old) | Reposted { old, .. }
                    if delta == (0., 0.) && input.kind == super::PortalEventKind::Move =>
                {
                    self.origin = Reposted { old, at: raw };
                }
                Warped(old) if whole_point(raw) => {
                    // On direction reversal after a warp, Quartz can round
                    // the next integer delta one point towards zero.
                    return self.offset((
                        after_warp(raw.0 - old.0, delta.0),
                        after_warp(raw.1 - old.1, delta.1),
                    ));
                }
                Reposted { old, at }
                    if close_pt((raw.0 - delta.0, raw.1 - delta.1), old, ABSOLUTE_TOLERANCE)
                        && dist_sq(raw, at) < dist_sq(raw, old) =>
                {
                    return self.offset((raw.0 - at.0, raw.1 - at.1));
                }
                _ => {}
            }
        }
        match self.motion_mode {
            MotionMode::Relative => self.offset(delta),
            MotionMode::Absolute => self.user_screen(users).map_or(self.virtual_pos, |screen| {
                project_to_screen(raw, self.geometry.display_bounds, screen)
            }),
            MotionMode::Unknown => self.classify_motion(raw, delta, users, warp),
        }
    }

    fn classify_motion(&mut self, raw: Point, delta: Point, users: &[Rect], warp: Point) -> Point {
        let Some(screen) = self.user_screen(users) else {
            if delta != (0.0, 0.0) {
                self.motion_mode = MotionMode::Relative;
                return self.offset(delta);
            }
            return self.virtual_pos;
        };
        let bounds = self.geometry.display_bounds;
        let proj = project_to_screen(raw, bounds, screen);
        if delta != (0.0, 0.0) {
            let expected_prev = (raw.0 - delta.0, raw.1 - delta.1);
            let proj_dist_sq = dist_sq(proj, self.virtual_pos);
            let delta_sq = dist_sq(delta, (0.0, 0.0));
            // Quartz may measure from an earlier point in the Viewer when
            // user-screen packets are still queued at the entry warp.
            let pre_warp_abs = (screen.contains(expected_prev)
                || close_pt(expected_prev, self.virtual_pos, ABSOLUTE_TOLERANCE))
                && proj_dist_sq < delta_sq;
            if pre_warp_abs && dist_sq(raw, warp) < proj_dist_sq {
                self.motion_mode = MotionMode::Relative;
                // Integer Quartz events use a truncated warp origin. A
                // device reporting fractional positions keeps its precision.
                let warp = if whole_point(raw) {
                    self.origin = Origin::Warped(raw);
                    (warp.0.trunc(), warp.1.trunc())
                } else {
                    warp
                };
                return self.offset((raw.0 - warp.0, raw.1 - warp.1));
            }
            let post_warp_abs = close_pt(expected_prev, warp, ABSOLUTE_TOLERANCE)
                && dist_sq(project_to_screen(warp, bounds, screen), self.virtual_pos)
                    > POST_WARP_ABS_GAP_SQ
                && proj_dist_sq < delta_sq;
            if pre_warp_abs || post_warp_abs {
                self.motion_mode = MotionMode::Absolute;
                return proj;
            }
            self.motion_mode = MotionMode::Relative;
            return self.offset(delta);
        }
        let target_jump_sq = dist_sq(raw, self.last_target);
        if target_jump_sq > 1.0 && dist_sq(proj, self.virtual_pos) < target_jump_sq {
            self.motion_mode = MotionMode::Absolute;
            return proj;
        }
        self.virtual_pos
    }
}

fn whole_point((x, y): Point) -> bool {
    x.fract() == 0. && y.fract() == 0.
}

fn after_warp(observed: f64, reported: f64) -> f64 {
    if reported * observed > 0. && (observed.abs() - reported.abs() - 1.).abs() < f64::EPSILON {
        observed
    } else {
        reported
    }
}

fn constrain_window(g: super::PortalGeometry, frame: Rect, from: Point, proposed: Point) -> Point {
    let to = super::viewer_to_agent(proposed, g.picture, g.display_bounds);
    let mut area = g.display_bounds;
    let menu = (g.entry.y - g.picture.y) * area.height / g.picture.height;
    if frame.height <= area.height - menu {
        area.y += menu;
        area.height -= menu;
    }
    let origin = crate::viewer_press::dragged_window_origin(frame, from, to, area);
    let at = (origin.0 + (from.0 - frame.x), origin.1 + (from.1 - frame.y));
    super::agent_to_viewer(at, g.display_bounds, g.picture)
}

#[cfg(test)]
mod tests {
    use crate::viewer_portal::{
        PortalEventKind, PortalGeometry, PortalInput, PortalMotion, PortalStep, Rect, Stamp,
        ViewerPortal,
    };
    use core::time::Duration;

    #[test]
    fn a_button_warp_must_not_become_the_first_drag_delta() {
        let users = &[Rect::new(0., 0., 1728., 1117.)];
        let picture = Rect::new(338.1, 268., 1052.8, 658.);
        let bounds = Rect::new(1728., -800., 1280., 800.);
        let g = PortalGeometry::new(7, 42, picture, bounds, 24., true);
        let stamp = Stamp(Duration::ZERO);
        for (last, raw, drag, delta) in [
            (
                (628.994, 364.412),
                (642.383, 370.672),
                (628.422, 364.859),
                (-13., -6.),
            ),
            (
                (677.45, 281.929),
                (665.738, 296.195),
                (676.625, 282.125),
                (11., -14.),
            ),
            (
                (676.914, 298.434),
                (763.648, 270.59),
                (675.398, 299.301),
                (-88., 28.),
            ),
        ] {
            let global = |(x, y): (f64, f64)| (bounds.x + x, bounds.y + y);
            let last = global(last);
            let at = crate::viewer_portal::agent_to_viewer(last, bounds, picture);
            let mut p = ViewerPortal::new();
            p.set_geometry(Some(g), users);
            p.activate(g, PortalEventKind::Move, at, stamp, users, vec![])
                .unwrap();
            let packet = |kind, raw, motion| PortalInput {
                kind,
                raw: global(raw),
                motion,
                timestamp: stamp,
                any_button_down: true,
            };
            p.step(
                packet(PortalEventKind::Move, raw, PortalMotion::Relative((0., 0.))),
                users,
            );
            let start = p.target().unwrap();
            p.step(
                packet(
                    PortalEventKind::Down(0),
                    raw,
                    PortalMotion::Quartz((0., 0.)),
                ),
                users,
            );
            p.note_pointer_warp(global(raw));
            let step = p.step(
                packet(PortalEventKind::Drag(0), drag, PortalMotion::Quartz(delta)),
                users,
            );
            assert_eq!(step, PortalStep::Swallow { surrogate: at });
            let up = packet(PortalEventKind::Up(0), drag, PortalMotion::Quartz((0., 0.)));
            assert!(matches!(
                p.step(up, users),
                PortalStep::Route { target, surrogate, .. } if target == start && surrogate == at
            ));
        }
    }

    #[test]
    fn whole_point_quartz_motion_keeps_the_first_step_after_a_warp() {
        let users = &[Rect::new(0., 0., 1728., 1117.)];
        let picture = Rect::new(338.52, 257., 1051.96, 680.);
        let bounds = Rect::new(1728., -1117., 1728., 1117.);
        let g = PortalGeometry::new(7, 42, picture, bounds, 24., true);
        let mut p = ViewerPortal::new();
        p.set_geometry(Some(g), users);
        p.activate(
            g,
            PortalEventKind::Move,
            (1388., 712.),
            Stamp(Duration::ZERO),
            users,
            vec![],
        )
        .unwrap();
        for (x, delta, expected) in [
            (3446., (2058., -1081.), 1384.),
            (3441., (-4., 0.), 1379.),
            (3436., (-5., 0.), 1374.),
        ] {
            let sample = PortalInput {
                kind: PortalEventKind::Move,
                raw: (x, -370.),
                motion: PortalMotion::Quartz(delta),
                timestamp: Stamp(Duration::from_millis(10)),
                any_button_down: false,
            };
            let PortalStep::Route { surrogate, .. } = p.step(sample, users) else {
                panic!("lost cursor");
            };
            assert!(
                super::close_pt(surrogate, (expected, 712.), 0.001),
                "{surrogate:?}"
            );
        }
    }

    #[test]
    fn a_stationary_repost_can_rebase_quartz_but_not_device_motion() {
        let users = &[Rect::new(0., 0., 1728., 1117.)];
        let picture = Rect::new(338.52, 257., 1051.96, 680.);
        let bounds = Rect::new(1728., -1117., 1728., 1117.);
        let geometry = PortalGeometry::new(7, 42, picture, bounds, 24., true);
        let mut portal = ViewerPortal::new();
        portal.set_geometry(Some(geometry), users);
        let stamp = Stamp(Duration::ZERO);
        portal
            .activate(
                geometry,
                PortalEventKind::Move,
                (677., 712.),
                stamp,
                users,
                vec![],
            )
            .unwrap();
        let step = |p: &mut ViewerPortal, raw, motion| {
            let input = PortalInput {
                kind: PortalEventKind::Move,
                raw,
                motion,
                timestamp: stamp,
                any_button_down: false,
            };
            let PortalStep::Route {
                target, surrogate, ..
            } = p.step(input, users)
            else {
                panic!("cursor left the picture");
            };
            (target, surrogate.0)
        };
        let (target, x) = step(&mut portal, (2090., -370.), PortalMotion::Quartz((18., 0.)));
        let check_x = |actual: f64, expected: f64| {
            assert!(
                (actual - expected).abs() < 1e-6,
                "expected {expected}, got {actual}"
            );
        };
        check_x(x, 695.);
        let mut queued = portal.clone();
        step(
            &mut queued,
            (2099.29, -369.83),
            PortalMotion::Quartz((0., 0.)),
        );
        check_x(
            step(
                &mut queued,
                (2092.29, -369.83),
                PortalMotion::Quartz((2., 0.)),
            )
            .1,
            697.,
        );
        let mut stale = portal.clone();
        step(&mut stale, (2619., -370.), PortalMotion::Quartz((-7., 0.)));
        step(
            &mut stale,
            (2099.29, -369.83),
            PortalMotion::Quartz((0., 0.)),
        );
        check_x(
            step(
                &mut stale,
                (2092.29, -369.83),
                PortalMotion::Quartz((-526., 0.)),
            )
            .1,
            681.,
        );
        step(&mut portal, target, PortalMotion::Quartz((0., 0.)));
        let raw = (target.0 + 18., target.1);
        let mut device = portal.clone();
        check_x(
            step(&mut portal, raw, PortalMotion::Quartz((243., 0.))).1,
            713.,
        );
        check_x(
            step(&mut device, raw, PortalMotion::Relative((243., 0.))).1,
            938.,
        );
    }
}
