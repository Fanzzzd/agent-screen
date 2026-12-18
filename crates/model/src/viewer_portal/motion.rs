use super::{
    ABSOLUTE_TOLERANCE, ActivePortal, MotionMode, POST_WARP_ABS_GAP_SQ, Point, Rect, close_pt,
    dist_sq, project_to_screen,
};

impl ActivePortal {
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

    pub(super) fn advance_on_agent(&mut self, raw: Point, delta: Point, users: &[Rect]) -> Point {
        self.seen_on_agent = true;
        match self.motion_mode {
            MotionMode::Relative => self.offset(delta),
            MotionMode::Absolute => self.user_screen(users).map_or(self.virtual_pos, |screen| {
                project_to_screen(raw, self.geometry.display_bounds, screen)
            }),
            MotionMode::Unknown => self.classify_motion(raw, delta, users),
        }
    }

    fn classify_motion(&mut self, raw: Point, delta: Point, users: &[Rect]) -> Point {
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
            let pre_warp_abs = close_pt(expected_prev, self.virtual_pos, ABSOLUTE_TOLERANCE)
                && proj_dist_sq < delta_sq;
            if pre_warp_abs && dist_sq(raw, self.last_target) < proj_dist_sq {
                self.motion_mode = MotionMode::Relative;
                return self.offset((raw.0 - self.last_target.0, raw.1 - self.last_target.1));
            }
            let post_warp_abs = close_pt(expected_prev, self.last_target, ABSOLUTE_TOLERANCE)
                && dist_sq(
                    project_to_screen(self.last_target, bounds, screen),
                    self.virtual_pos,
                ) > POST_WARP_ABS_GAP_SQ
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
