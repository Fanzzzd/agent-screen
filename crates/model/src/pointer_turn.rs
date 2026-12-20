//! One real pointer. A grant may contain an armed hold, a detached mouse
//! and one session operation. A Keyboard Borrow takes the session instead.
//! Run transitions and their pointer effects under the same adapter lock.
use crate::model::{DisplayRole, Rect};
use alloc::vec::Vec;
use core::time::Duration;

/// Elapsed uptime, on the same clock as the tap and synthetic posts.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Stamp(pub Duration);

impl Stamp {
    /// Only one distinct interpretation may be inside the capture window.
    pub fn resolve(now: Self, nanos: Self, ticks: Self) -> Result<Self, &'static str> {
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
#[derive(Clone, Copy, Debug)]
pub enum PointerInput {
    Hover(Point),
    Motion(Point),
    Other,
}

impl PointerInput {
    fn delta(self) -> Point {
        match self {
            Self::Hover(d) | Self::Motion(d) => d,
            Self::Other => (0., 0.),
        }
    }
}

mod motion;
mod returning;
pub use motion::visible;
pub use returning::{PointerReturn, ReturnResult};

type Point = (f64, f64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grant(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Session {
    KeyboardBorrow,
    Input { loan: Option<i32> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PortalToken(u64);

#[derive(Clone, Copy)]
pub enum Pause {
    Lock = 1,
    Sleep = 2,
    SwitchedOut = 4,
}

/// The generation remains available while the guard rebuilds its screen list.
#[derive(Clone, Copy)]
pub struct PointerLayout<'a> {
    pub generation: u64,
    pub users: &'a [Rect],
}

struct PortalLease {
    absolute: bool,
    clipped_motion: Option<Point>,
    began: Stamp,
    display: Rect,
    display_generation: u64,
    origin: Point,
    delta: Point,
    event_layout: Vec<Rect>,
    serial: PortalToken,
}

impl PortalLease {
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
    viewer: Option<PortalLease>,
    returned: Option<(PortalLease, Stamp)>,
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
            || self.mouse != Mouse::Attached
    }

    fn available(&self) -> bool {
        !self.is_busy()
    }

    /// Allow reserves the snapshot while the user still controls the mouse.
    /// Keep protecting hidden displays until the grant actually arms.
    pub fn guards(&self) -> bool {
        !self.armed()
            && self.session.is_none()
            && self.hold.is_none()
            && self.mouse == Mouse::Attached
            && self.viewer.is_none()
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

    pub fn can_warp(
        &self,
        serial: PortalToken,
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

    /// Revalidate on every return, including retries after a display change.
    pub fn return_point(&self, serial: PortalToken, users: &[Rect]) -> Option<Point> {
        self.viewer
            .as_ref()
            .filter(|p| p.serial == serial)?
            .point(users)
    }

    pub fn has_returned(&self) -> bool {
        self.returned.is_some()
    }

    pub fn released(&mut self, serial: PortalToken, ended: Option<Stamp>) {
        if self.portal_serial() != Some(serial) {
            return;
        }
        // A refused initial warp frees the turn without overwriting
        // the previous successful return's coordinates.
        if let Some(completed) = self.viewer.take().zip(ended) {
            self.returned = Some(completed);
        }
    }

    /// A queued HID event may still carry the hidden display's point
    /// after return. Remap it without moving back to the hidden display.
    pub fn pointer_input(
        &mut self,
        input: PointerInput,
        timestamp: Stamp,
        at: Point,
        layout: PointerLayout<'_>,
    ) -> Option<Point> {
        let users = layout.users;
        let follows_exit = matches!(input, PointerInput::Hover(_))
            && self.recent_portal(timestamp, layout).is_some();
        let queued = self
            .returned
            .as_mut()
            .filter(|(p, end)| follows_exit || (p.began..=*end).contains(&timestamp));
        let (p, _) = queued?;
        let delta = input.delta();
        if !(p.owns(at, layout) || p.continues_across_edge(at, delta, layout)) {
            if follows_exit && users.iter().any(|r| r.contains(at)) {
                self.returned = None;
            }
            return None;
        }
        p.accumulate(at, delta);
        p.event_point(users)
    }
    /// A grant must first return any portal under the same turn.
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
        Stamp(Duration::from_nanos(ns))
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
    fn each_session_pause_must_end_before_portal() {
        let mut turn = PointerTurn::default();
        for why in [Pause::Sleep, Pause::SwitchedOut, Pause::Lock] {
            turn.pause(why, true);
            assert!(turn.enter_portal(SCREEN, HOME, t(10), LAYOUT).is_none());
        }
        for why in [Pause::Lock, Pause::Sleep, Pause::SwitchedOut] {
            assert!(turn.enter_portal(SCREEN, HOME, t(10), LAYOUT).is_none());
            turn.pause(why, false);
        }
        assert!(turn.enter_portal(SCREEN, HOME, t(10), LAYOUT).is_some());
    }

    #[test]
    fn grant_preempts_only_after_return_and_stale_releases_cannot_warp() {
        let mut turns = PointerTurn::default();
        let viewer = turns.enter_portal(SCREEN, HOME, t(10), LAYOUT).unwrap();
        assert!(!turns.guards());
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
        assert!(turns.guards());
        assert!(turns.save(HOME).is_none());
        assert!(turns.enter_portal(SCREEN, HOME, t(10), LAYOUT).is_none());
        assert!(turns.start(Session::KeyboardBorrow).is_none());
        turns.arm(grant);
        assert!(!turns.guards());
        turns.end(grant);
        assert!(turns.guards());
    }

    #[test]
    fn borrow_returns_a_portal_before_taking_the_session() {
        let mut turns = PointerTurn::default();
        let viewer = turns.enter_portal(SCREEN, HOME, t(10), LAYOUT).unwrap();
        assert!(turns.start(Session::KeyboardBorrow).is_none());
        turns.update_portal_return(viewer, (4., 1.));
        assert_eq!(turns.return_point(viewer, USERS), Some((4., 1.)));
        turns.released(viewer, Some(t(20)));
        turns.start(Session::KeyboardBorrow).unwrap();
        assert!(turns.enter_portal(SCREEN, HOME, t(10), LAYOUT).is_none());
        turns.finish();
        let next = turns.enter_portal(SCREEN, HOME, t(10), LAYOUT).unwrap();
        assert_eq!(turns.return_point(viewer, USERS), None);
        turns.released(viewer, Some(t(20)));
        assert_eq!(turns.portal_serial(), Some(next));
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
        assert!(!turns.guards());
        assert!(turns.save(HOME).is_none());
        turns.attached();
        assert!(turns.guards());
    }

    #[test]
    fn borrow_excludes_grants_through_drain() {
        let mut turns = PointerTurn::default();
        assert!(turns.start(Session::KeyboardBorrow).is_some());
        assert!(!turns.guards());
        assert!(turns.hold(1, true));
        turns.finish();
        turns.drained(2);
        assert!(turns.save(HOME).is_none());
        turns.drained(1);
        assert!(turns.guards());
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
        assert!(turns.guards());
    }
}
