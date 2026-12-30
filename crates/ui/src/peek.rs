//! Peek's thumbnail strip, selection ring, and two-line caption.
use crate::Theme;
use gpui::prelude::FluentBuilder;
use gpui::{
    AnyElement, Div, InteractiveElement, ParentElement, Role, Stateful, StatefulInteractiveElement,
    Styled, div, px,
};

pub const TILE_WIDTH: f32 = 208.;
pub const THUMB_HEIGHT: f32 = 130.;
pub const LABEL_HEIGHT: f32 = 38.;
pub const PADDING: f32 = 10.;
pub const SPACING: f32 = 10.;
pub const RADIUS: f32 = 18.;
pub const TILE_RADIUS: f32 = RADIUS - PADDING;
#[must_use]
pub fn thumb_height(tile: f32) -> f32 {
    tile * THUMB_HEIGHT / TILE_WIDTH
}

pub fn strip(theme: &Theme) -> Stateful<Div> {
    div()
        .id("card")
        .flex()
        .gap(px(SPACING))
        .p(px(PADDING - 1.))
        .bg(theme.card)
        .border_1()
        .border_color(theme.card_border)
        .rounded(px(RADIUS))
}

pub struct Tile {
    pub id: u64,
    pub label: String,
    pub status: AnyElement,
    pub badge: Option<AnyElement>,
    pub active: bool,
    pub focused: bool,
    pub width: f32,
}

pub fn tile(
    parts: Tile,
    theme: &Theme,
    picture: Div,
    overlay: Option<AnyElement>,
    open: impl Fn(&mut gpui::Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let Tile {
        id,
        label,
        status,
        badge,
        active,
        focused,
        width,
    } = parts;
    let group = format!("tile-{id}");
    // Open in the Viewer: a full ring. Reached with the arrow keys: a
    // fainter one.
    let ring = if active {
        theme.accent
    } else if focused {
        theme.accent.opacity(0.6)
    } else {
        gpui::transparent_black()
    };
    let ringed = active || focused;

    let ring = div()
        .absolute()
        .inset_0()
        .rounded(px(TILE_RADIUS))
        .border(px(if ringed { 2. } else { 0. }))
        .border_color(ring)
        .when(!ringed, |ring| {
            ring.group_hover(group.clone(), |s| {
                s.border(px(1.5)).border_color(theme.label.opacity(0.55))
            })
        });
    div()
        .id(gpui::ElementId::Integer(id))
        .group(group.clone())
        .role(Role::Button)
        .aria_label(label.clone())
        .w(px(width))
        .flex_none()
        .flex()
        .flex_col()
        .active(|s| s.opacity(0.7))
        .on_click(move |_, window, cx| open(window, cx))
        .child(
            div()
                .w_full()
                .h(px(thumb_height(width)))
                .flex()
                .items_center()
                .justify_center()
                .child(picture.child(ring).children(overlay)),
        )
        .child(label_row(badge, label, group, status, theme))
}

pub fn label_row(
    recording: Option<AnyElement>,
    label: String,
    group: String,
    status_line: AnyElement,
    theme: &Theme,
) -> Div {
    div()
        .h(px(LABEL_HEIGHT))
        .flex()
        .flex_col()
        .justify_center()
        .items_center()
        .gap(px(1.))
        .child(
            div()
                .max_w_full()
                .flex()
                .items_center()
                .gap(px(4.))
                .children(recording)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.secondary)
                        .group_hover(group, |s| s.text_color(theme.label))
                        .child(label),
                ),
        )
        .child(
            div()
                .max_w_full()
                .flex()
                .justify_center()
                .child(status_line),
        )
}
