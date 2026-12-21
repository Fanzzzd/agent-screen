//! Visual palette for the Linux GPUI Viewer and Peek overlay, aligned with Agent Screen's
//! dark and light surfaces.

use gpui::{Hsla, WindowAppearance, rgb, rgba};

#[derive(Clone, Copy)]
pub(crate) struct Theme {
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
    pub(crate) fn for_appearance(appearance: WindowAppearance) -> Self {
        let dark = matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        if dark {
            Self {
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
                screen_empty: rgba(0x0000_0059).into(),
            }
        } else {
            Self {
                card: rgb(0x00f7_f7f9).into(),
                card_border: rgba(0x0000_001f).into(),
                asking_card: rgb(0x00ff_f7eb).into(),
                asking_border: rgba(0xe07b_00b3).into(),
                hairline: rgba(0x0000_0012).into(),
                label: rgb(0x001c_1c1e).into(),
                secondary: rgb(0x0063_6366).into(),
                control: rgba(0x0000_000d).into(),
                control_hover: rgba(0x0000_001a).into(),
                accent: rgb(0x0000_7aff).into(),
                orange: rgb(0x00d9_7706).into(),
                red: rgb(0x00d7_0015).into(),
                green: rgb(0x0024_8a3d).into(),
                screen_empty: rgba(0x0000_0012).into(),
            }
        }
    }
}
