//! Colors, icons, and macOS CoreVideo frame helpers.
//!
//! Shared Light/Dark palettes, embedded SVG [`Assets`], and pure geometry helpers
//! live in `agent_screen_ui`; this module keeps only macOS `CVPixelBuffer` rendering
//! and floating panel shadow wrappers.

use crate::ui::kit::Panel;
pub(crate) use agent_screen_ui::{
    Assets, Theme, ceil_count, count_f32, count_f64, fit_contain, palette, phone_screen_radius,
    phone_screen_ratio, set_accent, theme,
};
use gpui::{
    App, Bounds, ContentMask, Div, IntoElement, ParentElement, Pixels, Styled, Window, canvas, div,
    point, px,
};
use objc2_core_foundation::CFRetained;
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth};

/// A window's root for a floating card with corners of `radius`: the card
/// fills the window less `panel`'s margin, with its shadow behind it. On
/// macOS 26 WindowServer draws a panel's shadow and a light outline around
/// the whole window, at its own corner radius and a frame behind the card,
/// so a card that draws its own border showed two outlines. Every floating
/// card draws one outline, its border, and one shadow, this one
/// (`native::own_shadow`).
pub(crate) fn shadowed(panel: Panel, radius: f32, card: impl IntoElement) -> Div {
    let [top, left, bottom, right] = panel.margin().map(|m| px(crate::num::to_f32(m)));
    let place = |d: Div| d.absolute().top(top).left(left).bottom(bottom).right(right);
    div()
        .size_full()
        .relative()
        .child(place(div()).rounded(px(radius)).shadow(panel.shadows()))
        .child(place(div()).child(card))
}

/// The window's root around a floating panel that draws its own shadow:
/// the panel fills the window less its margin.
pub(crate) fn in_margin(content: impl IntoElement) -> Div {
    let [top, left, bottom, right] = Panel::Floating.margin().map(|m| px(crate::num::to_f32(m)));
    div().size_full().relative().child(
        div()
            .absolute()
            .top(top)
            .left(left)
            .bottom(bottom)
            .right(right)
            .child(content),
    )
}

/// The visible size of a phone's live `frame`: its screen, `screen`
/// pixels big, without the block padding a stream may add at the right
/// and bottom (`phone::visible_frame`).
pub(crate) fn phone_frame_size(frame: &CVPixelBuffer, screen: (u32, u32)) -> Option<(u32, u32)> {
    let (w, h) = (
        u32::try_from(CVPixelBufferGetWidth(frame)).ok()?,
        u32::try_from(CVPixelBufferGetHeight(frame)).ok()?,
    );
    (w > 0 && h > 0).then(|| agent_screen_model::phone::visible_frame((w, h), screen))
}

/// A phone's live `frame`, fitted into the element's bounds like
/// `ObjectFit::Contain`, showing only the part that is its screen.
pub(crate) fn phone_picture(
    frame: CFRetained<CVPixelBuffer>,
    screen: (u32, u32),
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, (), window: &mut Window, _: &mut App| {
            let Some(visible) = phone_frame_size(&frame, screen) else {
                return;
            };
            let fit = fit_contain(bounds, visible);
            paint_phone_frame(window, fit, &frame, visible);
        },
    )
    .size_full()
}

/// Paints `frame` so its top-left `visible` part fills `fit` exactly; the
/// padding beyond it is clipped away.
#[expect(
    clippy::cast_precision_loss,
    reason = "pixel sizes stay far below 2^24, where f32 is exact"
)]
pub(crate) fn paint_phone_frame(
    window: &mut Window,
    fit: Bounds<Pixels>,
    frame: &CFRetained<CVPixelBuffer>,
    visible: (u32, u32),
) {
    let scale = f32::from(fit.size.width) / visible.0.max(1) as f32;
    let whole = Bounds::new(
        fit.origin,
        gpui::size(
            px(CVPixelBufferGetWidth(frame) as f32 * scale),
            px(CVPixelBufferGetHeight(frame) as f32 * scale),
        ),
    );
    // GPUI widens a content mask out to whole device pixels, which lets a
    // column of the padding show at the right edge; narrow it in first.
    let mask = inner_pixels(window, fit);
    window.with_content_mask(Some(ContentMask { bounds: mask }), |window| {
        window.paint_surface(whole, frame.clone());
    });
}

/// `bounds` shrunk to whole device pixels.
#[expect(
    clippy::many_single_char_names,
    reason = "l, t, r, b are the edges and s the scale factor"
)]
fn inner_pixels(window: &Window, bounds: Bounds<Pixels>) -> Bounds<Pixels> {
    let s = window.scale_factor();
    let (l, t) = (f32::from(bounds.left()), f32::from(bounds.top()));
    let (r, b) = (f32::from(bounds.right()), f32::from(bounds.bottom()));
    let (l, t) = ((l * s).ceil() / s, (t * s).ceil() / s);
    let (r, b) = (((r * s).floor() / s).max(l), ((b * s).floor() / s).max(t));
    Bounds::from_corners(point(px(l), px(t)), point(px(r), px(b)))
}

/// Paints the parts `rects` (`x, y, w, h` in the screenshot's pixels) of a
/// screenshot `shot` of the whole screen over a phone's picture at `fit`:
/// what iOS leaves out of the video stream, such as the passcode keypad.
#[expect(
    clippy::cast_precision_loss,
    reason = "pixel sizes stay far below 2^24, where f32 is exact"
)]
pub(crate) fn paint_phone_overlay(
    window: &mut Window,
    fit: Bounds<Pixels>,
    shot: &CFRetained<CVPixelBuffer>,
    rects: &[(f32, f32, f32, f32)],
) {
    let scale = f32::from(fit.size.width) / CVPixelBufferGetWidth(shot).max(1) as f32;
    let whole = Bounds::new(
        fit.origin,
        gpui::size(
            px(CVPixelBufferGetWidth(shot) as f32 * scale),
            px(CVPixelBufferGetHeight(shot) as f32 * scale),
        ),
    );
    for &(x, y, w, h) in rects {
        let part = Bounds::new(
            point(fit.origin.x + px(x * scale), fit.origin.y + px(y * scale)),
            gpui::size(px(w * scale), px(h * scale)),
        )
        .intersect(&fit);
        window.with_content_mask(
            Some(ContentMask {
                bounds: inner_pixels(window, part),
            }),
            |window| window.paint_surface(whole, shot.clone()),
        );
    }
}
