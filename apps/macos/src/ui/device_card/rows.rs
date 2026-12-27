//! Rows of the Add Device card: phones, mesh suggestions and connection tips.

use super::mesh_suggest::MeshSuggestion;
use super::{GUIDE_ROW, ROW_H, SECTION_HEADER, release_window_keys};
use crate::i18n::t;
use crate::ui::shell::{Shell, tell};
use crate::ui::theme::Theme;

use gpui::{
    InteractiveElement, IntoElement, MouseButton, ParentElement, Role, SharedString,
    StatefulInteractiveElement, Styled, WeakEntity, div, prelude::FluentBuilder, px,
};

pub(super) fn section_label(text: &'static str, theme: &Theme) -> impl IntoElement {
    div()
        .h(px(SECTION_HEADER))
        .flex()
        .items_center()
        .text_size(px(10.5))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme.secondary)
        .child(text)
}

pub(super) fn mesh_suggestion_row(
    item: MeshSuggestion,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement {
    let endpoint = item.endpoint;
    let shell = shell.clone();
    let add_aria = SharedString::from(tf!("Connect {}", "连接 {}", item.title));
    let dot_color = if item.online {
        theme.green
    } else {
        theme.secondary.opacity(0.45)
    };
    let title_color = if item.online {
        theme.label
    } else {
        theme.secondary
    };
    div()
        .flex_none()
        .h(px(ROW_H))
        .px(px(8.))
        .rounded(px(8.))
        .bg(theme.control)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().flex_none().size(px(6.)).rounded_full().bg(dot_color))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(title_color)
                        .child(item.title),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.))
                        .text_color(theme.secondary)
                        .child(format!("{} · {}", item.badge, item.detail)),
                )
                .when(!item.online, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .px(px(4.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(theme.label.opacity(0.06))
                            .text_size(px(9.5))
                            .text_color(theme.secondary)
                            .child(t("Offline", "离线")),
                    )
                }),
        )
        .child(
            div()
                .id(gpui::ElementId::Name(item.id.into()))
                .role(Role::Button)
                .aria_label(add_aria)
                .flex_none()
                .px(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .bg(theme.label.opacity(0.08))
                .hover(|s| s.bg(theme.control_hover))
                .text_size(px(10.5))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.label)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    release_window_keys(window, cx);
                    let ep = endpoint.clone();
                    tell(&shell, cx, move |shell, cx| shell.add_remote_phone(ep, cx));
                })
                .tooltip(move |_, cx| {
                    crate::ui::shell::hint(
                        match item.badge {
                            "EraMesh" => t("Connect over EraMesh", "通过 EraMesh 连接"),
                            "Tailscale" => t("Connect over Tailscale", "通过 Tailscale 连接"),
                            _ => t("Connect remote device", "连接远程设备"),
                        },
                        cx,
                    )
                })
                .tooltip_show_delay(crate::ui::shell::HINT_DELAY)
                .child(t("Connect", "连接")),
        )
}

pub(super) struct GuideAction {
    pub(super) id: &'static str,
    pub(super) label: &'static str,
    pub(super) on_click: Box<dyn Fn(&mut gpui::App)>,
}

pub(super) fn guide_row(
    title: &'static str,
    detail: &'static str,
    action: Option<GuideAction>,
    theme: &Theme,
) -> impl IntoElement {
    div()
        .h(px(GUIDE_ROW))
        .px(px(8.))
        .py(px(6.))
        .rounded(px(8.))
        .bg(theme.label.opacity(0.04))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .flex_col()
                .justify_center()
                .gap(px(1.))
                .child(
                    div()
                        .text_size(px(11.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.label)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .line_height(px(13.5))
                        .line_clamp(2)
                        .text_ellipsis()
                        .text_color(theme.secondary)
                        .child(detail),
                ),
        )
        .children(action.map(|action| {
            let on_click = action.on_click;
            div()
                .id(action.id)
                .role(Role::Button)
                .aria_label(action.label)
                .flex_none()
                .px(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .bg(theme.control)
                .hover(|s| s.bg(theme.control_hover))
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.label)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    release_window_keys(window, cx);
                    on_click(cx);
                })
                .child(action.label)
        }))
}
