//! Shared Light and Dark color tokens and pure layout geometry helpers.

use gpui::{Bounds, Hsla, Pixels, Window, WindowAppearance, point, px, rgb, rgba};
use std::cell::Cell;

/// A small count (rows, steps, tiles) as `f32`; counts past `u16::MAX`
/// saturate, far beyond anything laid out.
#[must_use]
pub fn count_f32(count: usize) -> f32 {
    f32::from(u16::try_from(count).unwrap_or(u16::MAX))
}

/// A count as `f64`; counts past `u32::MAX` saturate.
#[must_use]
pub fn count_f64(count: usize) -> f64 {
    f64::from(u32::try_from(count).unwrap_or(u32::MAX))
}

/// A measure rounded up to a whole count, at least zero.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to zero or more and bounded by screen geometry"
)]
#[must_use]
pub fn ceil_count(value: f32) -> usize {
    value.max(0.).ceil() as usize
}

/// Semantic color palette shared across macOS, Windows, and Linux.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    /// Whether this palette targets a dark appearance.
    pub dark: bool,
    /// The card behind the Viewer, Peek, and Settings surfaces.
    pub card: Hsla,
    pub card_border: Hsla,
    /// Warm amber-tinted card surface and border while an approval waits.
    pub asking_card: Hsla,
    pub asking_border: Hsla,
    /// Between the rows of a list on a card.
    pub hairline: Hsla,
    pub label: Hsla,
    pub secondary: Hsla,
    /// Resting fill of a plain button or grouped row card.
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
    /// Tactile keycap (`<kbd>`) fill, border and 1 px bottom edge.
    pub kbd_bg: Hsla,
    pub kbd_border: Hsla,
    pub kbd_shadow: Hsla,
}

impl Theme {
    /// Opaque window canvas color for full desktop shell windows (Windows / Linux).
    #[must_use]
    pub fn window_bg(&self) -> Hsla {
        if self.dark {
            rgb(0x0016_1618).into()
        } else {
            self.card
        }
    }

    /// Elevated card surface color inside opaque desktop shell windows.
    #[must_use]
    pub fn elevated_card(&self) -> Hsla {
        if self.dark {
            self.card
        } else {
            rgb(0x00ff_ffff).into()
        }
    }

    /// Crisp dark ink for text/icons rendered on amber/orange fills.
    #[must_use]
    pub fn on_orange() -> Hsla {
        rgb(0x0028_1900).into()
    }

    /// Crisp white ink for text/icons rendered on solid accent/green/red fills.
    #[must_use]
    pub fn on_solid() -> Hsla {
        gpui::white()
    }
}

/// Build the canonical Light or Dark palette from hex values.
#[must_use]
pub fn palette(dark: bool) -> Theme {
    if dark {
        Theme {
            dark: true,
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
            kbd_bg: rgb(0x002b_2b2f).into(),
            kbd_border: rgba(0xffff_ff22).into(),
            kbd_shadow: rgba(0x0000_0099).into(),
        }
    } else {
        Theme {
            dark: false,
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
            kbd_bg: rgb(0x00ff_ffff).into(),
            kbd_border: rgba(0x0000_001e).into(),
            kbd_shadow: rgba(0x0000_0016).into(),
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

/// Resolve the active [`Theme`] from a GPUI [`WindowAppearance`].
#[must_use]
pub fn theme_for_appearance(appearance: WindowAppearance) -> Theme {
    let dark = matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );
    let mut theme = palette(dark);
    if let Some((light, night)) = ACCENT.with(Cell::get) {
        theme.accent = if dark { night } else { light };
    }
    theme
}

/// Resolve the active [`Theme`] from a GPUI [`Window`].
#[must_use]
pub fn theme(window: &Window) -> Theme {
    theme_for_appearance(window.appearance())
}

/// A phone screen's corner radius as a share of its shorter side.
#[must_use]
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
/// at most under half the shorter side.
#[must_use]
pub fn phone_screen_radius(ratio: f32, bounds: Bounds<Pixels>) -> f32 {
    let short = f32::from(bounds.size.width)
        .min(f32::from(bounds.size.height))
        .max(0.0);
    (short * ratio).max(4.0).min(short * 0.45)
}

/// `visible` (w, h) scaled to fit `bounds`, centered.
#[expect(
    clippy::cast_precision_loss,
    reason = "pixel sizes stay far below 2^24, where f32 is exact"
)]
#[must_use]
pub fn fit_contain(bounds: Bounds<Pixels>, visible: (u32, u32)) -> Bounds<Pixels> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(w: f32, h: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(0.)), gpui::size(px(w), px(h)))
    }

    #[test]
    fn phone_screen_too_small_for_corners_gets_no_panic() {
        for (w, h) in [(0., 0.), (0., 400.), (6., 13.), (-3., 10.), (f32::NAN, 10.)] {
            let r = phone_screen_radius(0.122, screen(w, h));
            assert!(r.is_nan() || r <= 4.0, "{w}x{h}: {r}");
        }
        assert_eq!(phone_screen_radius(0.122, screen(8., 100.)), 3.6);
        assert_eq!(phone_screen_radius(0.122, screen(20., 100.)), 4.0);
        assert!((phone_screen_radius(0.122, screen(428., 930.)) - 52.216).abs() < 0.01);
    }

    #[test]
    fn light_and_dark_palettes_report_appearance_flag() {
        assert!(!theme_for_appearance(WindowAppearance::Light).dark);
        assert!(theme_for_appearance(WindowAppearance::Dark).dark);
        assert!(theme_for_appearance(WindowAppearance::VibrantDark).dark);
    }
}
