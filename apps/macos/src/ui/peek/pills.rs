//! Pills on an Agent Display's Peek tile: answering a wait, Window Access, and the Autonomy Mode.

use crate::i18n::t;
use crate::model::DisplayId;
use crate::ui::kit;
use crate::ui::shell::{Shell, tell};
use crate::ui::status::{AccessLine, Wait};
use crate::ui::theme::Theme;
use gpui::{
    InteractiveElement, IntoElement, MouseButton, ParentElement, Role, SharedString,
    StatefulInteractiveElement, Styled, WeakEntity, Window, div, prelude::FluentBuilder, px, svg,
};

/// The pills at the bottom of the picture of a tile whose agent waits.
/// "Let the agent continue", for an action waiting on the user's front
/// app, runs it now with Agent Screen in front for a moment
/// (`control::front_hold`); for real input waiting in Auto it is the
/// user's Allow. Hand Over and Keep answer a Window Request waiting in
/// Auto (ADR 0025).
pub(super) fn wait_pills(
    id: DisplayId,
    wait: &Wait,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement {
    let row = div()
        .absolute()
        .bottom(px(6.))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .gap(px(6.));
    match wait {
        &Wait::Window(serial) => row
            .child(pill(
                format!("window-wait-give-{id}"),
                t("Hand Over", "交给它"),
                None,
                theme.accent,
                {
                    let shell = shell.clone();
                    move |_, cx| {
                        tell(&shell, cx, move |shell, cx| {
                            shell.answer_window_wait(
                                id,
                                Some(serial),
                                crate::autonomy::WaitAnswer::HandOver,
                                cx,
                            );
                        });
                    }
                },
            ))
            .child(pill(
                format!("window-wait-keep-{id}"),
                t("Keep", "保留"),
                None,
                theme.secondary,
                {
                    let shell = shell.clone();
                    move |_, cx| {
                        tell(&shell, cx, move |shell, cx| {
                            shell.answer_window_wait(
                                id,
                                Some(serial),
                                crate::autonomy::WaitAnswer::Keep,
                                cx,
                            );
                        });
                    }
                },
            )),
        Wait::Hands => row.child(pill(
            format!("hands-continue-{id}"),
            t("Let the agent continue", "让 Agent 继续"),
            Some("icons/play.svg"),
            theme.accent,
            {
                let shell = shell.clone();
                move |_, cx| tell(&shell, cx, move |shell, cx| shell.allow_hands(id, cx))
            },
        )),
        _ => row.child(pill(
            format!("let-continue-{id}"),
            t("Let the agent continue", "让 Agent 继续"),
            Some("icons/play.svg"),
            theme.accent,
            {
                let shell = shell.clone();
                move |window, cx| crate::ui::shell::let_continue(&shell, id, window, cx)
            },
        )),
    }
}

fn pill(
    id: String,
    title: &'static str,
    icon: Option<&'static str>,
    color: gpui::Hsla,
    action: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(gpui::ElementId::Name(id.into()))
        .role(Role::Button)
        .aria_label(title)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            action(window, cx);
        })
        .flex()
        .items_center()
        .gap(px(4.))
        .px(px(10.))
        .py(px(3.))
        .rounded(kit::control_radius(20.))
        .bg(color.opacity(0.88))
        .hover(move |s| s.bg(color))
        .text_size(px(11.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(gpui::white())
        .children(icon.map(|icon| {
            svg()
                .path(icon)
                .flex_none()
                .size(px(10.))
                .text_color(gpui::white())
        }))
        .child(title)
}

/// The session's Window Access on its tile: a pill at the bottom-left of
/// the picture, with the scope on hover and × to revoke it.
pub(super) fn access_pill(
    id: DisplayId,
    access: AccessLine,
    theme: &Theme,
    shell: WeakEntity<Shell>,
) -> impl IntoElement {
    let color = if access.paused {
        gpui::white().opacity(0.75)
    } else {
        theme.orange
    };
    let hint = access.long.clone();
    div()
        .id(gpui::ElementId::Name(format!("access-{id}").into()))
        .absolute()
        .left(px(5.))
        .bottom(px(5.))
        .max_w(px(180.))
        .h(px(18.))
        .pl(px(6.))
        .pr(px(2.))
        .flex()
        .items_center()
        .gap(px(3.))
        .rounded(kit::control_radius(18.))
        .bg(gpui::black().opacity(0.62))
        .text_size(px(10.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(color)
        .tooltip(move |_, cx| kit::hint(hint.clone(), cx))
        .tooltip_show_delay(kit::HINT_DELAY)
        .child(
            svg()
                .path("icons/give.svg")
                .flex_none()
                .size(px(10.))
                .text_color(color),
        )
        .child(div().min_w_0().truncate().child(access.short))
        .child(
            div()
                .id(gpui::ElementId::Name(format!("revoke-{id}").into()))
                .role(Role::Button)
                .aria_label(t("Revoke Window Access", "撤销窗口授权"))
                .flex_none()
                .size(px(14.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .hover(|s| s.bg(gpui::white().opacity(0.2)))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    tell(&shell, cx, move |shell, cx| shell.revoke_access(id, cx));
                })
                .child(
                    svg()
                        .path("icons/close.svg")
                        .size(px(7.))
                        .text_color(gpui::white()),
                ),
        )
}

/// The Autonomy Mode under "+": nothing in Ask, a neutral Auto, a red
/// YOLO. A click opens Settings at the Autonomy row (ADR 0025). Peek has
/// no header, so it sits where the add tile's label would.
pub(super) fn mode_pill(
    mode: agent_screen_model::autonomy::Mode,
    narrow: bool,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> Option<impl IntoElement> {
    use agent_screen_model::autonomy::Mode;
    let (label, color) = match mode {
        Mode::Ask => return None,
        Mode::Auto => (t("Auto", "自动"), theme.secondary),
        Mode::Yolo => ("YOLO", theme.red),
    };
    let name = crate::ui::setup::mode_name(mode);
    let shell = shell.clone();
    Some(
        div()
            .id("autonomy-pill")
            .role(Role::Button)
            .aria_label(SharedString::from(tf!(
                "Autonomy Mode: {name}. Open Settings",
                "自主模式：{name}，打开设置"
            )))
            .absolute()
            .when(narrow, |d| d.bottom(px(12.)).left_0().right_0())
            .when(!narrow, |d| d.top(px(6.)).right(px(6.)))
            .flex()
            .justify_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                tell(&shell, cx, Shell::open_setup);
            })
            .child(
                div()
                    .px(px(6.))
                    .py(px(1.))
                    .rounded(kit::control_radius(14.))
                    .bg(color.opacity(0.16))
                    .hover(move |s| s.bg(color.opacity(0.26)))
                    .text_size(px(9.5))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(color)
                    .child(label),
            ),
    )
}
