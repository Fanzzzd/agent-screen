//! The display Viewer's header and its buttons.

use super::display::recording_badge;
use super::{HEADER, LET_CONTINUE, MENU_BUTTONS};
use crate::i18n::t;
use crate::model::DisplayId;
use crate::ui::kit::control_radius;
use crate::ui::shell::{Shell, tell};
use crate::ui::status::{Kind, Wait};
use crate::ui::theme::Theme;
use gpui::{
    App, Bounds, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, Role,
    SharedString, StatefulInteractiveElement, Styled, WeakEntity, canvas, div,
    prelude::FluentBuilder, px, svg,
};
use std::cell::Cell;

/// What a display's header shows.
pub(super) struct HeaderParts<'a> {
    pub(super) id: DisplayId,
    pub(super) label: &'a str,
    pub(super) recording: bool,
    pub(super) status: gpui::AnyElement,
    pub(super) kind: Kind,
    pub(super) waiting: Wait,
    pub(super) agent: &'a str,
}

/// The primary button for `kind`: its title, icon and tint.
fn primary_button(
    kind: Kind,
    agent: &str,
    theme: &Theme,
) -> Option<(String, Option<&'static str>, Option<Hsla>)> {
    match kind {
        Kind::Manual => None,
        Kind::Agent => Some((t("Take Over", "接手操作").to_string(), None, None)),
        Kind::Help => Some((
            t("Take Over", "接手操作").to_string(),
            Some("icons/hand.svg"),
            Some(theme.orange),
        )),
        Kind::Takeover => Some((
            tf!("Let {agent} Continue", "让 {agent} 继续"),
            Some("icons/play.svg"),
            Some(theme.accent),
        )),
        Kind::Review | Kind::Disconnected => Some((
            t("Review Windows…", "查看窗口…").to_string(),
            None,
            Some(theme.accent),
        )),
    }
}

/// The buttons that answer what the agent waits for: the user leaving an
/// app, a window they use, or their hands.
fn wait_buttons(
    header: gpui::Stateful<gpui::Div>,
    id: DisplayId,
    waiting: Wait,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> gpui::Stateful<gpui::Div> {
    header
        // The agent waits for the user to leave an app: they may let it
    // continue now instead (`control::front_hold`).
    .when(waiting != Wait::Front, |d| {
        LET_CONTINUE.with(|b| b.set(None));
        d
    })
    // In Auto: a Window Request waits for a window the user is using,
    // or real input for their hands (ADR 0025).
    .when_some(
        match waiting {
            Wait::Window(serial) => Some(serial),
            _ => None,
        },
        |d, serial| {
            let (give, keep) = (shell.clone(), shell.clone());
            d.child(button(
                "window-wait-give",
                t("Hand Over", "交给它").to_string(),
                None,
                Some(theme.accent),
                theme,
                move |cx| {
                    tell(&give, cx, move |shell, cx| {
                        shell.answer_window_wait(
                            id,
                            Some(serial),
                            crate::autonomy::WaitAnswer::HandOver,
                            cx,
                        );
                    });
                },
            ))
            .child(button(
                "window-wait-keep",
                t("Keep", "保留").to_string(),
                None,
                None,
                theme,
                move |cx| {
                    tell(&keep, cx, move |shell, cx| {
                        shell.answer_window_wait(
                            id,
                            Some(serial),
                            crate::autonomy::WaitAnswer::Keep,
                            cx,
                        );
                    });
                },
            ))
        },
    )
    .when(waiting == Wait::Hands, |d| {
        let allow = shell.clone();
        d.child(button(
            "hands-continue",
            t("Let the agent continue", "让 Agent 继续").to_string(),
            Some("icons/play.svg"),
            Some(theme.accent),
            theme,
            move |cx| tell(&allow, cx, move |shell, cx| shell.allow_hands(id, cx)),
        ))
    })
    .when(waiting == Wait::Front, |d| {
        let shell = shell.clone();
        d.child(
            button(
                "let-continue",
                t("Let the agent continue", "让 Agent 继续").to_string(),
                Some("icons/play.svg"),
                Some(theme.accent),
                theme,
                |_| {},
            )
            .on_click(move |_, window, cx| {
                crate::ui::shell::let_continue(&shell, id, window, cx);
            })
            .child(
                canvas(
                    |bounds, _, _| LET_CONTINUE.with(|b| b.set(Some(bounds))),
                    |_, (), _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            ),
        )
    })
}

pub(super) fn header(
    parts: HeaderParts<'_>,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement + use<> {
    let HeaderParts {
        id,
        label,
        recording,
        status,
        kind,
        waiting,
        agent,
    } = parts;
    let primary = primary_button(kind, agent, theme);
    let primary_shell = shell.clone();
    let close_shell = shell.clone();
    let dismiss_shell = shell.clone();
    let header = div()
        .id("header")
        .h(px(HEADER))
        .flex_none()
        .flex()
        .items_center()
        .pl(px(16.))
        .pr(px(12.))
        .gap(px(8.))
        // Dragging the header moves the panel.
        .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
        .child(
            div()
                .flex_1()
                .min_w(px(120.))
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(13.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.label)
                                .truncate()
                                .child(label.to_string()),
                        )
                        .when(recording, |d| d.child(recording_badge(theme))),
                )
                .child(status),
        );
    wait_buttons(header, id, waiting, theme, shell)
        .when_some(primary, |d, (title, icon, color)| {
            d.child(button("primary", title, icon, color, theme, move |cx| {
                tell(&primary_shell, cx, move |shell, cx| shell.primary(id, cx));
            }))
        })
        .child(
            div()
                .flex_none()
                .h(px(28.))
                .flex()
                .rounded(control_radius(28.))
                .overflow_hidden()
                .bg(theme.control)
                .child(menu_button(
                    id,
                    WindowMenu::Give,
                    match kind {
                        Kind::Manual => t("Move Here", "移到这里"),
                        _ => t("Give", "交给"),
                    },
                    // An ended display takes no more windows.
                    !matches!(kind, Kind::Review | Kind::Disconnected),
                    theme,
                    shell,
                ))
                .child(div().w(px(1.)).my(px(6.)).bg(theme.secondary.opacity(0.25)))
                .child(menu_button(
                    id,
                    WindowMenu::TakeBack,
                    t("Take Back", "取回"),
                    true,
                    theme,
                    shell,
                )),
        )
        .child(icon_button(
            "close-display",
            "icons/close.svg",
            t("Close Display…", "关闭显示器…"),
            theme,
            move |cx| tell(&dismiss_shell, cx, move |shell, cx| shell.dismiss(id, cx)),
        ))
        .child(icon_button(
            "collapse",
            "icons/chevron-up.svg",
            t("Collapse to Menu Bar", "收起到菜单栏"),
            theme,
            move |cx| {
                tell(&close_shell, cx, |shell, cx| {
                    shell.close_viewer(crate::ui::shell::By::User, cx);
                });
            },
        ))
}

/// Where the header's "Let the agent continue" button was at the last
/// paint, while it shows.
pub(crate) fn let_continue_button() -> Option<Bounds<Pixels>> {
    LET_CONTINUE.with(Cell::get)
}

/// The header's two menus: the user's windows to give the agent, and the
/// display's windows to take back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WindowMenu {
    Give,
    TakeBack,
}

impl WindowMenu {
    fn index(self) -> usize {
        self as usize
    }

    /// Where its button was at the last paint.
    pub(crate) fn button(self) -> Option<Bounds<Pixels>> {
        MENU_BUTTONS.with(Cell::get)[self.index()]
    }
}

/// A button that drops `menu`: one half of the Give | Take Back pair.
pub(super) fn menu_button(
    id: DisplayId,
    menu: WindowMenu,
    title: &'static str,
    enabled: bool,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement {
    let (element_id, icon) = match menu {
        WindowMenu::Give => ("give", "icons/give.svg"),
        WindowMenu::TakeBack => ("take-back", "icons/take-back.svg"),
    };
    let fg = if enabled {
        theme.label
    } else {
        theme.secondary.opacity(0.6)
    };
    let shell = shell.clone();
    div()
        .id(element_id)
        .relative()
        .role(Role::Button)
        .aria_label(title)
        .flex_none()
        .h(px(28.))
        .flex()
        .items_center()
        .gap(px(5.))
        .px(px(12.))
        // GPUI clips children to rectangles, so each half rounds its own
        // outer side for the hover to match the capsule.
        .map(|d| match menu {
            WindowMenu::Give => d.rounded_l(control_radius(28.)),
            WindowMenu::TakeBack => d.rounded_r(control_radius(28.)),
        })
        .text_size(px(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(fg)
        .when(enabled, |d| {
            d.hover(|s| s.bg(theme.control_hover))
                .active(|s| s.opacity(0.7))
                .on_click(move |_, _, cx| {
                    let below = menu.button();
                    tell(&shell, cx, move |shell, cx| {
                        shell.window_menu(id, menu, below, cx);
                    });
                })
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(svg().path(icon).flex_none().size(px(14.)).text_color(fg))
        .child(title)
        .child(
            canvas(
                move |bounds, _, _| {
                    MENU_BUTTONS.with(|b| {
                        let mut all = b.get();
                        all[menu.index()] = Some(bounds);
                        b.set(all);
                    });
                },
                |_, (), _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
}

/// A capsule button. `prominent` fills it with that color.
pub(super) fn button(
    id: &'static str,
    title: String,
    icon: Option<&'static str>,
    prominent: Option<Hsla>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    // Tinted buttons rest a little faded and light up on hover.
    let (bg, hover, fg) = match prominent {
        Some(color) => (color.opacity(0.88), color, gpui::white()),
        None => (theme.control, theme.control_hover, theme.label),
    };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(SharedString::from(title.clone()))
        .flex_none()
        // A long agent name truncates instead of squeezing the title.
        .max_w(px(220.))
        .h(px(28.))
        .px(px(14.))
        .flex()
        .items_center()
        .gap(px(4.))
        .rounded(control_radius(28.))
        .bg(bg)
        .hover(move |s| s.bg(hover))
        .active(|s| s.opacity(0.7))
        .text_size(px(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(fg)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| action(cx))
        .when_some(icon, |d, path| {
            d.child(svg().path(path).flex_none().size(px(13.)).text_color(fg))
        })
        .child(div().min_w_0().truncate().child(title))
}

pub(super) fn icon_button(
    id: &'static str,
    icon: &'static str,
    hint: &'static str,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(hint)
        .tooltip(move |_, cx| crate::ui::shell::hint(hint, cx))
        .tooltip_show_delay(crate::ui::shell::HINT_DELAY)
        .flex_none()
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme.control)
        .hover(|s| s.bg(theme.control_hover))
        .active(|s| s.opacity(0.7))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| action(cx))
        .child(svg().path(icon).size(px(14.)).text_color(theme.label))
}
