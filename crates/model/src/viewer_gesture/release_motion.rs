use super::{
    Admission, PassedLeft, Point, Stamp, TapPoint, Token, ViewerGesture,
    placement::within_click_slop,
};
use crate::model::Rect;
use core::time::Duration;

/// Once the hand moves, the worker only has the cursor preparation budget.
pub(crate) const FOLLOW: Duration = Duration::from_millis(50);

pub(super) struct Trail {
    token: Token,
    up: Stamp,
    latest: Point,
}

impl Admission {
    pub(super) fn viewport(self) -> Rect {
        let [x, y, w, h] = self.picture.content;
        Rect::new(self.origin.0 + x, self.origin.1 + y, w, h)
    }
}

impl ViewerGesture {
    pub(super) fn follow_release(&mut self, now: Stamp, point: TapPoint) -> bool {
        let TapPoint::Raw(at) = point else {
            return false;
        };
        let (a, up, origin) = match (
            self.passed_left,
            self.tracking,
            self.last_left,
            self.sampled_at,
        ) {
            (Some(PassedLeft::Up(up, origin)), None, _, _) => {
                let Some(press) = self.press.as_ref() else {
                    return false;
                };
                if press.last.button != 0 || press.last.moved {
                    return false;
                }
                (press.admission, up, origin)
            }
            (None, Some(a), Some((token, origin)), Some(up))
                if a.token == token && self.captured[0].is_none() =>
            {
                (a, up, origin)
            }
            _ => return false,
        };
        let up = self.release_motion.as_ref().map_or(up, |trail| trail.up);
        if up.0.is_zero()
            || now.0.checked_sub(up.0).is_none_or(|age| age >= FOLLOW)
            || self.picture != Some(a.picture)
            || !self.current(a.token)
            || !a.viewport().contains(origin)
            || !a.viewport().contains(at)
        {
            return false;
        }
        self.release_motion = Some(Trail {
            token: a.token,
            up,
            latest: at,
        });
        true
    }

    pub(super) fn release_matches(
        &self,
        a: Admission,
        at: Point,
        cursor: Point,
        now: Stamp,
    ) -> bool {
        self.check_trail(a.token, now).is_ok()
            && within_click_slop(
                self.release_motion
                    .as_ref()
                    .map_or(at, |trail| trail.latest),
                cursor,
            )
    }

    pub(super) fn check_trail(&self, token: Token, now: Stamp) -> Result<(), &'static str> {
        if let Some(trail) = &self.release_motion
            && (trail.token != token
                || now
                    .0
                    .checked_sub(trail.up.0)
                    .is_none_or(|age| age >= FOLLOW))
        {
            return Err("hover_expired");
        }
        Ok(())
    }

    pub fn check_return_point(
        &self,
        token: Token,
        drawn: Point,
        point: Point,
    ) -> Result<(), &'static str> {
        let a = self.tracking.ok_or("tracking_interrupted")?;
        if a.token != token || !a.viewport().contains(drawn) || !a.viewport().contains(point) {
            return Err("outside_viewer");
        }
        match &self.release_motion {
            Some(trail) if trail.token == token && trail.latest == point => Ok(()),
            None if drawn == point => Ok(()),
            _ => Err("cursor_moved"),
        }
    }
}
