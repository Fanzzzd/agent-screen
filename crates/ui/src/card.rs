//! Shared floating card anatomy: dialog container, title row, reason text,
//! label row, and button row used by macOS floating cards and Windows approval popups.

use crate::hint::{HINT_DELAY, hint};
use crate::metrics::{BUTTONS, GAP, LABEL, PADDING, RADIUS, TITLE, tabular};
use crate::theme::Theme;
use gpui::{
    FontWeight, Hsla, InteractiveElement, ParentElement, Role, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px, svg,
};

/// The card family's title row: an icon, one line of semibold text, and an optional
/// pill badge that says the card waits for the user.
#[must_use]
pub fn title_row(
    icon: &'static str,
    color: Hsla,
    title: impl Into<SharedString>,
    badge: Option<SharedString>,
) -> gpui::Div {
    div()
        .flex_none()
        .h(px(TITLE))
        .flex()
        .items_center()
        .gap(px(7.))
        .child(svg().path(icon).flex_none().size(px(15.)).text_color(color))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(13.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.into()),
        )
        .when_some(badge, |d, badge_label| {
            d.child(
                div()
                    .flex_none()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(6.))
                    .bg(color.opacity(0.16))
                    .text_color(color)
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .whitespace_nowrap()
                    .child(badge_label),
            )
        })
}
/// The same approval order, disabled state and click guard in every Input Queue surface.
pub fn approval_actions(
    theme: &Theme,
    t: crate::viewer::Translate,
    can_approve: bool,
    decorate: impl Fn(&'static str, gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div>,
    answer: impl Fn(bool, &mut gpui::App) + 'static,
) -> gpui::Div {
    let answer = std::rc::Rc::new(answer);
    let allow = answer.clone();
    let action = |id, label, tone| decorate(id, crate::button(id, label, tone, theme));
    button_row()
        .child(
            action("input-allow", t("Allow", "允许"), crate::Tone::Orange)
                .flex_1()
                .when(!can_approve, |d| {
                    let why = t(
                        "Unavailable. Hand control back first.",
                        "暂不可用。请先交还控制。",
                    );
                    d.opacity(0.5)
                        .aria_description(why)
                        .tooltip(move |_, cx| hint(why, cx))
                })
                .on_click(move |_, _, cx| {
                    if can_approve {
                        allow(true, cx);
                    }
                }),
        )
        .child(
            action("input-decline", t("Not Now", "暂不"), crate::Tone::Plain)
                .px(px(16.))
                .on_click(move |_, _, cx| answer(false, cx)),
        )
}

/// The card family's floating dialog container: full-size rounded card with
/// border and padding. `asking` switches to the warm amber asking tint and border.
#[must_use]
pub fn dialog(
    id: &'static str,
    title: impl Into<SharedString>,
    asking: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .role(Role::Dialog)
        .aria_label(title.into())
        .size_full()
        .flex()
        .flex_col()
        .gap(px(GAP))
        .p(px(PADDING - 1.))
        .bg(if asking {
            theme.asking_card
        } else {
            theme.card
        })
        .border_2()
        .border_color(if asking {
            theme.asking_border
        } else {
            theme.card_border
        })
        .rounded(px(RADIUS))
        .text_color(theme.label)
}

/// The card family's fixed-height action-button row.
#[must_use]
pub fn button_row() -> gpui::Div {
    div().h(px(BUTTONS)).flex_none().flex().gap(px(8.))
}

/// The card family's reason: up to two lines, the rest in its hover tooltip.
#[must_use]
pub fn reason_text(id: &'static str, reason: String, zh: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .relative()
        .flex_none()
        .text_size(px(12.5))
        .line_height(px(if zh { 17. } else { 18. }))
        .line_clamp(2)
        .text_ellipsis()
        .tooltip({
            let reason = reason.clone();
            move |_, cx| hint(reason.clone(), cx)
        })
        .tooltip_show_delay(HINT_DELAY)
        .child(reason)
}

/// The secondary line under the picture: the display on the left and a tabular
/// clock or step label on the right.
#[must_use]
pub fn label_row(
    label: impl Into<SharedString>,
    right: Option<String>,
    theme: &Theme,
) -> gpui::Div {
    div()
        .flex_none()
        .h(px(LABEL))
        .flex()
        .justify_between()
        .gap(px(12.))
        .text_size(px(11.))
        .line_height(px(LABEL))
        .text_color(theme.secondary)
        .child(div().min_w_0().truncate().child(label.into()))
        .when_some(right, |d, right| {
            d.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .font_features(tabular())
                    .child(right),
            )
        })
}

/// A thin bar showing how far a download or install has come.
#[must_use]
pub fn progress_bar(progress: f32, theme: &Theme) -> gpui::Div {
    div()
        .w_full()
        .flex_none()
        .h(px(4.))
        .rounded_full()
        .bg(theme.label.opacity(0.1))
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .rounded_full()
                .bg(theme.accent)
                .w(gpui::relative(progress.clamp(0.0, 1.0))),
        )
}
