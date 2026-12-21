//! Peek display grid and aspect-preserving live WGC Viewer views for the
//! Windows GPUI desktop shell.

use super::kit::{
    BadgeTone, ButtonSize, ButtonTone, Theme, button, dot, empty_state, icon, status_badge,
};
use super::state::{UiAction, window_count_label};
use super::views::WindowsShellView;
use crate::core::DisplaySummary;
use crate::i18n::t;
use crate::tf;
use agent_screen_ui::elevation;
use gpui::{
    AnyElement, Context, Div, ElementId, FontWeight, ImageSource, InteractiveElement, IntoElement,
    ObjectFit, ParentElement, SharedString, StatefulInteractiveElement, Styled, StyledImage as _,
    div, img, px,
};

impl WindowsShellView {
    pub(super) fn render_peek_tab(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let displays = &self.state.snapshot.displays;
        if displays.is_empty() {
            return empty_state(
                "icons/display.svg",
                t("No Agent Displays Active", "暂无运行中的虚拟显示器"),
                t(
                    "Connect an MCP client and call create_display to launch an isolated Windows virtual display without touching your cursor or active window.",
                    "连接 MCP 客户端并调用 create_display，即可在不打扰您当前鼠标和窗口的情况下启动隔离的 Windows 虚拟显示器。",
                ),
                Some("agent-screen-windows.exe mcp"),
                theme,
            );
        }

        let mut grid = div().flex().flex_wrap().gap(px(14.));
        for disp in displays {
            grid = grid.child(self.render_peek_card(disp, theme, cx));
        }
        grid
    }

    fn render_peek_preview(
        &self,
        disp: &DisplaySummary,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let display_id = disp.display_id;
        let content: AnyElement = if let Some(frame) = self.state.frames.get(&display_id) {
            img(ImageSource::Render(frame.image.clone()))
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .child(icon("icons/display.svg", 20., theme.secondary))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme.secondary)
                        .child(t("Waiting for WGC frame…", "等待 WGC 画面…")),
                )
                .into_any_element()
        };

        div()
            .id(SharedString::from(format!("peek-thumb-{display_id}")))
            .w_full()
            .h(px(176.))
            .rounded(px(9.))
            .overflow_hidden()
            .bg(theme.screen_empty)
            .border_1()
            .border_color(if disp.takeover_active {
                theme.green
            } else {
                theme.hairline
            })
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.trigger(UiAction::OpenViewer(display_id), cx);
            }))
            .child(content)
    }

    fn render_peek_actions(disp: &DisplaySummary, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let display_id = disp.display_id;
        let takeover_tone = if disp.takeover_active {
            ButtonTone::Orange
        } else {
            ButtonTone::Plain
        };
        div()
            .pt(px(2.))
            .flex()
            .items_center()
            .gap(px(6.))
            .child(button(
                SharedString::from(format!("peek-open-{display_id}")),
                t("Viewer", "打开视图"),
                Some("icons/play.svg"),
                ButtonTone::Accent,
                ButtonSize::Small,
                theme,
                cx.listener(move |this, _, _, cx| {
                    this.trigger(UiAction::OpenViewer(display_id), cx);
                }),
            ))
            .child(button(
                SharedString::from(format!("peek-takeover-{display_id}")),
                if disp.takeover_active {
                    t("Let Continue", "交回 Agent")
                } else {
                    t("Take Over", "接手操作")
                },
                Some(if disp.takeover_active {
                    "icons/play.svg"
                } else {
                    "icons/hand.svg"
                }),
                takeover_tone,
                ButtonSize::Small,
                theme,
                cx.listener(move |this, _, _, cx| {
                    this.trigger(UiAction::ToggleTakeover(display_id), cx);
                }),
            ))
            .child(div().ml_auto().child(button(
                SharedString::from(format!("peek-end-{display_id}")),
                t("End", "关闭"),
                Some("icons/stop.svg"),
                ButtonTone::Stop,
                ButtonSize::Small,
                theme,
                cx.listener(move |this, _, _, cx| {
                    this.trigger(UiAction::EndDisplay(display_id), cx);
                }),
            )))
    }

    fn render_peek_card(
        &self,
        disp: &DisplaySummary,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let display_id = disp.display_id;
        let state_badge = if disp.takeover_active {
            status_badge(
                t("Takeover", "已接手"),
                BadgeTone::Green,
                Some("icons/hand.svg"),
                theme,
            )
        } else {
            status_badge(t("Working", "运行中"), BadgeTone::Accent, None, theme)
        };

        div()
            .w(px(316.))
            .p(px(12.))
            .rounded(px(12.))
            .bg(if disp.takeover_active {
                theme.asking_card
            } else {
                theme.elevated_card()
            })
            .border_1()
            .border_color(if disp.takeover_active {
                theme.asking_border
            } else {
                theme.card_border
            })
            .shadow(elevation::card())
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(self.render_peek_preview(disp, theme, cx))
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
                            .flex()
                            .flex_col()
                            .gap(px(1.))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme.label)
                                    .truncate()
                                    .child(tf!("Display #{display_id}", "显示器 #{display_id}")),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(theme.secondary)
                                    .truncate()
                                    .child(format!(
                                        "{}×{} · {} · {}",
                                        disp.width,
                                        disp.height,
                                        window_count_label(disp.window_count),
                                        disp.session_key
                                    )),
                            ),
                    )
                    .child(state_badge),
            )
            .child(Self::render_peek_actions(disp, theme, cx))
    }

    pub(super) fn render_viewer_tab(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let Some(disp) = self.state.active_display() else {
            return empty_state(
                "icons/display.svg",
                t("No Display Selected", "未选择显示器"),
                t(
                    "Once an agent creates a virtual display, open it from Peek to watch live WGC frames or take over.",
                    "当 Agent 创建虚拟显示器后，可从“预览”打开实时视图或随时接手操作。",
                ),
                None,
                theme,
            );
        };

        let mut container = div().flex_1().min_h_0().flex().flex_col().gap(px(12.));
        if self.state.snapshot.displays.len() > 1 {
            container = container.child(self.render_viewer_switcher(theme, cx));
        }
        let meta_footer = div()
            .flex_none()
            .px(px(4.))
            .flex()
            .items_center()
            .justify_between()
            .text_size(px(11.))
            .text_color(theme.secondary)
            .child(format!(
                "({}) · {}×{} @ {}Hz",
                disp.session_key, disp.width, disp.height, disp.refresh_hz
            ))
            .child(format!(
                "({},{}) · {}",
                disp.bounds.x,
                disp.bounds.y,
                window_count_label(disp.window_count)
            ));

        container
            .child(Self::render_viewer_control_bar(disp, theme, cx))
            .child(self.render_viewer_canvas(disp, theme))
            .child(meta_footer)
    }

    fn render_viewer_switcher(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let mut switcher = div().flex_none().flex().items_center().gap(px(6.));
        let accent = theme.accent;
        let hover_bg = theme.control_hover;
        for item in &self.state.snapshot.displays {
            let id = item.display_id;
            let active = Some(id) == self.state.selected_display;
            switcher = switcher.child(
                div()
                    .id(ElementId::Name(format!("viewer-pick-{id}").into()))
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(px(7.))
                    .bg(if active { accent } else { theme.control })
                    .hover(move |s| s.bg(if active { accent } else { hover_bg }))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if active {
                        Theme::on_solid()
                    } else {
                        theme.label
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.trigger(UiAction::OpenViewer(id), cx);
                    }))
                    .child(tf!("Display #{id}", "显示器 #{id}")),
            );
        }
        switcher
    }

    fn render_viewer_control_bar(
        disp: &DisplaySummary,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let display_id = disp.display_id;
        div()
            .flex_none()
            .p(px(12.))
            .rounded(px(12.))
            .bg(if disp.takeover_active {
                theme.asking_card
            } else {
                theme.elevated_card()
            })
            .border_1()
            .border_color(if disp.takeover_active {
                theme.asking_border
            } else {
                theme.card_border
            })
            .shadow(elevation::card())
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(dot(
                        9.,
                        if disp.takeover_active {
                            theme.green
                        } else {
                            theme.accent
                        },
                    ))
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
                                    .child(if disp.takeover_active {
                                        t("User Takeover Active", "您已接手此显示器")
                                    } else {
                                        t("Agent Working in Background", "Agent 正在后台操作")
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(theme.secondary)
                                    .truncate()
                                    .child(if disp.takeover_active {
                                        t(
                                            "Agent input is paused until you hand control back.",
                                            "Agent 输入已暂停，直到您交回控制权。",
                                        )
                                    } else {
                                        t(
                                            "Live Windows Graphics Capture stream · isolated from your cursor.",
                                            "实时 WGC 画面流 · 与您的鼠标和窗口完全隔离。",
                                        )
                                    }),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(button(
                        "viewer-toggle-takeover",
                        if disp.takeover_active {
                            t("Let Agent Continue", "让 Agent 继续")
                        } else {
                            t("Take Over", "接手操作")
                        },
                        Some(if disp.takeover_active {
                            "icons/play.svg"
                        } else {
                            "icons/hand.svg"
                        }),
                        if disp.takeover_active {
                            ButtonTone::Green
                        } else {
                            ButtonTone::Orange
                        },
                        ButtonSize::Regular,
                        theme,
                        cx.listener(move |this, _, _, cx| {
                            this.trigger(UiAction::ToggleTakeover(display_id), cx);
                        }),
                    ))
                    .child(button(
                        "viewer-end-display",
                        t("End Display", "关闭显示器"),
                        Some("icons/stop.svg"),
                        ButtonTone::Stop,
                        ButtonSize::Regular,
                        theme,
                        cx.listener(move |this, _, _, cx| {
                            this.trigger(UiAction::EndDisplay(display_id), cx);
                        }),
                    )),
            )
    }

    fn render_viewer_canvas(&self, disp: &DisplaySummary, theme: &Theme) -> Div {
        let canvas_inner: AnyElement = if let Some(frame) = self.state.frames.get(&disp.display_id)
        {
            img(ImageSource::Render(frame.image.clone()))
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(8.))
                .child(icon("icons/display.svg", 26., theme.secondary))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(theme.secondary)
                        .child(t(
                            "Waiting for live Windows Graphics Capture frame…",
                            "正在等待实时 WGC 画面帧…",
                        )),
                )
                .into_any_element()
        };

        div()
            .flex_1()
            .min_h(px(240.))
            .w_full()
            .p(px(6.))
            .rounded(px(12.))
            .overflow_hidden()
            .bg(theme.screen_empty)
            .border_1()
            .border_color(if disp.takeover_active {
                theme.green
            } else {
                theme.card_border
            })
            .shadow(elevation::card())
            .child(canvas_inner)
    }
}
