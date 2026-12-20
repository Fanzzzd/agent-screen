//! Color palette and spacing tokens for the Windows GPUI desktop shell.

use gpui::{Hsla, WindowAppearance, rgb, rgba};

/// Theme palette resolved from the host window appearance (light or dark).
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub bg: Hsla,
    pub card: Hsla,
    pub card_border: Hsla,
    pub asking_card: Hsla,
    pub asking_border: Hsla,
    pub hairline: Hsla,
    pub label: Hsla,
    pub secondary: Hsla,
    pub control: Hsla,
    pub control_hover: Hsla,
    pub accent: Hsla,
    pub orange: Hsla,
    pub red: Hsla,
    pub green: Hsla,
    pub screen_empty: Hsla,
}

impl Theme {
    /// Resolve light or dark palette from GPUI's current [`WindowAppearance`].
    pub fn from_appearance(appearance: WindowAppearance) -> Self {
        let dark = matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        Self::palette(dark)
    }

    /// Build the Windows shell palette directly for dark or light mode.
    pub fn palette(dark: bool) -> Self {
        if dark {
            Self {
                bg: rgb(0x0014_1518).into(),
                card: rgb(0x001e_1f24).into(),
                card_border: rgba(0xffff_ff22).into(),
                asking_card: rgb(0x002b_2317).into(),
                asking_border: rgba(0xff9f_0ab8).into(),
                hairline: rgba(0xffff_ff14).into(),
                label: rgb(0x00f5_f5f7).into(),
                secondary: rgb(0x009a_9ca4).into(),
                control: rgba(0xffff_ff18).into(),
                control_hover: rgba(0xffff_ff2b).into(),
                accent: rgb(0x000a_84ff).into(),
                orange: rgb(0x00ff_9f0a).into(),
                red: rgb(0x00ff_453a).into(),
                green: rgb(0x0030_d158).into(),
                screen_empty: rgb(0x000e_0f12).into(),
            }
        } else {
            Self {
                bg: rgb(0x00f4_f5f8).into(),
                card: rgb(0x00ff_ffff).into(),
                card_border: rgba(0x0000_001a).into(),
                asking_card: rgb(0x00ff_f8ec).into(),
                asking_border: rgba(0xd977_06a0).into(),
                hairline: rgba(0x0000_0012).into(),
                label: rgb(0x0018_191c).into(),
                secondary: rgb(0x005d_616b).into(),
                control: rgba(0x0000_000d).into(),
                control_hover: rgba(0x0000_0019).into(),
                accent: rgb(0x0000_67c0).into(),
                orange: rgb(0x00c2_6d00).into(),
                red: rgb(0x00c4_2b1c).into(),
                green: rgb(0x000f_7b0f).into(),
                screen_empty: rgb(0x00e6_e8ee).into(),
            }
        }
    }
}
