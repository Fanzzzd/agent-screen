//! One real pointer. A grant may contain an armed hold, a detached mouse
//! and one session operation. A Keyboard Borrow takes the session instead.
//! Run transitions and their pointer effects under the same adapter lock.
use crate::model::Rect;
use crate::viewer_gesture::{PointerInput, STALE_NS, Token};
use alloc::vec::Vec;

type Point = (f64, f64);

/// Use the union of the screens, not its bounding box. Keep a valid
/// subpixel position and project a point in a gap to the nearest edge.
fn visible(at: Point, users: &[Rect]) -> Option<Point> {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grant(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Session {
    KeyboardBorrow,
    Input { loan: Option<i32> },
}

/// Only this placement's timer may end it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReleasePointer(u64);

#[derive(Clone, Copy)]
pub enum Pause {
    Lock = 1,
    Sleep = 2,
    SwitchedOut = 4,
}

/// Every action carries the corrected Viewer point, including a return.
#[derive(Debug, PartialEq)]
pub enum PointerAction {
    Remap(Point),
    Follow(Point),
    Interrupt(Point),
}

struct Held {
    token: Token,
    expires: u64,
}

struct Placement {
    held: Option<Held>,
    began: u64,
    recovering: bool,
    display: Rect,
    origin: Point,
    delta: Point,
    posted_delta: Point,
    event_layout: Vec<Rect>,
    serial: ReleasePointer,
}

impl Placement {
    fn point(&self, users: &[Rect]) -> Option<Point> {
        visible(
            (self.origin.0 + self.delta.0, self.origin.1 + self.delta.1),
            users,
        )
    }

    /// Only event routing can use old geometry. Drawing and warping
    /// always require a current layout.
    fn event_point(&mut self, users: &[Rect]) -> Option<Point> {
        let Some(point) = self.point(users) else {
            return self.point(&self.event_layout);
        };
        if self.event_layout != users {
            self.event_layout.clear();
            self.event_layout.extend_from_slice(users);
        }
        Some(point)
    }
}

#[derive(Default, PartialEq, Eq)]
enum Mouse {
    #[default]
    Attached,
    Detached,
    Reconnecting,
}

#[derive(Default)]
pub struct PointerTurn {
    generation: u64,
    grant: Option<(Grant, Point)>,
    session: Option<Session>,
    hold: Option<u64>,
    mouse: Mouse,
    viewer: Option<Placement>,
    returned: Option<(Placement, u64)>,
    pauses: u8,
    // None before arming and after disarming, Some(true) after first touch.
    touched: Option<bool>,
}

/// A YOLO loan must keep the detached mouse until its action finishes.
pub fn with_loan_mouse<G, R>(
    required: bool,
    detach: impl FnOnce() -> Result<G, &'static str>,
    run: impl FnOnce() -> R,
) -> Result<R, &'static str> {
    let _guard = required.then(detach).transpose()?;
    Ok(run())
}

impl PointerTurn {
    fn available(&self) -> bool {
        self.viewer.is_none()
            && self.grant.is_none()
            && self.session.is_none()
            && self.hold.is_none()
            && self.mouse == Mouse::Attached
    }

    /// Allow reserves the snapshot while the user still controls the mouse.
    /// Keep protecting hidden displays until the grant actually arms.
    pub fn guards(&self, at: Point) -> bool {
        !self.armed()
            && self.session.is_none()
            && self.hold.is_none()
            && self.mouse == Mouse::Attached
            && self.viewer.as_ref().is_none_or(|p| !p.display.contains(at))
    }

    pub fn pause(&mut self, why: Pause, active: bool) {
        if active {
            self.pauses |= why as u8;
        } else {
            self.pauses &= !(why as u8);
        }
    }

    pub fn can_place(&self) -> bool {
        self.pauses == 0 && self.available()
    }

    pub fn place(
        &mut self,
        display: Rect,
        home: Point,
        began: u64,
        users: &[Rect],
    ) -> Option<ReleasePointer> {
        if !self.can_place() || !users.iter().any(|r| r.contains(home)) {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        let serial = ReleasePointer(self.generation);
        self.viewer = Some(Placement {
            held: None,
            began,
            recovering: false,
            display,
            origin: home,
            delta: (0., 0.),
            posted_delta: (0., 0.),
            event_layout: users.to_vec(),
            serial,
        });
        Some(serial)
    }

    pub fn placement(&self) -> Option<ReleasePointer> {
        self.viewer.as_ref().map(|p| p.serial)
    }

    pub fn held(&self) -> Option<Token> {
        self.viewer.as_ref()?.held.as_ref().map(|h| h.token)
    }

    pub fn drawn(&self, users: &[Rect]) -> Option<Point> {
        let p = self.viewer.as_ref()?;
        p.held.as_ref()?;
        p.point(users)
    }

    pub fn expiry(&self, serial: ReleasePointer) -> Option<u64> {
        let p = self
            .viewer
            .as_ref()
            .filter(|p| p.serial == serial && !p.recovering)?;
        Some(p.held.as_ref()?.expires)
    }

    /// Only this drag can reuse its placement. An up retires the drag
    /// watchdog and starts the same post-release hold as a click.
    pub fn track(&mut self, serial: ReleasePointer, token: Token, now: u64, up: bool) -> bool {
        if self.pauses != 0 {
            return false;
        }
        let Some(p) = self
            .viewer
            .as_mut()
            .filter(|p| p.serial == serial && !p.recovering)
        else {
            return false;
        };
        if p.held
            .as_ref()
            .is_some_and(|h| h.token != token || now >= h.expires)
        {
            return false;
        }
        p.posted_delta = p.delta;
        p.held = (!up).then_some(Held {
            token,
            expires: now.saturating_add(STALE_NS),
        });
        true
    }

    /// Revalidate on every return, including retries after a display change.
    pub fn return_point(&self, serial: ReleasePointer, users: &[Rect]) -> Option<Point> {
        self.viewer
            .as_ref()
            .filter(|p| p.serial == serial)?
            .point(users)
    }

    /// Only the first failure arms recovery. Its callback consumes the
    /// reservation before trying again. The original deadline cannot do so.
    pub fn recovery(&mut self, serial: ReleasePointer, pending: bool) -> bool {
        let Some(p) = self.viewer.as_mut().filter(|p| p.serial == serial) else {
            return false;
        };
        core::mem::replace(&mut p.recovering, pending) != pending
    }

    pub fn released(&mut self, serial: ReleasePointer, ended: Option<u64>) {
        if self.placement() != Some(serial) {
            return;
        }
        // A refused initial warp frees the turn without overwriting
        // the previous successful return's coordinates.
        if let Some(completed) = self.viewer.take().zip(ended) {
            self.returned = Some(completed);
        }
    }

    /// A queued HID event may still carry the hidden display's point
    /// after the timer returned the pointer. Never warp again for it.
    pub fn pointer_input(
        &mut self,
        input: PointerInput,
        timestamp: u64,
        at: Point,
        users: &[Rect],
    ) -> Option<PointerAction> {
        let queued = self
            .returned
            .as_mut()
            .filter(|(p, end)| (p.began..=*end).contains(&timestamp) && p.display.contains(at));
        let (p, completed) = match queued {
            Some((p, _)) => (p, true),
            None => (self.viewer.as_mut()?, false),
        };
        // Every delta moves the drawn point, including subpixel motion.
        // Only the accumulated displacement decides when to give it back.
        let (dx, dy) = input.delta();
        p.delta.0 += dx;
        p.delta.1 += dy;
        let home = p.event_point(users)?;
        // Location belongs to the placement even on up or a zero-delta
        // drag. Only a live placement may move the cursor or return it.
        Some(if completed || p.recovering {
            PointerAction::Remap(home)
        } else if let Some(held) = &p.held
            && matches!(input, PointerInput::LeftDrag(_) | PointerInput::LeftUp)
        {
            if timestamp < held.expires {
                PointerAction::Follow(home)
            } else {
                PointerAction::Interrupt(home)
            }
        } else if input.interrupts(p.posted_delta, p.delta) {
            PointerAction::Interrupt(home)
        } else {
            PointerAction::Remap(home)
        })
    }

    /// A grant must first return any placement under the same turn.
    pub fn save(&mut self, sampled: Point) -> Option<Grant> {
        if !self.available() {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        let id = Grant(self.generation);
        self.grant = Some((id, sampled));
        Some(id)
    }

    pub fn arm(&mut self, id: Grant) {
        if self.grant.is_some_and(|g| g.0 == id) {
            self.touched.get_or_insert(false);
        }
    }

    pub fn armed(&self) -> bool {
        self.touched.is_some()
    }
    pub fn touched(&self) -> bool {
        self.touched == Some(true)
    }
    pub fn touch(&mut self) -> bool {
        self.touched
            .as_mut()
            .is_some_and(|t| !core::mem::replace(t, true))
    }

    /// Replay always uses the grant's original point, even during recovery.
    pub fn saved_position(&self, id: Grant) -> Option<Point> {
        let (current, point) = self.grant?;
        (current == id).then_some(point)
    }

    pub fn restore(&self, id: Grant, by_mode: bool) -> Option<Point> {
        self.saved_position(id).filter(|_| {
            self.session.is_none() && self.mouse != Mouse::Detached && (by_mode || !self.touched())
        })
    }

    pub fn end(&mut self, id: Grant) {
        if self.grant.is_some_and(|g| g.0 == id) {
            self.grant = None;
            self.touched = None;
        }
    }

    pub fn start(&mut self, session: Session) -> Option<()> {
        if self.session.is_some() {
            return None;
        }
        let allowed = match session {
            Session::KeyboardBorrow => self.available(),
            Session::Input { .. } => self.armed() && self.mouse != Mouse::Reconnecting,
        };
        if !allowed {
            return None;
        }
        self.session = Some(session);
        Some(())
    }

    pub fn finish(&mut self) {
        self.session = None;
    }

    pub fn holding(&self, pid: i32) -> bool {
        pid != 0 && self.session == Some(Session::Input { loan: Some(pid) })
    }

    pub fn hold(&mut self, id: u64, borrow: bool) -> bool {
        if self.hold.is_some()
            || self.viewer.is_some()
            || (if borrow {
                self.session != Some(Session::KeyboardBorrow)
            } else {
                self.grant.is_none()
            })
        {
            return false;
        }
        self.hold = Some(id);
        true
    }

    pub fn drained(&mut self, id: u64) {
        if self.hold == Some(id) {
            self.hold = None;
        }
    }

    pub fn try_detach(&mut self, associate: impl FnOnce(bool) -> bool) -> Result<(), &'static str> {
        if !self.armed() || self.mouse != Mouse::Attached {
            return Err("the pointer is unavailable for this YOLO action");
        }
        if !associate(false) {
            return Err("macOS refused to detach the mouse from the cursor for this YOLO action");
        }
        self.mouse = Mouse::Detached;
        Ok(())
    }

    pub fn attached(&mut self) {
        self.mouse = Mouse::Attached;
    }

    pub fn reconnecting(&mut self) {
        self.mouse = Mouse::Reconnecting;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const USERS: &[Rect] = &[Rect::new(-100., -100., 200., 110.)];
    const HOME: Point = (1., 2.);
    const SCREEN: Rect = Rect {
        x: 10.,
        y: 10.,
        width: 100.,
        height: 100.,
    };

    #[test]
    fn deadline_before_tap_retargets_both_halves_of_the_second_click() {
        use PointerAction::Remap;
        use PointerInput::{Down, Motion, Scroll, Up};
        let mut turn = PointerTurn::default();
        let id = turn.place(SCREEN, HOME, 10, USERS).unwrap();
        turn.released(id, Some(20));
        let target = (15., 15.);
        let refused = turn.place(SCREEN, HOME, 21, USERS).unwrap();
        turn.released(refused, None);
        assert_eq!(turn.pointer_input(Down, 9, target, USERS), None);
        assert_eq!(turn.pointer_input(Up, 12, HOME, USERS), None);
        // Both events were captured before the timer ran at 20.
        assert_eq!(
            turn.pointer_input(Down, 14, target, USERS),
            Some(Remap(HOME))
        );
        assert_eq!(turn.pointer_input(Up, 15, target, USERS), Some(Remap(HOME)));
        assert_eq!(
            turn.pointer_input(Motion((0., 0.)), 16, target, USERS),
            Some(Remap(HOME))
        );
        assert_eq!(
            turn.pointer_input(Motion((2., 1.)), 18, target, USERS),
            Some(Remap((3., 3.)))
        );
        assert_eq!(
            turn.pointer_input(Scroll, 19, target, USERS),
            Some(Remap((3., 3.)))
        );
        assert_eq!(
            turn.pointer_input(Up, 20, target, USERS),
            Some(Remap((3., 3.)))
        );
        assert_eq!(turn.pointer_input(Up, 21, target, USERS), None);
        assert_eq!(turn.placement(), None);
    }

    #[test]
    fn every_event_uses_the_placement_that_owned_its_capture() {
        use PointerAction::{Interrupt, Remap};
        use PointerInput::{Down, LeftDrag, LeftUp, Motion, Scroll, Up};
        #[derive(Clone, Copy, Debug)]
        enum State {
            Active,
            Returned,
            Recovering,
        }
        // At 20 the deadline either still waits, has returned the pointer,
        // or tried and failed. Both timestamps are after placement began.
        for state in [State::Active, State::Returned, State::Recovering] {
            for timestamp in [19, 21] {
                for (input, active, home) in [
                    (LeftUp, Remap(HOME), HOME),
                    (Up, Remap(HOME), HOME),
                    (Down, Interrupt(HOME), HOME),
                    (LeftDrag((0., 0.)), Remap(HOME), HOME),
                    (LeftDrag((2., -1.)), Remap((3., 1.)), (3., 1.)),
                    (LeftDrag((3., 0.)), Interrupt((4., 2.)), (4., 2.)),
                    (Motion((0., 0.)), Remap(HOME), HOME),
                    (Motion((2., -1.)), Remap((3., 1.)), (3., 1.)),
                    (Motion((3., 0.)), Interrupt((4., 2.)), (4., 2.)),
                    (Scroll, Interrupt(HOME), HOME),
                ] {
                    let mut turn = PointerTurn::default();
                    let id = turn.place(SCREEN, HOME, 10, USERS).unwrap();
                    let expected = match state {
                        State::Active => Some(active),
                        State::Returned => {
                            turn.released(id, Some(20));
                            (timestamp <= 20).then_some(Remap(home))
                        }
                        State::Recovering => {
                            assert!(turn.recovery(id, true));
                            Some(Remap(home))
                        }
                    };
                    assert_eq!(
                        turn.pointer_input(input, timestamp, (15., 15.), USERS),
                        expected,
                        "{state:?} {timestamp} {input:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_second_click_stays_at_home_until_the_only_retry_succeeds() {
        use PointerAction::Remap;
        use PointerInput::{Down, LeftDrag, LeftUp};
        let mut turn = PointerTurn::default();
        let id = turn.place(SCREEN, HOME, 10, USERS).unwrap();
        assert!(turn.recovery(id, true));
        for input in [Down, LeftDrag((0., 0.)), LeftUp] {
            assert_eq!(
                turn.pointer_input(input, 21, (15., 15.), USERS),
                Some(Remap(HOME))
            );
            assert!(!turn.recovery(id, true));
        }
        assert!(turn.recovery(id, false));
        turn.released(id, Some(30));
        assert_eq!(turn.placement(), None);
        assert_eq!(
            turn.pointer_input(LeftUp, 29, (15., 15.), USERS),
            Some(Remap(HOME))
        );
        assert_eq!(turn.pointer_input(LeftUp, 31, (15., 15.), USERS), None);
    }

    #[test]
    fn recovery_has_one_timer_and_keeps_motion_until_success() {
        let mut turn = PointerTurn::default();
        let id = turn.place(SCREEN, HOME, 10, USERS).unwrap();
        for _ in 0..3 {
            assert!(turn.recovery(id, true));
            for _ in 0..4 {
                assert!(matches!(
                    turn.pointer_input(PointerInput::Motion((1., -1.)), 15, (15., 15.), USERS),
                    Some(PointerAction::Remap(_))
                ));
                assert!(!turn.recovery(id, true));
                assert!(turn.save(HOME).is_none());
            }
            assert!(turn.recovery(id, false));
        }
        assert_eq!(turn.return_point(id, USERS), Some((13., -10.)));
        turn.released(id, Some(20));
        assert!(!turn.recovery(id, true));
        assert!(turn.save(HOME).is_some());
    }

    #[test]
    fn each_session_pause_must_end_before_placement() {
        let mut turn = PointerTurn::default();
        for why in [Pause::Sleep, Pause::SwitchedOut, Pause::Lock] {
            turn.pause(why, true);
            assert!(turn.place(SCREEN, HOME, 10, USERS).is_none());
        }
        for why in [Pause::Lock, Pause::Sleep, Pause::SwitchedOut] {
            assert!(turn.place(SCREEN, HOME, 10, USERS).is_none());
            turn.pause(why, false);
        }
        assert!(turn.place(SCREEN, HOME, 10, USERS).is_some());
    }

    #[test]
    fn grant_preempts_only_after_return_and_stale_releases_cannot_warp() {
        let mut turns = PointerTurn::default();
        let viewer = turns.place(SCREEN, HOME, 10, USERS).unwrap();
        assert!(!turns.guards((11., 11.)));
        assert!(turns.guards((111., 11.)));
        assert!(turns.save((11., 11.)).is_none());
        let home = turns.return_point(viewer, USERS).unwrap();
        assert_eq!(home, HOME);
        turns.released(viewer, Some(20));
        let grant = turns.save(home).unwrap();
        assert_eq!(turns.restore(grant, false), Some(HOME));
        turns.end(grant);
        let next = turns.save((3., 4.)).unwrap();
        turns.end(grant);
        assert_eq!(turns.restore(grant, true), None);
        assert_eq!(turns.restore(next, true), Some((3., 4.)));
    }

    #[test]
    fn reservation_blocks_competitors_but_guards_until_arming() {
        let mut turns = PointerTurn::default();
        let grant = turns.save(HOME).unwrap();
        assert!(turns.guards((11., 11.)));
        assert!(turns.save(HOME).is_none());
        assert!(turns.place(SCREEN, HOME, 10, USERS).is_none());
        assert!(turns.start(Session::KeyboardBorrow).is_none());
        turns.arm(grant);
        assert!(!turns.guards((11., 11.)));
        turns.end(grant);
        assert!(turns.guards((11., 11.)));
    }

    #[test]
    fn borrow_returns_a_placement_before_taking_the_session() {
        let mut turns = PointerTurn::default();
        let viewer = turns.place(SCREEN, HOME, 10, USERS).unwrap();
        assert!(turns.start(Session::KeyboardBorrow).is_none());
        assert_eq!(
            turns.pointer_input(PointerInput::Motion((3., -1.)), 15, (15., 15.), USERS),
            Some(PointerAction::Interrupt((4., 1.)))
        );
        assert_eq!(turns.return_point(viewer, USERS), Some((4., 1.)));
        turns.released(viewer, Some(20));
        turns.start(Session::KeyboardBorrow).unwrap();
        assert!(turns.place(SCREEN, HOME, 10, USERS).is_none());
        turns.finish();
        let next = turns.place(SCREEN, HOME, 10, USERS).unwrap();
        assert_eq!(turns.return_point(viewer, USERS), None);
        turns.released(viewer, Some(20));
        assert_eq!(turns.placement(), Some(next));
    }

    #[test]
    fn refused_detach_posts_no_input_and_leaves_the_pointer_attached() {
        let mut turn = PointerTurn::default();
        let home = (5., 6.);
        let grant = turn.save(home).unwrap();
        turn.arm(grant);
        let mut posted = 0;
        let result = with_loan_mouse(
            true,
            || turn.try_detach(|connected| connected),
            || posted += 1,
        );
        assert_eq!(posted, 0);
        assert!(result.unwrap_err().contains("macOS refused"));
        assert_eq!(turn.restore(grant, true), Some(home));
        turn.end(grant);
        assert!(turn.save(home).is_some());
    }

    #[test]
    fn failed_reconnect_keeps_exclusion_past_grant_end() {
        let mut turns = PointerTurn::default();
        let grant = turns.save(HOME).unwrap();
        turns.arm(grant);
        turns.try_detach(|_| true).unwrap();
        turns.reconnecting();
        assert!(turns.touch());
        assert_eq!(turns.restore(grant, true), Some(HOME));
        assert_eq!(turns.saved_position(grant), Some(HOME));
        assert!(turns.start(Session::Input { loan: None }).is_none());
        turns.end(grant);
        assert!(turns.saved_position(grant).is_none());
        assert!(!turns.guards(HOME));
        assert!(turns.save(HOME).is_none());
        turns.attached();
        assert!(turns.guards(HOME));
    }

    #[test]
    fn borrow_excludes_grants_through_drain() {
        let mut turns = PointerTurn::default();
        assert!(turns.start(Session::KeyboardBorrow).is_some());
        assert!(!turns.guards(HOME));
        assert!(turns.hold(1, true));
        turns.finish();
        turns.drained(2);
        assert!(turns.save(HOME).is_none());
        turns.drained(1);
        assert!(turns.guards(HOME));
    }

    #[test]
    fn only_mode_grants_restore_after_touch_and_only_after_cleanup() {
        let mut turns = PointerTurn::default();
        let grant = turns.save(HOME).unwrap();
        assert!(turns.start(Session::KeyboardBorrow).is_none());
        assert!(turns.hold(7, false));
        turns.arm(grant);
        turns.try_detach(|_| true).unwrap();
        assert!(turns.start(Session::Input { loan: Some(42) }).is_some());
        assert!(turns.holding(42));
        assert!(turns.start(Session::Input { loan: None }).is_none());
        assert!(turns.touch());
        assert!(!turns.touch());
        assert_eq!(turns.restore(grant, true), None);
        turns.finish();
        assert_eq!(turns.restore(grant, true), None);
        turns.attached();
        assert_eq!(turns.restore(grant, false), None);
        assert_eq!(turns.restore(grant, true), Some(HOME));
        turns.drained(7);
        turns.end(grant);
        assert!(turns.guards(HOME));
    }
}
