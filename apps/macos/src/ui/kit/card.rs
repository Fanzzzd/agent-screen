//! Card family helpers backed by `agent_screen_ui::card`, plus macOS
//! `CVPixelBuffer` thumbnails and the painted-button debug registry.

use super::{Badge, Tone, button};
use crate::i18n::t;
use crate::model::DisplayId;
use crate::num::to_f32;
use crate::ui::theme::Theme;
pub(crate) use agent_screen_ui::card::{button_row, dialog, label_row, progress_bar, reason_text};
use gpui::{
    Bounds, IntoElement, ObjectFit, ParentElement, Pixels, SharedString, Styled, canvas, div,
    prelude::FluentBuilder, px, surface,
};
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;
use std::cell::RefCell;
use std::collections::HashMap;

/// The family's title row: an icon, one line of semibold text, and an optional
/// localized badge that says the card waits for the user.
pub(crate) fn title_row(
    icon: &'static str,
    color: gpui::Hsla,
    title: String,
    badge: Option<Badge>,
) -> gpui::Div {
    let badge_label = badge.map(|kind| {
        SharedString::from(match kind {
            Badge::Approval => t("Approval needed", "待批准"),
            Badge::Waiting => t("Waiting for you", "待处理"),
        })
    });
    agent_screen_ui::card::title_row(icon, color, title, badge_label)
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
    radius: f32,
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
        .rounded(px(radius))
        .overflow_hidden()
        .bg(theme.screen_empty)
        .child(picture)
        .map(overlays)
        .child(super::corner_mask(radius, surround))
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
