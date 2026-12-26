use super::{
    ABSOLUTE_TOLERANCE, ActivePortal, MotionMode, POST_WARP_ABS_GAP_SQ, Point, Rect, close_pt,
    dist_sq, history::whole_point, project_to_screen,
};

impl ActivePortal {
    pub(super) fn user_screen(&mut self, users: &[Rect]) -> Option<Rect> {
        let screen = users
            .iter()
            .find(|r| r.contains(self.virtual_pos))
            .or_else(|| {
                users
                    .iter()
                    .find(|r| r.contains(self.geometry.active_entry().mid()))
            })
            .copied()
            .or(self.origin_screen);
        if screen.is_some() {
            self.origin_screen = screen;
        }
        screen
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

    pub(super) fn advance(
        &mut self,
        input: super::PortalInput,
        users: &[Rect],
        on_agent: bool,
    ) -> Point {
        let raw = input.raw;
        let moving = input.kind.moves_pointer();
        let warp = self.history.entry_target().unwrap_or(self.last_target);
        let delta = self.history.travel(
            input,
            self.motion_mode,
            self.last_target,
            self.window_drag.is_some(),
            on_agent,
        );
        if !moving {
            return self.virtual_pos;
        }
        if !on_agent {
            return raw;
        }
        match self.motion_mode {
            MotionMode::Absolute => self.user_screen(users).map_or(self.virtual_pos, |screen| {
                project_to_screen(raw, self.geometry.display_bounds, screen)
            }),
            MotionMode::Unknown => self.classify_motion(raw, delta, users, warp),
            MotionMode::Relative => self.offset(delta),
        }
    }

    fn classify_motion(&mut self, raw: Point, delta: Point, users: &[Rect], warp: Point) -> Point {
        let moving = delta != (0., 0.);
        if moving {
            self.motion_mode = MotionMode::Relative;
        }
        let Some(screen) = self.user_screen(users) else {
            return self.offset(delta);
        };
        let bounds = self.geometry.display_bounds;
        let projected = project_to_screen(raw, bounds, screen);
        let projected_sq = dist_sq(projected, self.virtual_pos);
        if !moving {
            let jump = dist_sq(raw, self.last_target);
            if jump > 1. && projected_sq < jump {
                self.motion_mode = MotionMode::Absolute;
                return projected;
            }
            return self.virtual_pos;
        }
        if projected_sq >= dist_sq(delta, (0., 0.)) {
            return self.offset(delta);
        }

        // Quartz can start the first delta at a previous visit's last click.
        // At screen edges the raw location can be clipped.
        let from = (raw.0 - delta.0, raw.1 - delta.1);
        let from_warp = close_pt(from, warp, ABSOLUTE_TOLERANCE);
        let from_user =
            screen.contains(from) || close_pt(from, self.virtual_pos, ABSOLUTE_TOLERANCE);
        let stale = !from_warp
            && bounds.contains(from)
            && bounds.inset(1., 1.).contains(raw)
            && !close_pt(raw, warp, 1.);
        if (from_user || stale) && dist_sq(raw, warp) < projected_sq {
            // Integer Quartz events use a truncated warp origin.
            let warp = if whole_point(raw) {
                self.history.integer_entry(raw);
                (warp.0.trunc(), warp.1.trunc())
            } else {
                warp
            };
            return self.offset((raw.0 - warp.0, raw.1 - warp.1));
        }
        if from_user
            || (from_warp
                && dist_sq(project_to_screen(warp, bounds, screen), self.virtual_pos)
                    > POST_WARP_ABS_GAP_SQ)
        {
            self.motion_mode = MotionMode::Absolute;
            return projected;
        }
        self.offset(delta)
    }
}
