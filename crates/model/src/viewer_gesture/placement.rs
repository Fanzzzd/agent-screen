use super::{
    Admission, PassedLeft, Phase, Point, PointerInput, Post, TapPoint, Token, ViewerGesture,
};
use crate::model::Rect;
use crate::pointer_turn::{PointerLayout, PointerTurn, ReleasePointer};

use core::time::Duration;

/// Maximum age of a physical release accepted for placement.
pub const STALE: Duration = Duration::from_millis(500);

/// Elapsed uptime, on the same clock as the tap and synthetic posts.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Stamp(pub Duration);

impl Stamp {
    fn fresh_at(self, now: Self) -> Result<(), &'static str> {
        if self.0.is_zero() {
            return Err("missing_hid_time");
        }
        let age = now.0.checked_sub(self.0).ok_or("future")?;
        (age < STALE).then_some(()).ok_or("expired")
    }

    /// Only one distinct interpretation may be inside the capture window.
    pub fn resolve(now: Self, nanos: Self, ticks: Self) -> Result<Self, &'static str> {
        // Keep the ordering key for delayed events. Only placement needs
        // the tighter worker deadline and forbids any remaining clock skew.
        let plausible = |stamp: Self| {
            if stamp.0.is_zero() {
                Err("missing_hid_time")
            } else if stamp.0 > now.0.saturating_add(Duration::from_millis(1)) {
                Err("future")
            } else if now.0.saturating_sub(stamp.0) > Duration::from_secs(10) {
                Err("expired")
            } else {
                Ok(())
            }
        };
        match (plausible(nanos), plausible(ticks)) {
            (Ok(()), Ok(())) if nanos != ticks => Err("ambiguous_time"),
            (Ok(()), _) => Ok(nanos),
            (_, Ok(())) => Ok(ticks),
            (Err(a), Err(b)) => Err(if nanos.0.abs_diff(now.0) <= ticks.0.abs_diff(now.0) {
                a
            } else {
                b
            }),
        }
    }
}

pub(super) fn within_click_slop(a: Point, b: Point) -> bool {
    let (dx, dy) = (a.0 - b.0, a.1 - b.1);
    dx * dx + dy * dy < 9.
}

impl ViewerGesture {
    /// Only for a press the private tap has already swallowed. When display
    /// ownership is uncertain, never feed hidden coordinates to `AppKit`.
    pub fn captured_point(
        &mut self,
        receipt: Admission,
        point: TapPoint,
        layout: PointerLayout<'_>,
    ) -> Point {
        let at = point.location();
        if receipt.button != 0 {
            return at;
        }
        // An empty guard snapshot cannot vouch for raw coordinates. Pointer
        // Turn can still map a delta using the placement's last valid layout.
        let valid = if layout.users.is_empty() {
            matches!(point, TapPoint::Remapped(_))
        } else {
            layout.users.iter().any(|screen| screen.contains(at))
        };
        if let Some((token, last)) = self.last_left
            && token == receipt.token
            && !valid
        {
            return last;
        }
        self.last_left = Some((receipt.token, at));
        at
    }

    /// Check both deadlines at the same instant, after the last OS lookup.
    pub fn track_post(
        &self,
        turn: &mut PointerTurn,
        serial: ReleasePointer,
        post: Post,
        bounds: Rect,
        now: Stamp,
    ) -> Result<(), &'static str> {
        self.check_placement(post, bounds, now)?;
        let viewport = self.tracking.ok_or("tracking_interrupted")?.viewport();
        turn.track_release(serial, post.token, now, viewport)
            .then_some(())
            .ok_or("tracking_refused")
    }

    /// Called before the tap queues this event. Samples keep their HID
    /// time through main dispatch and delivery on the worker.
    pub fn sample(&mut self, input: PointerInput, stamp: Stamp, point: TapPoint) {
        let input = if let PointerInput::Hover(delta) = input {
            if self.follow_release(stamp, point) {
                return;
            }
            PointerInput::Motion(delta)
        } else {
            input
        };
        self.passed_left = match (self.passed_left, input) {
            (Some(PassedLeft::Down(start)), PointerInput::LeftDrag(_))
                if within_click_slop(start, point.location()) =>
            {
                return;
            }
            (Some(PassedLeft::Down(start)), PointerInput::LeftUp)
                if within_click_slop(start, point.location()) =>
            {
                Some(PassedLeft::Up(stamp, point.location()))
            }
            (Some(PassedLeft::Up(_, at)), PointerInput::Motion(_)) if at != point.location() => {
                None
            }
            (previous, PointerInput::Motion((0., 0.))) => previous,
            _ => None,
        };
        // Absolute input can report zero delta. Only compare raw positions
        // from this press, so a placement's own remap cannot cancel it.
        let displaced = matches!(
            (input, point, self.last_left, self.tracking),
            (PointerInput::Motion(_), TapPoint::Raw(at), Some((token, last)), Some(a))
                if token == a.token && at != last
        );
        if matches!(input, PointerInput::LeftDrag(_) | PointerInput::LeftUp)
            && let Some(a) = &mut self.captured[0]
            && self.tracking.is_some_and(|t| t.token == a.token)
        {
            self.sample_id.0 += 1;
            a.sample = self.sample_id;
            self.sampled_at = Some(stamp);
            self.tracking = Some(*a);
        } else if displaced || input.return_delta().is_some() {
            self.interrupt_release();
        }
    }

    /// `WindowServer` may route a press through a click-through overlay.
    /// Only `AppKit` delivery to the Viewer can claim a passed HID release.
    pub fn confirm_local_up(
        &mut self,
        receipt: Admission,
        stamp: Stamp,
        at: Point,
        observed: Stamp,
        cursor: Point,
    ) {
        if receipt.button != 0
            || self.tracking.is_some()
            || self.captured[0].is_some()
            || !self.current(receipt.token)
            || self.picture != Some(receipt.picture)
            || self
                .press
                .as_ref()
                .is_none_or(|p| p.last.token != receipt.token || p.last.moved)
        {
            return;
        }
        let Some(PassedLeft::Up(sample, point)) = self.passed_left.take() else {
            return;
        };
        // WindowServer can retimestamp the event between the HID tap and AppKit.
        if sample.fresh_at(stamp).is_ok()
            && sample.fresh_at(observed).is_ok()
            && within_click_slop(point, at)
            && self.release_matches(receipt, point, cursor, observed)
        {
            self.tracking = Some(receipt);
            self.sampled_at = Some(observed);
            self.last_left = Some((receipt.token, point));
        }
    }

    pub fn stop_tracking(&mut self, token: Token) {
        if self.tracking.is_some_and(|a| a.token == token) {
            self.interrupt_release();
        }
    }

    pub fn check_placement(
        &self,
        post: Post,
        bounds: Rect,
        now: Stamp,
    ) -> Result<(), &'static str> {
        let a = self.tracking.ok_or("tracking_interrupted")?;
        if a.token != post.token || a.sample != post.sample {
            return Err("superseded");
        }
        if self.picture != Some(a.picture) || a.picture.bounds != bounds {
            return Err("picture_changed");
        }
        self.sampled_at.ok_or("missing_hid_time")?.fresh_at(now)?;
        self.check_trail(post.token, now)?;
        if post.moved {
            return Err("drag");
        }
        (post.phase == Phase::Up && self.captured[0].is_none())
            .then_some(())
            .ok_or("ineligible_phase")
    }

    pub fn can_place(&self, post: Post, bounds: Rect, now: Stamp) -> bool {
        self.check_placement(post, bounds, now).is_ok()
    }
}

#[cfg(test)]
mod tests {
    fn t(ns: u64) -> Stamp {
        Stamp(Duration::from_nanos(ns))
    }
    use super::TapPoint::{Raw, Remapped};
    use super::*;
    use crate::pointer_turn::{Pause, PointerAction};
    const USERS: &[Rect] = &[Rect::new(0., 0., 500., 500.)];
    const LAYOUT: PointerLayout<'static> = PointerLayout {
        generation: 1,
        users: USERS,
    };
    const EMPTY: PointerLayout<'static> = PointerLayout {
        users: &[],
        ..LAYOUT
    };
    use crate::viewer_gesture::{
        PointerInput::{Down, LeftDrag, LeftUp, Motion, Scroll},
        tests::captured,
    };

    #[test]
    fn appkit_release_must_match_the_unclaimed_tap_sample() {
        for (time, point, interrupt, expected) in [
            (5000, (20., 20.), None, true),
            (4_697_542, (20., 20.), None, true),
            (500_005_000, (20., 20.), None, false),
            (5000, (20., 20.), Some(Scroll), false),
            (5000, (20., 20.), Some(Down), false),
            (5000, (20., 20.), Some(Motion((1., 0.))), false),
            (1000, (20., 20.), None, false),
            (5000, (24., 20.), None, false),
        ] {
            let (mut g, _) = captured();
            g.capture(0, (20., 20.), None);
            let a = g.admit(g.snapshot().unwrap(), 0, (0., 0.)).unwrap();
            let down = g.down(a, (10., 20.)).unwrap();
            assert!(g.dispatch(down));
            g.sample(LeftUp, t(5000), Raw((20., 20.)));
            if let Some(input) = interrupt {
                g.sample(input, t(5100), Raw((20., 20.)));
            }
            g.confirm_local_up(a, t(time), point, t(time), (20., 20.));
            let up = g.motion(a, (10., 20.), true).unwrap();
            assert_eq!(g.can_place(up, a.picture.bounds, t(time + 1000)), expected);
            assert!(g.dispatch(up));
            assert!(!g.dispatch(up));
        }
    }

    #[test]
    fn handoff_before_local_release_retires_placement_but_still_posts_up() {
        let (mut g, _) = captured();
        g.capture(0, (20., 20.), None);
        let a = g.admit(g.snapshot().unwrap(), 0, (0., 0.)).unwrap();
        let down = g.down(a, (10., 20.)).unwrap();
        assert!(g.dispatch(down));
        g.interrupt_release();
        g.sample(LeftUp, t(200), Raw((20., 20.)));
        g.confirm_local_up(a, t(201), (20., 20.), t(202), (20., 20.));
        let up = g.motion(a, (10., 20.), true).unwrap();
        assert!(!g.can_place(up, a.picture.bounds, t(203)));
        assert!(g.dispatch(up));
        assert!(!g.dispatch(up));
    }

    #[test]
    fn delayed_first_click_requires_a_fresh_stationary_cursor_read() {
        for (delay, cursor, expected) in [
            (418, (20., 20.), true),
            (418, (25., 20.), false),
            (500, (20., 20.), false),
        ] {
            let ms = |n| Stamp(Duration::from_millis(n));
            let (mut g, _) = captured();
            g.capture(0, (20., 20.), None);
            let a = g.admit(g.snapshot().unwrap(), 0, (0., 0.)).unwrap();
            g.down(a, (10., 20.)).unwrap();
            g.sample(LeftUp, ms(88), Raw((20., 20.)));
            g.confirm_local_up(a, ms(89), (20., 20.), ms(88 + delay), cursor);
            let up = g.motion(a, (10., 20.), true).unwrap();
            assert_eq!(g.can_place(up, a.picture.bounds, ms(636)), expected);
            assert!(!g.can_place(up, a.picture.bounds, ms(1006)));
            g.sample(Motion((1., 0.)), ms(637), Raw((21., 20.)));
            assert!(!g.can_place(up, a.picture.bounds, ms(638)));
        }
    }

    #[test]
    fn all_hand_releases_are_fresh_at_their_posts() {
        // Raw up, postedUp on 2a4b4a30. The original log lacked tapNow,
        // so use the later post time as an upper bound on capture age.
        let rows = include_str!("hand_times.csv");
        assert_eq!(rows.lines().count(), 34);
        for row in rows.lines() {
            let (raw, posted) = row.split_once(',').unwrap();
            let raw: u64 = raw.parse().unwrap();
            let now = t(posted.parse().unwrap());
            let up = Stamp::resolve(now, t(raw), t(raw * 125 / 3)).unwrap();
            let (mut g, a) = captured();
            g.down(a, (10., 20.)).unwrap();
            g.sample(LeftUp, up, Raw((10., 20.)));
            let receipt = g.follow(0, true).unwrap();
            let post = g.motion(receipt, (10., 20.), true).unwrap();
            assert_eq!(
                g.check_placement(post, a.picture.bounds, now),
                Ok(()),
                "{row}"
            );
        }
    }

    #[test]
    fn only_one_fresh_clock_interpretation_is_accepted() {
        let now = t(20_000_000_000);
        let ahead = t(20_001_000_000);
        let delayed = t(10_000_000_000);
        assert_eq!(Stamp::resolve(now, now, now), Ok(now));
        assert_eq!(Stamp::resolve(now, ahead, t(1)), Ok(ahead));
        assert_eq!(ahead.fresh_at(now), Err("future"));
        assert_eq!(Stamp::resolve(now, delayed, t(1)), Ok(delayed));
        assert_eq!(delayed.fresh_at(now), Err("expired"));
        assert_eq!(Stamp::resolve(now, now, delayed), Err("ambiguous_time"));
        assert_eq!(Stamp::resolve(now, t(0), t(0)), Err("missing_hid_time"));
    }

    #[test]
    fn drag_never_places_the_pointer_even_after_returning_to_the_press() {
        let (mut g, a) = captured();
        let b = a.picture.bounds;
        let down = g.down(a, (10., 10.)).unwrap();
        assert!(g.dispatch(down));
        let mut drag = |ns, x| {
            g.sample(LeftDrag((1., 0.)), t(ns), Raw((x, 10.)));
            let receipt = g.follow(0, false).unwrap();
            let p = g.motion(receipt, (x, 10.), false).unwrap();
            assert_eq!(g.dispatch(p), p.moved);
            (p, g.can_place(p, b, t(ns)))
        };
        assert!(!drag(1, 11.).1);
        let (first, eligible) = drag(2, 13.);
        assert!(!eligible);
        let (back, eligible) = drag(2, 10.);
        assert!(!eligible && back.moved);
        assert!(!g.can_place(first, b, t(3)));
        assert!(!g.can_place(back, b, Stamp(t(3).0 + STALE)));
        assert!(!g.can_place(back, b.offset(1., 0.), t(3)));
        g.sample(LeftUp, t(4), Raw((10., 10.)));
        let up = g.follow(0, true).unwrap();
        assert!(!g.can_place(back, b, t(4)));
        let up = g.motion(up, (10., 10.), true).unwrap();
        assert!(up.moved && g.dispatch(up) && !g.can_place(up, b, t(5)));
        g.invalidate();
        assert!(!g.can_place(up, b, t(6)));
    }

    #[test]
    fn zero_delta_motion_after_up_only_cancels_a_displaced_click() {
        let (mut g, a) = captured();
        let at = (75., 80.);
        g.captured_point(a, Raw(at), LAYOUT);
        g.down(a, a.local(at)).unwrap();
        g.sample(LeftUp, t(1), Raw(at));
        let up = g.follow(0, true).unwrap();
        let point = g.captured_point(up, Raw(at), LAYOUT);
        let post = g.motion(up, up.local(point), true).unwrap();
        let motion = Motion((0., 0.));
        g.sample(motion, t(2), Raw(at));
        assert!(g.can_place(post, a.picture.bounds, t(3)));
        g.sample(motion, t(3), Remapped((76., 81.)));
        assert!(g.can_place(post, a.picture.bounds, t(4)));
        g.sample(motion, t(4), Raw((200., 180.)));
        assert!(!g.can_place(post, a.picture.bounds, t(5)));
    }

    #[test]
    fn private_click_requires_a_fresh_up_and_unchanged_picture() {
        for input in [Down, Motion((2., -4.)), Scroll] {
            let (mut g, a) = captured();
            g.down(a, (10., 10.)).unwrap();
            g.sample(LeftUp, t(1), Raw((11., 10.)));
            let up = g.follow(0, true).unwrap();
            let p = g.motion(up, (11., 10.), true).unwrap();
            assert!(g.can_place(p, a.picture.bounds, t(2)));
            g.sample(input, t(3), Raw((11., 10.)));
            assert!(!g.can_place(p, a.picture.bounds, t(3)));
        }
        let (mut g, a) = captured();
        g.down(a, (10., 10.)).unwrap();
        let local = g.motion(a, (10., 10.), true).unwrap();
        assert!(!g.can_place(local, a.picture.bounds, t(1)));
    }

    #[test]
    fn a_new_picture_or_tap_loss_never_restarts_a_private_press() {
        for loss in [false, true] {
            let (mut g, a) = captured();
            let down = g.down(a, (10., 10.)).unwrap();
            assert!(g.dispatch(down));
            g.sample(LeftDrag((5., 0.)), t(1), Raw((15., 10.)));
            let drag = g.follow(0, false).unwrap();
            let p = g.motion(drag, (15., 10.), false).unwrap();
            assert_eq!(g.check_placement(p, a.picture.bounds, t(1)), Err("drag"));
            if loss {
                g.disable();
            } else {
                g.layout(None, false);
                g.layout(Some(a.picture), false);
            }
            g.sample(LeftDrag((3., 0.)), t(2), Raw((18., 10.)));
            assert!(!g.can_place(p, a.picture.bounds, t(2)));
            if let Some(drag) = g.follow(0, false) {
                let p = g.motion(drag, (18., 10.), false).unwrap();
                assert!(!g.can_place(p, a.picture.bounds, t(2)));
            }
        }
    }

    #[test]
    fn empty_layout_keeps_remapped_motion_but_rejects_adjacent_drag_and_up() {
        let (mut g, a) = captured();
        let bounds = a.picture.bounds;
        let adjacent = bounds.offset(bounds.width, 0.).mid();
        let home = (75., 80.);
        g.captured_point(a, Raw(home), LAYOUT);
        let mut turn = PointerTurn::default();
        let id = turn.place(bounds, home, t(10), LAYOUT).unwrap();
        assert!(turn.track(id, a.token, t(11), false));
        let drag = LeftDrag((2., -3.));
        let Some(PointerAction::Follow(mapped)) =
            turn.pointer_input(drag, t(12), bounds.mid(), EMPTY)
        else {
            panic!("expected remapped motion");
        };
        let receipt = g.follow(0, false).unwrap();
        assert_eq!(
            g.captured_point(receipt, Remapped(mapped), EMPTY),
            (77., 77.)
        );
        assert_eq!(
            turn.pointer_input(drag, t(13), adjacent, EMPTY),
            Some(PointerAction::Interrupt(None))
        );
        turn.released(id, Some(t(15)));
        assert_eq!(turn.pointer_input(LeftUp, t(14), adjacent, EMPTY), None);
        for up in [false, true] {
            let receipt = g.follow(0, up).unwrap();
            assert_eq!(g.captured_point(receipt, Raw(adjacent), EMPTY), mapped);
        }
    }

    #[test]
    fn adjacent_hidden_display_keeps_the_last_viewer_point_for_drag_and_up() {
        let (mut g, a) = captured();
        let mut turn = PointerTurn::default();
        let bounds = a.picture.bounds;
        let adjacent = bounds.offset(bounds.width, 0.).mid();
        let last = (75., 80.);
        g.captured_point(a, Raw((10., 20.)), LAYOUT);
        let drag = g.follow(0, false).unwrap();
        assert_eq!(g.captured_point(drag, Raw(last), LAYOUT), last);
        let id = turn.place(bounds, last, t(10), LAYOUT).unwrap();
        assert!(turn.track(id, a.token, t(11), false));
        assert_eq!(
            turn.pointer_input(LeftDrag((2., 0.)), t(12), adjacent, LAYOUT),
            Some(PointerAction::Interrupt(None))
        );
        turn.released(id, Some(t(14)));
        assert_eq!(turn.pointer_input(LeftUp, t(13), adjacent, LAYOUT), None);
        for up in [false, true] {
            let receipt = g.follow(0, up).unwrap();
            assert_eq!(g.captured_point(receipt, Raw(adjacent), LAYOUT), last);
        }
    }

    #[test]
    fn display_change_recovers_only_the_captured_drag_and_up() {
        let (mut g, a) = captured();
        let hidden = a.picture.bounds.mid();
        let last = (75., 80.);
        let pending = PointerLayout {
            generation: 2,
            users: &[],
        };
        g.captured_point(a, Raw((10., 20.)), LAYOUT);
        let drag = g.follow(0, false).unwrap();
        assert_eq!(g.captured_point(drag, Raw(last), LAYOUT), last);
        for up in [false, true] {
            let receipt = g.follow(0, up).unwrap();
            assert_eq!(g.captured_point(receipt, Raw(hidden), pending), last);
        }
        let next = g
            .capture(0, (20., 20.), Some((g.snapshot().unwrap(), (0., 0.))))
            .unwrap();
        assert_eq!(g.captured_point(next, Raw((42., 45.)), pending), (42., 45.));
    }

    #[test]
    fn display_query_can_expire_either_the_sample_or_the_held_turn() {
        for held in [false, true] {
            let (mut g, a) = captured();
            let bounds = a.picture.bounds;
            let down = g.down(a, (10., 10.)).unwrap();
            assert!(g.dispatch(down));
            let mut turn = PointerTurn::default();
            let id = turn.place(bounds, (10., 10.), t(1), LAYOUT).unwrap();
            if held {
                assert!(turn.track(id, a.token, t(1), false));
            }
            g.sample(LeftUp, t(if held { 10 } else { 1 }), Raw((10., 10.)));
            let receipt = g.follow(0, true).unwrap();
            let post = g.motion(receipt, (10., 10.), true).unwrap();
            assert!(g.dispatch(post));
            let before = Stamp(STALE);
            assert!(g.can_place(post, bounds, before));
            let expiry = turn.expiry(id);
            let after = Stamp(t(1).0 + STALE);
            assert_eq!(
                g.track_post(&mut turn, id, post, bounds, after),
                Err(if held { "tracking_refused" } else { "expired" })
            );
            assert_eq!(turn.expiry(id), expiry);
        }
    }

    #[test]
    fn display_change_before_refresh_does_not_retarget_a_user_click() {
        let (_, a) = captured();
        let mut turn = PointerTurn::default();
        let old = a.picture.bounds;
        let id = turn.place(old, (10., 10.), t(10), LAYOUT).unwrap();
        let pending = PointerLayout {
            generation: 2,
            users: &[],
        };
        // A User Display now covers the old Agent Display. Its bounds
        // have not reached the guard yet.
        assert_eq!(
            turn.pointer_input(Down, t(11), old.mid(), pending),
            Some(PointerAction::Interrupt(None))
        );
        assert!(turn.recovery(id, true));
        assert_eq!(turn.pointer_input(Down, t(12), old.mid(), pending), None);
        turn.released(id, Some(t(14)));
        assert_eq!(turn.pointer_input(LeftUp, t(13), old.mid(), pending), None);
    }

    #[test]
    fn display_change_while_waiting_for_the_turn_refuses_the_warp() {
        use crate::model::DisplayRole::{Agent, User};
        let (_, a) = captured();
        let mut turn = PointerTurn::default();
        let old = a.picture.bounds;
        let id = turn.place(old, (10., 10.), t(10), LAYOUT).unwrap();
        let at = old.mid();
        let changed = PointerLayout {
            generation: 2,
            ..LAYOUT
        };
        assert!(turn.can_warp(id, old, Agent, at, LAYOUT));
        assert!(!turn.can_warp(id, old, Agent, at, changed));
        assert!(!turn.can_warp(id, old.offset(1., 0.), Agent, at, LAYOUT));
        assert!(!turn.can_warp(id, old, User, at, LAYOUT));
        assert!(!turn.can_warp(id, old, Agent, (10., 10.), LAYOUT));
        let overlap = PointerLayout {
            users: &[old],
            ..LAYOUT
        };
        assert!(!turn.can_warp(id, old, Agent, at, overlap));
    }

    #[test]
    fn user_display_motion_never_changes_the_viewer_return_point() {
        let (_, a) = captured();
        let home = (11., 12.);
        let outside = (320., 400.);
        assert!(USERS[0].contains(outside));
        for input in [Down, LeftDrag((9., -6.)), LeftUp, Motion((4., 1.)), Scroll] {
            for held in [false, true] {
                let mut turn = PointerTurn::default();
                let id = turn.place(a.picture.bounds, home, t(10), LAYOUT).unwrap();
                assert!(turn.track(id, a.token, t(11), !held));
                assert_eq!(
                    turn.pointer_input(input, t(12), outside, LAYOUT),
                    Some(PointerAction::Interrupt(None)),
                    "{input:?}, held={held}"
                );
                assert_eq!(turn.return_point(id, USERS), Some(home));
                assert!(turn.recovery(id, true));
                assert_eq!(turn.pointer_input(input, t(13), outside, LAYOUT), None);
                assert_eq!(turn.return_point(id, USERS), Some(home));
            }
        }
    }

    #[test]
    fn held_advances_once_per_delta_and_the_release_retires_its_watchdog() {
        let (_, a) = captured();
        let mut turn = PointerTurn::default();
        let id = turn
            .place(a.picture.bounds, (11., 12.), t(10), LAYOUT)
            .unwrap();
        assert!(turn.track(id, a.token, t(10), false));
        let at = (510., 112.);
        assert_eq!(
            turn.pointer_input(LeftDrag((2., -4.)), t(12), at, LAYOUT),
            Some(PointerAction::Follow((13., 8.)))
        );
        assert!(turn.track(id, a.token, t(14), false));
        assert_eq!(turn.drawn(USERS), Some((13., 8.)));
        assert_eq!(turn.expiry(id), Some(Stamp(t(14).0 + STALE)));
        assert_eq!(
            turn.pointer_input(LeftUp, t(15), at, LAYOUT),
            Some(PointerAction::Follow((13., 8.)))
        );
        assert!(turn.track(id, a.token, t(16), true));
        assert_eq!(turn.expiry(id), None);
        assert_eq!(turn.return_point(id, USERS), Some((13., 8.)));
        turn.released(id, Some(t(18)));
        assert!(!turn.track(id, a.token, t(19), false));
    }

    #[test]
    fn held_cannot_cross_a_corner_into_a_hidden_display() {
        let (_, a) = captured();
        let mut turn = PointerTurn::default();
        let users = [
            Rect::new(0., 0., 500., 100.),
            Rect::new(-200., 0., 200., 100.),
        ];
        let hidden = a.picture.bounds;
        let layout = PointerLayout {
            users: &users,
            ..LAYOUT
        };
        assert!(hidden.contains((510., 110.)));
        assert!(turn.place(hidden, (510., 110.), t(1), layout).is_none());
        let id = turn.place(hidden, (490., 90.), t(10), layout).unwrap();
        assert!(turn.track(id, a.token, t(11), false));
        let follow = |point| Some(PointerAction::Follow(point));
        assert_eq!(
            turn.pointer_input(LeftDrag((20., 20.)), t(12), hidden.mid(), layout),
            follow((499., 99.))
        );
        assert_eq!(turn.drawn(&users), Some((499., 99.)));
        assert_eq!(
            turn.pointer_input(LeftDrag((-505., 0.)), t(13), hidden.mid(), layout),
            follow((5., 99.))
        );
        assert_eq!(
            turn.pointer_input(LeftDrag((-11., 0.)), t(14), hidden.mid(), layout),
            follow((-6., 99.))
        );
        assert!(turn.track(id, a.token, t(15), true));
        assert_eq!(turn.return_point(id, &[]), None);
        assert_eq!(turn.placement(), Some(id));
        // The left screen disappeared before the return.
        assert_eq!(turn.return_point(id, &users[..1]), Some((0., 99.)));
    }

    #[test]
    fn rejected_layout_does_not_move_the_drag_origin() {
        let (_, a) = captured();
        let mut turn = PointerTurn::default();
        let id = turn
            .place(a.picture.bounds, (30., 40.), t(10), LAYOUT)
            .unwrap();
        assert!(turn.track(id, a.token, t(11), false));
        let at = a.picture.bounds.mid();
        turn.pointer_input(LeftDrag((5., -8.)), t(12), at, LAYOUT);
        let transient = [Rect::new(-500., 0., 500., 500.)];
        // The display generation changed before this candidate could be used.
        assert_eq!(turn.return_point(id, &transient), Some((-1., 32.)));
        assert_eq!(turn.drawn(USERS), Some((35., 32.)));
        assert_eq!(turn.return_point(id, USERS), Some((35., 32.)));
    }

    #[test]
    fn release_during_reconfiguration_uses_the_latest_valid_screen_edges() {
        let (_, a) = captured();
        let mut turn = PointerTurn::default();
        let id = turn
            .place(a.picture.bounds, (30., 40.), t(10), LAYOUT)
            .unwrap();
        assert!(turn.track(id, a.token, t(11), false));
        let at = a.picture.bounds.mid();
        let latest = [Rect::new(0., 0., 50., 100.)];
        turn.pointer_input(
            LeftDrag((10., 2.)),
            t(12),
            at,
            PointerLayout {
                users: &latest,
                ..LAYOUT
            },
        );
        let release = (49., 45.);
        assert_eq!(
            turn.pointer_input(LeftDrag((20., 3.)), t(13), at, EMPTY),
            Some(PointerAction::Follow(release))
        );
        assert_eq!(
            turn.pointer_input(LeftUp, t(14), at, EMPTY),
            Some(PointerAction::Follow(release))
        );
        assert_eq!(turn.drawn(&[]), None);
        assert_eq!(turn.return_point(id, &[]), None);
        assert_eq!(turn.return_point(id, &latest), Some(release));
        assert_eq!(turn.return_point(id, USERS), Some((60., 45.)));
    }

    #[test]
    fn motion_during_an_empty_layout_survives_recovery_once() {
        let (_, a) = captured();
        let mut turn = PointerTurn::default();
        let id = turn
            .place(a.picture.bounds, (30., 40.), t(10), LAYOUT)
            .unwrap();
        assert!(turn.track(id, a.token, t(11), false));
        let at = a.picture.bounds.mid();
        turn.pointer_input(LeftDrag((5., -8.)), t(12), at, EMPTY);
        assert_eq!(turn.drawn(&[]), None);
        assert!(turn.recovery(id, true));
        assert_eq!(turn.return_point(id, &[]), None);
        turn.pointer_input(Motion((-2., 3.)), t(13), at, EMPTY);
        assert!(turn.recovery(id, false));
        assert_eq!(turn.drawn(USERS), Some((33., 35.)));
        assert_eq!(turn.return_point(id, USERS), Some((33., 35.)));
        turn.released(id, Some(t(14)));
        assert_eq!(turn.placement(), None);
    }

    #[test]
    fn pause_refuses_both_a_continuing_drag_and_its_release() {
        let (_, a) = captured();
        for reason in [Pause::Sleep, Pause::SwitchedOut, Pause::Lock] {
            let mut turn = PointerTurn::default();
            let id = turn
                .place(a.picture.bounds, (20., 30.), t(1), LAYOUT)
                .unwrap();
            assert!(turn.track(id, a.token, t(2), false));
            turn.pause(reason, true);
            assert!(!turn.track(id, a.token, t(3), false));
            assert!(!turn.track(id, a.token, t(4), true));
            assert_eq!(turn.expiry(id), Some(Stamp(t(2).0 + STALE)));
            assert_eq!(turn.return_point(id, USERS), Some((20., 30.)));
        }
    }

    #[test]
    fn expired_drag_cannot_be_renewed_by_a_stalled_worker() {
        let (_, a) = captured();
        let mut turn = PointerTurn::default();
        let id = turn
            .place(a.picture.bounds, (0., 0.), t(10), LAYOUT)
            .unwrap();
        assert!(turn.track(id, a.token, t(10), false));
        assert_eq!(
            turn.pointer_input(LeftUp, Stamp(t(10).0 + STALE), (510., 112.), LAYOUT),
            Some(PointerAction::Interrupt(Some((0., 0.))))
        );
        assert!(!turn.track(id, a.token, Stamp(t(10).0 + STALE), false));
        assert!(!turn.track(id, a.token, Stamp(t(10).0 + STALE), true));
    }
}
