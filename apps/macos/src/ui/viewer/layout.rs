//! Viewer geometry: card sizes and where the picture sits in its box.

use super::{
    HEADER, INSET, MIN_WIDTH, PHONE_DOCK, PHONE_HEADER, PHONE_INSET, PHONE_KEY_GUTTER,
    PHONE_MIN_WIDTH, Viewer,
};
use gpui::{Bounds, Pixels, point, px, size};

impl Viewer {
    /// Card size for a display on a screen with `visible` room, in points.
    pub(crate) fn card_size(display: (f64, f64), visible: (f64, f64)) -> (f64, f64) {
        let (header, inset) = (f64::from(HEADER), f64::from(INSET));
        let aspect = display.0 / display.1;
        let mut width = (visible.0 * 0.62).min(1500.0);
        let mut height = (width - inset * 2.0) / aspect + header + inset;
        let max_height = visible.1 * 0.86;
        if height > max_height {
            height = max_height;
            width = (height - header - inset) * aspect + inset * 2.0;
        }
        (width.max(MIN_WIDTH).round(), height.round())
    }

    /// Card size for a connected phone: the screen, inset `PHONE_INSET` on
    /// each side, keeps the phone's aspect ratio exactly, so the picture
    /// fills its area with no letterboxing. The size is the card's, plus
    /// the side keys' clear gutter on the left and right when `keys`: the
    /// window's less the margin for its shadow.
    pub(crate) fn phone_card_size(
        phone: (f64, f64),
        visible: (f64, f64),
        keys: bool,
    ) -> (f64, f64) {
        // The card's 1-pt border on each side, then the header and dock.
        let border = 2.0;
        let gutter = if keys {
            f64::from(PHONE_KEY_GUTTER) * 2.0
        } else {
            0.0
        };
        let chrome_h = f64::from(PHONE_HEADER + PHONE_DOCK) + border;
        let chrome_w = f64::from(PHONE_INSET) * 2.0 + border + gutter;
        let aspect = (phone.0 / phone.1.max(1.0)).clamp(0.38, 2.5);
        let mut height = (visible.1 * 0.86).min(900.0);
        let mut width = (height - chrome_h).max(200.0) * aspect + chrome_w;
        let max_width = (visible.0 * 0.62).min(1100.0);
        if width > max_width {
            width = max_width;
            height = (width - chrome_w) / aspect + chrome_h;
        }
        if width < PHONE_MIN_WIDTH + gutter {
            // The header's buttons need the room; the screen letterboxes.
            width = PHONE_MIN_WIDTH + gutter;
        }
        (width.round(), height.max(500.0).round())
    }
}

/// Where the display image sits in `bounds`: aspect-fit, centered.
pub(super) fn content_rect(bounds: Bounds<Pixels>, display: (f64, f64)) -> Bounds<Pixels> {
    let (w, h) = (
        f32::from(bounds.size.width).max(0.),
        f32::from(bounds.size.height).max(0.),
    );
    #[expect(
        clippy::cast_possible_truncation,
        reason = "display sizes in points fit f32"
    )]
    let (w_pt, h_pt) = (display.0 as f32, display.1 as f32);
    let scale = (w / w_pt).min(h / h_pt);
    let fit = size(px(w_pt * scale), px(h_pt * scale));
    Bounds::new(
        point(
            bounds.origin.x + (bounds.size.width - fit.width) / 2.,
            bounds.origin.y + (bounds.size.height - fit.height) / 2.,
        ),
        fit,
    )
}

/// Aspect size for `content_rect` and screen pixel size for input mapping,
/// oriented to match the live `frame` when the phone rotates (e.g. a
/// landscape stream while `wm size` still reports the natural portrait size).
pub(super) fn oriented_phone_sizes(
    frame_dims: Option<(u32, u32)>,
    logical: (f64, f64),
    screen: (u32, u32),
) -> ((f64, f64), (u32, u32)) {
    match frame_dims {
        Some((fw, fh)) if fw > 0 && fh > 0 => {
            let (mut sw, mut sh) = screen;
            if (sw > sh) != (fw > fh) && sw != sh && fw != fh {
                std::mem::swap(&mut sw, &mut sh);
            }
            ((f64::from(fw), f64::from(fh)), (sw, sh))
        }
        _ => (logical, screen),
    }
}

/// Promote `rect` to `f64` before clamping `p`, so a right/bottom edge release
/// never rounds outward past `rx + rw` or `ry + rh` in `f64` and fails
/// `map_viewer_point`.
pub(super) fn clamp_to_rect(
    p: gpui::Point<Pixels>,
    (rx, ry, rw, rh): (f32, f32, f32, f32),
) -> ([f64; 4], (f64, f64)) {
    let (rx, ry, rw, rh) = (f64::from(rx), f64::from(ry), f64::from(rw), f64::from(rh));
    (
        [rx, ry, rw, rh],
        (
            f64::from(f32::from(p.x)).clamp(rx, rx + rw),
            f64::from(f32::from(p.y)).clamp(ry, ry + rh),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::viewer::{
        MIN_WIDTH, PHONE_DOCK, PHONE_HEADER, PHONE_INSET, PHONE_KEY_GUTTER, PHONE_MIN_WIDTH,
    };
    use agent_screen_model::phone::map_viewer_point;

    #[test]
    fn resized_picture_maps_corners_and_center_and_excludes_letterboxing() {
        use agent_screen_model::model::Rect;
        use agent_screen_model::viewer_frame::{ResizeEdge, ResizeLimits};
        use agent_screen_model::viewer_portal::{agent_to_viewer, viewer_to_agent};
        use agent_screen_model::viewer_press::normalize_viewer_point;

        let display = Rect::new(-1280., -800., 1280., 800.);
        let card = Rect::new(80., 100., 916., 560.);
        let area = Rect::new(0., 0., 1728., 1100.);
        let limits = ResizeLimits {
            aspect: 1.6,
            minimum: (MIN_WIDTH, 360.),
        };
        for delta in [(0., 0.), (-48., 30.), (140., -90.)] {
            let frame = ResizeEdge::TopLeft.drag(card, area, limits, delta);
            let bounds = Bounds::new(
                point(px(INSET), px(HEADER)),
                size(
                    px(crate::num::to_f32(frame.width) - 2. * INSET),
                    px(crate::num::to_f32(frame.height) - HEADER - INSET),
                ),
            );
            let fit = content_rect(bounds, (display.width, display.height));
            let local = [fit.origin.x, fit.origin.y, fit.size.width, fit.size.height]
                .map(|v| f64::from(f32::from(v)));
            let [x, y, w, h] = local;
            let picture = Rect::new(frame.x + x, area.height - frame.max_y() + y, w, h);
            assert!(
                normalize_viewer_point((x - 1., frame.height - y - h / 2.), frame.height, local)
                    .is_none()
            );
            for (u, v) in [
                (0., 0.),
                (1279., 0.),
                (640., 400.),
                (0., 799.),
                (1279., 799.),
            ] {
                let at = (picture.x + u * w / 1280., picture.y + v * h / 800.);
                let target = (display.x + u, display.y + v);
                let mapped = viewer_to_agent(at, picture, display);
                let back = agent_to_viewer(target, display, picture);
                assert!((mapped.0 - target.0).abs() < 1e-6 && (mapped.1 - target.1).abs() < 1e-6);
                assert!((back.0 - at.0).abs() < 1e-6 && (back.1 - at.1).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn landscape_frame_maps_viewer_input_to_landscape_video_edges() {
        let natural = (1080, 2160);
        let video = (1080, 540);
        let (aspect, screen) = oriented_phone_sizes(Some(video), (1080., 2160.), natural);
        assert_eq!(aspect, (1080., 540.));
        assert_eq!(screen, (2160, 1080));

        // Portrait Viewer box showing a rotated landscape frame, letterboxed vertically.
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(300.), px(600.)));
        let fit = content_rect(bounds, aspect);
        assert_eq!(fit.size.width, px(300.));
        assert_eq!(fit.size.height, px(150.));
        assert_eq!(fit.origin.y, px(225.));

        let rect = [
            f64::from(f32::from(fit.origin.x)),
            f64::from(f32::from(fit.origin.y)),
            f64::from(f32::from(fit.size.width)),
            f64::from(f32::from(fit.size.height)),
        ];
        // Click near right-middle of the landscape picture (x=270 => 90%, y=300 => 50%).
        let mapped = map_viewer_point((270.0, 300.0), rect, screen).unwrap();
        let pos = agent_screen_model::scrcpy::to_video_position(mapped, natural, video);
        assert_eq!(pos.width, 1080);
        assert_eq!(pos.height, 540);
        assert!((pos.x - 972).abs() <= 1, "{pos:?}");
        assert!((pos.y - 270).abs() <= 1, "{pos:?}");
    }

    #[test]
    fn card_fits_the_screen() {
        // A 16:10 display on a laptop screen: 62% of the width.
        let (w, h) = Viewer::card_size((1440., 900.), (1728., 1080.));
        assert_eq!(w, 1071.);
        assert!(h <= 1080. * 0.86);
        // A portrait display is limited by the height instead.
        let (w, h) = Viewer::card_size((1000., 1500.), (1728., 1084.));
        assert_eq!(h, (1084. * 0.86f64).round());
        assert!(w < h);
        // The narrowest display still leaves the header room for its buttons.
        let (w, _) = Viewer::card_size((640., 1600.), (1728., 1084.));
        assert_eq!(w, MIN_WIDTH);
    }

    #[test]
    fn phone_card_hugs_portrait_aspect_without_letterboxing() {
        // The screen area: inside the side keys' gutters, if any, the 1-pt
        // border, the side insets, the header and the dock.
        let screen = |(w, h): (f64, f64), gutter: f64| {
            (
                w - gutter - 2. - f64::from(PHONE_INSET) * 2.,
                h - 2. - f64::from(PHONE_HEADER + PHONE_DOCK),
            )
        };
        for keys in [true, false] {
            let gutter = if keys {
                f64::from(PHONE_KEY_GUTTER) * 2.
            } else {
                0.
            };
            // A 428x930 portrait phone on a 1728x1080 laptop screen.
            let card = Viewer::phone_card_size((428., 930.), (1728., 1080.), keys);
            assert_eq!(card.1, 900.);
            assert!(
                (PHONE_MIN_WIDTH + gutter..=420.0 + gutter).contains(&card.0),
                "{card:?}"
            );
            // The card itself, between the gutters, keeps the header's room.
            assert!(card.0 - gutter >= PHONE_MIN_WIDTH);
            // The screen keeps the phone's aspect within rounding.
            let (sw, sh) = screen(card, gutter);
            assert!((sw / sh - 428. / 930.).abs() < 0.002, "{sw}x{sh}");
        }
        // A landscape phone, which shows no side keys, grows sideways,
        // still without letterboxing.
        let card = Viewer::phone_card_size((2556., 1179.), (1728., 1080.), false);
        assert!(card.0 > card.1);
        let (sw, sh) = screen(card, 0.);
        assert!((sw / sh - 2556. / 1179.).abs() < 0.01, "{sw}x{sh}");
    }

    #[test]
    fn content_is_centered_and_aspect_fit() {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(200.), px(100.)));
        let fit = content_rect(bounds, (1440., 900.));
        assert_eq!(fit.size.height, px(100.));
        assert_eq!(fit.size.width, px(160.));
        assert_eq!(fit.origin.x, px(20.));
    }

    #[test]
    fn right_and_bottom_edge_clamp_never_rounds_out_of_phone_rect() {
        // Choose f32 values where `(rx + rw) as f64 > (rx as f64) + (rw as f64)`.
        let rx: f32 = 10.1;
        let rw: f32 = 300.2;
        let ry: f32 = 10.1;
        let rh: f32 = 300.2;
        assert!(f64::from(rx + rw) > f64::from(rx) + f64::from(rw));
        // The old f32 clamp failed `map_viewer_point` on the right/bottom edge.
        assert_eq!(
            map_viewer_point(
                (f64::from(rx + rw), f64::from(ry + rh)),
                [f64::from(rx), f64::from(ry), f64::from(rw), f64::from(rh)],
                (1080, 2400)
            ),
            None
        );
        let (rect, clamped) = clamp_to_rect(point(px(999.0), px(999.0)), (rx, ry, rw, rh));
        assert_eq!(
            map_viewer_point(clamped, rect, (1080, 2400)),
            Some((1079.0, 2399.0))
        );
    }
}
