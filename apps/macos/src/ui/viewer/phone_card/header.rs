//! The phone card's title bar: name, status and controls.

use super::super::controls::{button, icon_button};
use super::super::{PHONE_HEADER, PHONE_INSET, Viewer, measure};
use crate::i18n::t;
use crate::ui::shell::{Dismissal, tell};
use crate::ui::theme::Theme;
use agent_screen_model::phone::PhoneSession;
use gpui::{
    Hsla, InteractiveElement, MouseButton, ParentElement, StatefulInteractiveElement, Styled, div,
    prelude::FluentBuilder, px,
};

/// The status line under the phone's name, as a display's Viewer says it
/// (`status::Status::of`).
struct PhoneStatus {
    text: String,
    color: Hsla,
    dot: Hsla,
    /// Shown in full on hover: a long reason, or the words the agent relayed.
    hover: Option<String>,
}

fn phone_status(phone: &PhoneSession, agent: &str, theme: &Theme) -> PhoneStatus {
    let platform_label = t(
        phone.info.platform.display_name_en(),
        phone.info.platform.display_name_zh(),
    );
    let is_live = phone.owner.is_some();
    let in_takeover = phone.takeover;
    // The words the agent relayed, on hover, as a display's access line
    // shows them.
    let instruction = phone
        .user_instruction
        .clone()
        .filter(|_| is_live)
        .map(|words| tf!("The agent relayed: “{words}”", "agent 转达：“{words}”"));

    // As a display's Viewer says it (`status::Status::of`).
    let (status_text, status_color, dot_color): (String, Hsla, Hsla) = if in_takeover {
        let text = match &phone.help_reason {
            Some(reason) => tf!(
                "You’re in control. {agent} asked: {reason}",
                "你在操作。{agent} 请你：{reason}"
            ),
            None => tf!(
                "You’re in control. {agent} is waiting to continue.",
                "你在操作，{agent} 在等你交还"
            ),
        };
        (text, theme.accent, theme.accent)
    } else if let Some(reason) = phone.help_reason.as_ref().filter(|_| is_live) {
        (
            tf!("Needs your help: {reason}", "需要你帮助：{reason}"),
            theme.orange,
            theme.orange,
        )
    } else if is_live && phone.user_instruction.is_some() {
        (
            tf!(
                "{agent} is operating on your word",
                "{agent} 按你的指示操控中"
            ),
            theme.secondary,
            theme.accent,
        )
    } else if is_live {
        (
            tf!("{agent} is operating", "{agent} 正在操控"),
            theme.secondary,
            theme.accent,
        )
    } else if phone.info.available {
        (
            tf!("{platform_label} · Live", "{platform_label} · 已连接"),
            theme.secondary,
            theme.green,
        )
    } else {
        (
            tf!(
                "{platform_label} · Setup needed",
                "{platform_label} · 需要配置"
            ),
            theme.orange,
            theme.orange,
        )
    };

    // A long reason doesn't fit one line: it shows in full on hover,
    // as on a display's Viewer; otherwise the relayed words do.
    let hover = if in_takeover || (is_live && phone.help_reason.is_some()) {
        Some(status_text.clone())
    } else {
        instruction
    };
    PhoneStatus {
        text: status_text,
        color: status_color,
        dot: dot_color,
        hover,
    }
}

impl Viewer {
    /// A compact title bar: the name and status on the left, controls on
    /// the right, the last one concentric with the card's top corner.
    pub(super) fn phone_header(
        &self,
        phone: &PhoneSession,
        theme: &Theme,
    ) -> gpui::Stateful<gpui::Div> {
        let label = phone.label();
        let agent = crate::ui::shell::shown_client(phone.agent_name());
        let status = phone_status(phone, &agent, theme);
        // Why the phone didn't take the user's last input, for a few
        // seconds, in place of the status, in full on hover.
        let (status_text, status_color, hover) = match self.phone_notice.clone() {
            Some(notice) => (notice.to_string(), theme.orange, Some(notice.to_string())),
            None => (status.text, status.color, status.hover),
        };
        let dot_color = status.dot;
        let header_row = div()
            .id("phone-header")
            .flex_none()
            .h(px(PHONE_HEADER))
            .pl(px(16.))
            .pr(px(PHONE_INSET))
            .flex()
            .items_center()
            .gap(px(6.))
            // Dragging the header moves the panel, as on a display's Viewer.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .mr(px(4.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().flex_none().size(px(6.)).rounded_full().bg(dot_color))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(px(13.))
                                    .line_height(px(16.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.label)
                                    .truncate()
                                    .child(label),
                            ),
                    )
                    .child(
                        div()
                            .id("phone-status")
                            .min_w_0()
                            .pl(px(12.))
                            .truncate()
                            .text_size(px(11.))
                            .line_height(px(14.))
                            .text_color(status_color)
                            .when_some(hover, |d, words| {
                                d.tooltip(move |_, cx| crate::ui::shell::hint(words.clone(), cx))
                                    .tooltip_show_delay(crate::ui::shell::HINT_DELAY)
                            })
                            .child(status_text),
                    ),
            );

        self.phone_header_buttons(header_row, phone, &agent, theme)
    }

    /// Take Over or Let Continue and Disconnect while an agent holds the
    /// phone, then Remove and Collapse.
    fn phone_header_buttons(
        &self,
        mut header_row: gpui::Stateful<gpui::Div>,
        phone: &PhoneSession,
        agent: &str,
        theme: &Theme,
    ) -> gpui::Stateful<gpui::Div> {
        let is_live = phone.owner.is_some();
        let in_takeover = phone.takeover;
        let pid_primary = phone.info.id.clone();
        let pid_disconnect = phone.info.id.clone();
        let pid_remove = phone.info.id.clone();
        let shell_primary = self.shell.clone();
        let shell_disconnect = self.shell.clone();
        let shell_remove = self.shell.clone();
        let shell_close = self.shell.clone();
        if is_live {
            let (title, icon, prominent) = if in_takeover {
                (
                    tf!("Let {agent} Continue", "让 {agent} 继续"),
                    Some("icons/play.svg"),
                    Some(theme.accent),
                )
            } else if phone.help_reason.is_some() {
                // An open Help Request: Take Over stands out, as on a
                // display's Viewer.
                (
                    t("Take Over", "接手操作").to_string(),
                    Some("icons/hand.svg"),
                    Some(theme.orange),
                )
            } else {
                (
                    t("Take Over", "接手操作").to_string(),
                    Some("icons/hand.svg"),
                    None,
                )
            };
            header_row = header_row.child(
                button("phone-primary", title, icon, prominent, theme, move |cx| {
                    let pid = pid_primary.clone();
                    tell(&shell_primary, cx, move |shell, cx| {
                        if in_takeover {
                            shell.phone_hand_back(&pid, cx);
                        } else {
                            shell.phone_take_over(&pid, cx);
                        }
                    });
                })
                .child(measure("phone-primary")),
            );
            header_row = header_row.child(
                icon_button(
                    "phone-disconnect",
                    "icons/stop.svg",
                    t("Disconnect Agent", "断开 agent 控制"),
                    theme,
                    move |cx| {
                        let pid = pid_disconnect.clone();
                        tell(&shell_disconnect, cx, move |shell, cx| {
                            shell.dismiss(Dismissal::PhoneAgent(pid), cx);
                        });
                    },
                )
                .child(measure("phone-disconnect")),
            );
        }
        header_row = header_row.child(
            icon_button(
                "phone-remove",
                "icons/close.svg",
                t("Remove Device", "移除设备"),
                theme,
                move |cx| {
                    let pid = pid_remove.clone();
                    tell(&shell_remove, cx, move |shell, cx| {
                        shell.dismiss(Dismissal::Phone(pid), cx);
                    });
                },
            )
            .child(measure("phone-remove")),
        );
        header_row = header_row.child(
            icon_button(
                "phone-collapse",
                "icons/chevron-up.svg",
                t("Collapse to Menu Bar", "收起到菜单栏"),
                theme,
                move |cx| {
                    tell(&shell_close, cx, |shell, cx| {
                        shell.close_viewer(crate::ui::shell::By::User, cx);
                    });
                },
            )
            .child(measure("phone-collapse")),
        );
        header_row
    }
}
