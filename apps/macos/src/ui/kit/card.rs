//! The card family's parts: title row, reason, label row and the painted-button registry.

use super::{Badge, HINT_DELAY, LABEL, TITLE, Tone, button, hint, tabular};
use crate::i18n::t;
use crate::ui::theme::to_f32;
use crate::ui::theme::{self, Theme};
use gpui::{
    Bounds, InteractiveElement, IntoElement, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement, Styled, canvas, div, prelude::FluentBuilder, px, svg,
};
use std::cell::RefCell;
use std::collections::HashMap;

/// The family's title row: an icon, one line of semibold text, and an optional
/// badge that says the card waits for the user (#206).
pub(crate) fn title_row(
    icon: &'static str,
    color: gpui::Hsla,
    title: String,
    badge: Option<Badge>,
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
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(title),
        )
        .when_some(badge, |d, badge| {
            d.child(
                div()
                    .flex_none()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(px(6.))
                    .bg(color.opacity(0.16))
                    .text_color(color)
                    .text_size(px(10.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .whitespace_nowrap()
                    .child(match badge {
                        Badge::Approval => t("Approval needed", "待批准"),
                        Badge::Waiting => t("Waiting for you", "待处理"),
                    }),
            )
        })
}

/// The family's reason: up to two lines, the rest in its tooltip.
pub(crate) fn reason_text(reason: String, zh: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id("help-reason")
        .relative()
        .flex_none()
        .text_size(px(12.5))
        .line_height(px(if zh { 17. } else { 18. }))
        // Without an ellipsis GPUI puts the rest of the text on the last
        // line, past the card's edge.
        .line_clamp(2)
        .text_ellipsis()
        .tooltip({
            let reason = reason.clone();
            move |_, cx| hint(reason.clone(), cx)
        })
        .tooltip_show_delay(HINT_DELAY)
        .child(reason)
}

/// The secondary line under the picture: the display, and on the right
/// the step or the idle clock.
pub(crate) fn label_row(label: String, right: Option<String>, theme: &Theme) -> gpui::Div {
    div()
        .flex_none()
        .h(px(LABEL))
        .flex()
        .justify_between()
        .gap(px(12.))
        .text_size(px(11.))
        .line_height(px(LABEL))
        .text_color(theme.secondary)
        .child(div().min_w_0().truncate().child(label))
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

/// A pill button that records where it was painted; see `painted_buttons`.
pub(crate) fn card_button(
    id: &'static str,
    title: impl Into<SharedString>,
    tone: Tone,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    button(id, title, tone, theme).child(painted(id))
}

/// Records its parent's bounds under `id` at each paint.
pub(crate) fn painted(id: &'static str) -> impl IntoElement {
    canvas(
        move |bounds, _, _| {
            // From the card's corner: its window has a margin around it
            // for the card's shadow.
            let [top, left, _, _] = theme::PANEL_MARGIN.map(|m| px(to_f32(m)));
            let bounds = Bounds::new(bounds.origin - gpui::point(left, top), bounds.size);
            PAINTED.with(|b| b.borrow_mut().insert(id, bounds));
        },
        |_, (), _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

thread_local! {
    /// Each card button's bounds in the card at its last paint, for the
    /// debug check that every button fits the card.
    static PAINTED: RefCell<HashMap<&'static str, Bounds<Pixels>>> =
        RefCell::new(HashMap::new());
}

/// A card starts a render: only what it draws reports its bounds.
pub(crate) fn forget_painted() {
    PAINTED.with(|b| b.borrow_mut().clear());
}

/// Where button `id` was last painted on the card, in points from its
/// corner.
pub(crate) fn painted_button(id: &str) -> Option<Bounds<Pixels>> {
    PAINTED.with(|b| b.borrow().get(id).copied())
}

/// The buttons as last painted: id and `[x, y, w, h]` in points from the
/// card's corner. Only what the last render drew is listed.
pub(crate) fn painted_buttons() -> Vec<(&'static str, [f32; 4])> {
    PAINTED.with(|b| {
        b.borrow()
            .iter()
            .map(|(id, b)| {
                let r = [b.origin.x, b.origin.y, b.size.width, b.size.height].map(f32::from);
                (*id, r)
            })
            .collect()
    })
}
