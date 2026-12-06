//! Overview: what needs the user, with its fix, and a line per area that
//! leads to its pane.

use super::autonomy::mode_line;
use super::permissions::notifications_detail;
use super::widgets::{self, Frame};
use super::{Blocks, Setup, mode_name};
use crate::i18n::t;
use crate::mac::notify;
use crate::ui::theme::Theme;
use agent_screen_model::autonomy::Mode;
use agent_screen_model::settings::{self as rules, Attention, Pane};
use gpui::{
    AnyElement, FontWeight, IntoElement, ParentElement, SharedString, Styled, div,
    prelude::FluentBuilder, px,
};

impl Setup {
    pub(super) fn overview(&self, blocks: &mut Blocks, theme: &Theme) {
        blocks.add(Some(widgets::pane_header(t("Overview", "概览"), None)));
        blocks.add(Some(widgets::pane_status(self.header_status(), theme)));
        let attention = self.attention_rows(theme);
        if !attention.is_empty() {
            let n = attention.len();
            blocks.add(widgets::section(
                tf!("Needs You · {n}", "需要处理 · {n}"),
                None,
                attention,
                None,
                Frame {
                    title_color: Some(theme.orange),
                    tint: None,
                },
                theme,
            ));
        }
        blocks.add(widgets::section(
            t("Status", "当前状态"),
            None,
            vec![
                self.permissions_summary(theme),
                self.clients_summary(theme),
                self.autonomy_summary(theme),
                self.displays_summary(theme),
            ],
            None,
            Frame::default(),
            theme,
        ));
        if let Some(prompt) = self.prompt_row(false, theme) {
            blocks.add(widgets::section(
                t("Try It", "试一试"),
                None,
                vec![prompt],
                None,
                Frame::default(),
                theme,
            ));
        }
    }

    fn header_status(&self) -> String {
        match self.agent.clone() {
            Some(agent) => tf!(
                "{agent} loaded Agent Screen's tools. Ask your agent to create a display: its apps run there, off your screen.",
                "{agent} 已加载 Agent Screen 的工具。让 agent 创建显示器，它的 app 将在其中运行，不占用你的屏幕。"
            ),
            None if !self.registered.is_empty() || self.connected() > 0 => t(
                "Start a new agent session and ask it to create a display. Its apps run there, off your screen.",
                "新建一个 agent 会话，让它创建显示器。它的 app 将在其中运行，不占用你的屏幕。",
            )
            .into(),
            None => t(
                "Connect your agent, then ask it to create a display.",
                "先接入 agent，再让它创建显示器。",
            )
            .into(),
        }
    }

    /// Needs You: faults, conflicts and denials, each with its fix; a
    /// click on the row leads to its pane.
    fn attention_rows(&self, theme: &Theme) -> Vec<AnyElement> {
        let pairs = self.pairs();
        let rows = self.rows();
        rules::attention(&self.facts(), &pairs)
            .into_iter()
            .map(|item| {
                let pane = item.pane();
                let rid = item.row(&pairs);
                let base = widgets::row().top().nav(
                    SharedString::from(format!("setup-attention-{rid}")),
                    self.jump_to(pane, rid.clone()),
                );
                let (color, row) = match item {
                    Attention::Client(i) => {
                        let client = &rows[i];
                        let (label, color) = super::agents::pill_label(client, theme);
                        let title = div()
                            .flex()
                            .gap(px(6.))
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_height(px(21.))
                            .child(client.name)
                            .child(div().text_color(color).child(label))
                            .into_any_element();
                        let row = base.title_el(title).action(self.client_action(client, theme));
                        let row = match (&client.error, client.pill) {
                            (Some(error), _) => row.note(error.clone(), theme.orange),
                            (None, super::Pill::Invalid) => row.detail(t(
                                "Agent Screen can't read its config and left it as it is",
                                "无法读取其配置，Agent Screen 未作改动",
                            )),
                            (None, _) => row.detail(t(
                                "Its config points to an old copy of Agent Screen",
                                "配置指向旧位置的 Agent Screen",
                            )),
                        };
                        (color, row)
                    }
                    Attention::Notifications => (
                        theme.orange,
                        base.title(t("Notifications", "通知"))
                            .detail(notifications_detail(notify::Auth::Denied))
                            .action(self.notifications_action(theme)),
                    ),
                    Attention::Spaces => (
                        theme.orange,
                        base.title(t("Displays Have Separate Spaces", "显示器具有单独的空间"))
                            .detail(t(
                                "Off: switching desktops moves agents' windows away",
                                "已关闭：切换桌面会移走 agent 的窗口",
                            ))
                            .action(self.spaces_action(theme)),
                    ),
                    Attention::AeroSpace => (
                        theme.orange,
                        base.title(t(
                            "Keep AeroSpace Off Agent Displays",
                            "让 AeroSpace 忽略 Agent 显示器",
                        ))
                        .detail(self.aerospace_detail())
                        .action(self.aerospace_action(theme)),
                    ),
                    Attention::Park => {
                        let shell = self.shell.clone();
                        (
                            theme.orange,
                            base.title(t("Side of Your Screens", "放在屏幕哪一侧"))
                                .detail(super::park_detail(self.park, self.uc_recommended).0)
                                .action(
                                    widgets::key_button(
                                        "setup-park-auto",
                                        t("Switch to Auto", "切为自动"),
                                        Some(theme.orange),
                                        theme,
                                        move |cx| {
                                            crate::ui::shell::tell(&shell, cx, |shell, cx| {
                                                shell.choose_park(
                                                    agent_screen_model::arrangement::ParkChoice::Auto,
                                                    cx,
                                                );
                                            })
                                        },
                                    )
                                    .into_any_element(),
                                ),
                        )
                    }
                    Attention::ColorSync => (
                        theme.orange,
                        base.title(t("Smooth Display Changes", "流畅切换显示器"))
                            .detail(self.colorsync_detail())
                            .action(self.colorsync_action(theme)),
                    ),
                };
                row.lead(widgets::dot(8., color).mt(px(7.)))
                    .render(theme, false)
            })
            .collect()
    }

    fn notifications_action(&self, theme: &Theme) -> AnyElement {
        let shell = self.shell.clone();
        widgets::key_button(
            "setup-attention-notifications-open",
            t("Open Settings…", "打开设置…"),
            Some(theme.orange),
            theme,
            move |cx| crate::ui::shell::tell(&shell, cx, |shell, _| shell.allow_notifications()),
        )
        .into_any_element()
    }

    fn permissions_summary(&self, theme: &Theme) -> AnyElement {
        let (detail, action) = if !self.status.complete() || self.restart {
            (
                t(
                    "Screen Recording or Accessibility needs you",
                    "录屏或辅助功能需要你处理",
                ),
                widgets::state(t("Off", "未开启"), theme.orange),
            )
        } else {
            let detail = if self.notifications == notify::Auth::Allowed {
                t(
                    "Screen Recording, Accessibility and Notifications are on",
                    "录屏、辅助功能和通知已开启",
                )
            } else {
                t(
                    "Screen Recording and Accessibility are on",
                    "录屏和辅助功能已开启",
                )
            };
            let action = if self.notifications == notify::Auth::Denied {
                widgets::state(t("Notifications off", "通知已关闭"), theme.orange)
            } else {
                widgets::done(t("On", "已开启"), theme)
            };
            (detail, action)
        };
        widgets::row()
            .title(t("Permissions", "权限"))
            .detail(detail)
            .action(action)
            .nav("setup-overview-permissions", self.go_to(Pane::Permissions))
            .render(theme, true)
    }

    fn clients_summary(&self, theme: &Theme) -> AnyElement {
        let rows = self.rows();
        let connected: Vec<_> = rows.iter().filter(|r| r.pill.connected()).collect();
        let others = rows
            .iter()
            .filter(|r| r.pill == super::Pill::NotConnected)
            .count();
        let action = if !connected.is_empty() {
            if others > 0 {
                widgets::busy(
                    tf!("{others} not connected", "另有 {others} 个未接入"),
                    theme,
                )
            } else {
                div().into_any_element()
            }
        } else {
            widgets::key_button(
                "setup-overview-connect",
                t("Connect", "接入"),
                Some(theme.accent),
                theme,
                self.go_to(Pane::Agents),
            )
            .into_any_element()
        };
        // In the Agent pane's order, so live clients come first.
        let list: Vec<AnyElement> = rules::groups(&self.pairs(), &self.order)
            .listed
            .into_iter()
            .filter(|&i| rows[i].pill.connected())
            .take(3)
            .map(|i| self.client_row(&rows[i], false, theme))
            .collect();
        div()
            .flex()
            .flex_col()
            .child(
                widgets::row()
                    .title(t("MCP Clients", "MCP 客户端"))
                    .detail(self.clients_detail())
                    .action(action)
                    .nav("setup-overview-agents", self.go_to(Pane::Agents))
                    .render(theme, true),
            )
            .when(!list.is_empty(), |d| {
                d.child(div().px(px(14.)).pb(px(10.)).mt(px(-4.)).children(list))
            })
            .into_any_element()
    }

    fn autonomy_summary(&self, theme: &Theme) -> AnyElement {
        let mut row = widgets::row()
            .title(t("Autonomy", "自主模式"))
            .detail(mode_line(self.autonomy));
        if self.unrestricted {
            row = row.note(
                t("No restrictions is on", "“不拦截任何弹窗与 app”已开启"),
                theme.red,
            );
        }
        if self.user_displays {
            row = row.note(
                t("Agents may use your screens", "允许 agent 使用你的屏幕"),
                theme.orange,
            );
        }
        let yolo = self.autonomy == Mode::Yolo;
        row.action(widgets::state(
            mode_name(self.autonomy),
            if yolo { theme.red } else { theme.label },
        ))
        .nav("setup-overview-autonomy", self.go_to(Pane::Autonomy))
        .render(theme, true)
    }

    fn displays_summary(&self, theme: &Theme) -> AnyElement {
        let n = self.displays.len();
        let row = widgets::row().title(t("Agent Displays", "Agent 显示器"));
        let row = if n == 0 {
            row.detail(t(
                "None open. An agent creates one when it needs a screen.",
                "暂无。Agent 需要屏幕时会自己创建。",
            ))
        } else {
            row.action(widgets::busy(tf!("{n} open", "{n} 块"), theme))
        };
        let list = self.displays.iter().map(|d| {
            let color = d.tone.color(theme);
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .py(px(1.))
                .min_w_0()
                .child(widgets::dot(7., color))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(d.label.clone()),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.))
                        .text_color(color)
                        .child(d.status.clone()),
                )
        });
        div()
            .flex()
            .flex_col()
            .child(
                row.nav("setup-overview-displays", self.go_to(Pane::Displays))
                    .render(theme, true),
            )
            .when(n > 0, |d| {
                d.child(div().px(px(14.)).pb(px(10.)).mt(px(-4.)).children(list))
            })
            .into_any_element()
    }
}
