//! One real pointer. A grant may contain an armed hold, a detached mouse
//! and one session operation. A Keyboard Borrow takes the session instead.
//! Run transitions and their pointer effects under the same adapter lock.
use crate::model::Rect;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, Ordering};

type Point = (f64, f64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grant(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Session {
    KeyboardBorrow,
    Input { loan: Option<i32> },
}

/// Retained by the Viewer. A displaced holder must abandon its pending work.
#[derive(Debug)]
pub struct ReleasePointer {
    lost: Arc<AtomicBool>,
}

impl ReleasePointer {
    pub fn preempted(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }
}

pub struct Started {
    pub return_to: Option<Point>,
}

struct Placement {
    display: Rect,
    home: Point,
    notice: Arc<AtomicBool>,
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
        self.grant.is_none()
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

    pub fn place(&mut self, display: Rect, home: Point) -> Option<ReleasePointer> {
        if self.viewer.is_some() || !self.available() {
            return None;
        }
        let lost = Arc::new(AtomicBool::new(false));
        self.viewer = Some(Placement {
            display,
            home,
            notice: lost.clone(),
        });
        Some(ReleasePointer { lost })
    }

    pub fn release(&mut self, holder: &ReleasePointer) -> Option<Point> {
        if !Arc::ptr_eq(&self.viewer.as_ref()?.notice, &holder.lost) {
            return None;
        }
        self.viewer.take().map(|p| p.home)
    }

    /// Return the user's pointer before sampling it for another holder.
    fn preempt(&mut self) -> Option<Point> {
        let p = self.viewer.take()?;
        p.notice.store(true, Ordering::Release);
        Some(p.home)
    }

    /// A placement's home wins over the sampled cursor on an Agent Display.
    pub fn save(&mut self, sampled: Point) -> Option<(Grant, Option<Point>)> {
        if !self.available() {
            return None;
        }
        let home = self.preempt();
        self.generation = self.generation.wrapping_add(1);
        let id = Grant(self.generation);
        self.grant = Some((id, home.unwrap_or(sampled)));
        Some((id, home))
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

    pub fn start(&mut self, session: Session) -> Option<Started> {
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
        Some(Started {
            return_to: self.preempt(),
        })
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
    const HOME: Point = (1., 2.);
    const SCREEN: Rect = Rect {
        x: 10.,
        y: 10.,
        width: 100.,
        height: 100.,
    };

    #[test]
    fn grant_preempts_only_after_return_and_stale_releases_cannot_warp() {
        let mut turns = PointerTurn::default();
        let viewer = turns.place(SCREEN, HOME).unwrap();
        assert!(!turns.guards((11., 11.)));
        assert!(turns.guards((111., 11.)));
        let (grant, home) = turns.save((11., 11.)).unwrap();
        assert_eq!(home, Some(HOME));
        assert!(viewer.preempted());
        assert_eq!(turns.release(&viewer), None);
        assert_eq!(turns.restore(grant, false), Some(HOME));
        turns.end(grant);
        let (next, _) = turns.save((3., 4.)).unwrap();
        turns.end(grant);
        assert_eq!(turns.restore(grant, true), None);
        assert_eq!(turns.restore(next, true), Some((3., 4.)));
    }

    #[test]
    fn reservation_blocks_competitors_but_guards_until_arming() {
        let mut turns = PointerTurn::default();
        let (grant, _) = turns.save(HOME).unwrap();
        assert!(turns.guards((11., 11.)));
        assert!(turns.save(HOME).is_none());
        assert!(turns.place(SCREEN, HOME).is_none());
        assert!(turns.start(Session::KeyboardBorrow).is_none());
        turns.arm(grant);
        assert!(!turns.guards((11., 11.)));
        turns.end(grant);
        assert!(turns.guards((11., 11.)));
    }

    #[test]
    fn borrow_returns_a_placement_before_taking_the_session() {
        let mut turns = PointerTurn::default();
        let viewer = turns.place(SCREEN, HOME).unwrap();
        let borrow = turns.start(Session::KeyboardBorrow).unwrap();
        assert_eq!(borrow.return_to, Some(HOME));
        assert!(viewer.preempted());
        assert_eq!(turns.release(&viewer), None);
        assert!(turns.place(SCREEN, HOME).is_none());
        turns.finish();
        assert!(turns.place(SCREEN, HOME).is_some());
    }

    #[test]
    fn refused_detach_posts_no_input_and_leaves_the_pointer_attached() {
        let mut turn = PointerTurn::default();
        let home = (5., 6.);
        let (grant, _) = turn.save(home).unwrap();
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
        let (grant, _) = turns.save(HOME).unwrap();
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
        let (grant, _) = turns.save(HOME).unwrap();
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
