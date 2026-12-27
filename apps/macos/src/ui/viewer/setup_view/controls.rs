use super::{SetupPlan, Theme, Viewer, measure, t};
use crate::mac::native;
use crate::ui::kit::Keyboard;
use agent_screen_model::phone::PhoneInfo;
use gpui::{
    App, Context, InteractiveElement, MouseButton, ParentElement, Role, StatefulInteractiveElement,
    Styled, div, prelude::FluentBuilder, px,
};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(in crate::ui::viewer) struct Controls {
    pub(in crate::ui::viewer) code: Option<&'static str>,
    expanded: bool,
    copied: Option<(&'static str, Instant)>,
}

impl Controls {
    pub(super) fn footer(
        &mut self,
        phone: &PhoneInfo,
        plan: &SetupPlan,
        theme: &Theme,
        cx: &mut Context<Viewer>,
    ) -> gpui::Div {
        if self.code != Some(plan.code) {
            *self = Self {
                code: Some(plan.code),
                ..Self::default()
            };
        }
        let prompt = plan.agent_prompt(phone);
        let viewer = cx.weak_entity();
        let toggle = if self.expanded {
            t("Hide details", "收起详情")
        } else {
            t("Details", "查看详情")
        };
        let row = div()
            .flex()
            .justify_center()
            .gap(px(14.))
            .child(self.copy_button(
                "setup-copy-agent",
                t("Copy for agent", "复制给 agent"),
                prompt,
                theme,
                cx,
            ))
            .child(link("setup-details", toggle, theme, move |cx| {
                viewer
                    .update(cx, |v, cx| {
                        v.setup_controls.expanded = !v.setup_controls.expanded;
                        cx.notify();
                    })
                    .ok();
            }));
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(row)
            .when(self.expanded, |d| {
                let diagnostics = plan.diagnostics(phone);
                let details = plan.details(&diagnostics);
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .p(px(10.))
                        .rounded(px(10.))
                        .bg(theme.label.opacity(0.05))
                        .text_size(px(11.))
                        .line_height(px(15.))
                        .text_color(theme.secondary)
                        .child(diagnostics)
                        .children(
                            plan.detail
                                .as_ref()
                                .map(|text| div().text_color(theme.label).child(text.clone())),
                        )
                        .child(self.copy_button(
                            "setup-copy-details",
                            t("Copy details", "复制详情"),
                            details,
                            theme,
                            cx,
                        )),
                )
            })
    }

    fn copy_button(
        &self,
        id: &'static str,
        label: &'static str,
        text: String,
        theme: &Theme,
        cx: &Context<Viewer>,
    ) -> gpui::Stateful<gpui::Div> {
        let viewer = cx.weak_entity();
        let label = if self.copied.is_some_and(|(which, _)| which == id) {
            t("Copied", "已复制")
        } else {
            label
        };
        link(id, label, theme, move |cx| {
            native::copy(&text);
            viewer
                .update(cx, |v, cx| {
                    let copied = Some((id, Instant::now()));
                    v.setup_controls.copied = copied;
                    cx.notify();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(1500))
                            .await;
                        this.update(cx, |v, cx| {
                            if v.setup_controls.copied == copied {
                                v.setup_controls.copied = None;
                                cx.notify();
                            }
                        })
                        .ok();
                    })
                    .detach();
                })
                .ok();
        })
    }
}

fn link(
    id: &'static str,
    label: &'static str,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let mut ink = theme.accent;
    ink.l = if theme.card.l < 0.5 { 0.77 } else { 0.34 };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .flex()
        .items_center()
        .justify_center()
        .h(px(24.))
        .text_size(px(12.))
        .cursor_pointer()
        .text_color(ink)
        .hover(Styled::underline)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .keyboard(action, theme)
        .child(label)
        .child(measure(id))
}
