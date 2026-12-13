//! Agents: each MCP client with a switch to connect it, broken ones first
//! with their fix, the config for any other client, the test prompt, and
//! bug reports.

use super::widgets::{self, Frame};
use super::{AgentRow, Blocks, Pill, Prompt, Setup, TEST_PROMPT};
use crate::i18n::t;
use crate::mac::native::{self, MenuAction, Native};
use crate::ui::kit::key_button;
use crate::ui::shell::tell;
use crate::ui::theme::Theme;
use agent_screen_model::settings::{self as rules, client_row};
use gpui::{
    AnyElement, FontWeight, Hsla, IntoElement, ParentElement, SharedString, Styled, div,
    prelude::FluentBuilder, px,
};

/// docs/clients.md: each client's config.
pub(super) fn open_client_guide() {
    std::process::Command::new("/usr/bin/open")
        .arg("https://github.com/Fanzzzd/agent-screen/blob/main/docs/clients.md")
        .spawn()
        .ok();
}

/// A client's state in words and its color.
pub(super) fn pill_label(row: &AgentRow, theme: &Theme) -> (&'static str, Hsla) {
    match row.pill {
        Pill::Live => (t("Live now", "已实时连入"), theme.green),
        Pill::Configured if row.restart => (
            t("Configured · restart the app", "已配置，重启后生效"),
            theme.green,
        ),
        Pill::Configured => (
            t(
                "Configured · new sessions pick it up",
                "已配置，新开会话生效",
            ),
            theme.green,
        ),
        Pill::Stale => (t("Old path", "路径已过期"), theme.orange),
        Pill::NotConnected => (t("Not connected", "未接入"), theme.secondary),
        Pill::Invalid => (t("Config can't be read", "配置格式有误"), theme.red),
    }
}

impl Setup {
    pub(super) fn agents_pane(&self, blocks: &mut Blocks, theme: &Theme) {
        blocks.add(Some(widgets::pane_header("Agent", self.connect_all(theme))));
        blocks.add(Some(widgets::pane_status(self.clients_detail(), theme)));
        self.client_groups(blocks, theme);
        blocks.add(widgets::section(
            t("Other MCP Clients", "其他客户端"),
            None,
            vec![self.other_clients_row(theme)],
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
        blocks.add(widgets::section(
            t("Feedback", "反馈"),
            None,
            vec![self.reports_row(theme)],
            None,
            Frame::default(),
            theme,
        ));
    }

    /// Connect All Detected, blue until a client is connected.
    pub(super) fn connect_all(&self, theme: &Theme) -> Option<AnyElement> {
        if self.agents.busy == Some("all") {
            return Some(widgets::busy(t("Connecting…", "正在接入…"), theme));
        }
        let pending = rules::pending(&self.pairs());
        if pending == 0 {
            return None;
        }
        let shell = self.shell.clone();
        Some(
            key_button(
                "setup-connect",
                tf!(
                    "Connect All Detected ({pending})",
                    "一键接入全部 ({pending})"
                ),
                (self.connected() == 0).then_some(theme.accent),
                theme,
                move |cx| tell(&shell, cx, |shell, cx| shell.connect_client(None, cx)),
            )
            .into_any_element(),
        )
    }

    /// What the agents did with the tools, or how many clients were found.
    pub(super) fn clients_detail(&self) -> String {
        match (&self.agent, &self.earlier, &self.agents.rows) {
            (Some(agent), _, _) => tf!("{agent} loaded the tools", "{agent} 已加载工具"),
            (None, _, None) => t("Looking for agent clients…", "正在查找 agent 客户端…").into(),
            (None, _, Some(rows)) if rows.is_empty() => t(
                "No agent client found. Use Other MCP Clients below",
                "未找到 agent 客户端，请使用下方的其他客户端",
            )
            .into(),
            (None, Some((client, day)), _) => tf!(
                "{client} last loaded the tools on {day}",
                "{client} 上次于 {day}加载工具"
            ),
            (None, None, Some(rows)) => tf!(
                "{} found on this Mac",
                "在这台 Mac 上找到 {} 个",
                rows.len()
            ),
        }
    }

    /// Needs Fixing, then every other client in the window's fixed order.
    pub(super) fn client_groups(&self, blocks: &mut Blocks, theme: &Theme) {
        let name = t("MCP Clients", "MCP 客户端");
        let empty = match &self.agents.rows {
            None => Some(t("Looking for agent clients…", "正在查找 agent 客户端…")),
            Some(rows) if rows.is_empty() => Some(t(
                "No agent client found. Use Other MCP Clients below",
                "未找到 agent 客户端，请使用下方的其他客户端",
            )),
            Some(_) => None,
        };
        if let Some(text) = empty {
            blocks.add(widgets::section(
                name,
                None,
                vec![widgets::row().detail(text).render(theme, false)],
                None,
                Frame::default(),
                theme,
            ));
            return;
        }
        let rows = self.rows();
        let groups = rules::groups(&self.pairs(), &self.order);
        blocks.add_with(
            widgets::section(
                t("Needs Fixing", "需要修复"),
                None,
                groups
                    .fixing
                    .iter()
                    .map(|&i| self.client_row(&rows[i], true, theme))
                    .collect(),
                None,
                Frame {
                    title_color: Some(theme.orange),
                    tint: None,
                },
                theme,
            ),
            groups.fixing.iter().map(|&i| client_row(rows[i].id)),
        );
        blocks.add_with(
            widgets::section(
                name,
                None,
                groups
                    .listed
                    .iter()
                    .map(|&i| self.client_row(&rows[i], true, theme))
                    .collect(),
                None,
                Frame::default(),
                theme,
            ),
            groups.listed.iter().map(|&i| client_row(rows[i].id)),
        );
    }

    /// A client's switch, or its fix while it's broken.
    pub(super) fn client_action(&self, row: &AgentRow, theme: &Theme) -> AnyElement {
        let id = row.id;
        if self.agents.busy == Some(id) || (self.agents.busy == Some("all") && row.pill.pending()) {
            return widgets::busy(t("Working…", "正在处理…"), theme);
        }
        let shell = self.shell.clone();
        let element = |name: &str| {
            gpui::ElementId::NamedChild(
                std::sync::Arc::new(gpui::ElementId::Name(SharedString::from(name.to_string()))),
                id.into(),
            )
        };
        match row.pill {
            Pill::Stale => widgets::small_button(
                element("setup-client-fix"),
                t("Fix Path", "修复路径"),
                Some(theme.orange),
                theme,
                move |cx| {
                    tell(&shell, cx, move |shell, cx| {
                        shell.connect_client(Some(id), cx);
                    });
                },
            ),
            Pill::Invalid => widgets::small_button(
                element("setup-client-show"),
                t("Show File…", "显示文件…"),
                Some(theme.orange),
                theme,
                move |cx| tell(&shell, cx, move |shell, _| shell.reveal_config(id)),
            ),
            pill => {
                let on = pill.connected();
                widgets::toggle(
                    element("setup-client"),
                    row.name,
                    on,
                    theme.accent,
                    theme,
                    move |cx| {
                        tell(&shell, cx, move |shell, cx| {
                            if on {
                                shell.disconnect_client(id, cx);
                            } else {
                                shell.connect_client(Some(id), cx);
                            }
                        });
                    },
                )
            }
        }
    }

    /// A client: its dot, name and state, an error under them, and its
    /// switch or fix when `action`.
    pub(super) fn client_row(&self, row: &AgentRow, action: bool, theme: &Theme) -> AnyElement {
        let (label, color) = pill_label(row, theme);
        let flash = action && self.flashing(&client_row(row.id));
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .when(action, |d| d.px(px(14.)).py(px(8.)).rounded(px(12.)))
            .when(!action, |d| d.py(px(1.)))
            .when(flash, |d| {
                d.bg(theme.accent.opacity(0.15))
                    .shadow(vec![gpui::BoxShadow {
                        color: theme.accent,
                        offset: gpui::point(px(0.), px(0.)),
                        blur_radius: px(0.),
                        spread_radius: px(1.5),
                        inset: true,
                    }])
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .min_w_0()
                            .child(widgets::dot(7., color))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(row.name),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(color)
                                    .child(label),
                            ),
                    )
                    .when_some(row.error.clone(), |d, error| {
                        d.child(
                            div()
                                .pl(px(13.))
                                .text_size(px(11.))
                                .text_color(theme.orange)
                                .child(error),
                        )
                    }),
            )
            .when(action, |d| d.child(self.client_action(row, theme)))
            .into_any_element()
    }

    /// Any other MCP client: the config to copy, in each format, and the
    /// guide.
    pub(super) fn other_clients_row(&self, theme: &Theme) -> AnyElement {
        use agent_screen_mcp::install::Snippet;
        let copied = self.agents.copied;
        let copy = |id: &'static str, kind: Snippet, label: &'static str| {
            let shell = self.shell.clone();
            widgets::small_button(
                id,
                if copied == Some(kind) {
                    t("Copied", "已复制")
                } else {
                    label
                },
                None,
                theme,
                move |cx| tell(&shell, cx, move |shell, cx| shell.copy_snippet(kind, cx)),
            )
        };
        let buttons = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .mt(px(6.))
            .child(copy("setup-copy-json", Snippet::Json, "JSON"))
            .child(copy("setup-copy-opencode", Snippet::OpenCode, "OpenCode"))
            .child(copy("setup-copy-toml", Snippet::Toml, "TOML"))
            .child(copy(
                "setup-copy-command",
                Snippet::Command,
                t("Command", "命令"),
            ))
            .child(div().w(px(6.)))
            .child(widgets::link(
                "setup-client-guide",
                t("Client Guide…", "客户端说明…"),
                theme,
                |_| open_client_guide(),
            ));
        widgets::row()
            .detail(t(
                "Copy the server's config in the format your client takes",
                "按客户端的格式复制服务器配置",
            ))
            .extra(buttons)
            .render(theme, false)
    }

    /// The first thing to ask an agent, until one loads the tools; then
    /// green. `force` shows it waiting even while hidden, for the wizard.
    pub(super) fn prompt_row(&self, force: bool, theme: &Theme) -> Option<AnyElement> {
        let prompt = match &self.agents.prompt {
            Prompt::Hidden if force => Prompt::Waiting {
                copied: self.agents.prompt_copied,
            },
            Prompt::Hidden => return None,
            other => other.clone(),
        };
        let shell = self.shell.clone();
        let (detail, action) = match prompt {
            Prompt::Done(agent) => (
                tf!(
                    "{agent} is using Agent Screen",
                    "{agent} 已在使用 Agent Screen"
                ),
                widgets::done(t("Working", "已生效"), theme),
            ),
            Prompt::Waiting { copied } => (
                t(
                    "Paste it into a new agent session",
                    "粘贴到新的 agent 会话中",
                )
                .to_string(),
                key_button(
                    "setup-copy-prompt",
                    if copied {
                        t("Copied", "已复制")
                    } else {
                        t("Copy", "复制")
                    },
                    (!copied).then_some(theme.accent),
                    theme,
                    move |cx| tell(&shell, cx, super::super::shell::Shell::copy_test_prompt),
                )
                .into_any_element(),
            ),
            Prompt::Hidden => return None,
        };
        Some(
            widgets::row()
                .title(TEST_PROMPT())
                .detail(detail)
                .action(action)
                .render(theme, false),
        )
    }

    /// Agents' bug reports: each waits on a card for the user, or not.
    fn reports_row(&self, theme: &Theme) -> AnyElement {
        let on = self.reports_on;
        widgets::row()
            .title(t("Bug Reports", "问题报告"))
            .detail(if on {
                t(
                    "Agents' reports wait on a card for your review",
                    "Agent 的报告先显示在卡片上供你审阅",
                )
            } else {
                t(
                    "Agents only show you their report, with no review card",
                    "Agent 仅向你展示报告，不弹出审阅卡片",
                )
            })
            .action(widgets::toggle(
                "setup-reports",
                t("Bug Reports", "问题报告"),
                on,
                theme.accent,
                theme,
                |_| native::send(Native::Menu(MenuAction::ToggleReports)),
            ))
            .render(theme, false)
    }
}
