use crate::mac::{native, viewer_input};
use agent_screen_model::viewer_frame::{ResizeEdge, ResizeLimits};
use gpui::{CursorStyle, InteractiveElement, MouseButton, ParentElement, Styled, div, px};

pub(super) fn handles(limits: ResizeLimits) -> gpui::Div {
    use ResizeEdge::{Bottom, BottomLeft, BottomRight, Left, Right, Top, TopLeft, TopRight};
    let handle = move |edge| {
        let cursor = match edge {
            Left | Right => CursorStyle::ResizeLeftRight,
            Top | Bottom => CursorStyle::ResizeUpDown,
            TopLeft | BottomRight => CursorStyle::ResizeUpLeftDownRight,
            TopRight | BottomLeft => CursorStyle::ResizeUpRightDownLeft,
        };
        div()
            .occlude()
            .cursor(cursor)
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                cx.stop_propagation();
                if let Some(ns) = native::ns_window(window) {
                    let point = event.position;
                    let at = (f64::from(f32::from(point.x)), f64::from(f32::from(point.y)));
                    viewer_input::begin_resize(&ns, edge, at, limits);
                }
            })
    };
    let depth = px(super::INSET);
    let corner = px(super::RADIUS);
    let row = |left, middle, right| {
        div()
            .absolute()
            .left_0()
            .right_0()
            .h(depth)
            .flex()
            .child(handle(left).w(corner))
            .child(handle(middle).flex_1())
            .child(handle(right).w(corner))
    };
    let column = |top, middle, bottom| {
        div()
            .absolute()
            .top(depth)
            .bottom(depth)
            .w(depth)
            .flex()
            .flex_col()
            .child(handle(top).h(corner - depth))
            .child(handle(middle).flex_1())
            .child(handle(bottom).h(corner - depth))
    };
    div()
        .absolute()
        .inset_0()
        .child(row(TopLeft, Top, TopRight).top_0())
        .child(row(BottomLeft, Bottom, BottomRight).bottom_0())
        .child(column(TopLeft, Left, BottomLeft).left_0())
        .child(column(TopRight, Right, BottomRight).right_0())
}
