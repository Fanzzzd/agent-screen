//! The display Viewer's header and its buttons.

use super::display::recording_badge;
use super::sidebar::Sidebar;
use super::{LET_CONTINUE, MENU_BUTTONS};
use crate::i18n::t;
use crate::model::DisplayId;
use crate::ui::shell::{Dismissal, Shell, tell};
use crate::ui::status::{Kind, Wait};
use crate::ui::theme::Theme;
use agent_screen_ui::transfer::Direction;
use agent_screen_ui::viewer::{self, Action, Mode};
pub(super) use agent_screen_ui::viewer::{button, icon_button};
use gpui::{
    App, Bounds, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels, SharedString,
    StatefulInteractiveElement, Styled, WeakEntity, canvas, div, prelude::FluentBuilder, px,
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
    pub(super) sidebar: &'a Sidebar,
    pub(super) card_width: f64,
}

/// A card narrower than this has no room for the buttons of a wait at their
/// full length beside the header's others.
const ROOMY: f64 = 840.;

/// The buttons that answer what the agent waits for: the user leaving an
/// app, a window they use, or their hands.
fn wait_buttons(
    header: gpui::Stateful<gpui::Div>,
    id: DisplayId,
    waiting: Wait,
    tight: bool,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> gpui::Stateful<gpui::Div> {
    let full = t("Let the agent continue", "让 Agent 继续");
    let let_continue = if tight { t("Continue", "继续") } else { full };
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
            d.child(
                button(
                    "hands-continue",
                    let_continue.to_string(),
                    Some("icons/play.svg"),
                    Some(theme.accent),
                    theme,
                    move |cx| tell(&allow, cx, move |shell, cx| shell.allow_hands(id, cx)),
                )
                .aria_label(full),
            )
        })
        .when(waiting == Wait::Front, |d| {
            let shell = shell.clone();
            d.child(
                button(
                    "let-continue",
                    let_continue.to_string(),
                    Some("icons/play.svg"),
                    Some(theme.accent),
                    theme,
                    |_| {},
                )
                .aria_label(full)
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
        sidebar,
        card_width,
    } = parts;
    let tight = waiting != Wait::None && card_width < ROOMY;
    let mode = match kind {
        Kind::Manual => Mode::Manual,
        Kind::Agent => Mode::Agent,
        Kind::Help => Mode::Help,
        Kind::Takeover => Mode::Takeover,
        Kind::Review | Kind::Disconnected => Mode::Review,
    };
    let owner = shell.clone();
    let menus = agent_screen_ui::transfer::controls(
        theme,
        t,
        viewer::Frame::Floating,
        mode,
        move |direction, cx| {
            let menu = WindowMenu::from(direction);
            let below = menu.button();
            tell(&owner, cx, move |shell, cx| {
                shell.window_menu(id, menu, below, cx);
            });
        },
        |direction, bounds| {
            MENU_BUTTONS.with(|b| {
                let mut all = b.get();
                all[WindowMenu::from(direction).index()] = Some(bounds);
                b.set(all);
            });
        },
    );
    let target = shell.clone();
    viewer::header(
        viewer::Header {
            frame: viewer::Frame::Floating,
            label,
            agent,
            mode,
            status,
            badge: recording.then(|| recording_badge(theme).into_any_element()),
            t,
        },
        theme,
        |header| {
            wait_buttons(
                header.on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move()),
                id,
                waiting,
                tight,
                theme,
                shell,
            )
        },
        Some(
            div()
                .flex_none()
                .flex()
                .gap(px(8.))
                .child(menus)
                .when(!sidebar.shows(), |d| {
                    d.child(close_button(id, label, tight, theme, shell))
                })
                .when(sidebar.switches(), |d| {
                    d.child(sidebar_button(sidebar.shows(), theme, shell))
                })
                .into_any_element(),
        ),
        move |action, _, cx| {
            tell(&target, cx, move |shell, cx| match action {
                Action::Close | Action::Review => shell.dismiss(Dismissal::Display(id), cx),
                Action::Collapse => shell.close_viewer(crate::ui::shell::By::User, cx),
                Action::TakeOver | Action::Resume => shell.primary(id, cx),
                Action::Pause => {}
            });
        },
    )
}

/// Close for the display in the picture, while no tile offers it. Without
/// room for its title it shows the icon alone.
fn close_button(
    id: DisplayId,
    label: &str,
    tight: bool,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement + use<> {
    let shell = shell.clone();
    let name = crate::ui::peek::close_label(label);
    let hint = name.clone();
    let close = move |cx: &mut App| {
        tell(&shell, cx, move |shell, cx| {
            shell.dismiss(Dismissal::Display(id), cx);
        });
    };
    let icon = "icons/close.svg";
    let button = if tight {
        let hint = t("Close Display…", "关闭显示器…");
        viewer::circle("close-display", icon, hint, theme).on_click(move |_, _, cx| close(cx))
    } else {
        let title = t("Close", "关闭").to_string();
        button("close-display", title, Some(icon), None, theme, close)
            .tooltip(move |_, cx| crate::ui::kit::hint(hint.clone(), cx))
            .tooltip_show_delay(crate::ui::kit::HINT_DELAY)
    };
    button
        .relative()
        .aria_label(SharedString::from(name))
        .child(HeaderButton::Close.measure())
}

fn sidebar_button(
    shown: bool,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement + use<> {
    let shell = shell.clone();
    let (icon, hint) = if shown {
        ("icons/sidebar-shown.svg", t("Hide Sidebar", "收起侧栏"))
    } else {
        ("icons/sidebar.svg", t("Show Sidebar", "展开侧栏"))
    };
    viewer::circle("toggle-sidebar", icon, hint, theme)
        .relative()
        .on_click(move |_, _, cx| tell(&shell, cx, Shell::toggle_sidebar))
        .child(HeaderButton::Sidebar.measure())
}

thread_local! {
    static HEADER_BUTTONS: Cell<[Option<Bounds<Pixels>>; 2]> = const { Cell::new([None; 2]) };
}

/// The header's buttons for the display in the picture and the sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeaderButton {
    Close,
    Sidebar,
}

impl HeaderButton {
    fn measure(self) -> impl IntoElement {
        canvas(
            move |bounds, _, _| {
                HEADER_BUTTONS.with(|b| {
                    let mut all = b.get();
                    all[self as usize] = Some(bounds);
                    b.set(all);
                });
            },
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// Where it was at the last paint that drew it.
    pub(crate) fn bounds(self) -> Option<Bounds<Pixels>> {
        HEADER_BUTTONS.with(Cell::get)[self as usize]
    }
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

impl From<Direction> for WindowMenu {
    fn from(value: Direction) -> Self {
        match value {
            Direction::Give => Self::Give,
            Direction::TakeBack => Self::TakeBack,
        }
    }
}
