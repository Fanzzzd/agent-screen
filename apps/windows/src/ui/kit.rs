//! Thin Windows-localized adapter over `agent_screen_ui` primitives so Windows
//! shares the exact same color tokens, elevation shadows, button metrics,
//! keyboard focus rings, badges, and section cards as macOS and Linux.

use super::state::autonomy_mode_label;
use crate::i18n::t;
use agent_screen_model::autonomy::Mode;
pub use agent_screen_ui::{BadgeTone, ButtonSize, Theme, Tone as ButtonTone};
use agent_screen_ui::{elevation, icon_button, widgets};
use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, FontWeight, Hsla, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Role, SharedString, StatefulInteractiveElement, Styled, Window,
    div, prelude::FluentBuilder as _, px, svg,
};
use std::rc::Rc;

/// Render an embedded SVG icon tinted to `color`.
pub fn icon(path: &'static str, size_px: f32, color: Hsla) -> impl IntoElement {
    svg()
        .path(path)
        .flex_none()
        .size(px(size_px))
        .text_color(color)
}

/// Small solid status dot (delegates to `agent_screen_ui::widgets::dot`).
pub fn dot(size_px: f32, color: Hsla) -> Div {
    widgets::dot(size_px, color)
}

/// Accessible push button backed by `agent_screen_ui::icon_button`.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon_path: Option<&'static str>,
    tone: ButtonTone,
    size: ButtonSize,
    theme: &Theme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<Div> {
    let ring = theme.accent;
    icon_button(id, label, icon_path, tone, size, theme)
        .tab_index(0)
        .focus_visible(move |s| s.shadow(vec![elevation::focus_ring(ring)]))
        .on_click(on_click)
}

/// Compact pill status badge backed by `agent_screen_ui::status_badge`.
pub fn status_badge(
    label: impl Into<SharedString>,
    tone: BadgeTone,
    icon_path: Option<&'static str>,
    theme: &Theme,
) -> Div {
    agent_screen_ui::status_badge(label, icon_path, tone, theme)
}

/// Grouped section card (macOS Settings style) with optional header, hairline-divided rows,
/// and optional footer note.
pub fn section_card(
    title: impl Into<SharedString>,
    subtitle: Option<&'static str>,
    rows: Vec<AnyElement>,
    footer: Option<&'static str>,
    theme: &Theme,
) -> Div {
    let mut header = div().flex().flex_col().gap(px(2.)).px(px(2.)).child(
        div()
            .text_size(px(12.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.label)
            .child(title.into()),
    );
    if let Some(sub) = subtitle {
        header = header.child(
            div()
                .text_size(px(11.5))
                .text_color(theme.secondary)
                .child(sub),
        );
    }

    let mut card = div()
        .rounded(px(12.))
        .bg(theme.elevated_card())
        .border_1()
        .border_color(theme.card_border)
        .shadow(elevation::card())
        .flex()
        .flex_col();

    for (idx, row) in rows.into_iter().enumerate() {
        let mut wrapper = div();
        if idx > 0 {
            wrapper = wrapper.border_t_1().border_color(theme.hairline);
        }
        card = card.child(wrapper.child(row));
    }

    let mut out = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(header)
        .child(card);
    if let Some(foot) = footer {
        out = out.child(
            div()
                .px(px(2.))
                .text_size(px(11.))
                .text_color(theme.secondary)
                .child(foot),
        );
    }
    out
}

/// One structured row inside a [`section_card`]: leading icon badge, title + detail, trailing element.
pub fn setting_row(
    icon_path: &'static str,
    icon_color: Hsla,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    trailing: AnyElement,
    theme: &Theme,
) -> AnyElement {
    div()
        .px(px(14.))
        .py(px(11.))
        .flex()
        .items_center()
        .gap(px(12.))
        .child(
            div()
                .flex_none()
                .size(px(28.))
                .rounded(px(7.))
                .bg(icon_color.opacity(0.14))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(icon_path, 14., icon_color)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.label)
                        .truncate()
                        .child(title.into()),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme.secondary)
                        .truncate()
                        .child(detail.into()),
                ),
        )
        .child(trailing)
        .into_any_element()
}

/// Segmented Autonomy Mode selector (`Ask` / `Auto` / `YOLO`) matching macOS's
/// raised pill control geometry and focus rings.
pub fn segmented_autonomy(
    current: Mode,
    theme: &Theme,
    on_pick: impl Fn(&Mode, &mut Window, &mut App) + 'static,
) -> Div {
    let on_pick = Rc::new(on_pick);
    let modes = [
        (Mode::Ask, "autonomy-seg-ask"),
        (Mode::Auto, "autonomy-seg-auto"),
        (Mode::Yolo, "autonomy-seg-yolo"),
    ];
    let mut track = div()
        .flex()
        .items_center()
        .gap(px(3.))
        .p(px(3.))
        .rounded(px(9.))
        .bg(theme.control)
        .border_1()
        .border_color(theme.hairline);

    for (mode, id) in modes {
        let active = current == mode;
        let label = autonomy_mode_label(mode);
        let ring = theme.accent;
        let active_bg = match mode {
            Mode::Ask => theme.segment,
            Mode::Auto => theme.orange,
            Mode::Yolo => theme.red,
        };
        let active_fg = match mode {
            Mode::Ask => theme.label,
            Mode::Auto => Theme::on_orange(),
            Mode::Yolo => Theme::on_solid(),
        };
        let pick_cb = Rc::clone(&on_pick);

        track = track.child(
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .tab_index(0)
                .flex_1()
                .h(px(26.))
                .px(px(12.))
                .rounded(px(6.5))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .font_weight(if active {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .cursor_pointer()
                .when(active, |d| {
                    d.bg(active_bg)
                        .text_color(active_fg)
                        .shadow(elevation::raised())
                })
                .when(!active, |d| {
                    d.text_color(theme.secondary)
                        .hover(|s| s.bg(theme.control_hover).text_color(theme.label))
                })
                .focus_visible(move |s| s.shadow(vec![elevation::focus_ring(ring)]))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| pick_cb(&mode, window, cx))
                .child(label),
        );
    }
    track
}

/// Inline YOLO confirmation box matching macOS's red confirmation box.
pub fn yolo_confirm_box(
    theme: &Theme,
    on_cancel: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_confirm: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .mt(px(4.))
        .p(px(12.))
        .rounded(px(10.))
        .bg(theme.red.opacity(0.08))
        .shadow(vec![elevation::inset_ring(theme.red.opacity(0.25), 1.)])
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_size(px(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.red)
                .child(icon("icons/alert.svg", 14., theme.red))
                .child(t("Enable YOLO mode?", "确认开启 YOLO 模式？")),
        )
        .child(
            div()
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(theme.secondary)
                .child(t(
                    "Agents can borrow your cursor even while you are active. Protected apps, password fields, and UAC prompts still ask or block. Click Stop anytime to reset to Ask.",
                    "开启后即使您正在操作电脑，Agent 也可以自动借用光标。受保护应用、密码输入框和 UAC 提权仍会拦截或询问。随时点击停止即可恢复询问模式。",
                )),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(8.))
                .child(button(
                    "yolo-cancel",
                    t("Cancel", "取消"),
                    None,
                    ButtonTone::Plain,
                    ButtonSize::Regular,
                    theme,
                    on_cancel,
                ))
                .child(button(
                    "yolo-confirm",
                    t("Turn On YOLO", "确认开启 YOLO"),
                    Some("icons/alert.svg"),
                    ButtonTone::Danger,
                    ButtonSize::Regular,
                    theme,
                    on_confirm,
                )),
        )
}

/// Dismissible status / error notice banner backed by `agent_screen_ui::notice_banner`.
pub fn notice_banner(
    message: impl Into<SharedString>,
    tone: BadgeTone,
    icon_path: &'static str,
    theme: &Theme,
    on_dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let dismiss = div()
        .id("notice-dismiss")
        .role(Role::Button)
        .aria_label(t("Dismiss", "关闭"))
        .flex_none()
        .size(px(22.))
        .rounded(px(6.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.bg(theme.control_hover))
        .on_click(on_dismiss)
        .child(icon("icons/close.svg", 12., theme.secondary))
        .into_any_element();
    agent_screen_ui::notice_banner(tone, icon_path, message, Some(dismiss), theme)
}

/// Centered empty-state card backed by `agent_screen_ui::empty_state`.
pub fn empty_state(
    icon_path: &'static str,
    title: impl Into<SharedString>,
    body: impl Into<SharedString>,
    command_chip: Option<&str>,
    theme: &Theme,
) -> Div {
    div()
        .w_full()
        .py(px(40.))
        .flex()
        .justify_center()
        .child(agent_screen_ui::empty_state(
            icon_path,
            title,
            body,
            command_chip.map(SharedString::from),
            theme,
        ))
}
