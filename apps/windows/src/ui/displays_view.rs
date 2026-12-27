//! Windows frame and command adapters for Peek and the Viewer.
use super::kit::Theme;
use super::state::{UiAction, UiTab};
use super::views::WindowsShellView;
use crate::core::{CoreError, DisplaySummary, WindowsCore};
use crate::i18n::t;
use agent_screen_ui::{
    desktop,
    viewer::{self, Action, Mode},
};
use gpui::{
    Context, Div, InteractiveElement, IntoElement, MouseButton, ParentElement, Styled, div,
};
use std::sync::Arc;

impl WindowsShellView {
    /// Run a host operation that waits for other apps' windows off the UI thread.
    pub(super) fn run_host(
        &mut self,
        cx: &mut Context<Self>,
        operation: impl FnOnce(&WindowsCore) -> Result<(), CoreError> + Send + 'static,
        failure: &'static str,
    ) {
        if self.host_operation.is_some() {
            self.state.last_error = Some(
                t(
                    "Another window is still moving. Try again in a moment.",
                    "另一个窗口仍在移动，请稍后再试。",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        let core = Arc::clone(&self.core);
        let work = cx
            .background_executor()
            .spawn(async move { operation(&core) });
        self.host_operation = Some(cx.spawn(async move |view, cx| {
            let result = work.await;
            view.update(cx, |this, cx| {
                this.host_operation = None;
                if let Err(err) = result {
                    tracing::warn!(%err, "windows ui: host operation failed");
                    this.state.last_error = Some(failure.into());
                }
                this.sync_from_core(cx);
            })
            .ok();
        }));
        cx.notify();
    }

    fn display<'a>(&'a self, d: &'a DisplaySummary) -> desktop::Display<'a> {
        desktop::Display {
            id: d.display_id,
            label: &d.label,
            agent: &d.client,
            mode: if d.takeover_active {
                Mode::Paused
            } else {
                Mode::ReadOnly
            },
            frame: self.state.frames.get(&d.display_id).map(|f| &f.image),
            t,
        }
    }

    pub(super) fn render_peek_tab(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let tiles = self.state.snapshot.displays.iter().map(|d| {
            let id = d.display_id;
            let view = cx.weak_entity();
            self.display(d).tile(theme, move |_, cx| {
                view.update(cx, |this, cx| this.trigger(UiAction::OpenViewer(id), cx))
                    .ok();
            })
        });
        let mut tools = desktop::peek_tools(theme, t("Hide to tray", "收起到托盘"));
        for (id, tab, label, icon) in [
            (
                "approvals",
                UiTab::Approvals,
                t("Approvals", "审批队列"),
                "icons/bell.svg",
            ),
            (
                "setup",
                UiTab::Setup,
                t("Settings", "设置"),
                "icons/overview.svg",
            ),
        ] {
            let view = cx.weak_entity();
            tools = tools.child(viewer::icon_button(id, icon, label, theme, move |cx| {
                view.update(cx, |this, cx| this.trigger(UiAction::SelectTab(tab), cx))
                    .ok();
            }));
        }
        if self.state.snapshot.displays.is_empty() {
            desktop::empty(theme, t, "agent-screen-windows.exe mcp", tools)
        } else {
            desktop::peek_page(theme, tiles, tools)
        }
    }

    pub(super) fn render_viewer_tab(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
        alerts: Option<Div>,
        viewport: gpui::Size<gpui::Pixels>,
    ) -> Div {
        let Some(d) = self.state.active_display() else {
            return self.render_peek_tab(theme, cx);
        };
        let id = d.display_id;
        let controls = Self::window_controls(id, theme, cx);
        let mut details: Vec<_> = alerts
            .into_iter()
            .map(IntoElement::into_any_element)
            .collect();
        if self.closing == Some(id) {
            let view = cx.weak_entity();
            details.push(desktop::confirmation(theme, t, move |yes, cx| {
                view.update(cx, |this, cx| {
                    this.closing = None;
                    if yes && this.state.selected_display == Some(id) {
                        this.run_host(
                            cx,
                            move |core| core.end_display_from_ui(id),
                            t(
                                "Could not close the display. Try again.",
                                "无法关闭显示器，请重试。",
                            ),
                        );
                    }
                    cx.notify();
                })
                .ok();
            }));
        }
        let picker = self.picker_view(id, theme, cx, viewport);
        let view = cx.weak_entity();
        div().relative().size_full().child(self.display(d).viewer(
            theme,
            Some(controls.into_any_element()),
            details,
            |screen| {
                div()
                    .relative()
                    .size_full()
                    .child(screen.on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| {
                            if this.picker.take().is_some() {
                                cx.notify();
                            }
                        }),
                    ))
                    .children(picker)
            },
            move |action, _, cx| {
                view.update(cx, |this, cx| {
                    if this.state.selected_display != Some(id) {
                        return;
                    }
                    match action {
                        Action::Pause => this.trigger(UiAction::SetTakeover(id, true), cx),
                        Action::Resume => this.trigger(UiAction::SetTakeover(id, false), cx),
                        Action::Collapse => this.trigger(UiAction::SelectTab(UiTab::Peek), cx),
                        Action::Close => {
                            this.picker = None;
                            this.closing = Some(id);
                            cx.notify();
                        }
                        Action::TakeOver | Action::Review => {}
                    }
                })
                .ok();
            },
        ))
    }
}
