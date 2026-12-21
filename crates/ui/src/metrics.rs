//! Shared card family metrics, AppKit-measured button sizes, and tabular digits.

use gpui::{FontWeight, Styled, px};

pub const PADDING: f32 = 14.;
pub const GAP: f32 = 8.;
pub const TITLE: f32 = 20.;
/// Two lines of the reason; the tooltip has all of it.
pub const REASON: f32 = 36.;
pub const LABEL: f32 = 16.;
pub const BUTTONS: f32 = ButtonSize::Large.height();
pub const RADIUS: f32 = 18.;
pub const THUMB_RADIUS: f32 = 9.;

/// Push button sizes measured with AppKit on macOS 26 and shared across platforms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonSize {
    Small,
    Regular,
    Large,
}

impl ButtonSize {
    #[must_use]
    pub const fn height(self) -> f32 {
        match self {
            Self::Small => 20.,
            Self::Regular => 24.,
            Self::Large => 28.,
        }
    }

    #[must_use]
    pub const fn radius(self) -> f32 {
        match self {
            Self::Small | Self::Regular => self.height() / 4.,
            Self::Large => self.height() / 2.,
        }
    }

    #[must_use]
    pub const fn font(self) -> f32 {
        match self {
            Self::Small => 11.,
            Self::Regular | Self::Large => 13.,
        }
    }

    /// Apply height, horizontal inset, corner radius, and typography to a button container.
    #[must_use]
    pub fn style<S: Styled>(self, element: S) -> S {
        element
            .h(px(self.height()))
            .px(px(self.height() / 2.))
            .rounded(px(self.radius()))
            .text_size(px(self.font()))
            .font_weight(FontWeight::NORMAL)
    }
}

/// Minutes and seconds: `01:05`.
#[must_use]
pub fn clock(seconds: u64) -> String {
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

/// Digits of one width, so a ticking clock does not jitter.
#[must_use]
pub fn tabular() -> gpui::FontFeatures {
    gpui::FontFeatures::new([(gpui::FontFeatureTag::expect_valid(*b"tnum"), 1)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::continuous_corner::ContinuousCorner;
    use gpui::StyleRefinement;

    #[test]
    fn button_metrics_match_reference_table() {
        let reference = "20 11 10.429 1.5\n24 13 12.253 1.75\n28 13 14.253 4";
        let mut rows = reference.lines();
        for size in [ButtonSize::Small, ButtonSize::Regular, ButtonSize::Large] {
            let row = rows.next().expect("missing reference size");
            let mut values = row.split_whitespace().map(|n| n.parse::<f32>().unwrap());
            let [height, font, inset, diagonal] =
                std::array::from_fn(|_| values.next().expect("incomplete size"));
            let style = size.style(StyleRefinement::default());
            assert_eq!(style.size.height, Some(px(height).into()));
            assert_eq!(style.text.font_size, Some(px(font).into()));
            let padding = Some(px(inset.round()).into());
            assert_eq!(style.padding.left, padding);
            assert_eq!(style.padding.right, padding);
            let r = Some(px(size.radius()).into());
            let corners = style.corner_radii;
            assert_eq!(
                [
                    corners.top_left,
                    corners.top_right,
                    corners.bottom_left,
                    corners.bottom_right
                ],
                [r; 4]
            );
            let corner = ContinuousCorner::fit(size.radius(), height).unwrap();
            let (edge, _) = corner.point(0.5);
            assert!((edge - diagonal).abs() <= 0.25);
        }
    }
}
