//! Give and Take Back controls for hosts that can move existing windows.
use crate::{
    ButtonSize, Keyboard as _, Theme,
    viewer::{Frame, Mode, Translate},
};
use gpui::{
    App, Bounds, InteractiveElement, MouseButton, ParentElement, Pixels, Role,
    StatefulInteractiveElement, Styled, canvas, div, prelude::FluentBuilder, px, svg,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Give,
    TakeBack,
}

pub fn controls(
    theme: &Theme,
    t: Translate,
    frame: Frame,
    mode: Mode,
    open: impl Fn(Direction, &mut App) + Clone + 'static,
    measured: impl Fn(Direction, Bounds<Pixels>) + Copy + 'static,
) -> gpui::Div {
    div()
        .flex_none()
        .h(px(ButtonSize::Large.height()))
        .flex()
        .rounded(px(ButtonSize::Large.radius()))
        .overflow_hidden()
        .bg(theme.control)
        .child(half(
            Direction::Give,
            frame,
            if mode == Mode::Manual {
                t("Move Here", "移到这里")
            } else {
                t("Give", "交给")
            },
            mode != Mode::Review,
            theme,
            open.clone(),
            measured,
        ))
        .child(div().w(px(1.)).my(px(6.)).bg(theme.secondary.opacity(0.25)))
        .child(half(
            Direction::TakeBack,
            frame,
            t("Take Back", "取回"),
            true,
            theme,
            open,
            measured,
        ))
}
fn half(
    menu: Direction,
    frame: Frame,
    title: &'static str,
    enabled: bool,
    theme: &Theme,
    open: impl Fn(Direction, &mut App) + 'static,
    measured: impl Fn(Direction, Bounds<Pixels>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let (element_id, icon) = match menu {
        Direction::Give => ("give", "icons/give.svg"),
        Direction::TakeBack => ("take-back", "icons/take-back.svg"),
    };
    let fg = if enabled {
        theme.label
    } else {
        theme.secondary.opacity(0.6)
    };

    div()
        .id(element_id)
        .relative()
        .role(Role::Button)
        .aria_label(title)
        .flex_none()
        .h(px(ButtonSize::Large.height()))
        .flex()
        .items_center()
        .gap(px(5.))
        .px(px(12.))
        // GPUI clips children to rectangles, so each half rounds its own
        // outer side for the hover to match the capsule.
        .map(|d| match menu {
            Direction::Give => d.rounded_l(px(ButtonSize::Large.radius())),
            Direction::TakeBack => d.rounded_r(px(ButtonSize::Large.radius())),
        })
        .text_size(px(13.))
        .font_weight(gpui::FontWeight::NORMAL)
        .text_color(fg)
        .when(enabled && frame == Frame::Window, |d| {
            d.focusable_button(theme)
        })
        .when(enabled, |d| {
            d.hover(|s| s.bg(theme.control_hover))
                .active(|s| s.opacity(0.7))
                .on_click(move |_, _, cx| {
                    open(menu, cx);
                })
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(svg().path(icon).flex_none().size(px(14.)).text_color(fg))
        .child(title)
        .child(
            canvas(
                move |bounds, _, _| {
                    measured(menu, bounds);
                },
                |_, (), _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
}
