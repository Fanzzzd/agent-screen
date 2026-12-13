//! The phone Viewer's Setup view, rendered from a `SetupPlan`.

use super::measure;
use crate::i18n::t;
use crate::phone::setup::{SetupPlan, SetupTone};
use crate::ui::shell::{Shell, tell};
use crate::ui::theme::Theme;
use gpui::{
    Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Role, SharedString,
    StatefulInteractiveElement, Styled, WeakEntity, div, prelude::FluentBuilder, px, svg,
};
use std::cell::Cell;

/// One clickable pill button inside the phone Viewer's Setup view.
pub(super) fn setup_button(
    id: &'static str,
    label: impl Into<SharedString>,
    primary: bool,
    disabled: bool,
    theme: &Theme,
    on_press: impl Fn(&mut Shell, &mut Context<Shell>) + 'static,
    shell: WeakEntity<Shell>,
) -> gpui::Stateful<gpui::Div> {
    let label = label.into();
    let bg = if primary {
        if disabled {
            theme.accent.opacity(0.45)
        } else {
            theme.accent
        }
    } else {
        theme.control
    };
    let fg = if primary {
        gpui::white()
    } else if disabled {
        theme.secondary
    } else {
        theme.label
    };
    let on_press = std::rc::Rc::new(on_press);
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .h(px(30.))
        .px(px(14.))
        .rounded(px(8.))
        .bg(bg)
        .when(!disabled, |d| {
            d.hover(|s| {
                if primary {
                    s.opacity(0.88)
                } else {
                    s.bg(theme.control_hover)
                }
            })
            .active(|s| s.opacity(0.75))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let on_press = std::rc::Rc::clone(&on_press);
                tell(&shell, cx, move |shell, cx| on_press(shell, cx));
            })
        })
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(fg)
        .child(label)
        .child(measure(id))
}

/// Data-driven Setup view rendered from [`SetupPlan`] (#378, ADR 0037).
pub(super) fn setup_view(
    phone: &agent_screen_model::phone::PhoneInfo,
    retrying: bool,
    preview: Option<SetupPlan>,
    active_code: &Cell<Option<&'static str>>,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> gpui::Div {
    let plan = preview
        .or_else(|| crate::phone::setup(phone, retrying))
        .unwrap_or_else(|| SetupPlan {
            code: "connecting",
            title: t("Connecting to phone…", "正在连接手机…").into(),
            detail: None,
            steps: Vec::new(),
            actions: Vec::new(),
            progress: None,
            note: None,
        });
    active_code.set(Some(plan.code));
    let detail_box = plan.detail.map(|(text, tone)| {
        let color = match tone {
            SetupTone::Neutral => theme.label,
            SetupTone::Secondary => theme.secondary,
            SetupTone::Warning => theme.orange,
            SetupTone::Error => theme.red,
        };
        (text, color)
    });
    let actions: Vec<gpui::AnyElement> = plan
        .actions
        .into_iter()
        .map(|btn| {
            let pid = phone.id.clone();
            let action = btn.action;
            setup_button(
                btn.id,
                btn.label,
                btn.primary,
                btn.busy,
                theme,
                move |shell, cx| shell.run_phone_setup_action(pid.clone(), action, cx),
                shell.clone(),
            )
            .into_any_element()
        })
        .collect();

    div()
        .size_full()
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(10.))
        .px(px(20.))
        .child(
            div().flex().justify_center().child(
                svg()
                    .path("icons/phone.svg")
                    .size(px(26.))
                    .text_color(theme.orange),
            ),
        )
        .child(
            div()
                .text_center()
                .text_size(px(13.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.label)
                .child(plan.title),
        )
        .children(detail_box.map(|(text, color)| {
            div()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(theme.label.opacity(0.05))
                .text_size(px(11.5))
                .line_height(px(15.5))
                .text_color(color)
                .child(text)
        }))
        .children(plan.progress.map(|progress| progress_bar(progress, theme)))
        .when(!plan.steps.is_empty(), |d| {
            d.child(step_list(plan.steps, theme))
        })
        .when(!actions.is_empty(), |d| {
            d.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .pt(px(2.))
                    .children(actions),
            )
        })
        .children(plan.note.map(|other| {
            div()
                .text_size(px(11.5))
                .text_color(theme.secondary)
                .child(other)
        }))
        .child(
            div()
                .text_center()
                .text_size(px(11.))
                .text_color(theme.secondary)
                .child(t(
                    "Agent Screen checks again every few seconds.",
                    "Agent Screen 每隔几秒会重新检查。",
                )),
        )
}

/// A thin bar showing how far a download or install has come.
fn progress_bar(progress: f32, theme: &Theme) -> gpui::Div {
    div()
        .w_full()
        .h(px(4.))
        .rounded_full()
        .bg(theme.label.opacity(0.1))
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .rounded_full()
                .bg(theme.accent)
                .w(gpui::relative(progress.clamp(0.0, 1.0))),
        )
}

/// The numbered steps the user follows to finish setup.
fn step_list(steps: Vec<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap(px(5.))
        .children(steps.into_iter().enumerate().map(|(index, step)| {
            div()
                .flex()
                .gap(px(6.))
                .text_size(px(12.))
                .child(
                    div()
                        .flex_none()
                        .w(px(14.))
                        .text_color(theme.accent)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(format!("{}.", index + 1)),
                )
                .child(div().min_w_0().text_color(theme.label).child(step))
        }))
}
