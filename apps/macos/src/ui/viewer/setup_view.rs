//! The phone Viewer's Setup view, rendered from a `SetupPlan`.

mod controls;
use super::{Viewer, measure};
use crate::i18n::t;
use crate::phone::setup::SetupPlan;
use crate::ui::kit::key_button_if;
use crate::ui::shell::tell;
use crate::ui::theme::Theme;
pub(super) use controls::Controls;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px, svg,
};

pub(super) fn setup_view(
    viewer: &mut Viewer,
    phone: &agent_screen_model::phone::PhoneInfo,
    plan: SetupPlan,
    theme: &Theme,
    cx: &mut Context<Viewer>,
) -> gpui::Div {
    let footer = viewer.setup_controls.footer(phone, &plan, theme, cx);
    let preparing = matches!(plan.code, "ios-ddi" | "connecting");
    let actions: Vec<gpui::AnyElement> = plan
        .actions
        .into_iter()
        .map(|btn| {
            let pid = phone.id.clone();
            let action = btn.action;
            let shell = viewer.shell.clone();
            let button = key_button_if(
                btn.id,
                btn.label,
                btn.primary.then_some(theme.accent),
                !btn.busy,
                theme,
                move |cx| {
                    let pid = pid.clone();
                    tell(&shell, cx, move |shell, cx| {
                        shell.run_phone_setup_action(&pid, action, cx);
                    });
                },
            );
            div()
                .relative()
                .child(button)
                .child(measure(btn.id))
                .into_any_element()
        })
        .collect();

    let content = div()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(12.))
        .child(
            div().flex().justify_center().child(
                svg()
                    .path("icons/phone.svg")
                    .size(px(28.))
                    .text_color(if preparing {
                        theme.accent
                    } else {
                        theme.orange
                    }),
            ),
        )
        .child(
            div()
                .text_center()
                .text_size(px(15.))
                .line_height(px(20.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.label)
                .child(plan.title),
        )
        .children(plan.status.map(|text| {
            div()
                .text_center()
                .text_size(px(12.))
                .text_color(theme.secondary)
                .child(text)
        }))
        .children(plan.progress.map(|progress| progress_bar(progress, theme)))
        .when(!plan.steps.is_empty(), |d| {
            d.child(step_list(plan.steps, theme))
        })
        .children(plan.note.map(|note| {
            div()
                .text_center()
                .text_size(px(12.))
                .line_height(px(17.))
                .text_color(theme.secondary)
                .child(note)
        }))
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
        .child(footer);

    div()
        .size_full()
        .flex()
        .flex_col()
        .justify_center()
        .px(px(18.))
        .py(px(26.))
        .child(
            div()
                .id(plan.code)
                .max_h_full()
                .overflow_y_scroll()
                .px(px(4.))
                .py(px(6.))
                .child(content),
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
                        .text_color(theme.label)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(format!("{}.", index + 1)),
                )
                .child(div().min_w_0().text_color(theme.label).child(step))
        }))
}
