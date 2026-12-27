//! Wayland and X11 delegate interactive resizing to the app for client decorations.
use gpui::ResizeEdge::{Bottom, BottomLeft, BottomRight, Left, Right, Top, TopLeft, TopRight};
use gpui::{
    CursorStyle, Decorations, Div, InteractiveElement, MouseButton, Styled, Window, div, px,
};

pub(super) fn handles(window: &Window) -> Vec<Div> {
    let Decorations::Client { tiling } = window.window_decorations() else {
        return Vec::new();
    };
    if window.is_fullscreen() || window.is_maximized() {
        return Vec::new();
    }
    let edge = px(5.);
    let corner = px(9.);
    let mut handles = Vec::with_capacity(8);
    for side in [
        Left,
        Right,
        Top,
        Bottom,
        TopLeft,
        TopRight,
        BottomLeft,
        BottomRight,
    ] {
        let left = matches!(side, Left | TopLeft | BottomLeft);
        let right = matches!(side, Right | TopRight | BottomRight);
        let top = matches!(side, Top | TopLeft | TopRight);
        let bottom = matches!(side, Bottom | BottomLeft | BottomRight);
        if (left && tiling.left)
            || (right && tiling.right)
            || (top && tiling.top)
            || (bottom && tiling.bottom)
        {
            continue;
        }
        let handle = div()
            .absolute()
            .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                cx.stop_propagation();
                window.start_window_resize(side);
            });
        let handle = match side {
            Top | Bottom => handle.w_full().h(edge).cursor(CursorStyle::ResizeUpDown),
            Left | Right => handle.h_full().w(edge).cursor(CursorStyle::ResizeLeftRight),
            TopLeft | BottomRight => handle
                .size(corner)
                .cursor(CursorStyle::ResizeUpLeftDownRight),
            TopRight | BottomLeft => handle
                .size(corner)
                .cursor(CursorStyle::ResizeUpRightDownLeft),
        };
        let handle = if right {
            handle.right_0()
        } else {
            handle.left_0()
        };
        handles.push(if bottom {
            handle.bottom_0()
        } else {
            handle.top_0()
        });
    }
    handles
}

pub(super) fn floating(window: &Window) -> bool {
    !window.is_maximized()
        && !window.is_fullscreen()
        && matches!(window.window_decorations(), Decorations::Client { tiling } if !tiling.is_tiled())
}

pub(super) fn restore(window: &mut Window, size: gpui::Size<gpui::Pixels>) {
    window.resize(size);
    // Wayland can clamp xdg_surface geometry to the smaller Peek buffer until the
    // first Viewer frame has been committed. Resend only for the restored size.
    window.on_next_frame(move |window, _| {
        window.on_next_frame(move |window, _| {
            if window.viewport_size() == size && floating(window) {
                window.resize(size);
                window.refresh();
            }
        });
    });
}
