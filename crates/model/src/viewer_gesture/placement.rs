use super::{Phase, Point, PointerInput, Post, Token, ViewerGesture};
use crate::model::Rect;

/// Longer than the first drag's eight 16 ms steps and 100 ms settle.
pub const STALE_NS: u64 = 500_000_000;

/// Hardware events can carry Mach ticks, while posted events already
/// carry nanoseconds. Keep the interpretation nearest the tap's uptime.
pub fn hid_timestamp_ns(raw: u64, now: u64, numer: u32, denom: u32) -> u64 {
    if numer == denom || denom == 0 || numer == 0 {
        return raw;
    }
    let ns = u128::from(raw) * u128::from(numer) / u128::from(denom);
    if let Ok(ns) = u64::try_from(ns)
        && ns.abs_diff(now) < raw.abs_diff(now)
    {
        ns
    } else {
        raw
    }
}

pub fn within_click_slop(a: Point, b: Point) -> bool {
    let (dx, dy) = (a.0 - b.0, a.1 - b.1);
    dx * dx + dy * dy < 9.
}

impl ViewerGesture {
    /// Called before the tap queues this event. Samples keep their HID
    /// time through main dispatch and every interpolated worker post.
    pub fn sample(&mut self, input: PointerInput, ns: u64) {
        if matches!(input, PointerInput::LeftDrag(_) | PointerInput::LeftUp)
            && let Some(a) = &mut self.captured[0]
            && self.tracking.is_some_and(|t| t.token == a.token)
        {
            a.sample = ns;
            self.tracking = Some(*a);
            self.pending_motion = (0., 0.);
        } else if self.tracking.is_some() {
            let (dx, dy) = input.delta();
            self.pending_motion.0 += dx;
            self.pending_motion.1 += dy;
            if input.interrupts((0., 0.), self.pending_motion) {
                self.interrupt_release();
            }
        }
    }

    pub fn stop_tracking(&mut self, token: Token) {
        if self.tracking.is_some_and(|a| a.token == token) {
            self.interrupt_release();
        }
    }

    pub fn check_placement(&self, post: Post, bounds: Rect, now: u64) -> Result<(), &'static str> {
        let a = self.tracking.ok_or("tracking_interrupted")?;
        if a.token != post.token || a.sample != post.sample {
            return Err("superseded");
        }
        if self.picture != Some(a.picture) || a.picture.bounds != bounds {
            return Err("picture_changed");
        }
        if a.sample == 0 {
            return Err("missing_hid_time");
        }
        if now.saturating_sub(a.sample) >= STALE_NS {
            return Err("expired");
        }
        match post.phase {
            Phase::Drag if post.moved && self.captured[0].is_some() && self.live(post.token) => {
                Ok(())
            }
            Phase::Up if self.captured[0].is_none() => Ok(()),
            _ => Err("ineligible_phase"),
        }
    }

    pub fn can_place(&self, post: Post, bounds: Rect, now: u64) -> bool {
        self.check_placement(post, bounds, now).is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pointer_turn::{Pause, PointerAction, PointerTurn};
    const USERS: &[Rect] = &[Rect::new(0., 0., 500., 500.)];
    use crate::viewer_gesture::{
        PointerInput::{Down, LeftDrag, LeftUp, Motion, Scroll},
        tests::captured,
    };

    #[test]
    fn physical_click_with_subpixel_jitter_uses_the_same_clock_as_the_post() {
        // First physical release in the hand test on 2a4b4a30.
        let raw = 58_845_788_480_512;
        let post_ns = 2_451_907_861_247_500;
        let up_ns = hid_timestamp_ns(raw, post_ns, 125, 3);
        assert_eq!(up_ns, 2_451_907_853_354_666);
        assert_eq!(hid_timestamp_ns(up_ns, post_ns, 125, 3), up_ns);
        assert_eq!(hid_timestamp_ns(up_ns, post_ns, 1, 1), up_ns);
        let (mut g, a) = captured();
        g.down(a, (10.484_375, 20.964_843_75)).unwrap();
        g.sample(LeftUp, up_ns);
        let receipt = g.follow(0, true).unwrap();
        let post = g.motion(receipt, (10.75, 20.625), true).unwrap();
        let jitter = (0.25, -0.125);
        assert!(g.can_place(post, a.picture.bounds, post_ns));
        let mapped = super::super::global(post.at, a.picture.bounds).unwrap();
        assert!(within_click_slop(
            mapped,
            (mapped.0 + jitter.0, mapped.1 + jitter.1)
        ));
        let saved = (802.5, 585.875);
        assert!(within_click_slop(
            saved,
            (saved.0 + jitter.0, saved.1 + jitter.1)
        ));
        assert!(!within_click_slop(post.at, (post.at.0 + 3., post.at.1)));
        assert_eq!(
            g.check_placement(post, a.picture.bounds, up_ns + STALE_NS),
            Err("expired")
        );
        let mut turn = PointerTurn::default();
        turn.place(a.picture.bounds, (10., 10.), post_ns, USERS)
            .unwrap();
        // The same motion can arrive while the up is queued or after the post.
        for i in 1..=10 {
            g.sample(Motion(jitter), up_ns + i);
            assert!(g.can_place(post, a.picture.bounds, post_ns));
            assert!(matches!(
                turn.pointer_input(Motion(jitter), post_ns + i, mapped, USERS),
                Some(PointerAction::Remap(_))
            ));
        }
        g.sample(Motion(jitter), up_ns + 11);
        assert!(!g.can_place(post, a.picture.bounds, post_ns));
        assert_eq!(
            turn.pointer_input(Motion(jitter), post_ns + 11, mapped, USERS),
            Some(PointerAction::Interrupt((12.75, 8.625)))
        );
    }

    #[test]
    fn drag_latches_on_excursion_and_only_the_latest_sample_can_place() {
        let (mut g, a) = captured();
        let b = a.picture.bounds;
        let down = g.down(a, (10., 10.)).unwrap();
        assert!(g.dispatch(down));
        let mut drag = |ns, x| {
            g.sample(LeftDrag((1., 0.)), ns);
            let receipt = g.follow(0, false).unwrap();
            let p = g.motion(receipt, (x, 10.), false).unwrap();
            assert!(g.dispatch(p));
            (p, g.can_place(p, b, ns))
        };
        assert!(!drag(1, 11.).1);
        let (first, eligible) = drag(2, 13.);
        assert!(eligible);
        let (back, eligible) = drag(3, 10.);
        assert!(eligible && back.moved);
        assert!(!g.can_place(first, b, 3));
        assert!(!g.can_place(back, b, 3 + STALE_NS));
        assert!(!g.can_place(back, b.offset(1., 0.), 3));
        g.sample(LeftUp, 4);
        let up = g.follow(0, true).unwrap();
        assert!(!g.can_place(back, b, 4));
        let up = g.motion(up, (10., 10.), true).unwrap();
        assert!(up.moved && g.dispatch(up) && g.can_place(up, b, 5));
        g.invalidate();
        assert!(!g.can_place(up, b, 6));
    }

    #[test]
    fn private_click_requires_a_fresh_up_and_unchanged_picture() {
        for input in [Down, Motion((2., -4.)), Scroll] {
            let (mut g, a) = captured();
            g.down(a, (10., 10.)).unwrap();
            g.sample(LeftUp, 1);
            let up = g.follow(0, true).unwrap();
            let p = g.motion(up, (11., 10.), true).unwrap();
            assert!(g.can_place(p, a.picture.bounds, 2));
            g.sample(input, 3);
            assert!(!g.can_place(p, a.picture.bounds, 3));
        }
        let (mut g, a) = captured();
        g.down(a, (10., 10.)).unwrap();
        let local = g.motion(a, (10., 10.), true).unwrap();
        assert!(!g.can_place(local, a.picture.bounds, 1));
    }

    #[test]
    fn a_new_picture_or_tap_loss_never_restarts_a_private_drag() {
        for loss in [false, true] {
            let (mut g, a) = captured();
            let down = g.down(a, (10., 10.)).unwrap();
            assert!(g.dispatch(down));
            g.sample(LeftDrag((5., 0.)), 1);
            let drag = g.follow(0, false).unwrap();
            let p = g.motion(drag, (15., 10.), false).unwrap();
            assert!(g.can_place(p, a.picture.bounds, 1));
            if loss {
                g.disable();
            } else {
                g.layout(None, false);
                g.layout(Some(a.picture), false);
            }
            g.sample(LeftDrag((3., 0.)), 2);
            assert!(!g.can_place(p, a.picture.bounds, 2));
            if let Some(drag) = g.follow(0, false) {
                let p = g.motion(drag, (18., 10.), false).unwrap();
                assert!(!g.can_place(p, a.picture.bounds, 2));
            }
        }
    }

    #[test]
    fn held_advances_once_per_delta_and_the_release_retires_its_watchdog() {
        let (_, a) = captured();
        let mut turn = PointerTurn::default();
        let id = turn.place(a.picture.bounds, (11., 12.), 10, USERS).unwrap();
        assert!(turn.track(id, a.token, 10, false));
        let at = (510., 112.);
        assert_eq!(
            turn.pointer_input(LeftDrag((2., -4.)), 12, at, USERS),
            Some(PointerAction::Follow((13., 8.)))
        );
        assert!(turn.track(id, a.token, 14, false));
        assert_eq!(turn.drawn(USERS), Some((13., 8.)));
        assert_eq!(turn.expiry(id), Some(14 + STALE_NS));
        assert_eq!(
            turn.pointer_input(LeftUp, 15, at, USERS),
            Some(PointerAction::Follow((13., 8.)))
        );
        assert!(turn.track(id, a.token, 16, true));
        assert_eq!(turn.expiry(id), None);
        assert_eq!(turn.return_point(id, USERS), Some((13., 8.)));
        turn.released(id, Some(18));
        assert!(!turn.track(id, a.token, 19, false));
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
        assert!(hidden.contains((510., 110.)));
        assert!(turn.place(hidden, (510., 110.), 1, &users).is_none());
        let id = turn.place(hidden, (490., 90.), 10, &users).unwrap();
        assert!(turn.track(id, a.token, 11, false));
        let follow = |point| Some(PointerAction::Follow(point));
        assert_eq!(
            turn.pointer_input(LeftDrag((20., 20.)), 12, hidden.mid(), &users),
            follow((499., 99.))
        );
        assert_eq!(turn.drawn(&users), Some((499., 99.)));
        assert_eq!(
            turn.pointer_input(LeftDrag((-505., 0.)), 13, hidden.mid(), &users),
            follow((5., 99.))
        );
        assert_eq!(
            turn.pointer_input(LeftDrag((-11., 0.)), 14, hidden.mid(), &users),
            follow((-6., 99.))
        );
        assert!(turn.track(id, a.token, 15, true));
        assert_eq!(turn.return_point(id, &[]), None);
        assert_eq!(turn.placement(), Some(id));
        // The left screen disappeared before the return.
        assert_eq!(turn.return_point(id, &users[..1]), Some((0., 99.)));
    }

    #[test]
    fn rejected_layout_does_not_move_the_drag_origin() {
        let (_, a) = captured();
        let mut turn = PointerTurn::default();
        let id = turn.place(a.picture.bounds, (30., 40.), 10, USERS).unwrap();
        assert!(turn.track(id, a.token, 11, false));
        let at = a.picture.bounds.mid();
        turn.pointer_input(LeftDrag((5., -8.)), 12, at, USERS);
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
        let id = turn.place(a.picture.bounds, (30., 40.), 10, USERS).unwrap();
        assert!(turn.track(id, a.token, 11, false));
        let at = a.picture.bounds.mid();
        let latest = [Rect::new(0., 0., 50., 100.)];
        turn.pointer_input(LeftDrag((10., 2.)), 12, at, &latest);
        let release = (49., 45.);
        assert_eq!(
            turn.pointer_input(LeftDrag((20., 3.)), 13, at, &[]),
            Some(PointerAction::Follow(release))
        );
        assert_eq!(
            turn.pointer_input(LeftUp, 14, at, &[]),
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
        let id = turn.place(a.picture.bounds, (30., 40.), 10, USERS).unwrap();
        assert!(turn.track(id, a.token, 11, false));
        let at = a.picture.bounds.mid();
        turn.pointer_input(LeftDrag((5., -8.)), 12, at, &[]);
        assert_eq!(turn.drawn(&[]), None);
        assert!(turn.recovery(id, true));
        assert_eq!(turn.return_point(id, &[]), None);
        turn.pointer_input(Motion((-2., 3.)), 13, at, &[]);
        assert!(turn.recovery(id, false));
        assert_eq!(turn.drawn(USERS), Some((33., 35.)));
        assert_eq!(turn.return_point(id, USERS), Some((33., 35.)));
        turn.released(id, Some(14));
        assert_eq!(turn.placement(), None);
    }

    #[test]
    fn pause_refuses_both_a_continuing_drag_and_its_release() {
        let (_, a) = captured();
        for reason in [Pause::Sleep, Pause::SwitchedOut, Pause::Lock] {
            let mut turn = PointerTurn::default();
            let id = turn.place(a.picture.bounds, (20., 30.), 1, USERS).unwrap();
            assert!(turn.track(id, a.token, 2, false));
            turn.pause(reason, true);
            assert!(!turn.track(id, a.token, 3, false));
            assert!(!turn.track(id, a.token, 4, true));
            assert_eq!(turn.expiry(id), Some(2 + STALE_NS));
            assert_eq!(turn.return_point(id, USERS), Some((20., 30.)));
        }
    }

    #[test]
    fn expired_drag_cannot_be_renewed_by_a_stalled_worker() {
        let (_, a) = captured();
        let mut turn = PointerTurn::default();
        let id = turn.place(a.picture.bounds, (0., 0.), 10, USERS).unwrap();
        assert!(turn.track(id, a.token, 10, false));
        assert_eq!(
            turn.pointer_input(LeftUp, 10 + STALE_NS, (510., 112.), USERS),
            Some(PointerAction::Interrupt((0., 0.)))
        );
        assert!(!turn.track(id, a.token, 10 + STALE_NS, false));
        assert!(!turn.track(id, a.token, 10 + STALE_NS, true));
    }
}
