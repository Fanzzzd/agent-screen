//! Floating non-activating Input Queue Approval Card anchored above the
//! Windows taskbar, plus shared approval request row rendering.

use super::kit::{
    BadgeTone, ButtonSize, ButtonTone, Theme, button, icon, notice_banner, status_badge,
};
use super::state::{UiAction, UiTab, WindowsUiState};
use crate::core::{PendingApprovalItem, WindowsCore};
use crate::i18n::t;
use crate::tf;
use agent_screen_ui::theme as resolve_theme;
use gpui::{
    Context, Div, FontWeight, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use std::sync::Arc;

/// Compact floating non-activating popup card for pending Input Queue approvals.
pub struct ApprovalPopupView {
    core: Arc<WindowsCore>,
    pub(crate) state: WindowsUiState,
}

impl ApprovalPopupView {
    pub fn new(core: Arc<WindowsCore>) -> Self {
        let state = WindowsUiState::new(&core, UiTab::Approvals);
        Self { core, state }
    }

    pub fn sync_from_core(&mut self, cx: &mut Context<Self>) {
        let _ = self.state.sync(&self.core);
        cx.notify();
    }

    fn render_header(count: usize, theme: &Theme) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_none()
                            .size(px(26.))
                            .rounded(px(7.))
                            .bg(theme.orange.opacity(0.18))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon("icons/alert.svg", 14., theme.orange)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.label)
                                    .truncate()
                                    .child(t(
                                        "Agent Requests Real Input",
                                        "Agent 请求前台输入借用",
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(theme.secondary)
                                    .child(t(
                                        "Your active window keeps focus",
                                        "您当前的窗口焦点不会被抢占",
                                    )),
                            ),
                    ),
            )
            .child(status_badge(
                tf!("{count} waiting", "{count} 项待确认"),
                BadgeTone::Orange,
                None,
                theme,
            ))
    }

    fn render_actions(
        approval: u64,
        reviewed_ids: &[u64],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let allow_ids = reviewed_ids.to_vec();
        let decline_ids = reviewed_ids.to_vec();
        div()
            .pt(px(8.))
            .border_t_1()
            .border_color(theme.hairline)
            .flex()
            .items_center()
            .justify_end()
            .gap(px(8.))
            .child(button(
                "popup-decline",
                t("Not Now", "暂不"),
                None,
                ButtonTone::Plain,
                ButtonSize::Regular,
                theme,
                cx.listener(move |this, _, _, cx| {
                    let _ = this.state.apply_action(
                        &this.core,
                        UiAction::DeclineInputQueue {
                            approval,
                            reviewed_ids: decline_ids.clone(),
                        },
                    );
                    cx.notify();
                }),
            ))
            .child(button(
                "popup-allow",
                t("Allow", "允许"),
                Some("icons/check.svg"),
                ButtonTone::Green,
                ButtonSize::Regular,
                theme,
                cx.listener(move |this, _, _, cx| {
                    let _ = this.state.apply_action(
                        &this.core,
                        UiAction::ApproveInputQueue {
                            approval,
                            reviewed_ids: allow_ids.clone(),
                        },
                    );
                    cx.notify();
                }),
            ))
    }
}

impl Render for ApprovalPopupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = resolve_theme(window);
        let queue = self.state.queue();
        let approval = queue.approval;
        let count = queue.pending.len();
        let reviewed_ids: Vec<u64> = queue.pending.iter().map(|item| item.request_id).collect();

        let mut list = div()
            .id("popup-pending-list")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(8.))
            .overflow_y_scroll();
        for item in &queue.pending {
            list = list.child(render_approval_row(item, &theme));
        }

        let mut card = div()
            .size_full()
            .p(px(14.))
            .rounded(px(8.))
            .bg(theme.asking_card)
            .border_1()
            .border_color(theme.asking_border)
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_key_down(|ev, window, cx| {
                let m = &ev.keystroke.modifiers;
                if ev.keystroke.key == "tab" && !m.control && !m.alt && !m.platform {
                    if m.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                    cx.stop_propagation();
                }
            })
            .child(Self::render_header(count, &theme));

        if let Some(err) = &self.state.last_error {
            card = card.child(notice_banner(
                err.clone(),
                BadgeTone::Red,
                "icons/alert.svg",
                &theme,
                cx.listener(|this, _, _, cx| {
                    let _ = this.state.apply_action(&this.core, UiAction::DismissNotice);
                    cx.notify();
                }),
            ));
        }

        card.child(list)
            .child(Self::render_actions(approval, &reviewed_ids, &theme, cx))
    }
}

/// Shared structured card for one pending Input Queue approval request.
pub fn render_approval_row(item: &PendingApprovalItem, theme: &Theme) -> Div {
    let badge = if item.ask_only {
        status_badge(
            t("Protected App", "受保护应用"),
            BadgeTone::Red,
            Some("icons/lock.svg"),
            theme,
        )
    } else {
        status_badge(
            t("Input Loan", "输入借用"),
            BadgeTone::Orange,
            Some("icons/pointer.svg"),
            theme,
        )
    };

    let mut row = div()
        .w_full()
        .min_w_0()
        .p(px(10.))
        .rounded(px(8.))
        .bg(theme.elevated_card())
        .border_1()
        .border_color(theme.card_border)
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.label)
                        .truncate()
                        .child(format!("{} · {}", item.owner_label, item.operation)),
                )
                .child(badge),
        )
        .child(
            div()
                .text_size(px(11.5))
                .text_color(theme.secondary)
                .child(item.reason.clone()),
        );

    if let Some(purpose) = &item.purpose {
        row = row.child(
            div()
                .w_full()
                .min_w_0()
                .mt(px(2.))
                .px(px(8.))
                .py(px(5.))
                .rounded(px(6.))
                .bg(theme.control)
                .text_size(px(11.))
                .line_height(px(16.))
                .text_color(theme.label)
                .child(purpose.clone()),
        );
    }
    row
}
