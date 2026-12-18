use super::{
    Placement, Point, PointerInput, PointerLayout, PointerTurn, Rect, ReleasePointer, Stamp,
};
use crate::viewer_gesture::FOLLOW;

/// Use the union of the screens, not its bounding box. Keep a valid
/// subpixel position and project a point in a gap to the nearest edge.
pub fn visible(at: Point, users: &[Rect]) -> Option<Point> {
    if users.iter().any(|r| r.contains(at)) {
        return Some(at);
    }
    let distance = |(x, y): Point| (x - at.0) * (x - at.0) + (y - at.1) * (y - at.1);
    users
        .iter()
        .filter(|r| r.width >= 1. && r.height >= 1.)
        .map(|r| {
            (
                at.0.clamp(r.x, r.max_x() - 1.),
                at.1.clamp(r.y, r.max_y() - 1.),
            )
        })
        .min_by(|a, b| distance(*a).total_cmp(&distance(*b)))
}

impl PointerTurn {
    pub(super) fn start_placement(
        &mut self,
        display: Rect,
        home: Point,
        began: Stamp,
        layout: PointerLayout<'_>,
        portal: bool,
    ) -> Option<ReleasePointer> {
        let users = layout.users;
        if !self.can_place() || !users.iter().any(|r| r.contains(home)) {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        let serial = ReleasePointer(self.generation);
        self.viewer = Some(Placement {
            viewport: None,
            absolute: false,
            portal,
            clipped_motion: None,
            began,
            recovering: false,
            display,
            display_generation: layout.generation,
            origin: home,
            delta: (0., 0.),
            event_layout: users.to_vec(),
            serial,
        });
        Some(serial)
    }

    pub fn enter_portal(
        &mut self,
        display: Rect,
        home: Point,
        began: Stamp,
        layout: PointerLayout<'_>,
    ) -> Option<ReleasePointer> {
        if !display.x.is_finite()
            || !display.y.is_finite()
            || !display.width.is_finite()
            || !display.height.is_finite()
            || display.width < 1.0
            || display.height < 1.0
        {
            return None;
        }
        self.start_placement(display, home, began, layout, true)
    }

    pub fn update_portal_return(&mut self, serial: ReleasePointer, home: Point) {
        if !home.0.is_finite() || !home.1.is_finite() {
            return;
        }
        if let Some(p) = self
            .viewer
            .as_mut()
            .filter(|p| p.portal && p.serial == serial)
        {
            p.origin = home;
            p.delta = (0., 0.);
        }
    }

    pub fn is_portal(&self) -> bool {
        self.viewer.as_ref().is_some_and(|p| p.portal)
    }

    pub fn portal_serial(&self) -> Option<ReleasePointer> {
        self.viewer.as_ref().filter(|p| p.portal).map(|p| p.serial)
    }

    pub(super) fn recent_portal(
        &self,
        now: Stamp,
        layout: PointerLayout<'_>,
    ) -> Option<&Placement> {
        let (p, ended) = self.returned.as_ref()?;
        (p.portal
            && p.serial.0 == self.generation
            && p.display_generation == layout.generation
            && self.can_place()
            && now.0.checked_sub(ended.0)? <= FOLLOW)
            .then_some(p)
    }

    /// After remapping a queued hover, identify the old hardware origin.
    /// Only advance it if the cursor is still there on the same User Display.
    pub fn queued_portal_origin(
        &self,
        input: PointerInput,
        at: Point,
        now: Stamp,
        layout: PointerLayout<'_>,
    ) -> Option<Point> {
        let PointerInput::Hover((dx, dy)) = input else {
            return None;
        };
        let p = self.recent_portal(now, layout)?;
        if p.absolute || !p.owns(at, layout) || (dx, dy) == (0., 0.) {
            return None;
        }
        let to = (p.origin.0 + p.delta.0, p.origin.1 + p.delta.1);
        let from = (to.0 - dx, to.1 - dy);
        layout
            .users
            .iter()
            .any(|r| r.contains(from) && r.contains(to))
            .then_some(from)
    }

    /// While `WindowServer` drains the old display, the guard must use the
    /// exit position, even if it last saw a good point at the opposite edge.
    pub fn portal_recovery_point(
        &self,
        now: Stamp,
        at: Point,
        layout: PointerLayout<'_>,
    ) -> Option<Point> {
        let p = self.recent_portal(now, layout)?;
        p.owns(at, layout).then(|| p.point(layout.users))?
    }

    pub(crate) fn track_release(&mut self, serial: ReleasePointer, viewport: Rect) -> bool {
        let Some(p) = self
            .viewer
            .as_mut()
            .filter(|p| p.serial == serial && !p.recovering && !p.portal && self.pauses == 0)
        else {
            return false;
        };
        p.viewport = Some(viewport);
        true
    }
}

impl Placement {
    // WindowServer can clip a packet in a display gap to the nearest user
    // edge. A queued successor then measures its delta from that clipped
    // position. Quartz rounds those deltas to whole points.
    pub(super) fn continues_across_edge(
        &mut self,
        at: Point,
        delta: Option<Point>,
        layout: PointerLayout<'_>,
    ) -> bool {
        let Some((dx, dy)) = delta else { return false };
        if !self.portal || self.display_generation != layout.generation || (dx, dy) == (0., 0.) {
            return false;
        }
        let from = (at.0 - dx, at.1 - dy);
        let clipped = self
            .clipped_motion
            .take()
            .is_some_and(|(x, y)| (x - from.0).abs() <= 1. && (y - from.1).abs() <= 1.);
        if !clipped && (!self.display.contains(from) || layout.users.iter().any(|r| r.contains(at)))
        {
            return false;
        }
        self.clipped_motion = visible(at, layout.users);
        true
    }

    pub(super) fn following(
        &self,
        input: PointerInput,
        time: Stamp,
        home: Point,
        layout: PointerLayout<'_>,
    ) -> bool {
        self.absolute
            && matches!(input, PointerInput::Hover(_))
            && time
                .0
                .checked_sub(self.began.0)
                .is_some_and(|age| age < FOLLOW)
            && self
                .viewport
                .is_some_and(|r| r.contains(self.origin) && r.contains(home))
            && layout
                .users
                .iter()
                .any(|r| r.contains(home) && r.contains(self.origin))
    }
    pub(super) fn accumulate(&mut self, at: Point, delta: Option<Point>) {
        let Some((dx, dy)) = delta else { return };
        if (dx, dy) == (0., 0.) {
            return;
        }
        let current = (self.origin.0 + self.delta.0, self.origin.1 + self.delta.1);
        // An absolute device can report the first move in the placed
        // display's coordinates, with a delta measured from the User Display.
        // The two endpoints are quantized separately by WindowServer.
        if let Some(screen) = self.event_layout.iter().find(|r| r.contains(current))
            && (self.absolute
                || (self.display.contains((current.0 + dx, current.1 + dy))
                    && (at.0 - dx - current.0).abs() <= 2.
                    && (at.1 - dy - current.1).abs() <= 2.))
        {
            let x = screen.x + (at.0 - self.display.x) * screen.width / self.display.width;
            let y = screen.y + (at.1 - self.display.y) * screen.height / self.display.height;
            let (mx, my) = (x - current.0, y - current.1);
            if self.absolute || mx * mx + my * my < dx * dx + dy * dy {
                self.absolute = true;
                self.delta = (x - self.origin.0, y - self.origin.1);
                return;
            }
        }
        self.delta.0 += dx;
        self.delta.1 += dy;
    }
}

#[cfg(test)]
mod tests {
    use super::super::{PointerAction, PointerInput, PointerLayout, PointerTurn, Rect, Stamp};
    use core::time::Duration;

    const USERS: &[Rect] = &[Rect::new(0., 0., 1280., 720.)];
    const LAYOUT: PointerLayout<'static> = PointerLayout {
        generation: 5,
        users: USERS,
    };
    const TARGET: Rect = Rect::new(1280., -800., 1280., 800.);
    fn time(ms: u64) -> Stamp {
        Stamp(Duration::from_millis(ms))
    }

    #[test]
    fn absolute_motion_after_placement_never_adds_the_display_offset_to_the_hand() {
        for (origin, raw, delta, expected) in [
            (
                (563.492_187_5, 398.492_187_5),
                (1_844.492_187_5, -356.113_281_25),
                (1280., -754.),
                (564.492_187_5, 399.498_046_875),
            ),
            (
                (641.988_281_25, 429.992_187_5),
                (1_920.992_187_5, -322.777_343_75),
                (1279., -751.),
                (640.992_187_5, 429.500_390_625),
            ),
        ] {
            for completed in [false, true] {
                let mut turn = PointerTurn::default();
                let id = turn.place(TARGET, origin, time(1), LAYOUT).unwrap();
                if completed {
                    turn.released(id, Some(time(3)));
                }
                let action = turn.pointer_input(PointerInput::Motion(delta), time(2), raw, LAYOUT);
                let pos = match action {
                    Some(PointerAction::Remap(at)) if completed => at,
                    Some(PointerAction::Interrupt(Some(at))) if !completed => at,
                    other => panic!("unexpected action {other:?}"),
                };
                assert!((pos.0 - expected.0).abs() < 0.01 && (pos.1 - expected.1).abs() < 0.01);
                if !completed {
                    assert_eq!(turn.return_point(id, USERS), Some(pos));
                }
            }
        }
    }

    #[test]
    fn only_an_absolute_hover_in_the_same_view_can_follow_a_live_release() {
        let viewport = Rect::new(500., 300., 200., 160.);
        let home = (563.492_187_5, 398.492_187_5);
        let projected = (1_844.492_187_5, -356.113_281_25);
        let hover = PointerInput::Hover((1280., -754.));
        for (input, t, at, follows) in [
            (hover, 2, projected, true),
            (hover, 51, projected, false),
            (PointerInput::Motion((1280., -754.)), 2, projected, false),
            (
                PointerInput::Hover((1480., -754.)),
                2,
                (projected.0 + 200., projected.1),
                false,
            ),
            (PointerInput::LeftDrag((1280., -754.)), 2, projected, false),
        ] {
            let mut turn = PointerTurn::default();
            let id = turn.place(TARGET, home, time(1), LAYOUT).unwrap();
            assert!(turn.track_release(id, viewport));
            let action = turn.pointer_input(input, time(t), at, LAYOUT);
            assert_eq!(matches!(action, Some(PointerAction::Follow(_))), follows);
            if follows {
                let latest = turn.drawn(USERS).unwrap();
                assert_eq!(
                    turn.pointer_input(PointerInput::Down, time(3), TARGET.mid(), LAYOUT),
                    Some(PointerAction::Interrupt(Some(latest)))
                );
            }
        }
    }

    #[test]
    fn ordinary_relative_move_near_a_shared_edge_cannot_jump_to_the_opposite_edge() {
        let mut turn = PointerTurn::default();
        let adjacent = Rect::new(1280., 0., 1280., 720.);
        let id = turn
            .place(adjacent, (1279., 300.), time(1), LAYOUT)
            .unwrap();
        turn.pointer_input(
            PointerInput::Motion((2., 0.)),
            time(2),
            (1281., 300.),
            LAYOUT,
        );
        assert_eq!(turn.return_point(id, USERS), Some((1279., 300.)));
    }

    #[test]
    fn absolute_device_projects_to_the_original_display_on_the_left() {
        let layout = PointerLayout {
            generation: 3,
            users: &[Rect::new(-1600., 100., 1600., 900.), USERS[0]],
        };
        let mut turn = PointerTurn::default();
        let id = turn.place(TARGET, (-805., 548.), time(1), layout).unwrap();
        turn.pointer_input(
            PointerInput::Motion((2725., -948.)),
            time(2),
            TARGET.mid(),
            layout,
        );
        assert_eq!(turn.return_point(id, layout.users), Some((-800., 550.)));
    }

    #[test]
    fn relative_motion_uses_device_delta_even_when_the_event_is_on_the_hidden_display() {
        let mut turn = PointerTurn::default();
        let id = turn.place(TARGET, (641., 430.), time(1), LAYOUT).unwrap();
        turn.pointer_input(
            PointerInput::Motion((-4., 2.)),
            time(2),
            TARGET.mid(),
            LAYOUT,
        );
        assert_eq!(turn.return_point(id, USERS), Some((637., 432.)));
    }

    #[test]
    fn portal_lease_disables_guards_and_blocks_competitors() {
        use super::super::{Pause, Session};
        let mut turn = PointerTurn::default();
        assert!(!turn.is_portal());
        assert_eq!(turn.portal_serial(), None);
        assert!(!turn.is_busy());

        assert!(
            turn.enter_portal(Rect::new(0., 0., 0., 100.), (100., 100.), time(1), LAYOUT)
                .is_none()
        );
        turn.pause(Pause::Lock, true);
        assert!(
            turn.enter_portal(TARGET, (100., 100.), time(1), LAYOUT)
                .is_none()
        );
        turn.pause(Pause::Lock, false);

        let serial = turn
            .enter_portal(TARGET, (400., 300.), time(10), LAYOUT)
            .unwrap();
        assert!(turn.is_portal());
        assert_eq!(turn.portal_serial(), Some(serial));
        assert_eq!(turn.placement(), Some(serial));
        assert!(turn.is_busy());

        assert!(!turn.guards(TARGET.mid()));
        assert!(!turn.guards((TARGET.max_x(), TARGET.max_y())));
        assert!(!turn.guards((5000., -500.)));

        assert!(turn.save((400., 300.)).is_none());
        assert!(turn.start(Session::KeyboardBorrow).is_none());
        assert!(turn.place(TARGET, (400., 300.), time(11), LAYOUT).is_none());
        assert_eq!(
            turn.pointer_input(
                PointerInput::Motion((5., 0.)),
                time(12),
                TARGET.mid(),
                LAYOUT
            ),
            None
        );
    }

    #[test]
    fn queued_hover_advances_the_return_origin_only_while_owned() {
        let users = &[Rect::new(0., 0., 1728., 1117.)];
        let layout = PointerLayout {
            generation: 5,
            users,
        };
        let display = Rect::new(1728., -1117., 1728., 1117.);
        for (exit, dx, raw, expected) in [
            (1395., 6., (2785., -370.), 1401.),
            (331., -8., (2386., -370.), 323.),
        ] {
            let mut turn = PointerTurn::default();
            let serial = turn
                .enter_portal(display, (1100., 712.), time(1), layout)
                .unwrap();
            turn.update_portal_return(serial, (exit, 712.));
            turn.released(serial, Some(time(20)));
            let input = PointerInput::Hover((dx, 0.));
            assert_eq!(
                turn.pointer_input(input, time(19), raw, layout),
                Some(PointerAction::Remap((expected, 712.)))
            );
            let origin =
                |turn: &PointerTurn, at, ms| turn.queued_portal_origin(input, at, time(ms), layout);
            assert_eq!(origin(&turn, raw, 21), Some((exit, 712.)));
            assert_eq!(origin(&turn, (exit, 712.), 21), None);
            assert_eq!(origin(&turn, raw, 80), None);
            let grant = turn.save((expected, 712.)).unwrap();
            assert_eq!(origin(&turn, raw, 22), None);
            turn.end(grant);
            assert_eq!(origin(&turn, raw, 23), None);
        }
    }

    #[test]
    fn queued_portal_motion_across_the_display_edge_continues_from_the_exit() {
        let layout = PointerLayout {
            generation: 5,
            users: &[Rect::new(0., 0., 1728., 1117.)],
        };
        let mut turn = PointerTurn::default();
        let display = Rect::new(1728., -1117., 1728., 1117.);
        let serial = turn
            .enter_portal(display, (1100., 712.), time(1), layout)
            .unwrap();
        turn.update_portal_return(serial, (335.5, 712.));
        turn.released(serial, Some(time(20)));
        let edge = (1726.59, -370.26);
        let left = PointerInput::Hover((-9., 0.));
        assert_eq!(
            turn.pointer_input(left, time(15), edge, layout),
            Some(PointerAction::Remap((326.5, 712.)))
        );
        assert_eq!(
            turn.pointer_input(left, time(16), (300., 712.), layout),
            None
        );
        assert_eq!(
            turn.pointer_input(left, time(17), (1000., -370.), layout),
            None
        );
        assert_eq!(
            turn.pointer_input(
                left,
                time(18),
                edge,
                PointerLayout {
                    generation: 6,
                    ..layout
                }
            ),
            None
        );
        assert_eq!(turn.pointer_input(left, time(80), edge, layout), None);
    }

    #[test]
    fn the_next_packet_can_start_at_the_screen_edge_where_the_gap_was_clipped() {
        let mut turn = PointerTurn::default();
        let serial = turn
            .enter_portal(TARGET, (500., 300.), time(1), LAYOUT)
            .unwrap();
        turn.update_portal_return(serial, (336., 300.));
        turn.released(serial, Some(time(20)));
        let left = PointerInput::Hover((-4., 0.));
        for (ms, raw, x) in [
            (18, (1278.57, -370.), 332.),
            (23, (1274.70, 0.), 328.),
            (31, (1270.80, 0.), 324.),
        ] {
            assert_eq!(
                turn.pointer_input(left, time(ms), raw, LAYOUT),
                Some(PointerAction::Remap((x, 300.)))
            );
        }
        assert_eq!(turn.pointer_input(left, time(33), (310., 0.), LAYOUT), None);
    }

    #[test]
    fn late_relative_motion_follows_the_exit_only_until_user_screen_input() {
        let mut turn = PointerTurn::default();
        let serial = turn
            .enter_portal(TARGET, (105., 300.), time(1), LAYOUT)
            .unwrap();
        turn.update_portal_return(serial, (745., 300.));
        turn.released(serial, Some(time(20)));
        let right = PointerInput::Hover((4., 0.));
        assert_eq!(
            turn.portal_recovery_point(time(21), TARGET.mid(), LAYOUT),
            Some((745., 300.))
        );
        assert_eq!(
            turn.pointer_input(right, time(24), (2555., -300.), LAYOUT),
            Some(PointerAction::Remap((749., 300.)))
        );
        assert_eq!(
            turn.pointer_input(right, time(32), (2562., -300.), LAYOUT),
            Some(PointerAction::Remap((753., 300.)))
        );
        assert_eq!(
            turn.pointer_input(right, time(33), (757., 300.), LAYOUT),
            None
        );
        assert_eq!(
            turn.portal_recovery_point(time(34), TARGET.mid(), LAYOUT),
            None
        );
        assert_eq!(
            turn.pointer_input(right, time(34), (2559., -300.), LAYOUT),
            None
        );
    }

    #[test]
    fn portal_return_tracks_surrogate_and_exit_clears_busy_for_grants() {
        use super::super::{PointerReturn, ReturnResult};
        let mut turn = PointerTurn::default();
        let serial = turn
            .enter_portal(TARGET, (400., 300.), time(10), LAYOUT)
            .unwrap();

        turn.update_portal_return(serial, (455., 325.));
        turn.update_portal_return(serial, (f64::NAN, 10.));
        assert_eq!(turn.return_point(serial, USERS), Some((455., 325.)));

        let mut warped_to = None;
        let result = PointerReturn::viewer(serial).execute(
            &turn,
            LAYOUT,
            Some(TARGET.mid()),
            |pt| {
                warped_to = Some(pt);
                true
            },
            || unreachable!(),
        );
        assert!(matches!(result, ReturnResult::Returned((455., 325.))));
        assert_eq!(warped_to, Some((455., 325.)));

        turn.released(serial, Some(time(20)));
        assert!(!turn.is_portal());
        assert_eq!(turn.portal_serial(), None);
        assert!(!turn.is_busy());
        assert!(turn.guards(TARGET.mid()));
        assert_eq!(
            turn.pointer_input(
                PointerInput::Motion((2., -1.)),
                time(18),
                TARGET.mid(),
                LAYOUT
            ),
            Some(PointerAction::Remap((457., 324.)))
        );
        turn.update_portal_return(serial, (10., 10.));
        let grant = turn.save((455., 325.)).unwrap();
        turn.end(grant);
        assert!(!turn.is_busy());
    }
}
