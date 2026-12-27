//! Floating non-activating Input Queue Approval Card anchored above the
//! Windows taskbar, plus shared approval request row rendering.

use super::kit::{BadgeTone, Theme, icon, notice_banner, status_badge};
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
}

pub(super) fn queue_actions(
    approval: u64,
    reviewed_ids: Vec<u64>,
    theme: &Theme,
    trigger: impl Fn(UiAction, &mut gpui::App) + 'static,
) -> Div {
    let ring = theme.accent;
    agent_screen_ui::card::approval_actions(
        theme,
        t,
        true,
        |_, button| {
            button
                .tab_index(0)
                .focus_visible(move |s| s.shadow(vec![agent_screen_ui::focus_ring(ring)]))
        },
        move |allow, cx| {
            let reviewed_ids = reviewed_ids.clone();
            let action = if allow {
                UiAction::ApproveInputQueue {
                    approval,
                    reviewed_ids,
                }
            } else {
                UiAction::DeclineInputQueue {
                    approval,
                    reviewed_ids,
                }
            };
            trigger(action, cx);
        },
    )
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

        let view = cx.weak_entity();
        card.child(list).child(queue_actions(
            approval,
            reviewed_ids,
            &theme,
            move |action, cx| {
                view.update(cx, |this, cx| {
                    let _ = this.state.apply_action(&this.core, action);
                    cx.notify();
                })
                .ok();
            },
        ))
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
