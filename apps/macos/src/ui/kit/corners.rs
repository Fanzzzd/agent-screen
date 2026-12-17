//! GPUI clips video surfaces and their overlays to rectangles. Paint the
//! four cutouts above them, under any stroke on the same bounds.

use crate::ui::theme::count_f32;
use agent_screen_model::continuous_corner::ContinuousCorner;
use gpui::{Bounds, Hsla, IntoElement, PathBuilder, Pixels, Styled, Window, canvas, point, px};

/// The outside of a rounded picture, in the surrounding card's color.
pub(crate) fn corner_mask(radius: f32, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| paint_corner_mask(window, bounds, radius, color),
    )
    .absolute()
    .inset_0()
}

/// Like `corner_mask` for a picture fitted inside a larger canvas.
pub(crate) fn paint_corner_mask(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    radius: f32,
    color: Hsla,
) {
    let start = window.pixel_snap_point(bounds.origin);
    let end = window.pixel_snap_point(bounds.bottom_right());
    let short = f32::from((end.x - start.x).min(end.y - start.y));
    let Some(corner) = ContinuousCorner::fit(radius, short) else {
        return;
    };
    let curve = std::array::from_fn::<_, 33, _>(|i| corner.point(count_f32(i) / 32.));
    for (x, y, dx, dy) in [
        (start.x, start.y, 1., 1.),
        (end.x, start.y, -1., 1.),
        (end.x, end.y, -1., -1.),
        (start.x, end.y, 1., -1.),
    ] {
        let mut path = PathBuilder::fill();
        path.move_to(point(x, y));
        for (u, v) in curve {
            path.line_to(point(x + px(dx * u), y + px(dy * v)));
        }
        path.close();
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }
}
