//! Viewer header bar backed by `agent_screen_ui`: display switcher pills,
//! semantic status badge, Takeover / Hand-back CTA, Takeover-gated clipboard
//! sync buttons, and restrained End Display action.

use super::Viewer;
use crate::core::ui_api::UiDisplaySnapshot;
use crate::linux::input::MouseButton as LinuxMouseButton;
use crate::ui::i18n::t;
use agent_screen_model::model::DisplayId;
use agent_screen_ui::{BadgeTone, ButtonSize, Theme, Tone, icon_button, status_badge, widgets};
use gpui::{
    AnyElement, Context, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Role, StatefulInteractiveElement, Styled, div, px,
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
            let dot_color = if disp.help_reason.is_some() {
                theme.orange
            } else if disp.in_takeover {
                theme.green
            } else {
                theme.accent
            };
            let hover_bg = theme.control_hover;
            tabs = tabs.child(
                div()
                    .id(gpui::ElementId::NamedInteger("tab".into(), u64::from(id)))
                    .role(Role::Button)
                    .aria_label(disp.label.clone())
                    .h(px(ButtonSize::Regular.height()))
                    .px(px(10.0))
                    .rounded(px(8.0))
                    .bg(if is_active {
                        theme.accent
                    } else {
                        theme.control
                    })
                    .hover(move |s| {
                        if is_active {
                            s.bg(theme.accent)
                        } else {
                            s.bg(hover_bg)
                        }
                    })
                    .active(|s| s.opacity(0.75))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_display(Some(id), window, cx);
                    }))
                    .child(widgets::dot(
                        7.0,
                        if is_active {
                            Theme::on_solid()
                        } else {
                            dot_color
                        },
                    ))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(if is_active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::MEDIUM
                            })
                            .text_color(if is_active {
                                Theme::on_solid()
                            } else {
                                theme.label
                            })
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
        let (status_text, status_tone, status_icon) = if disp.help_reason.is_some() {
            (
                t("Help Requested", "请求协助"),
                BadgeTone::Orange,
                Some("icons/alert.svg"),
            )
        } else if disp.in_takeover {
            (
                t("You are in control", "已接管"),
                BadgeTone::Green,
                Some("icons/hand.svg"),
            )
        } else {
            (t("Agent working", "Agent 运行中"), BadgeTone::Accent, None)
        };
        actions = actions.child(status_badge(status_text, status_icon, status_tone, theme));

        if disp.in_takeover {
            actions = actions
                .child(
                    icon_button(
                        "paste-clip",
                        t("Paste → Display", "粘贴到屏幕"),
                        Some("icons/give.svg"),
                        Tone::Plain,
                        ButtonSize::Regular,
                        theme,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.paste_host_clipboard(id, cx);
                    })),
                )
                .child(
                    icon_button(
                        "copy-clip",
                        t("Copy → Host", "复制到本机"),
                        Some("icons/take-back.svg"),
                        Tone::Plain,
                        ButtonSize::Regular,
                        theme,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.copy_display_clipboard(id, window, cx);
                    })),
                )
                .child(
                    icon_button(
                        "hand-back",
                        t("Let Agent Continue", "交还给 Agent"),
                        Some("icons/play.svg"),
                        Tone::Green,
                        ButtonSize::Regular,
                        theme,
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
                icon_button(
                    "take-over",
                    t("Take Over", "接管屏幕"),
                    Some("icons/hand.svg"),
                    Tone::Accent,
                    ButtonSize::Regular,
                    theme,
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
            icon_button(
                "end-display",
                t("End", "结束"),
                Some("icons/stop.svg"),
                Tone::Stop,
                ButtonSize::Regular,
                theme,
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.core.ui_end_display(id).ok();
                this.sync_displays(this.core.ui_snapshots(), window, cx);
            })),
        )
    }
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
