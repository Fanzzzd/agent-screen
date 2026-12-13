//! Colors and the icon set. Light and dark follow the system appearance.

use core_video::pixel_buffer::CVPixelBuffer;
use gpui::{
    App, AssetSource, Bounds, BoxShadow, ContentMask, Div, Hsla, IntoElement, ParentElement,
    PathBuilder, Pixels, Result, SharedString, Styled, Window, WindowAppearance, canvas, div,
    point, px, rgb, rgba,
};
use std::borrow::Cow;
use std::cell::Cell;

/// Room around a floating card in its window, top, left, bottom, right,
/// where the app draws the card's shadow (`native::own_shadow`). On macOS
/// 26 WindowServer draws a panel's shadow and a light outline around the
/// whole window, at its own corner radius and a frame behind the card, so
/// a card that draws its own border showed two outlines. Every floating
/// card draws one outline, its border, and one shadow, this one.
pub(crate) const PANEL_MARGIN: [f64; 4] = [8., 28., 40., 28.];
const PANEL_SHADOW: [(f32, f32, f32); 2] = [
    // Opacity, drop, blur: a tight contact shadow and a soft wide one.
    (0.12, 1., 2.5),
    (0.28, 10., 28.),
];

/// A floating card's shadow, as Peek's.
pub(crate) fn panel_shadow() -> Vec<BoxShadow> {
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

/// `PANEL_MARGIN` in GPUI pixels.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the margins are small whole numbers, exact in f32"
)]
fn margin_px() -> [Pixels; 4] {
    PANEL_MARGIN.map(|m| px(m as f32))
}

/// A window's root for a floating card with corners of `radius`: the card
/// fills the window less `PANEL_MARGIN`, with its shadow behind it. The
/// card keeps its own border, the one outline.
pub(crate) fn shadowed(radius: f32, card: impl IntoElement) -> Div {
    let [top, left, bottom, right] = margin_px();
    let place = |d: Div| d.absolute().top(top).left(left).bottom(bottom).right(right);
    div()
        .size_full()
        .relative()
        .child(place(div()).rounded(px(radius)).shadow(panel_shadow()))
        .child(place(div()).child(card))
}

/// The window's root around content that draws its own shadow: the content
/// fills the window less `PANEL_MARGIN`.
pub(crate) fn in_margin(content: impl IntoElement) -> Div {
    let [top, left, bottom, right] = margin_px();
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
    pub(crate) card: Hsla,
    pub(crate) card_border: Hsla,
    /// Warm amber-tinted card surface and border while an approval waits (#206).
    pub(crate) asking_card: Hsla,
    pub(crate) asking_border: Hsla,
    /// Between the rows of a list on a card.
    pub(crate) hairline: Hsla,
    pub(crate) label: Hsla,
    pub(crate) secondary: Hsla,
    /// Resting fill of a plain button.
    pub(crate) control: Hsla,
    pub(crate) control_hover: Hsla,
    pub(crate) accent: Hsla,
    pub(crate) orange: Hsla,
    pub(crate) red: Hsla,
    /// On, connected, running.
    pub(crate) green: Hsla,
    /// Behind Settings' sidebar, and its selected row.
    pub(crate) sidebar: Hsla,
    pub(crate) sidebar_selected: Hsla,
    /// Behind a display image that has no frame yet.
    pub(crate) screen_empty: Hsla,
    /// Covers the user's menu bar on an Agent Display's picture.
    pub(crate) menu_strip: Hsla,
    /// The chosen segment of a segmented control, raised off its track.
    pub(crate) segment: Hsla,
    /// The dimmed layer under a sheet.
    pub(crate) scrim: Hsla,
    pub(crate) sheet: Hsla,
}

/// The palettes, built from hex values.
pub(crate) fn palette(dark: bool) -> Theme {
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

/// Rounds the corners of a live surface using a fixed radius.
pub(crate) fn round_corners(radius: f32, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, (), window: &mut Window, _: &mut App| {
            paint_corners(window, bounds, radius, color);
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// The visible size of a phone's live `frame`: its screen, `screen`
/// pixels big, without the block padding a stream may add at the right
/// and bottom (`phone::visible_frame`).
pub(crate) fn phone_frame_size(frame: &CVPixelBuffer, screen: (u32, u32)) -> Option<(u32, u32)> {
    let (w, h) = (
        u32::try_from(frame.get_width()).ok()?,
        u32::try_from(frame.get_height()).ok()?,
    );
    (w > 0 && h > 0).then(|| agent_screen_model::phone::visible_frame((w, h), screen))
}

/// A phone's live `frame`, fitted into the element's bounds like
/// `ObjectFit::Contain`, showing only the part that is its screen.
pub(crate) fn phone_picture(frame: CVPixelBuffer, screen: (u32, u32)) -> impl IntoElement {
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
    frame: &CVPixelBuffer,
    visible: (u32, u32),
) {
    let scale = f32::from(fit.size.width) / visible.0.max(1) as f32;
    let whole = Bounds::new(
        fit.origin,
        gpui::size(
            px(frame.get_width() as f32 * scale),
            px(frame.get_height() as f32 * scale),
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
    shot: &CVPixelBuffer,
    rects: &[(f32, f32, f32, f32)],
) {
    let scale = f32::from(fit.size.width) / shot.get_width().max(1) as f32;
    let whole = Bounds::new(
        fit.origin,
        gpui::size(
            px(shot.get_width() as f32 * scale),
            px(shot.get_height() as f32 * scale),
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

/// The edge of one corner of an Apple continuous-curvature rounded
/// rectangle (`UIBezierPath(roundedRect:cornerRadius:)`, the shape of an
/// iPhone's screen), as `(along, across)` multiples of the radius from the
/// corner: three cubics from one edge, 1.5287 r from the corner, round to
/// the other. Its curvature grows from zero instead of jumping to 1/r as a
/// quarter circle's does.
const CONTINUOUS_CORNER: [[(f32, f32); 4]; 3] = [
    [
        (1.528_665, 0.0),
        (1.088_493, 0.0),
        (0.868_407, 0.0),
        (0.669_934, 0.065_496),
    ],
    [
        (0.631_494, 0.074_911),
        (0.372_824, 0.169_059),
        (0.169_060, 0.372_824),
        (0.074_912, 0.631_494),
    ],
    [
        (0.065_496, 0.669_934),
        (0.0, 0.868_407),
        (0.0, 1.088_493),
        (0.0, 1.528_665),
    ],
];

/// How far a continuous corner reaches along each edge, in radii.
const CONTINUOUS_REACH: f32 = 1.528_665;

/// The points of one continuous corner of radius `r` at `corner`, whose
/// two edges run along `dx` and `dy` (each +1 or -1), from the point on
/// the horizontal edge to the point on the vertical one.
#[expect(
    clippy::many_single_char_names,
    reason = "Bezier weights a..d over t, as in the standard formula"
)]
#[expect(clippy::cast_precision_loss, reason = "step counts are tiny")]
fn continuous_corner(corner: (f32, f32), (dx, dy): (f32, f32), r: f32) -> Vec<(f32, f32)> {
    const STEPS: usize = 10;
    let at = |(u, v): (f32, f32)| (corner.0 + dx * u * r, corner.1 + dy * v * r);
    let mut out = vec![at(CONTINUOUS_CORNER[0][0])];
    for [p0, c1, c2, p1] in CONTINUOUS_CORNER {
        if out.last() != Some(&at(p0)) {
            out.push(at(p0));
        }
        for step in 1..=STEPS {
            let t = step as f32 / STEPS as f32;
            let m = 1. - t;
            let (a, b, c, d) = (m * m * m, 3. * m * m * t, 3. * m * t * t, t * t * t);
            out.push(at((
                a * p0.0 + b * c1.0 + c * c2.0 + d * p1.0,
                a * p0.1 + b * c1.1 + c * c2.1 + d * p1.1,
            )));
        }
    }
    out
}

/// The radius a continuous corner gets in `bounds`: `r`, or less when the
/// corners' reach would meet on the shorter side.
fn continuous_radius(bounds: Bounds<Pixels>, r: f32) -> f32 {
    let short = f32::from(bounds.size.width)
        .min(f32::from(bounds.size.height))
        .max(0.);
    r.min(short / 2. / CONTINUOUS_REACH).max(0.)
}

/// Each corner of `bounds` as (corner point, direction into the shape).
fn corners_of(bounds: Bounds<Pixels>) -> [((f32, f32), (f32, f32)); 4] {
    let (l, t) = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
    let (r, b) = (
        l + f32::from(bounds.size.width),
        t + f32::from(bounds.size.height),
    );
    [
        ((l, t), (1., 1.)),
        ((r, t), (-1., 1.)),
        ((r, b), (-1., -1.)),
        ((l, b), (1., -1.)),
    ]
}

/// Paints `color` outside an Apple continuous corner of radius `r` at
/// each corner of `bounds`, so a phone's rectangular picture under it
/// takes the shape of its screen.
pub(crate) fn paint_phone_corners(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    r: f32,
    color: Hsla,
) {
    let r = continuous_radius(bounds, r);
    if r <= 0. {
        return;
    }
    for (corner, dir) in corners_of(bounds) {
        let mut path = PathBuilder::fill();
        path.move_to(point(px(corner.0), px(corner.1)));
        for (x, y) in continuous_corner(corner, dir, r) {
            path.line_to(point(px(x), px(y)));
        }
        path.close();
        if let Ok(path) = path.build() {
            window.paint_path(path, color);
        }
    }
}

/// Fills `bounds` in `color` in the shape of a phone's screen: Apple
/// continuous corners of radius `r`.
pub(crate) fn paint_phone_shape(window: &mut Window, bounds: Bounds<Pixels>, r: f32, color: Hsla) {
    let r = continuous_radius(bounds, r);
    let mut path = PathBuilder::fill();
    let mut first = true;
    for (i, (corner, dir)) in corners_of(bounds).into_iter().enumerate() {
        let mut pts = continuous_corner(corner, dir, r);
        // Walk the outline one way round: corners 0 and 2 start on their
        // horizontal edge, 1 and 3 on their vertical one.
        if i % 2 == 0 {
            pts.reverse();
        }
        for (x, y) in pts {
            let p = point(px(x), px(y));
            if first {
                path.move_to(p);
                first = false;
            } else {
                path.line_to(p);
            }
        }
    }
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// [`paint_phone_corners`] over the whole element, for a phone's picture.
pub(crate) fn round_phone_corners(radius: f32, color: Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, (), window: &mut Window, _: &mut App| {
            paint_phone_corners(window, bounds, radius, color);
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Paints `color` outside a quarter circle of radius `r` at each corner of
/// `bounds`, so a rectangular surface under it reads as a rounded one.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the step count is clamped to 12..=32"
)]
#[expect(clippy::cast_precision_loss, reason = "step counts are tiny")]
pub(crate) fn paint_corners(window: &mut Window, bounds: Bounds<Pixels>, r: f32, color: Hsla) {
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

    #[test]
    fn a_continuous_corner_meets_both_edges_smoothly() {
        let r = 50.;
        let pts = continuous_corner((0., 0.), (1., 1.), r);
        let (first, last) = (pts[0], *pts.last().unwrap());
        assert!((first.0 - CONTINUOUS_REACH * r).abs() < 1e-3 && first.1 == 0.);
        assert!(last.0 == 0. && (last.1 - CONTINUOUS_REACH * r).abs() < 1e-3);
        // Mirror-symmetric about the diagonal, and close to a circle's
        // 45° point there (0.2929 r from each edge).
        let mid = pts[pts.len() / 2];
        assert!((mid.0 - mid.1).abs() < 0.01, "{mid:?}");
        assert!((mid.0 / r - 0.2915).abs() < 0.002, "{mid:?}");
        // Each step moves away from the first edge.
        assert!(pts.windows(2).all(|w| w[1].1 >= w[0].1));
        // A radius too big for the box shrinks so corners never overlap.
        let r = continuous_radius(screen(100., 300.), 60.);
        assert!(r * CONTINUOUS_REACH * 2. <= 100.001);
    }

    #[test]
    fn the_padding_of_a_frame_falls_outside_the_picture() {
        // 1290 x 2796 of a 1296 x 2816 frame, fitted into a 430 x 1000 box.
        let fit = fit_contain(screen(430., 1000.), (1290, 2796));
        let scale = f32::from(fit.size.width) / 1290.;
        assert!((f32::from(fit.size.height) - 2796. * scale).abs() < 0.01);
        assert!(f32::from(fit.size.height) <= 1000.);
    }
}
