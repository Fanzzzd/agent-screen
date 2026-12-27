//! Rows of the Add Device card: phones, mesh suggestions and connection tips.

use super::mesh_suggest::MeshSuggestion;
use super::{GUIDE_ROW, ROW_H, SECTION_HEADER, release_window_keys};
use crate::i18n::t;
use crate::ui::kit::ButtonSize;
use crate::ui::shell::{Dismissal, Shell, tell};
use crate::ui::theme::Theme;
use agent_screen_model::phone::{PhoneId, PhoneSession};
use gpui::{
    InteractiveElement, IntoElement, MouseButton, ParentElement, Role, SharedString,
    StatefulInteractiveElement, Styled, WeakEntity, div, prelude::FluentBuilder, px, svg,
};

pub(super) struct PhoneRowData {
    id: PhoneId,
    label: String,
    platform: &'static str,
    available: bool,
}

impl PhoneRowData {
    pub(super) fn from_session(p: &PhoneSession) -> Self {
        Self {
            id: p.info.id.clone(),
            label: p.label(),
            platform: t(
                p.info.platform.display_name_en(),
                p.info.platform.display_name_zh(),
            ),
            available: p.info.available,
        }
    }
}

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
    let add_aria = SharedString::from(format!("Add {}", item.title));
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
                        .child(item.detail),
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
                .map(|d| ButtonSize::Small.style(d))
                .flex()
                .items_center()
                .bg(theme.label.opacity(0.08))
                .hover(|s| s.bg(theme.control_hover))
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
                .child(t("Add", "添加")),
        )
}

pub(super) fn removed_device_row(
    row: PhoneRowData,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement {
    let restore_id = row.id.clone();
    let shell = shell.clone();
    let restore_aria = SharedString::from(format!("Add {}", row.label));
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
                .child(
                    svg()
                        .path("icons/phone.svg")
                        .size(px(13.))
                        .flex_none()
                        .text_color(theme.secondary),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.label)
                        .child(row.label),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.5))
                        .text_color(theme.secondary)
                        .child(row.platform),
                ),
        )
        .child(
            div()
                .id(gpui::ElementId::Name(
                    format!("restore-phone-{}", row.id).into(),
                ))
                .role(Role::Button)
                .aria_label(restore_aria)
                .map(|d| ButtonSize::Small.style(d))
                .flex()
                .items_center()
                .bg(theme.accent)
                .hover(|s| s.opacity(0.88))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(gpui::white())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    release_window_keys(window, cx);
                    let pid = restore_id.clone();
                    tell(&shell, cx, move |shell, cx| shell.restore_phone(&pid, cx));
                })
                .child(t("Add", "添加")),
        )
}

pub(super) fn active_device_row(
    row: PhoneRowData,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement {
    let open_id = row.id.clone();
    let remove_id = row.id.clone();
    let open_shell = shell.clone();
    let remove_shell = shell.clone();
    let dot = if row.available {
        theme.green
    } else {
        theme.orange
    };
    let open_aria = SharedString::from(format!("Open {}", row.label));
    let available = row.available;
    div()
        .flex_none()
        .h(px(ROW_H))
        .px(px(8.))
        .rounded(px(8.))
        .bg(theme.control)
        .hover(|s| s.bg(theme.control_hover))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .id(gpui::ElementId::Name(
                    format!("open-phone-{}", row.id).into(),
                ))
                .role(Role::Button)
                .aria_label(open_aria)
                .min_w_0()
                .flex_1()
                .flex()
                .items_center()
                .gap(px(6.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    release_window_keys(window, cx);
                    let pid = open_id.clone();
                    tell(&open_shell, cx, move |shell, cx| {
                        shell.dismiss_device_card(cx);
                        shell.select_phone(pid, cx);
                    });
                })
                .child(div().flex_none().size(px(6.)).rounded_full().bg(dot))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.label)
                        .child(row.label),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.5))
                        .text_color(theme.secondary)
                        .child(row.platform),
                )
                .when(!available, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .text_size(px(10.))
                            .text_color(theme.orange)
                            .child(t("Setup needed", "待设置")),
                    )
                }),
        )
        .child(
            div()
                .id(gpui::ElementId::Name(
                    format!("card-remove-phone-{}", row.id).into(),
                ))
                .role(Role::Button)
                .aria_label(t("Remove Device", "移除设备"))
                .tooltip(|_, cx| crate::ui::shell::hint(t("Remove Device", "移除设备"), cx))
                .tooltip_show_delay(crate::ui::shell::HINT_DELAY)
                .size(px(20.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(theme.control_hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    release_window_keys(window, cx);
                    let pid = remove_id.clone();
                    tell(&remove_shell, cx, move |shell, cx| {
                        shell.dismiss(Dismissal::Phone(pid), cx);
                    });
                })
                .child(
                    svg()
                        .path("icons/close.svg")
                        .size(px(9.))
                        .text_color(theme.secondary),
                ),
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
                .map(|d| ButtonSize::Small.style(d))
                .flex()
                .items_center()
                .bg(theme.control)
                .hover(|s| s.bg(theme.control_hover))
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
