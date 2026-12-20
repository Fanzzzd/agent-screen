//! The card family's parts: title row, reason, label row and the painted-button registry.

use super::{
    BUTTONS, Badge, GAP, HINT_DELAY, LABEL, PADDING, RADIUS, TITLE, Tone, button, hint, tabular,
};
use crate::i18n::t;
use crate::model::DisplayId;
use crate::num::to_f32;
use crate::ui::theme::Theme;
use gpui::{
    Bounds, InteractiveElement, IntoElement, ObjectFit, ParentElement, Pixels, Role, SharedString,
    StatefulInteractiveElement, Styled, canvas, div, prelude::FluentBuilder, px, surface, svg,
};
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;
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

/// The family's floating dialog container: full-size rounded card with
/// border and padding. `asking` switches to the asking card's tint and border.
pub(crate) fn dialog(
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

/// The family's fixed-height action-button row.
pub(crate) fn button_row() -> gpui::Div {
    div().h(px(BUTTONS)).flex_none().flex().gap(px(8.))
}

/// Rounded live thumbnail container for a display, showing the captured frame
/// when Screen Recording is granted or a waiting placeholder otherwise.
/// The mask covers the picture and its overlays. Add strokes afterwards.
pub(crate) fn display_thumb(
    id: DisplayId,
    frame: Option<CFRetained<CVPixelBuffer>>,
    fit: (f32, f32),
    theme: &Theme,
    surround: gpui::Hsla,
    overlays: impl FnOnce(gpui::Div) -> gpui::Div,
) -> gpui::Div {
    let picture = match frame.filter(|_| crate::mac::permissions::last().screen) {
        Some(frame) => surface(frame)
            .object_fit(ObjectFit::Contain)
            .size_full()
            .into_any_element(),
        None => crate::ui::peek::waiting(id, 10.5).into_any_element(),
    };
    div()
        .relative()
        .w(px(fit.0))
        .h(px(fit.1))
        .rounded(px(super::THUMB_RADIUS))
        .overflow_hidden()
        .bg(theme.screen_empty)
        .child(picture)
        .map(overlays)
        .child(super::corner_mask(super::THUMB_RADIUS, surround))
}

/// The family's reason: up to two lines, the rest in its tooltip.
pub(crate) fn reason_text(id: &'static str, reason: String, zh: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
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
            let [top, left, _, _] = super::Panel::Floating.margin().map(|m| px(to_f32(m)));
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
