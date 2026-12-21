//! Shared desktop shell chrome: semantic status pills, notice banners,
//! empty-state cards, and aspect-preserving display preview bezels.

use crate::elevation;
use crate::theme::Theme;
use gpui::{
    AnyElement, Div, FontWeight, Hsla, ParentElement, SharedString, Styled, div,
    prelude::FluentBuilder, px, rgb, svg,
};

/// Semantic color family for status badges and inline banners.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BadgeTone {
    Neutral,
    Accent,
    Green,
    Orange,
    Red,
}

impl BadgeTone {
    /// Resolve `(background, border, foreground)` for Light and Dark modes.
    #[must_use]
    pub fn colors(self, theme: &Theme) -> (Hsla, Hsla, Hsla) {
        let (base, fg_override) = match self {
            Self::Neutral => (theme.label, Some(theme.secondary)),
            Self::Accent => (theme.accent, None),
            Self::Green => (theme.green, None),
            Self::Orange => (theme.orange, (!theme.dark).then(|| rgb(0x00a8_5700).into())),
            Self::Red => (theme.red, None),
        };
        let bg_alpha = if theme.dark { 0.18 } else { 0.12 };
        let border_alpha = if theme.dark { 0.34 } else { 0.28 };
        (
            base.opacity(bg_alpha),
            base.opacity(border_alpha),
            fg_override.unwrap_or(base),
        )
    }
}

/// Compact pill status badge with an optional SVG icon.
#[must_use]
pub fn status_badge(
    label: impl Into<SharedString>,
    icon: Option<&'static str>,
    tone: BadgeTone,
    theme: &Theme,
) -> Div {
    let (bg, border, fg) = tone.colors(theme);
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(5.))
        .px(px(9.))
        .py(px(3.))
        .rounded_full()
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_size(px(11.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .whitespace_nowrap()
        .when_some(icon, |d, path| {
            d.child(svg().path(path).flex_none().size(px(12.)).text_color(fg))
        })
        .child(label.into())
}

/// Elevated notice / alert strip with icon, wrapping text, and optional trailing controls.
#[must_use]
pub fn notice_banner(
    tone: BadgeTone,
    icon: &'static str,
    message: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    theme: &Theme,
) -> Div {
    let (bg, border, fg) = tone.colors(theme);
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(12.))
        .py(px(9.))
        .rounded(px(10.))
        .bg(bg)
        .border_1()
        .border_color(border)
        .child(svg().path(icon).flex_none().size(px(15.)).text_color(fg))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.label)
                .child(message.into()),
        )
        .children(trailing)
}

/// Centered empty-state card with an accent icon badge, title, body, and optional command chip.
#[must_use]
pub fn empty_state(
    icon: &'static str,
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
    chip: Option<SharedString>,
    theme: &Theme,
) -> Div {
    div()
        .w_full()
        .max_w(px(460.))
        .p(px(26.))
        .rounded(px(14.))
        .bg(theme.elevated_card())
        .border_1()
        .border_color(theme.card_border)
        .shadow(elevation::card())
        .flex()
        .flex_col()
        .items_center()
        .gap(px(10.))
        .child(
            div()
                .size(px(42.))
                .rounded(px(10.))
                .bg(theme.accent.opacity(0.12))
                .flex()
                .items_center()
                .justify_center()
                .child(svg().path(icon).size(px(20.)).text_color(theme.accent)),
        )
        .child(
            div()
                .text_size(px(14.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.label)
                .child(title.into()),
        )
        .child(
            div()
                .text_size(px(12.5))
                .line_height(px(19.))
                .text_color(theme.secondary)
                .text_center()
                .child(body.into()),
        )
        .when_some(chip, |d, text| {
            d.child(
                div()
                    .mt(px(4.))
                    .px(px(12.))
                    .py(px(6.))
                    .rounded(px(8.))
                    .bg(theme.control)
                    .border_1()
                    .border_color(theme.hairline)
                    .text_size(px(11.5))
                    .text_color(theme.secondary)
                    .child(text),
            )
        })
}

/// Dark monitor bezel frame used to present live virtual display thumbnails or Viewer streams.
#[must_use]
pub fn display_bezel(content: AnyElement, radius: f32, border_color: Hsla, theme: &Theme) -> Div {
    div()
        .relative()
        .overflow_hidden()
        .rounded(px(radius))
        .bg(theme.screen_empty)
        .border_1()
        .border_color(border_color)
        .flex()
        .items_center()
        .justify_center()
        .child(content)
}
