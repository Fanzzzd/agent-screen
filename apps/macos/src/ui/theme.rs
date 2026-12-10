//! Colors and the icon set. Light and dark follow the system appearance.

use gpui::{
    App, AssetSource, Bounds, BoxShadow, Div, Hsla, IntoElement, ParentElement, PathBuilder,
    Pixels, Result, SharedString, Styled, Window, WindowAppearance, canvas, div, point, px, rgb,
    rgba,
};
use std::borrow::Cow;
use std::cell::Cell;

/// Room around a floating card in its window, top, left, bottom, right,
/// where the app draws the card's shadow (`native::own_shadow`). On macOS
/// 26 WindowServer draws a panel's shadow and a light outline around the
/// whole window, at its own corner radius and a frame behind the card, so
/// a card that draws its own border showed two outlines. Every floating
/// card draws one outline, its border, and one shadow, this one.
pub const PANEL_MARGIN: [f64; 4] = [8., 28., 40., 28.];
const PANEL_SHADOW: [(f32, f32, f32); 2] = [
    // Opacity, drop, blur: a tight contact shadow and a soft wide one.
    (0.12, 1., 2.5),
    (0.28, 10., 28.),
];

/// A floating card's shadow, as Peek's.
pub fn panel_shadow() -> Vec<BoxShadow> {
    PANEL_SHADOW
        .iter()
        .map(|&(opacity, drop, blur)| BoxShadow {
            color: gpui::black().opacity(opacity),
            offset: point(px(0.), px(drop)),
            blur_radius: px(blur),
            spread_radius: px(0.),
            inset: false,
        })
        .collect()
}

/// A window's root for a floating card with corners of `radius`: the card
/// fills the window less `PANEL_MARGIN`, with its shadow behind it. The
/// card keeps its own border, the one outline.
pub fn shadowed(radius: f32, card: impl IntoElement) -> Div {
    let [top, left, bottom, right] = PANEL_MARGIN.map(|m| px(m as f32));
    let place = |d: Div| d.absolute().top(top).left(left).bottom(bottom).right(right);
    div()
        .size_full()
        .relative()
        .child(place(div()).rounded(px(radius)).shadow(panel_shadow()))
        .child(place(div()).child(card))
}

/// The window's root around content that draws its own shadow: the content
/// fills the window less `PANEL_MARGIN`.
pub fn in_margin(content: impl IntoElement) -> Div {
    let [top, left, bottom, right] = PANEL_MARGIN.map(|m| px(m as f32));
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
pub struct Theme {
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
pub fn palette(dark: bool) -> Theme {
    if dark {
        Theme {
            card: rgb(0x1e1e20).into(),
            card_border: rgba(0xffffff26).into(),
            asking_card: rgb(0x282219).into(),
            asking_border: rgba(0xff9f0ab3).into(),
            hairline: rgba(0xffffff14).into(),
            label: rgb(0xf5f5f7).into(),
            secondary: rgb(0x98989d).into(),
            control: rgba(0xffffff1f).into(),
            control_hover: rgba(0xffffff33).into(),
            accent: rgb(0x0a84ff).into(),
            orange: rgb(0xff9f0a).into(),
            red: rgb(0xff453a).into(),
            green: rgb(0x30d158).into(),
            sidebar: rgba(0xffffff09).into(),
            sidebar_selected: rgba(0xffffff1c).into(),
            screen_empty: rgba(0x00000059).into(),
            menu_strip: rgb(0x323236).into(),
            segment: rgba(0xffffff38).into(),
            scrim: rgba(0x00000073).into(),
            sheet: rgba(0x2c2c2ef8).into(),
        }
    } else {
        Theme {
            card: rgb(0xf6f6f8).into(),
            card_border: rgba(0x0000001f).into(),
            asking_card: rgb(0xfffaf0).into(),
            asking_border: rgba(0xff950099).into(),
            hairline: rgba(0x00000012).into(),
            label: rgb(0x1d1d1f).into(),
            secondary: rgb(0x6e6e73).into(),
            control: rgba(0x0000000f).into(),
            control_hover: rgba(0x0000001f).into(),
            accent: rgb(0x007aff).into(),
            orange: rgb(0xff9500).into(),
            red: rgb(0xff3b30).into(),
            // Darker than dark mode's: #30d158 on the light card reads at 2:1.
            green: rgb(0x1f9d45).into(),
            sidebar: rgba(0x00000008).into(),
            sidebar_selected: rgba(0x00000013).into(),
            // Darker than the + tile, so an empty screen never reads as one,
            // and dark enough for the white "Waiting for picture…".
            screen_empty: rgba(0x0000008c).into(),
            menu_strip: rgb(0xe8e8ed).into(),
            segment: rgb(0xffffff).into(),
            scrim: rgba(0x00000059).into(),
            sheet: rgba(0xfbfbfdf8).into(),
        }
    }
}

thread_local! {
    /// The user's accent color for light and dark, when the system has one.
    static ACCENT: Cell<Option<(Hsla, Hsla)>> = const { Cell::new(None) };
}

/// Follow the user's accent color, given as sRGB for light and dark.
pub fn set_accent(accent: Option<([f32; 3], [f32; 3])>) {
    let hsla = |[r, g, b]: [f32; 3]| Hsla::from(gpui::Rgba { r, g, b, a: 1.0 });
    ACCENT.with(|a| a.set(accent.map(|(light, dark)| (hsla(light), hsla(dark)))));
}

pub fn theme(window: &Window) -> Theme {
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
pub struct Assets;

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
pub fn phone_screen_ratio(platform: agent_screen_model::phone::PhonePlatform) -> f32 {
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
pub fn phone_screen_radius(ratio: f32, bounds: Bounds<Pixels>) -> f32 {
    let short = f32::from(bounds.size.width)
        .min(f32::from(bounds.size.height))
        .max(0.0);
    (short * ratio).max(4.0).min(short * 0.45)
}

/// Rounds the corners of a live surface using a fixed radius.
pub fn round_corners(radius: f32, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window: &mut Window, _: &mut App| {
            paint_corners(window, bounds, radius, color);
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Paints `color` outside a quarter circle of radius `r` at each corner of
/// `bounds`, so a rectangular surface under it reads as a rounded one.
pub fn paint_corners(window: &mut Window, bounds: Bounds<Pixels>, r: f32, color: Hsla) {
    let (l, t) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
    let (rr, b) = (
        l + f32::from(bounds.size.width),
        t + f32::from(bounds.size.height),
    );
    // Large radii (a phone's glass) need more segments to stay smooth.
    let steps = ((r / 2.0).ceil() as usize).clamp(12, 32);
    // Each corner: the corner point and the center of its arc, plus
    // the quarter of the circle that faces the corner.
    let corners = [
        ((l, t), (l + r, t + r), 180.0f32),
        ((rr, t), (rr - r, t + r), 270.0),
        ((rr, b), (rr - r, b - r), 0.0),
        ((l, b), (l + r, b - r), 90.0),
    ];
    for (corner, center, start) in corners {
        let mut path = PathBuilder::fill();
        path.move_to(point(px(corner.0), px(corner.1)));
        for step in 0..=steps {
            let angle = (start + step as f32 * 90.0 / steps as f32).to_radians();
            path.line_to(point(
                px(center.0 + r * angle.cos()),
                px(center.1 + r * angle.sin()),
            ));
        }
        path.close();
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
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
