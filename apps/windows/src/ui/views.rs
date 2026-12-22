//! Main GPUI 0.3 desktop shell view for Windows: left navigation rail, context
//! header, live WGC Peek display cards, aspect-preserving Viewer cinema canvas,
//! Input Queue approvals, and Setup & Diagnostics.

use super::kit::{
    BadgeTone, ButtonSize, ButtonTone, Theme, button, dot, empty_state, icon, notice_banner,
    status_badge,
};
use super::popup::{queue_actions, render_approval_row};
use super::state::{UiAction, UiTab, WindowsUiState, autonomy_mode_label};
use crate::core::WindowsCore;
use crate::i18n::t;
use crate::tf;
use agent_screen_model::autonomy::Mode;
use agent_screen_ui::{elevation, theme as resolve_theme};
use gpui::{
    AnyElement, Context, Div, FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, RenderImage, Role, StatefulInteractiveElement, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};
use std::sync::Arc;

const SIDEBAR_WIDTH: f32 = 204.;

/// Main GPUI desktop window holding the navigation rail and active view pane.
pub struct WindowsShellView {
    pub(super) core: Arc<WindowsCore>,
    pub(super) picker: Option<super::picker::Picker>,
    panel: Option<super::panel::Panel>,
    pub(crate) state: WindowsUiState,
    focus_handle: FocusHandle,
    pub(super) closing: Option<u64>,
    pub(super) host_operation: Option<gpui::Task<()>>,
}

impl Focusable for WindowsShellView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl WindowsShellView {
    pub fn new(core: Arc<WindowsCore>, initial_tab: UiTab, cx: &mut Context<Self>) -> Self {
        let state = WindowsUiState::new(&core, initial_tab);
        Self {
            core,
            state,
            focus_handle: cx.focus_handle(),
            closing: None,
            host_operation: None,
            picker: None,
            panel: None,
        }
    }

    pub fn sync_from_core(&mut self, cx: &mut Context<Self>) {
        let evicted = self.state.sync(&self.core);
        drop_evicted_images(evicted, cx);
        if self
            .picker
            .as_ref()
            .is_some_and(|picker| Some(picker.id) != self.state.selected_display)
        {
            self.picker = None;
        }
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
        self.closing = None;
        self.picker = None;
        let evicted = self.state.apply_action(&self.core, action);
        drop_evicted_images(evicted, cx);
        cx.notify();
    }

    pub fn visible_frame_targets(&self) -> Vec<u64> {
        self.state.visible_frame_targets()
    }

    fn render_sidebar_brand(theme: &Theme) -> Div {
        div()
            .px(px(8.))
            .pt(px(6.))
            .pb(px(14.))
            .flex()
            .items_center()
            .gap(px(9.))
            .child(
                gpui::img(agent_screen_ui::app_icon())
                    .flex_none()
                    .size(px(36.)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.label)
                            .truncate()
                            .child(agent_screen_ui::APP_NAME),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme.secondary)
                            .truncate()
                            .child(t("Windows Beta", "Windows 测试版")),
                    ),
            )
    }

    fn render_sidebar_footer(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let queue = self.state.queue();
        let show_stop = queue.mode != Mode::Ask || queue.grant_open;
        let mode_color = match queue.mode {
            Mode::Ask => theme.accent,
            Mode::Auto => theme.orange,
            Mode::Yolo => theme.red,
        };

        let mode_badge_tone = match queue.mode {
            Mode::Ask => BadgeTone::Accent,
            Mode::Auto => BadgeTone::Orange,
            Mode::Yolo => BadgeTone::Red,
        };

        let mut footer_card = div()
            .p(px(10.))
            .rounded(px(10.))
            .bg(theme.elevated_card())
            .border_1()
            .border_color(theme.card_border)
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(icon("icons/autonomy.svg", 13., mode_color))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.secondary)
                                    .child(t("Autonomy", "自主模式")),
                            ),
                    )
                    .child(status_badge(
                        autonomy_mode_label(queue.mode),
                        mode_badge_tone,
                        None,
                        theme,
                    )),
            );

        if show_stop {
            footer_card = footer_card.child(button(
                "sidebar-stop-autonomy",
                t("Stop Autonomy", "停止自动模式"),
                Some("icons/stop.svg"),
                ButtonTone::Stop,
                ButtonSize::Small,
                theme,
                cx.listener(|this, _, _, cx| this.trigger(UiAction::StopAutonomy, cx)),
            ));
        }

        let version = env!("AGENTSCREEN_BUILD_VERSION");
        div()
            .mt_auto()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(footer_card)
            .child(
                div()
                    .px(px(6.))
                    .text_size(px(10.5))
                    .text_color(theme.secondary)
                    .child(tf!("Version {version}", "版本 {version}")),
            )
    }

    fn render_sidebar(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let diag = &self.state.snapshot.diagnostics;
        let display_count = self.state.snapshot.displays.len();
        let pending_count = self.state.queue().pending.len();
        let any_takeover = self
            .state
            .snapshot
            .displays
            .iter()
            .any(|d| d.takeover_active);

        let nav_items = div()
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(self.nav_row(
                "tab-peek",
                UiTab::Peek,
                "icons/tiles.svg",
                t("Peek", "Peek"),
                (display_count > 0).then(|| {
                    div()
                        .flex_none()
                        .px(px(6.))
                        .h(px(18.))
                        .rounded_full()
                        .bg(theme.control)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.secondary)
                        .child(display_count.to_string())
                        .into_any_element()
                }),
                theme,
                cx,
            ))
            .child(self.nav_row(
                "tab-viewer",
                UiTab::Viewer,
                "icons/display.svg",
                t("Viewer", "Viewer"),
                any_takeover.then(|| dot(7., theme.accent).into_any_element()),
                theme,
                cx,
            ))
            .child(self.nav_row(
                "tab-approvals",
                UiTab::Approvals,
                "icons/bell.svg",
                t("Approvals", "审批队列"),
                (pending_count > 0).then(|| {
                    div()
                        .flex_none()
                        .min_w(px(18.))
                        .h(px(18.))
                        .px(px(5.))
                        .rounded_full()
                        .bg(theme.orange)
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Theme::on_orange())
                        .child(pending_count.to_string())
                        .into_any_element()
                }),
                theme,
                cx,
            ))
            .child(
                self.nav_row(
                    "tab-setup",
                    UiTab::Setup,
                    "icons/overview.svg",
                    t("Setup", "设置与诊断"),
                    Some(
                        dot(
                            7.,
                            if diag.sudovda_available {
                                theme.green
                            } else {
                                theme.orange
                            },
                        )
                        .into_any_element(),
                    ),
                    theme,
                    cx,
                ),
            );

        div()
            .flex_none()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .p(px(10.))
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.hairline)
            .flex()
            .flex_col()
            .child(Self::render_sidebar_brand(theme))
            .child(nav_items)
            .child(self.render_sidebar_footer(theme, cx))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "sidebar nav helper takes id, tab, icon, label, badge, theme, and GPUI context"
    )]
    fn nav_row(
        &self,
        id: &'static str,
        tab: UiTab,
        icon_path: &'static str,
        label: &'static str,
        trailing: Option<AnyElement>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.state.tab == tab;
        let ring = theme.accent;
        let hover_bg = theme.control;
        div()
            .id(id)
            .role(Role::Tab)
            .aria_label(label)
            .tab_index(0)
            .h(px(34.))
            .px(px(9.))
            .rounded(px(8.))
            .flex()
            .items_center()
            .gap(px(9.))
            .cursor_pointer()
            .when(active, |d| d.bg(theme.sidebar_selected))
            .when(!active, |d| d.hover(move |s| s.bg(hover_bg)))
            .active(|s| s.opacity(0.72))
            .focus_visible(move |s| s.shadow(vec![elevation::focus_ring(ring)]))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.trigger(UiAction::SelectTab(tab), cx);
            }))
            .child(icon(
                icon_path,
                15.,
                if active {
                    theme.accent
                } else {
                    theme.secondary
                },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(13.))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(theme.label)
                    .child(label),
            )
            .children(trailing)
    }

    fn render_topbar(&self, theme: &Theme) -> Div {
        let diag = &self.state.snapshot.diagnostics;
        let (title, subtitle) = match self.state.tab {
            UiTab::Peek | UiTab::Viewer => return div(),
            UiTab::Approvals => {
                let count = self.state.queue().pending.len();
                let sub = if count == 0 {
                    t(
                        "All foreground input requests settled",
                        "暂无待处理的输入请求",
                    )
                    .to_owned()
                } else {
                    tf!("{count} waiting for confirmation", "{count} 个请求等待确认")
                };
                (t("Approvals", "审批队列").to_owned(), sub)
            }
            UiTab::Setup => (
                t("Setup & Diagnostics", "设置与诊断").to_owned(),
                t(
                    "Driver readiness, sealed autonomy, and MCP clients",
                    "驱动就绪检查、加密自主模式与 MCP 客户端",
                )
                .to_owned(),
            ),
        };

        let driver_badge = if diag.sudovda_available {
            status_badge(
                t("SudoVDA Ready", "SudoVDA 就绪"),
                BadgeTone::Green,
                Some("icons/check.svg"),
                theme,
            )
        } else {
            status_badge(
                t("SudoVDA Missing", "缺少 SudoVDA"),
                BadgeTone::Orange,
                Some("icons/alert.svg"),
                theme,
            )
        };

        div()
            .flex_none()
            .px(px(20.))
            .py(px(12.))
            .border_b_1()
            .border_color(theme.hairline)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .window_control_area(gpui::WindowControlArea::Drag)
                    .child(
                        div()
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.label)
                            .truncate()
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme.secondary)
                            .truncate()
                            .child(subtitle),
                    ),
            )
            .child(driver_badge)
            .child(super::panel::hide_button(theme))
    }

    fn render_approvals_empty(grant_open: bool, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let mut wrap = div().flex().flex_col().gap(px(12.)).child(empty_state(
            "icons/check.svg",
            t("No Pending Input Approvals", "暂无待审批的输入请求"),
            t(
                "Background UIA and CDP actions run silently on Agent Displays. Only foreground SendInput loans and Protected App requests appear here for confirmation.",
                "后台 UIA 与 CDP 操作会在虚拟显示器上静默运行。仅当需要前台 SendInput 借用或涉及受保护应用时，才会在此等待您的确认。",
            ),
            None,
            theme,
        ));

        if grant_open {
            wrap = wrap.child(
                div()
                    .p(px(12.))
                    .rounded(px(10.))
                    .bg(theme.elevated_card())
                    .border_1()
                    .border_color(theme.card_border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme.label)
                            .child(t(
                                "An approved foreground input loan is active.",
                                "当前有一个已批准的前台输入借用正在运行。",
                            )),
                    )
                    .child(button(
                        "approvals-interrupt-active",
                        t("Interrupt Loan", "中断借用"),
                        Some("icons/stop.svg"),
                        ButtonTone::Stop,
                        ButtonSize::Regular,
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.trigger(UiAction::InterruptInputQueue, cx);
                        }),
                    )),
            );
        }
        wrap
    }

    fn render_approvals_tab(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let queue = self.state.queue();
        if queue.pending.is_empty() {
            return Self::render_approvals_empty(queue.grant_open, theme, cx);
        }

        let approval = queue.approval;
        let reviewed_ids: Vec<u64> = queue.pending.iter().map(|i| i.request_id).collect();
        let view = cx.weak_entity();

        let mut card = div()
            .p(px(16.))
            .rounded(px(12.))
            .bg(theme.asking_card)
            .border_1()
            .border_color(theme.asking_border)
            .shadow(elevation::card())
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(icon("icons/alert.svg", 16., theme.orange))
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.label)
                                    .child(tf!(
                                        "{} foreground input request(s) waiting",
                                        "{} 个前台输入请求等待批准",
                                        queue.pending.len()
                                    )),
                            ),
                    )
                    .child(status_badge(
                        t("Approval Required", "需要确认"),
                        BadgeTone::Orange,
                        None,
                        theme,
                    )),
            );

        for item in &queue.pending {
            card = card.child(render_approval_row(item, theme));
        }

        card.child(
            div()
                .pt(px(6.))
                .border_t_1()
                .border_color(theme.hairline)
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    queue_actions(approval, reviewed_ids, theme, move |action, cx| {
                        view.update(cx, |this, cx| this.trigger(action, cx)).ok();
                    })
                    .flex_1(),
                )
                .child(div().ml_auto().child(button(
                    "approvals-interrupt",
                    t("Interrupt Loan", "中断借用"),
                    Some("icons/stop.svg"),
                    ButtonTone::Stop,
                    ButtonSize::Regular,
                    theme,
                    cx.listener(|this, _, _, cx| {
                        this.trigger(UiAction::InterruptInputQueue, cx);
                    }),
                ))),
        )
    }

    fn render_alert_strip(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let mut alerts = div().flex_none().flex().flex_col().gap(px(8.));
        let mut has_alerts = false;

        if let Some(err) = &self.state.last_error {
            has_alerts = true;
            alerts = alerts.child(notice_banner(
                err.clone(),
                BadgeTone::Red,
                "icons/alert.svg",
                theme,
                cx.listener(|this, _, _, cx| this.trigger(UiAction::DismissNotice, cx)),
            ));
        } else if let Some(notice) = &self.state.last_notice {
            has_alerts = true;
            alerts = alerts.child(notice_banner(
                notice.clone(),
                BadgeTone::Green,
                "icons/check.svg",
                theme,
                cx.listener(|this, _, _, cx| this.trigger(UiAction::DismissNotice, cx)),
            ));
        }

        if self.state.has_pending_approvals() && self.state.tab != UiTab::Approvals {
            has_alerts = true;
            let count = self.state.queue().pending.len();
            alerts = alerts.child(
                div()
                    .px(px(12.))
                    .py(px(9.))
                    .rounded(px(9.))
                    .bg(theme.asking_card)
                    .border_1()
                    .border_color(theme.asking_border)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(icon("icons/alert.svg", 14., theme.orange))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme.label)
                                    .truncate()
                                    .child(tf!(
                                        "{count} input approval(s) waiting for your confirmation",
                                        "有 {count} 个输入请求正在等待您的确认"
                                    )),
                            ),
                    )
                    .child(button(
                        "banner-review-approvals",
                        t("Review", "去处理"),
                        Some("icons/chevron-right.svg"),
                        ButtonTone::Orange,
                        ButtonSize::Small,
                        theme,
                        cx.listener(|this, _, _, cx| {
                            this.trigger(UiAction::SelectTab(UiTab::Approvals), cx);
                        }),
                    )),
            );
        }

        let queue = self.state.queue();
        if matches!(self.state.tab, UiTab::Peek | UiTab::Viewer)
            && (queue.mode != Mode::Ask || queue.grant_open)
        {
            has_alerts = true;
            alerts = alerts.child(div().flex().justify_end().pr(px(12.)).child(button(
                "stop-autonomy",
                t("Stop Autonomy", "停止自动模式"),
                Some("icons/stop.svg"),
                ButtonTone::Stop,
                ButtonSize::Regular,
                theme,
                cx.listener(|this, _, _, cx| this.trigger(UiAction::StopAutonomy, cx)),
            )));
        }
        has_alerts.then_some(alerts)
    }
}

impl Render for WindowsShellView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = resolve_theme(window);
        let alerts = self.render_alert_strip(&theme, cx);

        let panel = super::panel::Panel::current(&self.state, alerts.is_some());
        if self.panel != Some(panel) {
            self.panel = Some(panel);
            window.defer(cx, move |window, _| panel.apply(window));
        }
        let fullscreen = matches!(self.state.tab, UiTab::Viewer | UiTab::Peek);
        let content_area: AnyElement =
            if self.state.tab == UiTab::Viewer && self.state.active_display().is_some() {
                self.render_viewer_tab(&theme, cx, alerts, window.viewport_size())
                    .into_any_element()
            } else if fullscreen {
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .children(alerts)
                    .child(self.render_peek_tab(&theme, cx))
                    .into_any_element()
            } else {
                let mut body = div()
                    .id("shell-scroll-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p(px(18.))
                    .flex()
                    .flex_col()
                    .gap(px(14.));
                if let Some(strip) = alerts {
                    body = body.child(strip);
                }
                let pane = match self.state.tab {
                    UiTab::Peek | UiTab::Viewer => unreachable!("handled above"),
                    UiTab::Approvals => self.render_approvals_tab(&theme, cx),
                    UiTab::Setup => self.render_setup_tab(&theme, cx),
                };
                body.child(pane).into_any_element()
            };

        div()
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(theme.window_bg())
            .text_color(theme.label)
            .flex()
            .on_key_down(cx.listener(|this, ev: &gpui::KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape"
                    && (this.picker.take().is_some() || this.closing.take().is_some())
                {
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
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
            .when(!fullscreen, |d| d.child(self.render_sidebar(&theme, cx)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .when(!fullscreen, |d| d.child(self.render_topbar(&theme)))
                    .child(content_area),
            )
    }
}

fn drop_evicted_images(evicted: Vec<Arc<RenderImage>>, cx: &mut Context<WindowsShellView>) {
    for image in evicted {
        cx.drop_image(image, None);
    }
}
