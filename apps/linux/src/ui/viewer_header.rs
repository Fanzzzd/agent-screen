//! Viewer header bar: display switcher pills, Takeover / Hand-back CTA,
//! Takeover-gated clipboard sync buttons, and End Display action.

use super::Viewer;
use crate::core::ui_api::UiDisplaySnapshot;
use crate::linux::input::MouseButton as LinuxMouseButton;
use crate::ui::i18n::t;
use crate::ui::theme::Theme;
use agent_screen_model::model::DisplayId;
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};

impl Viewer {
    pub(super) fn render_header(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let tabs = self.render_display_tabs(theme, cx);
        let actions = self.render_header_actions(theme, cx);
        div()
            .flex_none()
            .h(px(50.0))
            .px(px(14.0))
            .border_b_1()
            .border_color(theme.hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(tabs)
            .child(actions)
            .into_any_element()
    }

    fn render_display_tabs(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let mut tabs = div().flex().items_center().gap(px(6.0));
        for disp in &self.displays {
            let id = disp.id;
            let is_active = Some(id) == self.selected_id;
            let dot = if disp.help_reason.is_some() {
                theme.orange
            } else if disp.in_takeover {
                theme.green
            } else {
                theme.accent
            };
            tabs = tabs.child(
                div()
                    .id(gpui::ElementId::NamedInteger("tab".into(), u64::from(id)))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(8.0))
                    .bg(if is_active {
                        theme.control_hover
                    } else {
                        theme.control
                    })
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_display(Some(id), window, cx);
                    }))
                    .child(div().w(px(7.0)).h(px(7.0)).rounded(px(4.0)).bg(dot))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(theme.label)
                            .child(disp.label.clone()),
                    ),
            );
        }
        tabs
    }

    fn render_header_actions(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let mut actions = div().flex().items_center().gap(px(8.0));
        let Some(disp) = self.current_display().cloned() else {
            return actions;
        };
        let id = disp.id;
        let status_text = if disp.help_reason.is_some() {
            t("Help Requested", "请求协助")
        } else if disp.in_takeover {
            t("You are in control", "已接管")
        } else {
            t("Agent working", "Agent 运行中")
        };
        actions = actions.child(
            div()
                .text_size(px(12.0))
                .text_color(theme.secondary)
                .child(status_text),
        );

        if disp.in_takeover {
            actions = actions
                .child(
                    action_button(
                        "paste-clip",
                        t("Paste -> Display", "粘贴到屏幕"),
                        theme.control,
                        theme.label,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.paste_host_clipboard(id, cx);
                    })),
                )
                .child(
                    action_button(
                        "copy-clip",
                        t("Copy -> Host", "复制到本机"),
                        theme.control,
                        theme.label,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.copy_display_clipboard(id, window, cx);
                    })),
                )
                .child(
                    action_button(
                        "hand-back",
                        t("Let Agent Continue", "交还给 Agent"),
                        theme.accent,
                        gpui::rgb(0x00ff_ffff).into(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.core.ui_hand_back(id).ok();
                        this.displays = this.core.ui_snapshots();
                        this.password_focused = false;
                        cx.notify();
                    })),
                );
        } else {
            actions = actions.child(
                action_button(
                    "take-over",
                    t("Take Over", "接管屏幕"),
                    theme.accent,
                    gpui::rgb(0x00ff_ffff).into(),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    this.core.ui_take_over(id).ok();
                    this.displays = this.core.ui_snapshots();
                    cx.notify();
                })),
            );
        }

        actions.child(
            action_button(
                "end-display",
                t("End", "结束"),
                theme.red,
                gpui::rgb(0x00ff_ffff).into(),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.core.ui_end_display(id).ok();
                this.sync_displays(this.core.ui_snapshots(), window, cx);
            })),
        )
    }
}

fn action_button(
    id: &'static str,
    label: &'static str,
    bg: gpui::Hsla,
    fg: gpui::Hsla,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px(px(10.0))
        .py(px(5.0))
        .rounded(px(7.0))
        .bg(bg)
        .text_size(px(12.0))
        .text_color(fg)
        .cursor_pointer()
        .child(SharedString::from(label))
}

pub(super) fn pick_selected(
    displays: &[UiDisplaySnapshot],
    preferred: Option<DisplayId>,
) -> Option<DisplayId> {
    if let Some(id) = preferred
        && displays.iter().any(|d| d.id == id)
    {
        return Some(id);
    }
    displays
        .iter()
        .find(|d| d.help_reason.is_some())
        .or_else(|| displays.first())
        .map(|d| d.id)
}

pub(super) const fn map_mouse_button(button: MouseButton) -> Option<LinuxMouseButton> {
    match button {
        MouseButton::Left => Some(LinuxMouseButton::Left),
        MouseButton::Right => Some(LinuxMouseButton::Right),
        MouseButton::Middle => Some(LinuxMouseButton::Middle),
        MouseButton::Navigate(_) => None,
    }
}

pub(super) const fn gpui_mods(m: gpui::Modifiers) -> agent_screen_model::keychord::Modifiers {
    agent_screen_model::keychord::Modifiers {
        control: m.control,
        alt: m.alt,
        shift: m.shift,
        command: m.platform,
        function: false,
    }
}
