//! The display Viewer's header and its buttons.

use super::display::recording_badge;
use super::{LET_CONTINUE, MENU_BUTTONS};
use crate::i18n::t;
use crate::model::DisplayId;
use crate::ui::shell::{Shell, tell};
use crate::ui::status::{Kind, Wait};
use crate::ui::theme::Theme;
use agent_screen_ui::transfer::Direction;
use agent_screen_ui::viewer::{self, Action, Mode};
pub(super) use agent_screen_ui::viewer::{button, icon_button};
use gpui::{
    Bounds, InteractiveElement, IntoElement, MouseButton, ParentElement, Pixels,
    StatefulInteractiveElement, Styled, WeakEntity, canvas, prelude::FluentBuilder,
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
                theme,
                shell,
            )
        },
        Some(menus.into_any_element()),
        move |action, _, cx| {
            tell(&target, cx, move |shell, cx| match action {
                Action::Close | Action::Review => shell.dismiss(id, cx),
                Action::Collapse => shell.close_viewer(crate::ui::shell::By::User, cx),
                Action::TakeOver | Action::Resume => shell.primary(id, cx),
                Action::Pause => {}
            });
        },
    )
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
