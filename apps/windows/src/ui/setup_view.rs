//! Setup & Diagnostics view: Host Readiness checklist, DPAPI-sealed Autonomy
//! Mode with inline YOLO confirmation and rules matrix, and MCP connection guide.

use super::kit::{
    BadgeTone, ButtonSize, ButtonTone, Theme, button, icon, section_card, segmented_autonomy,
    setting_row, status_badge, yolo_confirm_box,
};
use super::state::{UiAction, autonomy_mode_description};
use super::views::WindowsShellView;
use crate::i18n::t;
use agent_screen_model::autonomy::Mode;
use gpui::{AnyElement, Context, Div, FontWeight, IntoElement, ParentElement, Styled, div, px};

impl WindowsShellView {
    pub(super) fn render_setup_tab(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let checks = self.state.diagnostic_checks();
        let icons = [
            "icons/display.svg",
            "icons/tiles.svg",
            "icons/clients.svg",
            "icons/lock.svg",
        ];
        let readiness_rows: Vec<AnyElement> = checks
            .into_iter()
            .enumerate()
            .map(|(idx, check)| {
                let row_icon = icons.get(idx).copied().unwrap_or("icons/overview.svg");
                let color = if check.ok { theme.green } else { theme.orange };
                let trailing = if check.ok {
                    status_badge(
                        t("Ready", "就绪"),
                        BadgeTone::Green,
                        Some("icons/check.svg"),
                        theme,
                    )
                } else {
                    status_badge(
                        t("Action Needed", "需处理"),
                        BadgeTone::Orange,
                        Some("icons/alert.svg"),
                        theme,
                    )
                };
                setting_row(
                    row_icon,
                    color,
                    check.label,
                    check.detail,
                    trailing.into_any_element(),
                    theme,
                )
            })
            .collect();

        let readiness_section = section_card(
            t("Host Readiness", "主机就绪状态"),
            Some(t(
                "All four checks should be green before connecting an MCP agent.",
                "连接 MCP 客户端前，建议确认以下四项均为就绪状态。",
            )),
            readiness_rows,
            None,
            theme,
        );

        let autonomy_section = self.render_autonomy_section(theme, cx);
        let mcp_section = self.render_mcp_section(theme);

        div()
            .flex()
            .flex_col()
            .gap(px(16.))
            .child(readiness_section)
            .child(autonomy_section)
            .child(mcp_section)
    }

    fn render_autonomy_section(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let queue = self.state.queue();
        let current_mode = queue.mode;
        let show_stop = current_mode != Mode::Ask || queue.grant_open;

        let seg = segmented_autonomy(
            current_mode,
            theme,
            cx.listener(|this, mode: &Mode, _, cx| {
                let mode = *mode;
                if mode == Mode::Yolo && this.state.queue().mode != Mode::Yolo {
                    this.trigger(UiAction::RequestYoloConfirm, cx);
                } else {
                    this.trigger(UiAction::SetAutonomyMode(mode), cx);
                }
            }),
        );

        let mut controls_bar = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .child(seg);

        if show_stop {
            controls_bar = controls_bar.child(button(
                "setup-stop-autonomy",
                t("Stop", "停止"),
                Some("icons/stop.svg"),
                ButtonTone::Stop,
                ButtonSize::Regular,
                theme,
                cx.listener(|this, _, _, cx| this.trigger(UiAction::StopAutonomy, cx)),
            ));
        }

        let mut mode_row = div()
            .px(px(14.))
            .py(px(12.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(controls_bar)
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme.secondary)
                    .child(autonomy_mode_description(current_mode)),
            );

        if self.state.confirming_yolo {
            mode_row = mode_row.child(yolo_confirm_box(
                theme,
                cx.listener(|this, _, _, cx| this.trigger(UiAction::CancelYoloConfirm, cx)),
                cx.listener(|this, _, _, cx| this.trigger(UiAction::ConfirmYolo, cx)),
            ));
        }

        let rules_row = render_rules_matrix(theme);

        section_card(
            t("Autonomy Mode", "自主模式"),
            Some(t(
                "Sealed with Windows DPAPI so agents cannot raise their own autonomy.",
                "通过 Windows DPAPI 加密封印，防止 Agent 自行提升权限。",
            )),
            vec![mode_row.into_any_element(), rules_row],
            Some(t(
                "You can also reset to Ask anytime from the Windows system tray.",
                "您也可以随时通过 Windows 系统托盘菜单一键停止并恢复为询问模式。",
            )),
            theme,
        )
    }

    fn render_mcp_section(&self, theme: &Theme) -> Div {
        let pipe = if self.state.snapshot.diagnostics.pipe_endpoint.is_empty() {
            r"\\.\pipe\agent-screen-control-<user>".to_owned()
        } else {
            self.state.snapshot.diagnostics.pipe_endpoint.clone()
        };

        let mcp_row = setting_row(
            "icons/clients.svg",
            theme.accent,
            t("MCP Stdio Command", "MCP 标准输入输出命令"),
            t(
                "Point Claude Code, Codex, or Cursor at: agent-screen-windows.exe mcp",
                "在 Claude Code、Codex 或 Cursor 中配置启动命令：agent-screen-windows.exe mcp",
            ),
            status_badge("stdio", BadgeTone::Accent, None, theme).into_any_element(),
            theme,
        );

        let pipe_row = setting_row(
            "icons/lock.svg",
            theme.green,
            t("Current-User Named Pipe", "当前用户隔离命名管道"),
            pipe,
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(4.))
                .text_size(px(11.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.secondary)
                .child(icon("icons/check.svg", 12., theme.green))
                .child(t("SID ACL", "SID 权限隔离"))
                .into_any_element(),
            theme,
        );

        section_card(
            t("MCP Clients", "MCP 客户端连接"),
            None,
            vec![mcp_row, pipe_row],
            None,
            theme,
        )
    }
}

/// Compact 4-row matrix showing which boundaries stay protected across Ask, Auto, and YOLO.
fn render_rules_matrix(theme: &Theme) -> AnyElement {
    let ask = t("Asks", "询问");
    let runs = t("Runs", "自动");
    let blocked = t("Blocked", "阻止");

    let rows: [(&str, &str, &str, &str); 4] = [
        (
            t("Foreground SendInput loans", "前台 SendInput 借用"),
            ask,
            runs,
            runs,
        ),
        (t("Protected apps", "受保护应用"), ask, ask, ask),
        (
            t("UAC & elevated windows", "UAC 与提权窗口"),
            blocked,
            blocked,
            blocked,
        ),
        (
            t("Password fields", "密码输入框"),
            blocked,
            blocked,
            blocked,
        ),
    ];

    let header = div()
        .flex()
        .items_center()
        .pb(px(6.))
        .border_b_1()
        .border_color(theme.hairline)
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.secondary)
        .child(div().flex_1().child(t("What Still Asks", "仍受保护的边界")))
        .child(div().w(px(60.)).text_right().child(t("Ask", "询问")))
        .child(div().w(px(60.)).text_right().child(t("Auto", "自动")))
        .child(div().w(px(60.)).text_right().child("YOLO"));

    let mut table = div()
        .px(px(14.))
        .py(px(11.))
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(header);

    for (rule, c_ask, c_auto, c_yolo) in rows {
        table = table.child(
            div()
                .flex()
                .items_center()
                .text_size(px(11.5))
                .child(div().flex_1().text_color(theme.label).child(rule))
                .child(
                    div()
                        .w(px(60.))
                        .text_right()
                        .text_color(theme.secondary)
                        .child(c_ask),
                )
                .child(
                    div()
                        .w(px(60.))
                        .text_right()
                        .text_color(if c_auto == runs {
                            theme.orange
                        } else {
                            theme.secondary
                        })
                        .child(c_auto),
                )
                .child(
                    div()
                        .w(px(60.))
                        .text_right()
                        .text_color(if c_yolo == runs {
                            theme.red
                        } else {
                            theme.secondary
                        })
                        .child(c_yolo),
                ),
        );
    }

    table.into_any_element()
}
