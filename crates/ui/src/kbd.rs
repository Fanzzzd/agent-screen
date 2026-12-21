//! Tactile shortcut keycap (`<kbd>`) badges for keyboard chords.

use crate::theme::Theme;
use gpui::{
    BoxShadow, Div, FontWeight, ParentElement, SharedString, Styled, div, point,
    prelude::FluentBuilder, px,
};

/// One physical keycap in a shortcut chord.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Keycap {
    pub label: &'static str,
    pub pressed: bool,
    /// Optically raise baseline punctuation glyphs (such as `.`) to sit centered.
    pub lift_glyph: bool,
}

fn kbd(cap: Keycap, theme: &Theme) -> Div {
    let (bg, border, fg, shadow) = if cap.pressed {
        (
            theme.red.opacity(0.16),
            theme.red.opacity(0.65),
            theme.red,
            Vec::new(),
        )
    } else {
        (
            theme.kbd_bg,
            theme.kbd_border,
            theme.label,
            vec![BoxShadow {
                color: theme.kbd_shadow,
                offset: point(px(0.), px(1.)),
                blur_radius: px(0.),
                spread_radius: px(0.),
                inset: false,
            }],
        )
    };
    div()
        .flex_none()
        .min_w(px(22.))
        .h(px(22.))
        .px(px(5.))
        .rounded(px(5.5))
        .flex()
        .items_center()
        .justify_center()
        .bg(bg)
        .border_1()
        .border_color(border)
        .shadow(shadow)
        .when(cap.pressed, |d| d.mt(px(1.)))
        .text_size(if cap.lift_glyph { px(13.) } else { px(11.) })
        .line_height(px(11.))
        .font_weight(if cap.lift_glyph {
            FontWeight::BOLD
        } else {
            FontWeight::MEDIUM
        })
        .text_color(fg)
        .child(
            div()
                .when(cap.lift_glyph, |d| d.pb(px(3.5)))
                .child(SharedString::from(cap.label)),
        )
}

/// Render a horizontal sequence of keycaps joined by `+` separators.
#[must_use]
pub fn kbd_chord(keys: &[Keycap], theme: &Theme) -> Div {
    let mut group = div().flex_none().flex().items_center().gap(px(3.));
    for (idx, &cap) in keys.iter().enumerate() {
        if idx > 0 {
            group = group.child(
                div()
                    .flex_none()
                    .text_size(px(10.))
                    .text_color(theme.secondary.opacity(0.55))
                    .child("+"),
            );
        }
        group = group.child(kbd(cap, theme));
    }
    group
}
