//! Viewer geometry for phones: mapping Viewer points to phone pixels, the
//! pointer state machine, gesture classification, and frame padding.

#[cfg(not(test))]
use crate::prelude::*;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollDirection {
    Up,
    Down,
    Left,
    Right,
}

impl ScrollDirection {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }
}

/// Map a window-local point `(x, y)` inside `content_rect` (`[x, y, w, h]`) to
/// phone screenshot pixels `(px, py)`. Returns `None` if outside the phone image.
pub fn map_viewer_point(
    point: (f64, f64),
    content_rect: [f64; 4],
    screen_size: (u32, u32),
) -> Option<(f64, f64)> {
    let [rx, ry, rw, rh] = content_rect;
    if rw <= 0.0 || rh <= 0.0 || screen_size.0 == 0 || screen_size.1 == 0 {
        return None;
    }
    let (px, py) = point;
    if px < rx || px > rx + rw || py < ry || py > ry + rh {
        return None;
    }
    let u = ((px - rx) / rw).clamp(0.0, 1.0);
    let v = ((py - ry) / rh).clamp(0.0, 1.0);
    Some((
        (u * f64::from(screen_size.0.saturating_sub(1))).round(),
        (v * f64::from(screen_size.1.saturating_sub(1))).round(),
    ))
}

/// What the Viewer should send to a phone with direct input. `T` names the
/// phone, so a lift always goes to the phone that got the matching down.
#[derive(Clone, Debug, PartialEq)]
pub enum PointerAction<T> {
    Down {
        target: T,
        point: (f64, f64),
        click_count: i64,
    },
    Drag {
        target: T,
        point: (f64, f64),
    },
    Up {
        target: T,
        point: (f64, f64),
        click_count: i64,
    },
}

/// The user's left button on a direct phone in the Viewer. It makes sure a
/// touch that went down is lifted exactly once, wherever the button comes up:
/// inside the picture, outside it, outside the window, or never seen at all.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewerPointer<T> {
    active: Option<(T, (f64, f64), i64)>,
}

impl<T> Default for ViewerPointer<T> {
    fn default() -> Self {
        Self { active: None }
    }
}

impl<T: Clone> ViewerPointer<T> {
    pub fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// The phone holding a touch, if any.
    pub fn target(&self) -> Option<&T> {
        self.active.as_ref().map(|(t, _, _)| t)
    }

    /// Button went down on `target`. A touch still held from before is lifted first.
    pub fn down(
        &mut self,
        target: T,
        point: (f64, f64),
        click_count: i64,
    ) -> Vec<PointerAction<T>> {
        let mut out: Vec<_> = self.cancel().into_iter().collect();
        self.active = Some((target.clone(), point, click_count));
        out.push(PointerAction::Down {
            target,
            point,
            click_count,
        });
        out
    }

    /// Pointer moved. `dragging` is whether the button is still held. A move
    /// without the button means the release was missed: lift now.
    pub fn move_to(
        &mut self,
        dragging: bool,
        point: Option<(f64, f64)>,
    ) -> Option<PointerAction<T>> {
        let (target, last, click_count) = self.active.as_mut()?;
        if dragging {
            let point = point?;
            *last = point;
            return Some(PointerAction::Drag {
                target: target.clone(),
                point,
            });
        }
        let click_count = *click_count;
        self.up(point, click_count)
    }

    /// Button came up (inside or outside the picture). `None` for a point
    /// lifts where the finger last was. No-op when nothing is held.
    pub fn up(&mut self, point: Option<(f64, f64)>, click_count: i64) -> Option<PointerAction<T>> {
        let (target, last, _) = self.active.take()?;
        Some(PointerAction::Up {
            target,
            point: point.unwrap_or(last),
            click_count,
        })
    }

    /// The phone went away (switch, unavailable, Viewer closed): lift where it was.
    pub fn cancel(&mut self) -> Option<PointerAction<T>> {
        let (target, last, click_count) = self.active.take()?;
        Some(PointerAction::Up {
            target,
            point: last,
            click_count,
        })
    }
}

/// Touch gesture synthesized from a user mouse press + drag + release in the Viewer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ViewerGesture {
    Tap {
        x: f64,
        y: f64,
    },
    LongPress {
        x: f64,
        y: f64,
        duration_ms: u64,
    },
    Swipe {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
        duration_ms: u64,
    },
}

/// Classify a Viewer pointer press..release in phone screenshot pixels.
pub fn classify_gesture(
    start: (f64, f64),
    end: (f64, f64),
    elapsed_ms: u64,
    screen_size: (u32, u32),
) -> ViewerGesture {
    let dx = end.0 - start.0;
    let dy = end.1 - start.1;
    let dist = (dx * dx + dy * dy).sqrt();
    let min_dim = f64::from(screen_size.0.min(screen_size.1).max(320));
    let threshold = (min_dim * 0.025).clamp(12.0, 36.0);
    if dist < threshold {
        if elapsed_ms >= 450 {
            ViewerGesture::LongPress {
                x: start.0,
                y: start.1,
                duration_ms: elapsed_ms.clamp(450, 3000),
            }
        } else {
            ViewerGesture::Tap {
                x: start.0,
                y: start.1,
            }
        }
    } else {
        ViewerGesture::Swipe {
            x1: start.0,
            y1: start.1,
            x2: end.0,
            y2: end.1,
            duration_ms: elapsed_ms.clamp(80, 2000),
        }
    }
}

/// Clamp a Viewer drag swipe duration for physical/remote iOS WDA so releasing
/// a mouse drag executes snappily after pointer release.
pub fn viewer_wda_swipe_duration_ms(held_ms: u32) -> u32 {
    held_ms.clamp(60, 150)
}

/// Compute the `WebDriverAgent` pixel-to-point scale factor (`px / pt`).
///
/// Prefers WDA's explicit `/wda/screen` `scale` when valid (`1.0..=4.0`).
/// Otherwise derives an orientation-invariant ratio from the long edges of the
/// screenshot and `/window/size` so landscape screenshots paired with portrait
/// `/window/size` reports (mobile-mcp #554) or Dynamic Island height deltas
/// (midscene #2683) do not corrupt touch coordinates.
pub fn wda_point_scale(
    pixel_size: (u32, u32),
    logical_size: Option<(f64, f64)>,
    reported_scale: Option<f64>,
) -> f64 {
    if let Some(scale) = reported_scale
        && scale.is_finite()
        && (1.0..=4.0).contains(&scale)
    {
        return scale;
    }
    if let Some((lw, lh)) = logical_size
        && lw.is_finite()
        && lh.is_finite()
        && lw > 0.0
        && lh > 0.0
        && pixel_size.0 > 0
        && pixel_size.1 > 0
    {
        let long_px = f64::from(pixel_size.0.max(pixel_size.1));
        let long_pt = lw.max(lh);
        let raw = (long_px / long_pt).clamp(1.0, 4.0);
        let rounded = raw.round();
        if (raw - rounded).abs() <= 0.05 && (1.0..=4.0).contains(&rounded) {
            return rounded;
        }
        return raw;
    }
    3.0
}

/// [`PhoneInfo::logical_size`] of a phone that has not reported its size
/// yet: an iPhone 15 Pro's portrait screen.
pub const UNKNOWN_SCREEN: (f64, f64) = (1179., 2556.);

/// The part of a decoded `frame` that shows the phone's screen, anchored
/// at the frame's top-left corner.
///
/// An iPhone's `CoreDevice` stream codes whole blocks and says nothing of
/// the padding: a 1290 x 2796 screen arrives as 1296 x 2816 with black
/// columns at the right and rows at the bottom. When the frame is at most
/// [`MAX_FRAME_PADDING`] larger than `screen` (in the frame's orientation)
/// on each side, the screen's size is the visible part. Any other frame,
/// such as a stream scaled down, shows as a whole.
pub fn visible_frame(frame: (u32, u32), screen: (u32, u32)) -> (u32, u32) {
    let (fw, fh) = frame;
    let (mut sw, mut sh) = screen;
    if (sw > sh) != (fw > fh) {
        core::mem::swap(&mut sw, &mut sh);
    }
    let pad = |f: u32, s: u32| s > 0 && s <= f && f - s < MAX_FRAME_PADDING;
    if pad(fw, sw) && pad(fh, sh) {
        (sw, sh)
    } else {
        frame
    }
}

/// The most padding [`visible_frame`] cuts from either side: an encoder
/// rounds up to its 64-pixel coding block at most.
pub const MAX_FRAME_PADDING: u32 = 64;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_frame_cuts_an_iphones_block_padding() {
        // Measured on an iPhone 15 Pro Max over CoreDevice.
        assert_eq!(visible_frame((1296, 2816), (1290, 2796)), (1290, 2796));
        // Rotated: the frame turns, the lockdown size does not.
        assert_eq!(visible_frame((2816, 1296), (1290, 2796)), (2796, 1290));
        // Exact streams and scaled-down streams show whole.
        assert_eq!(visible_frame((1080, 2400), (1080, 2400)), (1080, 2400));
        assert_eq!(visible_frame((720, 1600), (1080, 2400)), (720, 1600));
        // Too far off to be padding, or no size known.
        assert_eq!(visible_frame((1296, 2900), (1290, 2796)), (1296, 2900));
        assert_eq!(visible_frame((1296, 2816), (0, 0)), (1296, 2816));
    }

    fn up_at(t: &'static str, p: (f64, f64), c: i64) -> PointerAction<&'static str> {
        PointerAction::Up {
            target: t,
            point: p,
            click_count: c,
        }
    }

    #[test]
    fn pointer_down_move_up_inside() {
        let mut p = ViewerPointer::default();
        assert_eq!(
            p.down("a", (1.0, 2.0), 1),
            vec![PointerAction::Down {
                target: "a",
                point: (1.0, 2.0),
                click_count: 1
            }]
        );
        assert_eq!(
            p.move_to(true, Some((3.0, 4.0))),
            Some(PointerAction::Drag {
                target: "a",
                point: (3.0, 4.0)
            })
        );
        assert_eq!(p.up(Some((5.0, 6.0)), 1), Some(up_at("a", (5.0, 6.0), 1)));
        assert!(!p.is_active());
    }

    #[test]
    fn pointer_up_out_uses_clamped_point_or_last() {
        let mut p = ViewerPointer::default();
        p.down("a", (1.0, 1.0), 1);
        p.move_to(true, Some((9.0, 9.0)));
        assert_eq!(
            p.up(Some((10.0, 10.0)), 1),
            Some(up_at("a", (10.0, 10.0), 1))
        );
        p.down("a", (1.0, 1.0), 2);
        p.move_to(true, Some((9.0, 8.0)));
        assert_eq!(p.up(None, 2), Some(up_at("a", (9.0, 8.0), 2)));
    }

    #[test]
    fn missed_release_is_caught_by_move_once() {
        let mut p = ViewerPointer::default();
        p.down("a", (1.0, 1.0), 1);
        p.move_to(true, Some((2.0, 2.0)));
        assert_eq!(p.move_to(false, None), Some(up_at("a", (2.0, 2.0), 1)));
        assert_eq!(p.move_to(false, Some((3.0, 3.0))), None);
        assert_eq!(p.up(None, 1), None);
    }

    #[test]
    fn move_without_button_lifts_at_given_point() {
        let mut p = ViewerPointer::default();
        p.down("a", (1.0, 1.0), 1);
        assert_eq!(
            p.move_to(false, Some((7.0, 7.0))),
            Some(up_at("a", (7.0, 7.0), 1))
        );
    }

    #[test]
    fn no_duplicate_up_after_up_out() {
        let mut p = ViewerPointer::default();
        p.down("a", (1.0, 1.0), 1);
        assert!(p.up(Some((2.0, 2.0)), 1).is_some());
        assert_eq!(p.move_to(false, Some((3.0, 3.0))), None);
        assert_eq!(p.cancel(), None);
    }

    #[test]
    fn idle_pointer_ignores_everything() {
        let mut p: ViewerPointer<&str> = ViewerPointer::default();
        assert_eq!(p.move_to(true, Some((1.0, 1.0))), None);
        assert_eq!(p.up(Some((1.0, 1.0)), 1), None);
        assert_eq!(p.cancel(), None);
    }

    #[test]
    fn cancel_lifts_on_the_original_phone() {
        let mut p = ViewerPointer::default();
        p.down("a", (1.0, 1.0), 1);
        p.move_to(true, Some((4.0, 5.0)));
        assert_eq!(p.target(), Some(&"a"));
        assert_eq!(p.cancel(), Some(up_at("a", (4.0, 5.0), 1)));
        assert_eq!(p.target(), None);
    }

    #[test]
    fn down_while_held_lifts_the_old_touch_first() {
        let mut p = ViewerPointer::default();
        p.down("a", (1.0, 1.0), 1);
        let out = p.down("b", (2.0, 2.0), 1);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], up_at("a", (1.0, 1.0), 1));
        assert_eq!(p.target(), Some(&"b"));
    }

    #[test]
    fn viewer_wda_swipe_duration_clamps_to_responsive_bounds() {
        assert_eq!(viewer_wda_swipe_duration_ms(0), 60);
        assert_eq!(viewer_wda_swipe_duration_ms(45), 60);
        assert_eq!(viewer_wda_swipe_duration_ms(60), 60);
        assert_eq!(viewer_wda_swipe_duration_ms(110), 110);
        assert_eq!(viewer_wda_swipe_duration_ms(150), 150);
        assert_eq!(viewer_wda_swipe_duration_ms(1450), 150);
    }

    #[test]
    fn coordinate_mapping_and_gestures_work_for_portrait_phones() {
        // Content rect inside Viewer: x=100, y=50, w=300, h=600
        let rect = [100.0, 50.0, 300.0, 600.0];
        let size = (1080, 2160);
        assert_eq!(map_viewer_point((50.0, 100.0), rect, size), None);
        let mid = map_viewer_point((250.0, 350.0), rect, size).unwrap();
        assert!((mid.0 - 540.0).abs() <= 1.0);
        assert!((mid.1 - 1080.0).abs() <= 1.0);

        assert_eq!(
            classify_gesture((500.0, 500.0), (504.0, 503.0), 120, size),
            ViewerGesture::Tap { x: 500.0, y: 500.0 }
        );
        assert_eq!(
            classify_gesture((500.0, 500.0), (502.0, 501.0), 700, size),
            ViewerGesture::LongPress {
                x: 500.0,
                y: 500.0,
                duration_ms: 700
            }
        );
        assert_eq!(
            classify_gesture((500.0, 1500.0), (500.0, 400.0), 260, size),
            ViewerGesture::Swipe {
                x1: 500.0,
                y1: 1500.0,
                x2: 500.0,
                y2: 400.0,
                duration_ms: 260
            }
        );
    }

    #[test]
    #[expect(clippy::float_cmp, reason = "the scales are exact small ratios")]
    fn wda_point_scale_is_orientation_invariant_and_handles_dynamic_island() {
        // Standard portrait iPhone Pro (3x).
        assert_eq!(
            wda_point_scale((1179, 2556), Some((393.0, 852.0)), None),
            3.0
        );
        // Regression (mobile-mcp #554): landscape screenshot paired with portrait /window/size.
        assert_eq!(
            wda_point_scale((2556, 1179), Some((393.0, 852.0)), None),
            3.0
        );
        // Regression (midscene #2683): Dynamic Island / status bar height delta in logical rect.
        assert_eq!(
            wda_point_scale((1179, 2556), Some((393.0, 846.0)), None),
            3.0
        );
        // Explicit /wda/screen scale takes precedence (e.g. 2x iPad).
        assert_eq!(
            wda_point_scale((2048, 2732), Some((393.0, 852.0)), Some(2.0)),
            2.0
        );
        // Out-of-range reported scale falls back to geometry, then default 3.0.
        assert_eq!(
            wda_point_scale((1640, 2360), Some((820.0, 1180.0)), Some(0.0)),
            2.0
        );
        assert_eq!(wda_point_scale((0, 0), None, None), 3.0);
    }
}
