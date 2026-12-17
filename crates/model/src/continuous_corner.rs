//! The live surface mask and GPUI's Metal shader use the same superellipse.
//! A power above two gives zero curvature where it meets the straight edge.
//! A reach of 1.2 radii at power 2.5 fits `SwiftUI`'s continuous corner.

/// One symmetric corner, measured inwards from the rectangle's vertex.
#[derive(Clone, Copy, Debug)]
pub struct ContinuousCorner {
    reach: f32,
    power: f32,
}

impl ContinuousCorner {
    /// Keep each corner within its quadrant. As space runs out, ease back
    /// to a circle so dots stay round and capsules keep semicircular ends.
    pub fn fit(radius: f32, short_side: f32) -> Option<Self> {
        let half = short_side * 0.5;
        let radius = radius.min(half);
        if radius <= 0.0 {
            return None;
        }
        let reach = (1.2 * radius).min(half);
        Some(Self {
            reach,
            power: 2.0 + 2.5 * (reach / radius - 1.0),
        })
    }

    /// Sample from one tangent to the other using the slope of a ray from
    /// the superellipse's center. Both endpoints lie exactly on the edges.
    pub fn point(self, t: f32) -> (f32, f32) {
        let x = t.clamp(0.0, 1.0);
        let y = 1.0 - x;
        let scale = self.reach / (x.powf(self.power) + y.powf(self.power)).powf(1.0 / self.power);
        (self.reach - x * scale, self.reach - y * scale)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_in_its_quadrant_while_a_viewer_opens() {
        assert!(ContinuousCorner::fit(20., 0.).is_none());
        assert!(ContinuousCorner::fit(0., 20.).is_none());
        for short in [0.1, 2., 39., 40., 42., 48., 200.] {
            let corner = ContinuousCorner::fit(20., short).unwrap();
            let (mut last_x, mut last_y) = (short / 2., 0.);
            for i in 0u8..=100 {
                let (x, y) = corner.point(f32::from(i) / 100.);
                assert!(x >= 0. && x <= last_x);
                assert!(y >= last_y && y <= short / 2.);
                (last_x, last_y) = (x, y);
            }
        }
    }

    #[test]
    fn a_capsule_ends_in_a_circle() {
        let corner = ContinuousCorner::fit(999., 30.).unwrap();
        for t in [0., 0.2, 0.5, 0.75, 1.] {
            let (x, y) = corner.point(t);
            assert!(((15. - x).hypot(15. - y) - 15.).abs() < 0.0001);
        }
    }

    #[test]
    fn follows_swiftui_continuous_at_the_shoulder_and_diagonal() {
        let corner = ContinuousCorner::fit(100., 400.).unwrap();
        // Samples from SwiftUI Path(roundedRect:cornerRadius:style: .continuous).
        for (x, y) in [(100.3856, 0.9364), (63.1494, 7.4911), (29.1507, 29.1507)] {
            let t = (corner.reach - x) / (2. * corner.reach - x - y);
            let (u, v) = corner.point(t);
            assert!((u - x).hypot(v - y) < 0.6, "{u}, {v}");
        }
    }
}
