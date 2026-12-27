//! Placement and resizing of the Viewer card, excluding its shadow.

use crate::model::Rect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeEdge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Clone, Copy)]
pub struct ResizeLimits {
    pub minimum: (f64, f64),
    pub aspect: f64,
}

impl ResizeEdge {
    /// Project the pointer delta onto the picture's diagonal, keeping
    /// the header, dock and existing letterbox margins fixed. Coordinates
    /// are screen points relative to the press, with y increasing up.
    pub fn drag(self, card: Rect, visible: Rect, limits: ResizeLimits, delta: (f64, f64)) -> Rect {
        use ResizeEdge::{Bottom, BottomLeft, BottomRight, Left, Right, Top, TopLeft, TopRight};
        let (x, y) = match self {
            TopLeft => (-1., 1.),
            TopRight => (1., 1.),
            BottomLeft => (-1., -1.),
            BottomRight => (1., -1.),
            Left => (-1., 0.),
            Right => (1., 0.),
            Top => (0., 1.),
            Bottom => (0., -1.),
        };
        let ratio = limits.aspect;
        if !ratio.is_finite() || ratio <= 0. {
            return card;
        }
        let growth = if x == 0. {
            y * delta.1
        } else if y == 0. {
            x * delta.0 / ratio
        } else {
            (x * delta.0 * ratio + y * delta.1) / (ratio * ratio + 1.)
        };
        let room = |direction: f64, before: f64, after: f64| {
            if direction < 0. {
                before
            } else if direction > 0. {
                after
            } else {
                before + after
            }
        };
        let bounds = visible.union(&card);
        let max_w = room(x, card.x - bounds.x, bounds.max_x() - card.max_x())
            .floor()
            .max(0.);
        let max_h = room(y, card.y - bounds.y, bounds.max_y() - card.max_y())
            .floor()
            .max(0.);
        let min_w = (limits.minimum.0 - card.width).ceil().min(0.);
        let min_h = (limits.minimum.1 - card.height).ceil().min(0.);
        let dh = growth.clamp(min_h.max(min_w / ratio), max_h.min(max_w / ratio));
        let (dw, dh) = if ratio >= 1. {
            let dw = (dh * ratio).round();
            let height = |width: f64| (width / ratio).round();
            (
                dw,
                (height(card.width + dw) - height(card.width)).clamp(min_h, max_h),
            )
        } else {
            let dh = dh.round();
            let width = |height: f64| (height * ratio).round();
            (
                (width(card.height + dh) - width(card.height)).clamp(min_w, max_w),
                dh,
            )
        };
        Rect::new(
            card.x + ((x - 1.) * dw / 2.).round(),
            card.y + ((y - 1.) * dh / 2.).round(),
            card.width + dw,
            card.height + dh,
        )
        .kept_inside(&bounds)
    }
}

/// The visible part of the screen that holds the card's center. Each
/// screen is its whole frame, then its visible part.
pub fn visible_around(card: Rect, screens: &[(Rect, Rect)]) -> Option<Rect> {
    let center = (card.x + card.width / 2., card.y + card.height / 2.);
    screens
        .iter()
        .find(|(frame, _)| frame.contains(center))
        .map(|&(_, visible)| visible)
}

/// Where the card opens: around the center of its `last` place, on that
/// screen, or in the middle of `host` when it has none. The sidebar got
/// `grown` wider since then. `size` gives the card's size for the room on
/// the screen it opens on.
pub fn opening(
    last: Option<Rect>,
    grown: f64,
    screens: &[(Rect, Rect)],
    host: Rect,
    size: impl FnOnce((f64, f64)) -> (f64, f64),
) -> Rect {
    let last = last.and_then(|card| Some((card, visible_around(card, screens)?)));
    let visible = last.map_or(host, |(_, visible)| visible);
    let (width, height) = size((visible.width, visible.height));
    let width = width.min(visible.width);
    let (x, y) = last.map_or_else(
        || {
            (
                (host.x + (host.width - width) / 2.).round(),
                (host.y + (host.height - height) / 2.).round(),
            )
        },
        |(card, _)| {
            (
                card.x + (card.width + grown - width) / 2.,
                card.y + card.height - height,
            )
        },
    );
    Rect::new(x, y, width, height).kept_inside(&visible)
}

/// How wide `card` is once its sidebar got `grown` wider, or narrower when
/// negative, down to `min_width`.
pub fn width_with_sidebar_change(card: Rect, grown: f64, min_width: f64) -> f64 {
    (card.width + grown).max(min_width)
}

/// The card once the sidebar on its right got `grown` wider, or narrower
/// when negative, down to `min_width`. The left edge stays, so the picture
/// does too unless the screen has no room on the right.
pub fn with_sidebar_change(card: Rect, visible: Rect, grown: f64, min_width: f64) -> Rect {
    Rect {
        width: width_with_sidebar_change(card, grown, min_width),
        ..card
    }
    .kept_inside(&visible)
}

/// The card once the user folds the `sidebar`-wide sidebar away: the picture
/// grows into its room as far as the screen's height allows, and the card
/// gets no narrower than `limits`, the card's without a sidebar. The top right
/// corner stays, and with it the button the user pressed.
pub fn with_sidebar_folded(card: Rect, visible: Rect, sidebar: f64, limits: ResizeLimits) -> Rect {
    let room = (visible.height - card.height).max(0.);
    let taller = (sidebar / limits.aspect).min(room).floor();
    let width = (card.width - sidebar + taller * limits.aspect)
        .round()
        .max(limits.minimum.0);
    from_top_right(card, width, card.height + taller).kept_inside(&visible)
}

/// The card once the sidebar is back: the picture gives up its room, down to
/// `limits` (the card's without a sidebar), and the card widens for the rest.
pub fn with_sidebar_unfolded(
    card: Rect,
    visible: Rect,
    sidebar: f64,
    limits: ResizeLimits,
) -> Rect {
    let (min_width, min_height) = limits.minimum;
    let shorter = (sidebar / limits.aspect)
        .min((card.width - min_width) / limits.aspect)
        .min(card.height - min_height)
        .max(0.)
        .floor();
    let width = (card.width - shorter * limits.aspect + sidebar).round();
    from_top_right(card, width, card.height - shorter).kept_inside(&visible)
}

fn from_top_right(card: Rect, width: f64, height: f64) -> Rect {
    Rect::new(card.max_x() - width, card.max_y() - height, width, height)
}

/// The smallest correction to the card (without its shadow) that fits
/// it on one of the user's visible screens. Leave an on-screen card
/// alone, including one the user dragged to another screen.
pub fn after_screen_change(card: Rect, visible: impl Iterator<Item = Rect>) -> Option<Rect> {
    let distance = |r: &Rect| {
        let dx = r.x - card.x;
        let dy = r.y - card.y;
        let dw = r.width - card.width;
        let dh = r.height - card.height;
        dx * dx + dy * dy + dw * dw + dh * dh
    };
    visible
        .filter(|r| r.width > 0.0 && r.height > 0.0)
        .map(|area| card.kept_inside(&area))
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))
        .filter(|r| *r != card)
}

/// `card` scaled to fit inside `target`, centered on it.
fn fit_into(card: Rect, target: Rect) -> Rect {
    if card.width <= 0. || card.height <= 0. || target.width <= 0. || target.height <= 0. {
        return target;
    }
    let scale = (target.width / card.width).min(target.height / card.height);
    let (width, height) = (card.width * scale, card.height * scale);
    Rect::new(
        target.x + (target.width - width) / 2.,
        target.y + (target.height - height) / 2.,
        width,
        height,
    )
}

/// Where the Viewer's open or close morph starts or ends, in Cocoa screen
/// points (y increasing up). `screens` holds `(frame, visible)` pairs and
/// `margin` is `[top, left, bottom, right]` of the window's transparent shadow.
///
/// On the same screen as `anchor`, the card morphs to or from `anchor`. When
/// `anchor` lies on another screen, morphing across the display seam lets macOS
/// keep the panel pinned to `anchor`'s Space whenever the resting window's
/// shadow margin still overlaps that screen; morphing in place on `card`'s own
/// screen inside its shadow-safe interior orders the panel in on the target
/// display's Space from the first frame.
pub fn morph_frame(card: Rect, anchor: Rect, screens: &[(Rect, Rect)], margin: [f64; 4]) -> Rect {
    const IN_PLACE_SCALE: f64 = 0.82;
    let screen_of = |r: Rect| {
        screens
            .iter()
            .find(|(frame, _)| frame.contains(r.mid()))
            .map(|&(frame, _)| frame)
    };
    let Some(target) = screen_of(card) else {
        return fit_into(card, anchor);
    };
    if screen_of(anchor) == Some(target) {
        return fit_into(card, anchor);
    }
    let [top, left, bottom, right] = margin;
    let safe = Rect::new(
        target.x + left,
        target.y + bottom,
        (target.width - left - right).max(0.),
        (target.height - top - bottom).max(0.),
    );
    let container = if safe.width >= 1. && safe.height >= 1. {
        safe
    } else {
        target
    };
    let scale = IN_PLACE_SCALE
        .min(container.width / card.width.max(1.))
        .min(container.height / card.height.max(1.));
    let width = (card.width * scale).round().max(1.).min(container.width);
    let height = (card.height * scale).round().max(1.).min(container.height);
    let (mid_x, mid_y) = card.mid();
    Rect::new(
        (mid_x - width / 2.).round(),
        (mid_y - height / 2.).round(),
        width,
        height,
    )
    .kept_inside(&container)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: Rect = Rect::new(0.0, 54.0, 1280.0, 636.0);
    const CARD: Rect = Rect::new(854.0, 99.0, 794.0, 546.0);

    const LIMITS: ResizeLimits = ResizeLimits {
        minimum: (640., 360.),
        aspect: 1.6,
    };

    #[test]
    fn all_edges_scale_the_picture_with_fixed_chrome_on_a_second_screen() {
        use ResizeEdge::{Bottom, BottomLeft, BottomRight, Left, Right, Top, TopLeft, TopRight};
        let card = Rect::new(-1000., 100., 816., 560.);
        let area = MAIN.offset(-1280., 0.);
        for (edge, dx, dy, x, y) in [
            (Left, -32., 0., -1032., 90.),
            (Right, 32., 0., -1000., 90.),
            (Top, 0., 20., -1016., 100.),
            (Bottom, 0., -20., -1016., 80.),
            (TopLeft, -32., 20., -1032., 100.),
            (TopRight, 32., 20., -1000., 100.),
            (BottomLeft, -32., -20., -1032., 80.),
            (BottomRight, 32., -20., -1000., 80.),
        ] {
            assert_eq!(
                edge.drag(card, area, LIMITS, (dx, dy)),
                Rect::new(x, y, 848., 580.)
            );
        }
    }

    #[test]
    fn a_corner_projects_off_axis_motion_and_limits_both_dimensions_together() {
        let card = Rect::new(200., 100., 816., 560.);
        let drag = |delta| ResizeEdge::TopRight.drag(card, MAIN, LIMITS, delta);
        assert_eq!(drag((1000., 0.)), Rect::new(200., 100., 864., 590.));
        assert_eq!(drag((-2000., -2000.)), Rect::new(200., 100., 640., 450.));
        assert_eq!(drag((50., -80.)), card);
        let phone = ResizeLimits {
            minimum: (310., 500.),
            aspect: 0.5,
        };
        assert_eq!(
            ResizeEdge::Right.drag(Rect::new(100., 60., 320., 600.), MAIN, phone, (1000., 0.)),
            Rect::new(100., 54., 338., 636.)
        );
    }

    #[test]
    fn resizing_a_viewer_across_screens_preserves_its_position() {
        let across = Rect::new(-350., 100., 816., 560.);
        let top = |delta| ResizeEdge::Top.drag(across, MAIN, LIMITS, delta);
        assert_eq!(top((1., 0.)), across);
        assert_eq!(top((0., -1.)), Rect::new(-349., 100., 814., 559.));
        assert_eq!(top((0., 10.)), Rect::new(-350., 100., 832., 570.));

        let below = Rect::new(100., -100., 816., 560.);
        let right = |delta| ResizeEdge::Right.drag(below, MAIN, LIMITS, delta);
        assert_eq!(right((0., 1.)), below);
        assert_eq!(right((-16., 0.)), Rect::new(100., -95., 800., 550.));
    }

    #[test]
    fn a_fractional_point_of_room_cannot_move_the_opposite_edge() {
        let card = Rect::new(463.5, 100., 816., 560.);
        assert_eq!(ResizeEdge::Right.drag(card, MAIN, LIMITS, (12., 0.)), card);
        let phone = Rect::new(200., 89.5, 320., 600.);
        let limits = ResizeLimits {
            minimum: (310., 500.),
            aspect: 0.5,
        };
        assert_eq!(ResizeEdge::Top.drag(phone, MAIN, limits, (0., 12.)), phone);
    }

    #[test]
    fn single_point_drags_do_not_accumulate_aspect_error() {
        let start = Rect::new(100., 100., 816., 560.);
        let area = Rect::new(0., 0., 2000., 1600.);
        let mut card = start;
        for _ in 0..160 {
            card = ResizeEdge::Right.drag(card, area, LIMITS, (1., 0.));
        }
        assert_eq!(card.width, start.width + 160.);
        assert_eq!(card.height, start.height + 100.);
    }

    #[test]
    fn the_sidebar_comes_and_goes_right_of_a_picture_that_stays() {
        let card = Rect::new(100., 100., 816., 560.);
        let wide = Rect::new(100., 100., 1000., 560.);
        assert_eq!(
            with_sidebar_change(card, MAIN, 184., LIMITS.minimum.0),
            wide
        );
        assert_eq!(
            with_sidebar_change(wide, MAIN, -184., LIMITS.minimum.0),
            card
        );
        let at_right = card.offset(364., 0.);
        assert_eq!(
            with_sidebar_change(at_right, MAIN, 184., LIMITS.minimum.0),
            wide.offset(180., 0.)
        );
        let small = Rect::new(0., 0., 900., 700.);
        assert_eq!(
            with_sidebar_change(card, small, 184., LIMITS.minimum.0),
            Rect::new(0., 100., 900., 560.)
        );
    }

    #[test]
    fn folding_the_sidebar_grows_the_picture_from_the_top_right_corner() {
        let area = Rect::new(0., 0., 2000., 1200.);
        let card = Rect::new(500., 300., 1000., 560.);
        let folded = with_sidebar_folded(card, area, 184., LIMITS);
        assert_eq!(folded, Rect::new(500., 185., 1000., 675.));
        assert_eq!(
            (folded.max_x(), folded.max_y()),
            (card.max_x(), card.max_y())
        );
        assert_eq!(
            with_sidebar_unfolded(folded, area, 184., LIMITS),
            Rect::new(500., 300., 1000., 560.)
        );
        // No taller than the screen: the card narrows for the rest.
        let low = Rect::new(0., 0., 2000., 910.);
        assert_eq!(
            with_sidebar_folded(Rect::new(500., 0., 1000., 860.), low, 184., LIMITS),
            Rect::new(604., 0., 896., 910.)
        );
    }

    #[test]
    fn unfolding_the_sidebar_never_squeezes_the_picture_past_its_limits() {
        let area = Rect::new(0., 0., 2000., 1200.);
        let card = Rect::new(500., 300., LIMITS.minimum.0, 500.);
        assert_eq!(
            with_sidebar_unfolded(card, area, 184., LIMITS),
            Rect::new(316., 300., LIMITS.minimum.0 + 184., 500.)
        );
    }

    #[test]
    fn losing_the_sidebar_never_makes_the_card_narrower_than_its_minimum() {
        // A tall display on a small screen.
        let area = Rect::new(0., 0., 800., 600.);
        let card = Rect::new(0., 42., 800., 516.);
        let limits = ResizeLimits {
            minimum: (720., 360.),
            aspect: 0.4,
        };
        let folded = with_sidebar_folded(card, area, 184., limits);
        assert_eq!(folded, Rect::new(80., 0., 720., 600.));
        let gone = with_sidebar_change(card, area, -184., 720.);
        assert_eq!(gone, Rect::new(0., 42., 720., 516.));
        // The display in the picture closed: the Viewer opens on the other.
        let switched = opening(Some(card), -184., &[(area, area)], area, |_| {
            (width_with_sidebar_change(card, -184., 720.), card.height)
        });
        assert_eq!(switched, Rect::new(0., 42., 720., 516.));
        let narrow = Rect::new(0., 0., 700., 600.);
        assert_eq!(
            with_sidebar_folded(narrow, narrow, 184., limits).width,
            700.
        );
    }

    #[test]
    fn a_card_opens_with_the_room_of_the_screen_it_was_last_on() {
        let laptop = (
            Rect::new(0., 0., 1280., 800.),
            Rect::new(0., 0., 1280., 775.),
        );
        let external = (
            Rect::new(1280., 0., 2560., 1440.),
            Rect::new(1280., 0., 2560., 1415.),
        );
        let screens = [laptop, external];
        let last = Rect::new(1500., 200., 1600., 1000.);
        assert_eq!(
            opening(Some(last), 0., &screens, laptop.1, |_| (1600., 1000.)),
            last
        );
        assert_eq!(
            opening(Some(last), 0., &screens, laptop.1, |(w, h)| (
                w / 2.,
                h - 415.
            )),
            Rect::new(1660., 200., 1280., 1000.)
        );
        let beside = Rect::new(800., 100., 900., 600.);
        assert_eq!(
            opening(Some(beside), 184., &screens, laptop.1, |_| (1084., 600.)),
            Rect::new(196., 100., 1084., 600.)
        );
        let unplugged = opening(Some(last), 0., &screens[..1], laptop.1, |_| (1600., 700.));
        assert_eq!(unplugged, Rect::new(0., 38., 1280., 700.));
        assert_eq!(
            opening(None, 0., &screens, laptop.1, |_| (800., 575.)),
            Rect::new(240., 100., 800., 575.)
        );
    }

    #[test]
    fn adding_a_display_pushed_the_right_controls_off_screen() {
        let corrected = Rect::new(486.0, 99.0, 794.0, 546.0);
        assert_eq!(
            after_screen_change(CARD, [MAIN].into_iter()),
            Some(corrected)
        );
        assert_eq!(after_screen_change(corrected, [MAIN].into_iter()), None);
    }

    #[test]
    fn a_viewer_on_another_screen_stays_there() {
        let left = MAIN.offset(-1280.0, 0.0);
        let screens = [MAIN, left];
        let dragged = CARD.offset(-1740.0, 0.0);
        assert_eq!(after_screen_change(dragged, screens.into_iter()), None);
        let past_left = dragged.offset(-500.0, 0.0);
        assert_eq!(
            after_screen_change(past_left, screens.into_iter()),
            Some(Rect {
                x: left.x,
                ..dragged
            })
        );
    }

    #[test]
    fn a_missing_screen_waits_and_a_smaller_screen_fits_the_card() {
        assert_eq!(after_screen_change(CARD, core::iter::empty()), None);
        let small = Rect::new(0.0, 0.0, 700.0, 500.0);
        assert_eq!(after_screen_change(CARD, [small].into_iter()), Some(small));
    }

    #[test]
    fn cross_display_morph_starts_inside_target_screens_shadow_safe_area() {
        let laptop = (
            Rect::new(0., 0., 1512., 982.),
            Rect::new(0., 0., 1512., 949.),
        );
        let external = (
            Rect::new(1512., -458., 2560., 1440.),
            Rect::new(1512., -458., 2560., 1410.),
        );
        let screens = [laptop, external];
        let margin = [48., 60., 72., 60.];
        let icon_on_laptop = Rect::new(885., 950., 24., 24.);
        // Resting card 16 pt inside the external monitor so its 60 pt left shadow overhangs the laptop.
        let near_seam = Rect::new(1528., -12., 937., 636.);
        let start = morph_frame(near_seam, icon_on_laptop, &screens, margin);
        assert!(start.x - margin[1] >= external.0.x);
        assert!(start.max_x() + margin[3] <= external.0.max_x());
        assert!(start.y - margin[2] >= external.0.y);
        assert!(start.max_y() + margin[0] <= external.0.max_y());

        // Even flush against every seam, the outer window starts strictly inside the target display.
        let flush_left_bottom = Rect::new(1512., -458., 640., 450.);
        let start_flush = morph_frame(flush_left_bottom, icon_on_laptop, &screens, margin);
        assert!(start_flush.x - margin[1] >= external.0.x);
        assert!(start_flush.y - margin[2] >= external.0.y);

        // Same-screen anchor preserves the icon/tile morph.
        let on_laptop = Rect::new(300., 200., 800., 500.);
        let same = morph_frame(on_laptop, icon_on_laptop, &screens, margin);
        assert_eq!(same, Rect::new(885., 954.5, 24., 15.));

        // Vertically stacked display (above laptop): morph stays inside upper display's shadow-safe area.
        let upper = (
            Rect::new(0., 982., 1920., 1080.),
            Rect::new(0., 982., 1920., 1050.),
        );
        let stacked = [laptop, upper];
        let near_bottom_seam = Rect::new(200., 990., 900., 600.);
        let start_upper = morph_frame(near_bottom_seam, icon_on_laptop, &stacked, margin);
        assert!(start_upper.y - margin[2] >= upper.0.y);
        assert!(start_upper.max_y() + margin[0] <= upper.0.max_y());

        // Tiny screen smaller than the shadow margin falls back cleanly inside the screen bounds.
        let tiny = (
            Rect::new(2000., 0., 100., 100.),
            Rect::new(2000., 0., 100., 100.),
        );
        let on_tiny = Rect::new(2010., 10., 80., 80.);
        let start_tiny = morph_frame(on_tiny, icon_on_laptop, &[laptop, tiny], margin);
        assert!(start_tiny.x >= tiny.0.x && start_tiny.max_x() <= tiny.0.max_x());
        assert!(start_tiny.y >= tiny.0.y && start_tiny.max_y() <= tiny.0.max_y());

        // Anchor off every screen still morphs in place on the card's display.
        let off_screen_anchor = Rect::new(-5000., -5000., 24., 24.);
        let start_off = morph_frame(near_seam, off_screen_anchor, &screens, margin);
        assert!(start_off.x - margin[1] >= external.0.x);
        assert!(start_off.max_x() + margin[3] <= external.0.max_x());
    }
}
