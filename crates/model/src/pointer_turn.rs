//! One real pointer. A grant may contain an armed hold, a detached mouse
//! and one session operation. A Keyboard Borrow takes the session instead.
//! Run transitions and their pointer effects under the same adapter lock.
use crate::model::{DisplayRole, Rect};
use crate::viewer_gesture::{PointerInput, STALE, Stamp, Token};
use alloc::vec::Vec;

mod returning;
pub use returning::{PointerReturn, ReturnResult};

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

#[derive(Debug, PartialEq)]
pub enum PointerAction {
    Remap(Point),
    Follow(Point),
    /// Return the pointer. None preserves the event's own coordinates.
    Interrupt(Option<Point>),
}

struct Held {
    token: Token,
    expires: Stamp,
}

/// The generation remains available while the guard rebuilds its screen list.
#[derive(Clone, Copy)]
pub struct PointerLayout<'a> {
    pub generation: u64,
    pub users: &'a [Rect],
}

struct Placement {
    held: Option<Held>,
    began: Stamp,
    recovering: bool,
    display: Rect,
    display_generation: u64,
    origin: Point,
    delta: Point,
    event_layout: Vec<Rect>,
    serial: ReleasePointer,
}

impl Placement {
    fn owns(&self, at: Point, layout: PointerLayout<'_>) -> bool {
        self.display_generation == layout.generation
            && self.display.contains(at)
            && !layout.users.iter().any(|screen| screen.contains(at))
    }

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
    returned: Option<(Placement, Stamp)>,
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
    pub fn is_busy(&self) -> bool {
        self.grant.is_some()
            || self.session.is_some()
            || self.hold.is_some()
            || self.viewer.is_some()
            || self.returned.is_some()
            || self.mouse != Mouse::Attached
    }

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
        began: Stamp,
        layout: PointerLayout<'_>,
    ) -> Option<ReleasePointer> {
        let users = layout.users;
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
            display_generation: layout.generation,
            origin: home,
            delta: (0., 0.),
            event_layout: users.to_vec(),
            serial,
        });
        Some(serial)
    }

    pub fn placement(&self) -> Option<ReleasePointer> {
        self.viewer.as_ref().map(|p| p.serial)
    }

    pub fn can_warp(
        &self,
        serial: ReleasePointer,
        bounds: Rect,
        role: DisplayRole,
        at: Point,
        layout: PointerLayout<'_>,
    ) -> bool {
        self.viewer.as_ref().is_some_and(|p| {
            p.serial == serial
                && p.display == bounds
                && p.owns(at, layout)
                && role == DisplayRole::Agent
                && !layout.users.is_empty()
        })
    }

    pub fn held(&self) -> Option<Token> {
        self.viewer.as_ref()?.held.as_ref().map(|h| h.token)
    }

    pub fn drawn(&self, users: &[Rect]) -> Option<Point> {
        let p = self.viewer.as_ref()?;
        p.held.as_ref()?;
        p.point(users)
    }

    pub fn expiry(&self, serial: ReleasePointer) -> Option<Stamp> {
        let p = self
            .viewer
            .as_ref()
            .filter(|p| p.serial == serial && !p.recovering)?;
        Some(p.held.as_ref()?.expires)
    }

    /// Only this drag can reuse its placement. An up retires the drag
    /// watchdog and starts the same post-release hold as a click.
    pub fn track(&mut self, serial: ReleasePointer, token: Token, now: Stamp, up: bool) -> bool {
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
        p.held = (!up).then_some(Held {
            token,
            expires: Stamp(now.0.saturating_add(STALE)),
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

    pub fn released(&mut self, serial: ReleasePointer, ended: Option<Stamp>) {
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
        timestamp: Stamp,
        at: Point,
        layout: PointerLayout<'_>,
    ) -> Option<PointerAction> {
        let users = layout.users;
        let queued = self
            .returned
            .as_mut()
            .filter(|(p, end)| (p.began..=*end).contains(&timestamp));
        let (p, completed) = match queued {
            Some((p, _)) => (p, true),
            None => (self.viewer.as_mut()?, false),
        };
        // An absolute event elsewhere already has its intended location.
        // It ends a live hold without contributing motion to the Viewer.
        let live = !completed && !p.recovering;
        if !p.owns(at, layout) {
            return live.then_some(PointerAction::Interrupt(None));
        }
        let delta = input.return_delta();
        let (dx, dy) = delta.unwrap_or_default();
        p.delta.0 += dx;
        p.delta.1 += dy;
        let home = p.event_point(users)?;
        // Location belongs to the placement even on up or a zero-delta
        // drag. Only a live placement may move the cursor or return it.
        Some(if !live {
            PointerAction::Remap(home)
        } else if let Some(held) = &p.held
            && matches!(input, PointerInput::LeftDrag(_) | PointerInput::LeftUp)
        {
            if timestamp < held.expires {
                PointerAction::Follow(home)
            } else {
                PointerAction::Interrupt(Some(home))
            }
        } else if delta.is_some() {
            PointerAction::Interrupt(Some(home))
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

    /// Resolve held input against the User Displays visible at replay time.
    pub fn saved_position(&self, id: Grant, users: &[Rect]) -> Option<Point> {
        let (current, point) = self.grant?;
        (current == id).then(|| visible(point, users))?
    }

    pub fn restore(&self, id: Grant, by_mode: bool, users: &[Rect]) -> Option<Point> {
        self.saved_position(id, users).filter(|_| {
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
    fn t(ns: u64) -> Stamp {
        Stamp(core::time::Duration::from_nanos(ns))
    }
    use super::*;
    const USERS: &[Rect] = &[Rect::new(-100., -100., 200., 110.)];
    const LAYOUT: PointerLayout<'static> = PointerLayout {
        generation: 1,
        users: USERS,
    };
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
        let id = turn.place(SCREEN, HOME, t(10), LAYOUT).unwrap();
        turn.released(id, Some(t(20)));
        let target = (15., 15.);
        let refused = turn.place(SCREEN, HOME, t(21), LAYOUT).unwrap();
        turn.released(refused, None);
        assert_eq!(turn.pointer_input(Down, t(9), target, LAYOUT), None);
        assert_eq!(turn.pointer_input(Up, t(12), HOME, LAYOUT), None);
        // Both events were captured before the timer ran at 20.
        assert_eq!(
            turn.pointer_input(Down, t(14), target, LAYOUT),
            Some(Remap(HOME))
        );
        assert_eq!(
            turn.pointer_input(Up, t(15), target, LAYOUT),
            Some(Remap(HOME))
        );
        assert_eq!(
            turn.pointer_input(Motion((0., 0.)), t(16), target, LAYOUT),
            Some(Remap(HOME))
        );
        assert_eq!(
            turn.pointer_input(Motion((2., 1.)), t(18), target, LAYOUT),
            Some(Remap((3., 3.)))
        );
        assert_eq!(
            turn.pointer_input(Scroll, t(19), target, LAYOUT),
            Some(Remap((3., 3.)))
        );
        assert_eq!(
            turn.pointer_input(Up, t(20), target, LAYOUT),
            Some(Remap((3., 3.)))
        );
        assert_eq!(turn.pointer_input(Up, t(21), target, LAYOUT), None);
        assert_eq!(turn.placement(), None);
    }

    #[test]
    fn current_user_display_wins_over_an_old_agent_display_boundary() {
        let mut turn = PointerTurn::default();
        let id = turn.place(SCREEN, HOME, t(10), LAYOUT).unwrap();
        let moved = [USERS[0], SCREEN];
        let layout = PointerLayout {
            users: &moved,
            ..LAYOUT
        };
        let input = PointerInput::Motion((4., 2.));
        let at = SCREEN.mid();
        assert_eq!(
            turn.pointer_input(input, t(11), at, layout),
            Some(PointerAction::Interrupt(None))
        );
        assert!(turn.recovery(id, true));
        assert_eq!(turn.pointer_input(input, t(12), at, layout), None);
        assert_eq!(turn.return_point(id, &moved), Some(HOME));
        turn.released(id, Some(t(15)));
        assert_eq!(turn.pointer_input(input, t(14), at, layout), None);
    }

    #[test]
    fn second_click_outside_the_viewer_interrupts_without_retargeting() {
        use PointerInput::{Down, LeftUp};
        let mut turn = PointerTurn::default();
        let id = turn.place(SCREEN, HOME, t(10), LAYOUT).unwrap();
        let elsewhere = (-60., -40.);
        assert!(USERS[0].contains(elsewhere));
        assert_eq!(
            turn.pointer_input(Down, t(12), elsewhere, LAYOUT),
            Some(PointerAction::Interrupt(None))
        );
        assert_eq!(turn.return_point(id, USERS), Some(HOME));
        assert!(turn.recovery(id, true));
        assert_eq!(turn.pointer_input(LeftUp, t(13), elsewhere, LAYOUT), None);
        turn.released(id, Some(t(15)));
        assert_eq!(turn.pointer_input(LeftUp, t(14), elsewhere, LAYOUT), None);
        assert_eq!(turn.pointer_input(LeftUp, t(16), elsewhere, LAYOUT), None);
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
                    (Down, Interrupt(Some(HOME)), HOME),
                    (LeftDrag((0., 0.)), Remap(HOME), HOME),
                    (LeftDrag((2., -1.)), Interrupt(Some((3., 1.))), (3., 1.)),
                    (Motion((0., 0.)), Remap(HOME), HOME),
                    (Motion((2., -1.)), Interrupt(Some((3., 1.))), (3., 1.)),
                    (Scroll, Interrupt(Some(HOME)), HOME),
                ] {
                    let mut turn = PointerTurn::default();
                    let id = turn.place(SCREEN, HOME, t(10), LAYOUT).unwrap();
                    let expected = match state {
                        State::Active => Some(active),
                        State::Returned => {
                            turn.released(id, Some(t(20)));
                            (timestamp <= 20).then_some(Remap(home))
                        }
                        State::Recovering => {
                            assert!(turn.recovery(id, true));
                            Some(Remap(home))
                        }
                    };
                    assert_eq!(
                        turn.pointer_input(input, t(timestamp), (15., 15.), LAYOUT),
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
        let id = turn.place(SCREEN, HOME, t(10), LAYOUT).unwrap();
        assert!(turn.recovery(id, true));
        for input in [Down, LeftDrag((0., 0.)), LeftUp] {
            assert_eq!(
                turn.pointer_input(input, t(21), (15., 15.), LAYOUT),
                Some(Remap(HOME))
            );
            assert!(!turn.recovery(id, true));
        }
        assert!(turn.recovery(id, false));
        turn.released(id, Some(t(30)));
        assert_eq!(turn.placement(), None);
        assert_eq!(
            turn.pointer_input(LeftUp, t(29), (15., 15.), LAYOUT),
            Some(Remap(HOME))
        );
        assert_eq!(turn.pointer_input(LeftUp, t(31), (15., 15.), LAYOUT), None);
    }

    #[test]
    fn recovery_has_one_timer_and_keeps_motion_until_success() {
        let mut turn = PointerTurn::default();
        let id = turn.place(SCREEN, HOME, t(10), LAYOUT).unwrap();
        for _ in 0..3 {
            assert!(turn.recovery(id, true));
            for _ in 0..4 {
                assert!(matches!(
                    turn.pointer_input(PointerInput::Motion((1., -1.)), t(15), (15., 15.), LAYOUT),
                    Some(PointerAction::Remap(_))
                ));
                assert!(!turn.recovery(id, true));
                assert!(turn.save(HOME).is_none());
            }
            assert!(turn.recovery(id, false));
        }
        assert_eq!(turn.return_point(id, USERS), Some((13., -10.)));
        turn.released(id, Some(t(20)));
        assert!(!turn.recovery(id, true));
        assert!(turn.save(HOME).is_some());
    }

    #[test]
    fn each_session_pause_must_end_before_placement() {
        let mut turn = PointerTurn::default();
        for why in [Pause::Sleep, Pause::SwitchedOut, Pause::Lock] {
            turn.pause(why, true);
            assert!(turn.place(SCREEN, HOME, t(10), LAYOUT).is_none());
        }
        for why in [Pause::Lock, Pause::Sleep, Pause::SwitchedOut] {
            assert!(turn.place(SCREEN, HOME, t(10), LAYOUT).is_none());
            turn.pause(why, false);
        }
        assert!(turn.place(SCREEN, HOME, t(10), LAYOUT).is_some());
    }

    #[test]
    fn grant_preempts_only_after_return_and_stale_releases_cannot_warp() {
        let mut turns = PointerTurn::default();
        let viewer = turns.place(SCREEN, HOME, t(10), LAYOUT).unwrap();
        assert!(!turns.guards((11., 11.)));
        assert!(turns.guards((111., 11.)));
        assert!(turns.save((11., 11.)).is_none());
        let home = turns.return_point(viewer, USERS).unwrap();
        assert_eq!(home, HOME);
        turns.released(viewer, Some(t(20)));
        let grant = turns.save(home).unwrap();
        assert_eq!(turns.restore(grant, false, USERS), Some(HOME));
        turns.end(grant);
        let next = turns.save((3., 4.)).unwrap();
        turns.end(grant);
        assert_eq!(turns.restore(grant, true, USERS), None);
        assert_eq!(turns.restore(next, true, USERS), Some((3., 4.)));
    }

    #[test]
    fn reservation_blocks_competitors_but_guards_until_arming() {
        let mut turns = PointerTurn::default();
        let grant = turns.save(HOME).unwrap();
        assert!(turns.guards((11., 11.)));
        assert!(turns.save(HOME).is_none());
        assert!(turns.place(SCREEN, HOME, t(10), LAYOUT).is_none());
        assert!(turns.start(Session::KeyboardBorrow).is_none());
        turns.arm(grant);
        assert!(!turns.guards((11., 11.)));
        turns.end(grant);
        assert!(turns.guards((11., 11.)));
    }

    #[test]
    fn borrow_returns_a_placement_before_taking_the_session() {
        let mut turns = PointerTurn::default();
        let viewer = turns.place(SCREEN, HOME, t(10), LAYOUT).unwrap();
        assert!(turns.start(Session::KeyboardBorrow).is_none());
        assert_eq!(
            turns.pointer_input(PointerInput::Motion((3., -1.)), t(15), (15., 15.), LAYOUT),
            Some(PointerAction::Interrupt(Some((4., 1.))))
        );
        assert_eq!(turns.return_point(viewer, USERS), Some((4., 1.)));
        turns.released(viewer, Some(t(20)));
        turns.start(Session::KeyboardBorrow).unwrap();
        assert!(turns.place(SCREEN, HOME, t(10), LAYOUT).is_none());
        turns.finish();
        let next = turns.place(SCREEN, HOME, t(10), LAYOUT).unwrap();
        assert_eq!(turns.return_point(viewer, USERS), None);
        turns.released(viewer, Some(t(20)));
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
        assert_eq!(turn.restore(grant, true, USERS), Some(home));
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
        assert_eq!(turns.restore(grant, true, USERS), Some(HOME));
        assert_eq!(turns.saved_position(grant, USERS), Some(HOME));
        assert!(turns.start(Session::Input { loan: None }).is_none());
        turns.end(grant);
        assert!(turns.saved_position(grant, USERS).is_none());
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
        assert_eq!(turns.restore(grant, true, USERS), None);
        turns.finish();
        assert_eq!(turns.restore(grant, true, USERS), None);
        turns.attached();
        assert_eq!(turns.restore(grant, false, USERS), None);
        assert_eq!(turns.restore(grant, true, USERS), Some(HOME));
        turns.drained(7);
        turns.end(grant);
        assert!(turns.guards(HOME));
    }
}
