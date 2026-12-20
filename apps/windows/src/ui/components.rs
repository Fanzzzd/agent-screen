//! Shared GPUI 0.3 widgets and the floating non-activating Input Queue
//! approval card for the Windows desktop shell.

use super::state::{UiAction, UiTab, WindowsUiState, autonomy_mode_label};
use super::theme::Theme;
use crate::core::{PendingApprovalItem, WindowsCore};
use crate::i18n::t;
use crate::tf;
use agent_screen_model::autonomy::Mode;
use gpui::{
    Context, Div, InteractiveElement, IntoElement, ParentElement, Render,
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
}

impl Render for ApprovalPopupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::from_appearance(window.appearance());
        let queue = self.state.queue();
        let approval = queue.approval;
        let reviewed_ids: Vec<u64> = queue.pending.iter().map(|item| item.request_id).collect();
        let allow_ids = reviewed_ids.clone();
        let decline_ids = reviewed_ids;

        let mut list = div()
            .id("popup-pending-list")
            .flex()
            .flex_col()
            .gap(px(6.))
            .flex_1()
            .overflow_y_scroll();
        for item in &queue.pending {
            list = list.child(render_approval_row(item, theme));
        }

        let mut card = div()
            .size_full()
            .p(px(14.))
            .rounded(px(12.))
            .bg(theme.asking_card)
            .border_1()
            .border_color(theme.asking_border)
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.label)
                    .child(tf!(
                        "Agent Requests Real Input ({})",
                        "Agent 请求前台输入借用（{} 项）",
                        queue.pending.len()
                    )),
            );

        if let Some(err) = &self.state.last_error {
            card = card.child(banner(err.clone(), theme.red, theme));
        }

        card.child(list).child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(action_button(
                    "popup-allow",
                    t("Allow", "批准"),
                    theme.green,
                    theme.label,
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
                .child(action_button(
                    "popup-decline",
                    t("Not Now", "暂不"),
                    theme.control,
                    theme.label,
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
                )),
        )
    }
}

pub(super) fn render_approval_row(item: &PendingApprovalItem, theme: Theme) -> Div {
    let mut row = div()
        .p(px(8.))
        .rounded(px(6.))
        .bg(theme.card)
        .border_1()
        .border_color(theme.hairline)
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.label)
                        .child(format!("{} · {}", item.owner_label, item.operation)),
                )
                .child(if item.ask_only {
                    status_pill(t("Protected App", "受保护应用"), theme.red, theme)
                } else {
                    status_pill(t("Input Loan", "输入借用"), theme.orange, theme)
                }),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.secondary)
                .child(item.reason.clone()),
        );
    if let Some(purpose) = &item.purpose {
        row = row.child(
            div()
                .text_xs()
                .text_color(theme.secondary)
                .child(purpose.clone()),
        );
    }
    row
}

pub(super) fn status_pill(label: &'static str, color: gpui::Hsla, theme: Theme) -> Div {
    div()
        .px(px(8.))
        .py(px(3.))
        .rounded(px(999.))
        .bg(theme.control)
        .border_1()
        .border_color(color)
        .text_xs()
        .text_color(color)
        .child(label)
}

pub(super) fn tab_button(
    id: &'static str,
    label: String,
    active: bool,
    theme: Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px(px(10.))
        .py(px(6.))
        .rounded(px(6.))
        .bg(if active { theme.accent } else { theme.control })
        .hover(move |style| {
            style.bg(if active {
                theme.accent
            } else {
                theme.control_hover
            })
        })
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(theme.label)
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
}

pub(super) fn mode_button(
    id: &'static str,
    mode: Mode,
    active: bool,
    theme: Theme,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let active_bg = match mode {
        Mode::Ask => theme.accent,
        Mode::Auto => theme.orange,
        Mode::Yolo => theme.red,
    };
    div()
        .id(id)
        .px(px(12.))
        .py(px(6.))
        .rounded(px(6.))
        .bg(if active { active_bg } else { theme.control })
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(theme.label)
        .cursor_pointer()
        .on_click(on_click)
        .child(autonomy_mode_label(mode))
}

pub(super) fn action_button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    bg: gpui::Hsla,
    fg: gpui::Hsla,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .px(px(10.))
        .py(px(5.))
        .rounded(px(6.))
        .bg(bg)
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(fg)
        .cursor_pointer()
        .on_click(on_click)
        .child(label)
}

pub(super) fn empty_card(title: &'static str, detail: &'static str, theme: Theme) -> Div {
    div()
        .p(px(24.))
        .rounded(px(10.))
        .bg(theme.card)
        .border_1()
        .border_color(theme.card_border)
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .text_sm()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.label)
                .child(title),
        )
        .child(div().text_xs().text_color(theme.secondary).child(detail))
}

pub(super) fn banner(text: String, border: gpui::Hsla, theme: Theme) -> Div {
    div()
        .px(px(12.))
        .py(px(8.))
        .rounded(px(8.))
        .bg(theme.card)
        .border_1()
        .border_color(border)
        .text_xs()
        .text_color(theme.label)
        .child(text)
}
