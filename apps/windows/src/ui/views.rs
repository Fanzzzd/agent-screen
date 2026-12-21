//! GPUI 0.3 views for the Windows Agent Screen desktop shell and floating
//! non-activating Input Queue approval card.

use super::components::{
    action_button, banner, empty_card, mode_button, render_approval_row, status_pill, tab_button,
};
use super::state::{UiAction, UiTab, WindowsUiState, autonomy_mode_label};
use super::theme::Theme;
use crate::core::{DisplaySummary, WindowsCore};
use crate::i18n::t;
use crate::tf;
use agent_screen_model::autonomy::Mode;
use gpui::{
    Context, Div, ImageSource, IntoElement, ParentElement, Render, RenderImage, SharedString,
    Styled, Window, div, img, px,
};
use std::sync::Arc;

/// Main GPUI desktop window holding Peek, Viewer, Approvals, and Setup tabs.
pub struct WindowsShellView {
    core: Arc<WindowsCore>,
    pub(crate) state: WindowsUiState,
}

impl WindowsShellView {
    pub fn new(core: Arc<WindowsCore>, initial_tab: UiTab) -> Self {
        let state = WindowsUiState::new(&core, initial_tab);
        Self { core, state }
    }

    pub fn sync_from_core(&mut self, cx: &mut Context<Self>) {
        let evicted = self.state.sync(&self.core);
        drop_evicted_images(evicted, cx);
        cx.notify();
    }

    pub fn apply_frame(
        &mut self,
        display_id: u64,
        width: u32,
        height: u32,
        image: Arc<RenderImage>,
        cx: &mut Context<Self>,
    ) {
        if let Some(evicted) = self.state.store_frame(display_id, width, height, image) {
            cx.drop_image(evicted, None);
        }
        cx.notify();
    }

    pub fn trigger(&mut self, action: UiAction, cx: &mut Context<Self>) {
        let evicted = self.state.apply_action(&self.core, action);
        drop_evicted_images(evicted, cx);
        cx.notify();
    }

    pub fn visible_frame_targets(&self) -> Vec<u64> {
        self.state.visible_frame_targets()
    }

    fn render_header(&self, theme: Theme, cx: &mut Context<Self>) -> Div {
        let diag = &self.state.snapshot.diagnostics;
        let queue = self.state.queue();
        let driver_ok = diag.sudovda_available;
        let show_stop = queue.mode != Mode::Ask || queue.grant_open;

        let mut right = div().flex().items_center().gap(px(8.));
        right = right.child(status_pill(
            if driver_ok {
                t("SudoVDA Ready", "SudoVDA 就绪")
            } else {
                t("SudoVDA Missing", "缺少 SudoVDA")
            },
            if driver_ok { theme.green } else { theme.orange },
            theme,
        ));
        right = right.child(status_pill(
            autonomy_mode_label(queue.mode),
            if queue.mode == Mode::Yolo {
                theme.red
            } else if queue.mode == Mode::Auto {
                theme.orange
            } else {
                theme.accent
            },
            theme,
        ));
        if show_stop {
            right = right.child(action_button(
                "header-stop-autonomy",
                t("Stop", "停止"),
                theme.red,
                theme.label,
                cx.listener(|this, _, _, cx| this.trigger(UiAction::StopAutonomy, cx)),
            ));
        }

        div()
            .flex()
            .items_center()
            .justify_between()
            .px(px(16.))
            .py(px(12.))
            .border_b_1()
            .border_color(theme.hairline)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme.label)
                            .child(t(
                                "Agent Screen · Windows Beta",
                                "Agent Screen · Windows 测试版",
                            )),
                    )
                    .child(div().text_xs().text_color(theme.secondary).child(tf!(
                        "{} virtual displays active",
                        "当前 {} 个虚拟显示器运行中",
                        self.state.snapshot.displays.len()
                    ))),
            )
            .child(right)
    }

    fn render_tabs(&self, theme: Theme, cx: &mut Context<Self>) -> Div {
        let pending_count = self.state.queue().pending.len();
        let approvals_label = if pending_count > 0 {
            tf!("Approvals ({pending_count})", "待审批 ({pending_count})")
        } else {
            t("Approvals", "审批队列").to_owned()
        };

        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(16.))
            .py(px(8.))
            .border_b_1()
            .border_color(theme.hairline)
            .child(tab_button(
                "tab-peek",
                t("Peek", "预览").to_owned(),
                self.state.tab == UiTab::Peek,
                theme,
                cx.listener(|this, _, _, cx| this.trigger(UiAction::SelectTab(UiTab::Peek), cx)),
            ))
            .child(tab_button(
                "tab-viewer",
                t("Viewer", "视图").to_owned(),
                self.state.tab == UiTab::Viewer,
                theme,
                cx.listener(|this, _, _, cx| this.trigger(UiAction::SelectTab(UiTab::Viewer), cx)),
            ))
            .child(tab_button(
                "tab-approvals",
                approvals_label,
                self.state.tab == UiTab::Approvals,
                theme,
                cx.listener(|this, _, _, cx| {
                    this.trigger(UiAction::SelectTab(UiTab::Approvals), cx);
                }),
            ))
            .child(tab_button(
                "tab-setup",
                t("Setup & Diagnostics", "设置与诊断").to_owned(),
                self.state.tab == UiTab::Setup,
                theme,
                cx.listener(|this, _, _, cx| this.trigger(UiAction::SelectTab(UiTab::Setup), cx)),
            ))
    }

    fn render_peek_tab(&self, theme: Theme, cx: &mut Context<Self>) -> Div {
        let displays = &self.state.snapshot.displays;
        if displays.is_empty() {
            return empty_card(
                t("No Agent Displays Active", "暂无运行中的 Agent 显示器"),
                t(
                    "Connect an MCP client and call create_display to launch a dedicated Windows virtual display.",
                    "连接 MCP 客户端并调用 create_display 即可创建独立的 Windows 虚拟显示器。",
                ),
                theme,
            );
        }

        let mut list = div().flex().flex_wrap().gap(px(12.));
        for disp in displays {
            list = list.child(self.render_peek_card(disp, theme, cx));
        }
        list
    }

    fn render_peek_card(&self, disp: &DisplaySummary, theme: Theme, cx: &mut Context<Self>) -> Div {
        let display_id = disp.display_id;
        let preview = if let Some(frame) = self.state.frames.get(&display_id) {
            div()
                .w(px(280.))
                .h(px(158.))
                .rounded(px(8.))
                .overflow_hidden()
                .bg(theme.screen_empty)
                .child(img(ImageSource::Render(frame.image.clone())).size_full())
        } else {
            div()
                .w(px(280.))
                .h(px(158.))
                .rounded(px(8.))
                .bg(theme.screen_empty)
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(theme.secondary)
                .child(t("Waiting for WGC frame…", "等待 WGC 画面…"))
        };

        let takeover_label = if disp.takeover_active {
            t("Let Continue", "交回 Agent")
        } else {
            t("Take Over", "接手操作")
        };

        div()
            .w(px(304.))
            .p(px(12.))
            .rounded(px(10.))
            .bg(theme.card)
            .border_1()
            .border_color(if disp.takeover_active {
                theme.asking_border
            } else {
                theme.card_border
            })
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(preview)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.label)
                            .child(tf!("Display #{display_id}", "显示器 #{display_id}")),
                    )
                    .child(div().text_xs().text_color(theme.secondary).child(format!(
                        "{}×{} · {}w",
                        disp.width, disp.height, disp.window_count
                    ))),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(theme.secondary)
                    .child(disp.session_key.clone()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(action_button(
                        SharedString::from(format!("peek-open-{display_id}")),
                        t("Open Viewer", "打开视图"),
                        theme.accent,
                        theme.label,
                        cx.listener(move |this, _, _, cx| {
                            this.trigger(UiAction::OpenViewer(display_id), cx);
                        }),
                    ))
                    .child(action_button(
                        SharedString::from(format!("peek-takeover-{display_id}")),
                        takeover_label,
                        if disp.takeover_active {
                            theme.orange
                        } else {
                            theme.control
                        },
                        theme.label,
                        cx.listener(move |this, _, _, cx| {
                            this.trigger(UiAction::ToggleTakeover(display_id), cx);
                        }),
                    ))
                    .child(action_button(
                        SharedString::from(format!("peek-end-{display_id}")),
                        t("End", "关闭"),
                        theme.control,
                        theme.red,
                        cx.listener(move |this, _, _, cx| {
                            this.trigger(UiAction::EndDisplay(display_id), cx);
                        }),
                    )),
            )
    }

    fn render_viewer_canvas(&self, display_id: u64, theme: Theme) -> Div {
        if let Some(frame) = self.state.frames.get(&display_id) {
            div()
                .w_full()
                .h(px(360.))
                .rounded(px(10.))
                .overflow_hidden()
                .bg(theme.screen_empty)
                .child(img(ImageSource::Render(frame.image.clone())).size_full())
        } else {
            div()
                .w_full()
                .h(px(360.))
                .rounded(px(10.))
                .bg(theme.screen_empty)
                .flex()
                .items_center()
                .justify_center()
                .text_sm()
                .text_color(theme.secondary)
                .child(t(
                    "Live WGC stream will render here on Windows.",
                    "Windows 主机上的实时 WGC 画面将显示在此处。",
                ))
        }
    }

    fn render_viewer_tab(&self, theme: Theme, cx: &mut Context<Self>) -> Div {
        let Some(disp) = self.state.active_display() else {
            return empty_card(
                t("No Display Selected", "未选择显示器"),
                t(
                    "Open a display from Peek once an agent creates a virtual display.",
                    "当 Agent 创建虚拟显示器后，可从“预览”打开视图。",
                ),
                theme,
            );
        };
        let display_id = disp.display_id;
        let canvas = self.render_viewer_canvas(display_id, theme);

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .p(px(12.))
                    .rounded(px(10.))
                    .bg(if disp.takeover_active {
                        theme.asking_card
                    } else {
                        theme.card
                    })
                    .border_1()
                    .border_color(if disp.takeover_active {
                        theme.asking_border
                    } else {
                        theme.card_border
                    })
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.label)
                                    .child(tf!(
                                        "Display #{display_id} · {}×{} @ {}Hz",
                                        "显示器 #{display_id} · {}×{} @ {}Hz",
                                        disp.width,
                                        disp.height,
                                        disp.refresh_hz
                                    )),
                            )
                            .child(div().text_xs().text_color(theme.secondary).child(
                                if disp.takeover_active {
                                    t(
                                        "User Takeover active: agent input is paused.",
                                        "用户接手操作中：Agent 输入已暂停。",
                                    )
                                } else {
                                    t(
                                        "Agent has background control of this display.",
                                        "Agent 正在后台控制此显示器。",
                                    )
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(action_button(
                                "viewer-toggle-takeover",
                                if disp.takeover_active {
                                    t("Let Agent Continue", "让 Agent 继续")
                                } else {
                                    t("Take Over", "接手操作")
                                },
                                if disp.takeover_active {
                                    theme.green
                                } else {
                                    theme.orange
                                },
                                theme.label,
                                cx.listener(move |this, _, _, cx| {
                                    this.trigger(UiAction::ToggleTakeover(display_id), cx);
                                }),
                            ))
                            .child(action_button(
                                "viewer-end-display",
                                t("End Display", "关闭显示器"),
                                theme.control,
                                theme.red,
                                cx.listener(move |this, _, _, cx| {
                                    this.trigger(UiAction::EndDisplay(display_id), cx);
                                }),
                            )),
                    ),
            )
            .child(canvas)
    }

    fn render_approvals_tab(&self, theme: Theme, cx: &mut Context<Self>) -> Div {
        let queue = self.state.queue();
        let approval = queue.approval;
        let mut container = div().flex().flex_col().gap(px(10.));

        if queue.pending.is_empty() {
            container = container.child(empty_card(
                t("No Pending Input Approvals", "暂无待审批的输入请求"),
                t(
                    "Foreground SendInput loans and Protected App requests appear here for confirmation.",
                    "需要前台 SendInput 借用或涉及受保护应用的请求将显示在此处等待确认。",
                ),
                theme,
            ));
        } else {
            let mut card = div()
                .p(px(14.))
                .rounded(px(10.))
                .bg(theme.asking_card)
                .border_1()
                .border_color(theme.asking_border)
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme.label)
                        .child(tf!(
                            "{} foreground input request(s) waiting",
                            "{} 个前台输入请求等待批准",
                            queue.pending.len()
                        )),
                );
            for item in &queue.pending {
                card = card.child(render_approval_row(item, theme));
            }
            let reviewed_ids: Vec<u64> = queue.pending.iter().map(|i| i.request_id).collect();
            let allow_ids = reviewed_ids.clone();
            let decline_ids = reviewed_ids;
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(action_button(
                        "approvals-allow",
                        t("Allow Once", "批准执行"),
                        theme.green,
                        theme.label,
                        cx.listener(move |this, _, _, cx| {
                            this.trigger(
                                UiAction::ApproveInputQueue {
                                    approval,
                                    reviewed_ids: allow_ids.clone(),
                                },
                                cx,
                            );
                        }),
                    ))
                    .child(action_button(
                        "approvals-decline",
                        t("Not Now", "暂不批准"),
                        theme.control,
                        theme.label,
                        cx.listener(move |this, _, _, cx| {
                            this.trigger(
                                UiAction::DeclineInputQueue {
                                    approval,
                                    reviewed_ids: decline_ids.clone(),
                                },
                                cx,
                            );
                        }),
                    ))
                    .child(action_button(
                        "approvals-interrupt",
                        t("Interrupt Loan", "中断借用"),
                        theme.red,
                        theme.label,
                        cx.listener(|this, _, _, cx| {
                            this.trigger(UiAction::InterruptInputQueue, cx);
                        }),
                    )),
            );
            container = container.child(card);
        }
        container
    }

    fn render_setup_tab(&self, theme: Theme, cx: &mut Context<Self>) -> Div {
        let checks = self.state.diagnostic_checks();
        let current_mode = self.state.queue().mode;
        let mut checklist = div()
            .p(px(14.))
            .rounded(px(10.))
            .bg(theme.card)
            .border_1()
            .border_color(theme.card_border)
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.label)
                    .child(t("Host Readiness Checklist", "主机就绪检查")),
            );
        for check in checks {
            checklist = checklist.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .py(px(4.))
                    .border_t_1()
                    .border_color(theme.hairline)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_sm().text_color(theme.label).child(check.label))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.secondary)
                                    .child(check.detail),
                            ),
                    )
                    .child(status_pill(
                        if check.ok {
                            t("OK", "正常")
                        } else {
                            t("Action Needed", "需处理")
                        },
                        if check.ok { theme.green } else { theme.orange },
                        theme,
                    )),
            );
        }

        let autonomy_card = div()
            .p(px(14.))
            .rounded(px(10.))
            .bg(theme.card)
            .border_1()
            .border_color(theme.card_border)
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.label)
                    .child(t("Autonomy Mode (DPAPI Sealed)", "自动模式（DPAPI 加密保存）")),
            )
            .child(div().text_xs().text_color(theme.secondary).child(t(
                "Ask requires confirmation for foreground SendInput loans. Auto runs only while hands are idle. YOLO runs immediately until stopped.",
                "“询问”要求每次前台 SendInput 借用都经用户确认；“自动”仅在空闲时执行；“全自动 (YOLO)”立即执行，随时可停止。",
            )))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(mode_button(
                        "mode-ask",
                        Mode::Ask,
                        current_mode == Mode::Ask,
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.trigger(UiAction::SetAutonomyMode(Mode::Ask), cx);
                        }),
                    ))
                    .child(mode_button(
                        "mode-auto",
                        Mode::Auto,
                        current_mode == Mode::Auto,
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.trigger(UiAction::SetAutonomyMode(Mode::Auto), cx);
                        }),
                    ))
                    .child(mode_button(
                        "mode-yolo",
                        Mode::Yolo,
                        current_mode == Mode::Yolo,
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.trigger(UiAction::SetAutonomyMode(Mode::Yolo), cx);
                        }),
                    )),
            );

        div()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(checklist)
            .child(autonomy_card)
    }
}

impl Render for WindowsShellView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::from_appearance(window.appearance());
        let mut body = div().flex_1().p(px(16.)).flex().flex_col().gap(px(12.));

        if let Some(err) = &self.state.last_error {
            body = body.child(banner(err.clone(), theme.red, theme));
        } else if let Some(notice) = &self.state.last_notice {
            body = body.child(banner(notice.clone(), theme.green, theme));
        }

        if self.state.has_pending_approvals() && self.state.tab != UiTab::Approvals {
            let count = self.state.queue().pending.len();
            body = body.child(
                div()
                    .p(px(10.))
                    .rounded(px(8.))
                    .bg(theme.asking_card)
                    .border_1()
                    .border_color(theme.asking_border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_xs().text_color(theme.label).child(tf!(
                        "{count} input approval(s) waiting for your confirmation",
                        "有 {count} 个输入请求正在等待您的确认"
                    )))
                    .child(action_button(
                        "banner-review-approvals",
                        t("Review", "去处理"),
                        theme.orange,
                        theme.label,
                        cx.listener(|this, _, _, cx| {
                            this.trigger(UiAction::SelectTab(UiTab::Approvals), cx);
                        }),
                    )),
            );
        }

        body = body.child(match self.state.tab {
            UiTab::Peek => self.render_peek_tab(theme, cx),
            UiTab::Viewer => self.render_viewer_tab(theme, cx),
            UiTab::Approvals => self.render_approvals_tab(theme, cx),
            UiTab::Setup => self.render_setup_tab(theme, cx),
        });

        div()
            .size_full()
            .bg(theme.bg)
            .text_color(theme.label)
            .flex()
            .flex_col()
            .child(self.render_header(theme, cx))
            .child(self.render_tabs(theme, cx))
            .child(body)
    }
}

fn drop_evicted_images(evicted: Vec<Arc<RenderImage>>, cx: &mut Context<WindowsShellView>) {
    for image in evicted {
        cx.drop_image(image, None);
    }
}
