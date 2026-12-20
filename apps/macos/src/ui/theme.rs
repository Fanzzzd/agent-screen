//! Colors and the icon set. Light and dark follow the system appearance.

use crate::ui::kit::Panel;
use gpui::{
    App, AssetSource, Bounds, ContentMask, Div, Hsla, IntoElement, ParentElement, Pixels, Result,
    SharedString, Styled, Window, WindowAppearance, canvas, div, point, px, rgb, rgba,
};
use objc2_core_foundation::CFRetained;
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth};
use std::borrow::Cow;
use std::cell::Cell;

/// A small count (rows, steps, tiles) as `f32`; counts past `u16::MAX`
/// saturate, far beyond anything laid out.
pub(crate) fn count_f32(count: usize) -> f32 {
    f32::from(u16::try_from(count).unwrap_or(u16::MAX))
}

/// A count as `f64`; counts past `u32::MAX` saturate.
pub(crate) fn count_f64(count: usize) -> f64 {
    f64::from(u32::try_from(count).unwrap_or(u32::MAX))
}

/// A measure rounded up to a whole count, at least zero.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to zero or more and bounded by screen geometry"
)]
pub(crate) fn ceil_count(value: f32) -> usize {
    value.max(0.).ceil() as usize
}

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

#[derive(Clone, Copy)]
pub(crate) struct Theme {
    /// The card behind the Viewer and Peek.
    pub card: Hsla,
    pub card_border: Hsla,
    /// Warm amber-tinted card surface and border while an approval waits (#206).
    pub asking_card: Hsla,
    pub asking_border: Hsla,
    /// Between the rows of a list on a card.
    pub hairline: Hsla,
    pub label: Hsla,
    pub secondary: Hsla,
    /// Resting fill of a plain button.
    pub control: Hsla,
    pub control_hover: Hsla,
    pub accent: Hsla,
    pub orange: Hsla,
    pub red: Hsla,
    /// On, connected, running.
    pub green: Hsla,
    /// Behind Settings' sidebar, and its selected row.
    pub sidebar: Hsla,
    pub sidebar_selected: Hsla,
    /// Behind a display image that has no frame yet.
    pub screen_empty: Hsla,
    /// Covers the user's menu bar on an Agent Display's picture.
    pub menu_strip: Hsla,
    /// The chosen segment of a segmented control, raised off its track.
    pub segment: Hsla,
    /// The dimmed layer under a sheet.
    pub scrim: Hsla,
    pub sheet: Hsla,
}

/// The palettes, built from hex values.
pub(crate) fn palette(dark: bool) -> Theme {
    if dark {
        Theme {
            card: rgb(0x001e_1e20).into(),
            card_border: rgba(0xffff_ff26).into(),
            asking_card: rgb(0x0028_2219).into(),
            asking_border: rgba(0xff9f_0ab3).into(),
            hairline: rgba(0xffff_ff14).into(),
            label: rgb(0x00f5_f5f7).into(),
            secondary: rgb(0x0098_989d).into(),
            control: rgba(0xffff_ff1f).into(),
            control_hover: rgba(0xffff_ff33).into(),
            accent: rgb(0x000a_84ff).into(),
            orange: rgb(0x00ff_9f0a).into(),
            red: rgb(0x00ff_453a).into(),
            green: rgb(0x0030_d158).into(),
            sidebar: rgba(0xffff_ff09).into(),
            sidebar_selected: rgba(0xffff_ff1c).into(),
            screen_empty: rgba(0x0000_0059).into(),
            menu_strip: rgb(0x0032_3236).into(),
            segment: rgba(0xffff_ff38).into(),
            scrim: rgba(0x0000_0073).into(),
            sheet: rgba(0x2c2c_2ef8).into(),
        }
    } else {
        Theme {
            card: rgb(0x00f6_f6f8).into(),
            card_border: rgba(0x0000_001f).into(),
            asking_card: rgb(0x00ff_faf0).into(),
            asking_border: rgba(0xff95_0099).into(),
            hairline: rgba(0x0000_0012).into(),
            label: rgb(0x001d_1d1f).into(),
            secondary: rgb(0x006e_6e73).into(),
            control: rgba(0x0000_000f).into(),
            control_hover: rgba(0x0000_001f).into(),
            accent: rgb(0x0000_7aff).into(),
            orange: rgb(0x00ff_9500).into(),
            red: rgb(0x00ff_3b30).into(),
            // Darker than dark mode's: #30d158 on the light card reads at 2:1.
            green: rgb(0x001f_9d45).into(),
            sidebar: rgba(0x0000_0008).into(),
            sidebar_selected: rgba(0x0000_0013).into(),
            // Darker than the + tile, so an empty screen never reads as one,
            // and dark enough for the white "Waiting for picture…".
            screen_empty: rgba(0x0000_008c).into(),
            menu_strip: rgb(0x00e8_e8ed).into(),
            segment: rgb(0x00ff_ffff).into(),
            scrim: rgba(0x0000_0059).into(),
            sheet: rgba(0xfbfb_fdf8).into(),
        }
    }
}

thread_local! {
    /// The user's accent color for light and dark, when the system has one.
    static ACCENT: Cell<Option<(Hsla, Hsla)>> = const { Cell::new(None) };
}

/// Follow the user's accent color, given as sRGB for light and dark.
pub(crate) fn set_accent(accent: Option<([f32; 3], [f32; 3])>) {
    let hsla = |[r, g, b]: [f32; 3]| Hsla::from(gpui::Rgba { r, g, b, a: 1.0 });
    ACCENT.with(|a| a.set(accent.map(|(light, dark)| (hsla(light), hsla(dark)))));
}

pub(crate) fn theme(window: &Window) -> Theme {
    let dark = matches!(
        window.appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    let mut theme = palette(dark);
    if let Some((light, night)) = ACCENT.with(Cell::get) {
        theme.accent = if dark { night } else { light };
    }
    theme
}

/// Icons, compiled in.
pub(crate) struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let bytes: &'static [u8] = match path {
            "icons/plus.svg" => include_bytes!("../../assets/icons/plus.svg"),
            "icons/close.svg" => include_bytes!("../../assets/icons/close.svg"),
            "icons/chevron-up.svg" => include_bytes!("../../assets/icons/chevron-up.svg"),
            "icons/play.svg" => include_bytes!("../../assets/icons/play.svg"),
            "icons/hand.svg" => include_bytes!("../../assets/icons/hand.svg"),
            "icons/phone.svg" => include_bytes!("../../assets/icons/phone.svg"),
            "icons/tray.svg" => include_bytes!("../../assets/icons/tray.svg"),
            "icons/alert.svg" => include_bytes!("../../assets/icons/alert.svg"),
            "icons/give.svg" => include_bytes!("../../assets/icons/give.svg"),
            "icons/search.svg" => include_bytes!("../../assets/icons/search.svg"),
            "icons/take-back.svg" => include_bytes!("../../assets/icons/take-back.svg"),
            "icons/display.svg" => include_bytes!("../../assets/icons/display.svg"),
            "icons/pointer.svg" => include_bytes!("../../assets/icons/pointer.svg"),
            "icons/check.svg" => include_bytes!("../../assets/icons/check.svg"),
            "icons/bell.svg" => include_bytes!("../../assets/icons/bell.svg"),
            "icons/image.svg" => include_bytes!("../../assets/icons/image.svg"),
            "icons/tiles.svg" => include_bytes!("../../assets/icons/tiles.svg"),
            "icons/lock.svg" => include_bytes!("../../assets/icons/lock.svg"),
            "icons/stop.svg" => include_bytes!("../../assets/icons/stop.svg"),
            "icons/overview.svg" => include_bytes!("../../assets/icons/overview.svg"),
            "icons/autonomy.svg" => include_bytes!("../../assets/icons/autonomy.svg"),
            "icons/clients.svg" => include_bytes!("../../assets/icons/clients.svg"),
            "icons/update.svg" => include_bytes!("../../assets/icons/update.svg"),
            "icons/note.svg" => include_bytes!("../../assets/icons/note.svg"),
            "icons/chevron-right.svg" => include_bytes!("../../assets/icons/chevron-right.svg"),
            _ => return Ok(None),
        };
        Ok(Some(Cow::Borrowed(bytes)))
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// A phone screen's corner radius as a share of its shorter side. iPhone
/// Mirroring's frame carries the glass's own black corners, which reach
/// 52 px on a 428 px wide frame with their soft edge; 0.122 covers them.
/// The other streams are rectangular and get a phone's rounding.
pub(crate) fn phone_screen_ratio(platform: agent_screen_model::phone::PhonePlatform) -> f32 {
    use agent_screen_model::phone::PhonePlatform;
    match platform {
        PhonePlatform::Android => 0.09,
        PhonePlatform::IphoneMirroring | PhonePlatform::IosUsb | PhonePlatform::IosSimulator => {
            0.122
        }
    }
}

/// The corner radius for a phone screen drawn `bounds` big: at least 4 pt,
/// at most under half the shorter side. A screen too small for 4 pt, as
/// in the Viewer's first frames springing open from the menu bar, gets
/// the smaller bound, never a panic: `f32::clamp` with that upper bound
/// under 4 quit the app (#378).
pub(crate) fn phone_screen_radius(ratio: f32, bounds: Bounds<Pixels>) -> f32 {
    let short = f32::from(bounds.size.width)
        .min(f32::from(bounds.size.height))
        .max(0.0);
    (short * ratio).max(4.0).min(short * 0.45)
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

/// `visible` (w, h) scaled to fit `bounds`, centered.
#[expect(
    clippy::cast_precision_loss,
    reason = "pixel sizes stay far below 2^24, where f32 is exact"
)]
pub(crate) fn fit_contain(bounds: Bounds<Pixels>, visible: (u32, u32)) -> Bounds<Pixels> {
    let (w, h) = (
        f32::from(bounds.size.width).max(0.),
        f32::from(bounds.size.height).max(0.),
    );
    let scale = (w / visible.0.max(1) as f32).min(h / visible.1.max(1) as f32);
    let fit = gpui::size(px(visible.0 as f32 * scale), px(visible.1 as f32 * scale));
    Bounds::new(
        point(
            bounds.origin.x + (bounds.size.width - fit.width) / 2.,
            bounds.origin.y + (bounds.size.height - fit.height) / 2.,
        ),
        fit,
    )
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

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(0.)), gpui::size(px(w), px(h)))
    }

    #[test]
    fn a_phone_screen_too_small_for_its_corners_gets_no_panic() {
        // The Viewer's first frame, springing open from the menu bar
        // icon, lays the screen out at zero size (#378).
        for (w, h) in [(0., 0.), (0., 400.), (6., 13.), (-3., 10.), (f32::NAN, 10.)] {
            let r = phone_screen_radius(0.122, screen(w, h));
            assert!(r.is_nan() || r <= 4.0, "{w}x{h}: {r}");
        }
        assert_eq!(phone_screen_radius(0.122, screen(8., 100.)), 3.6);
        assert_eq!(phone_screen_radius(0.122, screen(20., 100.)), 4.0);
        assert!((phone_screen_radius(0.122, screen(428., 930.)) - 52.216).abs() < 0.01);
    }
}
