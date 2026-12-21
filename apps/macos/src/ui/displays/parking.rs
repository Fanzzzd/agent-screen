use super::Displays;
use super::arrange::{Grab, Grip};
use super::map::CANVAS;
use crate::i18n::t;
use crate::ui::kit::Keyboard;
use crate::ui::shell::tell;
use crate::ui::theme::Theme;
use agent_screen_model::arrangement::{ParkChoice, Side};
use gpui::{
    Context, CursorStyle, InteractiveElement, IntoElement, MouseButton, ParentElement, Role,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px, svg,
};

pub(super) const HEIGHT: f32 = 42.;
const WIDTH: f32 = 128.;

pub(super) fn target((x, y): (f32, f32)) -> Option<Side> {
    if !(0. ..=HEIGHT).contains(&y) {
        return None;
    }
    Side::ALL.into_iter().find(|&side| {
        let left = start(side);
        (left..=left + WIDTH).contains(&x)
    })
}

fn start(side: Side) -> f32 {
    match side {
        Side::Left => 10.,
        Side::Right => CANVAS.0 - WIDTH - 10.,
    }
}

impl Displays {
    pub(super) fn preview_park_drag(&mut self, to: Side, cx: &mut Context<Self>) {
        let from = self.park().0.side;
        let origin = self.canvas_origin();
        let point = |side| (origin.0 + start(side) + WIDTH / 2., origin.1 + HEIGHT / 2.);
        self.press(
            Grip::Park {
                from,
                at: point(from),
            },
            point(from),
            cx,
        );
        self.pointer_moved(point(to), true, cx);
        self.mouse_up(Some(point(to)), cx);
    }

    pub(super) fn park_on(&mut self, side: Side, cx: &mut Context<Self>) {
        if self.applying || self.fix || self.park().0.side == side {
            return;
        }
        if self.source.example().is_some() {
            self.preview_side = Some(side);
            cx.notify();
        } else {
            tell(&self.shell, cx, move |shell, cx| {
                shell.choose_park(ParkChoice::Side(side), cx);
            });
        }
    }

    pub(super) fn parking_row(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self.park().0.side;
        let drag = match self.grab {
            Some(Grab {
                grip: Grip::Park { at, .. },
                moved: true,
                ..
            }) => Some(at),
            _ => None,
        };
        let hover = theme.accent;
        let over = drag.and_then(target) == Some(active.other());
        let hint = if over {
            t("Release to switch sides", "松开切换停放侧")
        } else {
            t("Drop in the other corner", "拖到另一侧的虚线框内")
        };
        div()
            .absolute()
            .top_0()
            .left_0()
            .w_full()
            .h(px(HEIGHT))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(11.))
            .text_color(theme.secondary)
            .when(drag.is_some(), |d| d.child(hint))
            .children(Side::ALL.map(|side| {
                let chosen = side == active;
                let label = match (chosen, side) {
                    (true, _) => t("Agent Displays", "Agent 显示器"),
                    (false, Side::Left) => t("Park on the Left", "停到左侧"),
                    (false, Side::Right) => t("Park on the Right", "停到右侧"),
                };
                let entity = cx.entity().downgrade();
                div()
                    .id(if side == Side::Left {
                        "map-left"
                    } else {
                        "map-right"
                    })
                    .absolute()
                    .left(px(start(side)))
                    .top(px(7.))
                    .w(px(WIDTH))
                    .h(px(28.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap(px(5.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .when(over && !chosen, |d| {
                        d.bg(hover.opacity(0.12))
                            .border_color(hover)
                            .text_color(hover)
                    })
                    .when(chosen, |d| {
                        d.cursor(CursorStyle::OpenHand)
                            .bg(theme.control)
                            .text_color(theme.label)
                            .child(
                                svg()
                                    .path("icons/display.svg")
                                    .size(px(14.))
                                    .text_color(theme.secondary),
                            )
                            .when(drag.is_some(), |d| d.opacity(0.4))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, e: &gpui::MouseDownEvent, _, cx| {
                                    this.press(
                                        Grip::Park {
                                            from: side,
                                            at: (0., 0.),
                                        },
                                        (e.position.x.into(), e.position.y.into()),
                                        cx,
                                    );
                                    cx.stop_propagation();
                                }),
                            )
                    })
                    .when(!chosen, |d| {
                        d.role(Role::Button)
                            .aria_label(label)
                            .when(drag.is_some(), |d| d.border_dashed().border_color(hover))
                            .cursor_pointer()
                            .hover(move |s| s.text_color(hover).bg(hover.opacity(0.10)))
                            .keyboard(
                                move |cx| {
                                    entity.update(cx, |this, cx| this.park_on(side, cx)).ok();
                                },
                                theme,
                            )
                    })
                    .child(label)
            }))
            .when_some(drag, |d, at| {
                d.child(
                    div()
                        .absolute()
                        .top(px(10.))
                        .left(px((at.0 - 11.).clamp(0., CANVAS.0 - 22.)))
                        .child(
                            svg()
                                .path("icons/display.svg")
                                .size(px(22.))
                                .text_color(hover),
                        ),
                )
            })
    }
}
