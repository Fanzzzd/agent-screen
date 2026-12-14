//! The Help Card's asking bodies: a Window Request, a Control Request and a Help Request.

use super::answers::{answer_row, reply_row};
use super::{HelpCard, picture};
use crate::autonomy::CardNote;
use crate::core::{Core, DisplayHandle};
use crate::i18n::t;
use crate::model::Display;
use crate::ui::kit::{
    self, BUTTONS, Badge, GAP, HINT_DELAY, LABEL, PADDING, RADIUS, REASON, Tone, card_button, hint,
    reason_text, title_row,
};
use crate::ui::reply_field::ReplyField;
use crate::ui::shell::tell;
use crate::ui::theme::{self, Theme};
use crate::ui::{peek, pointer};
use agent_screen_model::held::Place;
use agent_screen_model::request::{Answer, Kind as RequestKind, NamedWindow, REPLY_CHARS};
use gpui::{
    Context, Entity, InteractiveElement, IntoElement, MouseButton, ObjectFit, ParentElement, Role,
    SharedString, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px, surface,
};

type Shown = Display<DisplayHandle>;

/// The asking card with its title and two lines of text; the rest follows.
pub(super) fn card(
    title: String,
    reason: String,
    badge: Badge,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id("help-card")
        .role(Role::Dialog)
        .aria_label(SharedString::from(title.clone()))
        .size_full()
        .flex()
        .flex_col()
        .gap(px(GAP))
        .p(px(PADDING - 1.))
        .bg(theme.asking_card)
        .border_2()
        .border_color(theme.asking_border)
        .rounded(px(RADIUS))
        .text_color(theme.label)
        .child(title_row(
            "icons/hand.svg",
            theme.orange,
            title,
            Some(badge),
        ))
        .child(reason_text(reason, kit::zh()).h(px(REASON)))
}

/// The line under the picture, or under the reason when there is none.
pub(super) fn caption(label: impl Into<SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .h(px(LABEL))
        .truncate()
        .text_size(px(11.))
        .text_color(theme.secondary)
        .child(label.into())
}

/// A row of the card's buttons.
pub(super) fn buttons() -> gpui::Div {
    div().h(px(BUTTONS)).flex().gap(px(8.))
}

/// Why the Autonomy Mode left a window to the user (ADR 0025, #414).
fn window_note(note: &CardNote) -> String {
    match note {
        CardNote::Kept => t("You kept this window.", "你留下了这个窗口。").to_string(),
        CardNote::Protected(app) => tf!("{app} is protected.", "{app} 是受保护的 app。"),
        CardNote::ReviewInAuto => t(
            "Auto still asks for windows waiting for review.",
            "自动模式下待审核窗口仍需确认。",
        )
        .to_string(),
        CardNote::ScreenLocked => t("Your screen is locked.", "你的屏幕已锁定。").to_string(),
    }
}

/// A Window Request's title, its body and what Keep is called. Another
/// session's window, or one waiting for review: the card names who has it
/// (ADR 0017).
fn window_words(display: &Shown, agent: &str, app: &str, window: &str) -> (String, String, String) {
    let Some(held) = display.requests.window_held() else {
        return (
            tf!(
                "{agent} asks for your {app} window",
                "{agent} 想要你的 {app} 窗口"
            ),
            tf!(
                "“{window}” goes to its display. Take Back in the Viewer returns it.",
                "“{window}”会移到它的显示器上。之后可在 Viewer 中点“取回”。"
            ),
            t("Keep", "保留").to_string(),
        );
    };
    let holder = &held.label;
    let holder_agent = &held.agent;
    let (where_it_is, keep) = match held.place {
        Place::Review => (
            tf!(
                "It waits for your review on {holder}.",
                "它在待查看的 {holder} 上。"
            ),
            t("Leave It", "保留原处").to_string(),
        ),
        Place::Display => (
            tf!("{holder} is using it.", "{holder} 正在使用。"),
            tf!("Keep with {holder_agent}", "留给 {holder_agent}"),
        ),
        Place::UserScreen => (
            tf!(
                "It is on your screen, and {holder} started it.",
                "它在你的屏幕上，由 {holder} 打开。"
            ),
            tf!("Keep with {holder_agent}", "留给 {holder_agent}"),
        ),
    };
    let hand_over = tf!(
        " Hand Over moves “{window}” to {agent}'s display.",
        "交给它后，“{window}”会移到 {agent} 的显示器上。"
    );
    (
        tf!("{agent} asks for {app}", "{agent} 想要 {app}"),
        format!("{where_it_is}{hand_over}"),
        keep,
    )
}

impl HelpCard {
    /// A Window Request: the window the agent asks for, with Hand Over or Keep.
    pub(super) fn window_request(
        &self,
        core: &Core,
        display: &Shown,
        request: &NamedWindow,
        theme: &Theme,
    ) -> gpui::AnyElement {
        let id = display.id;
        let agent = display.agent_name();
        let app = &request.app;
        let window = if request.title.is_empty() {
            app
        } else {
            &request.title
        };
        let (title, body, keep_label) = window_words(display, agent, app, window);
        let body = match core.window_notes.get(&id) {
            Some(note) => format!("{body} {}", window_note(note)),
            None => body,
        };
        let lifetime = display.lifetime;
        let request_id = display.requests.get(RequestKind::Window).map(|r| r.id);
        let (give, keep) = (self.shell.clone(), self.shell.clone());
        card(title, body, Badge::Approval, theme)
            .child(caption(display.label(), theme))
            .child(
                buttons()
                    .child(
                        card_button("window-give", t("Hand Over", "交给它"), Tone::Orange, theme)
                            .flex_1()
                            .on_click(move |_, _, cx| {
                                tell(&give, cx, move |shell, cx| {
                                    shell.answer_window(id, Some(lifetime), request_id, true, cx);
                                });
                            }),
                    )
                    .child(
                        card_button("window-keep", keep_label, Tone::Plain, theme)
                            .px(px(16.))
                            // One line, however long the holder's name.
                            .max_w(px(180.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .on_click(move |_, _, cx| {
                                tell(&keep, cx, move |shell, cx| {
                                    shell.answer_window(id, Some(lifetime), request_id, false, cx);
                                });
                            }),
                    ),
            )
            .into_any_element()
    }

    /// A Control Request during a Takeover: the agent's reason, or, when the
    /// user left the Viewer, whether they are done (ADR 0027), with Let It
    /// Continue or Keep Control.
    pub(super) fn control_request(
        &self,
        display: &Shown,
        reason: &str,
        left: bool,
        theme: &Theme,
    ) -> gpui::AnyElement {
        let id = display.id;
        let agent = display.agent_name();
        let (title, reason) = if left {
            (
                tf!("Let {agent} continue?", "让 {agent} 继续吗？"),
                t(
                    "You left the Viewer. If your step is done, let it continue.",
                    "你已离开 Viewer。如已完成，可让它继续。",
                )
                .to_string(),
            )
        } else {
            (
                tf!("{agent} asks to continue", "{agent} 想继续操作"),
                reason.to_string(),
            )
        };
        let (give, keep) = (self.shell.clone(), self.shell.clone());
        card(title, reason, Badge::Waiting, theme)
            .child(caption(display.label(), theme))
            .child(
                buttons()
                    .child(
                        // The title names the agent: a long name here pushed
                        // Keep Control off the card.
                        card_button(
                            "control-continue",
                            t("Let It Continue", "让它继续"),
                            Tone::Orange,
                            theme,
                        )
                        .flex_1()
                        .on_click(move |_, _, cx| {
                            tell(&give, cx, move |shell, cx| {
                                shell.answer_control(id, true, cx);
                            });
                        }),
                    )
                    .child(
                        card_button(
                            "control-keep",
                            t("Keep Control", "保持接手"),
                            Tone::Plain,
                            theme,
                        )
                        .px(px(16.))
                        .on_click(move |_, _, cx| {
                            tell(&keep, cx, move |shell, cx| {
                                shell.answer_control(id, false, cx);
                            });
                        }),
                    ),
            )
            .into_any_element()
    }

    /// A Help Request: the display's picture, which opens the Viewer, the
    /// reason and the answers, or the reply field once Reply opens it.
    pub(super) fn help_request(
        &self,
        display: &Shown,
        reply: Option<Entity<ReplyField>>,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let id = display.id;
        let agent = display.agent_name();
        let reason = display
            .requests
            .help()
            .map(|(reason, _)| reason.to_string())
            .unwrap_or_default();
        let caps = display.kind.capabilities();
        let answers = display.requests.help_answers();
        let over = reply
            .as_ref()
            .map(|f| f.read(cx).content.chars().count())
            .filter(|&n| n > REPLY_CHARS);
        let (give, later) = (self.shell.clone(), self.shell.clone());
        card(
            tf!("{agent} needs your help", "{agent} 需要你的协助"),
            reason,
            Badge::Waiting,
            theme,
        )
        .child(self.help_picture(display, theme, cx))
        .child(caption(display.label(), theme))
        .child(self.help_buttons(display, theme))
        .when(answers, |c| {
            c.child(match reply {
                Some(field) => reply_row(field, cx.entity().downgrade(), over, theme),
                None => answer_row(
                    cx.entity().downgrade(),
                    give,
                    later,
                    id,
                    caps.help_card_give_window,
                    theme,
                ),
            })
        })
        .into_any_element()
    }

    /// The display's live picture; with Take Over a click opens the Viewer.
    fn help_picture(
        &self,
        display: &Shown,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let id = display.id;
        let size = (display.width, display.height);
        let fit = picture(size);
        let takeover = display.kind.capabilities().help_card_takeover;
        let open = self.shell.clone();
        let live = match self.streams.read(cx).frame(id) {
            Some(frame) if crate::mac::permissions::last().screen => surface(frame)
                .object_fit(ObjectFit::Contain)
                .size_full()
                .into_any_element(),
            _ => peek::waiting(id, 10.5).into_any_element(),
        };
        div()
            .id("help-picture")
            .flex()
            .justify_center()
            .when(takeover, |d| {
                d.role(Role::Button)
                    .aria_label(t("Open in Viewer", "在 Viewer 中打开"))
                    .tooltip(|_, cx| hint(t("Open in Viewer", "在 Viewer 中打开"), cx))
                    .tooltip_show_delay(HINT_DELAY)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        tell(&open, cx, move |shell, cx| shell.card_open(id, cx));
                    })
            })
            .child(
                div()
                    .relative()
                    .w(px(fit.0))
                    .h(px(fit.1))
                    .rounded(px(9.))
                    .overflow_hidden()
                    .bg(theme.screen_empty)
                    .child(live)
                    .child(theme::round_corners(9., theme.card))
                    .child(pointer::layer(id, display.pointer, size, theme.accent))
                    .when(takeover, |d| {
                        d.child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(px(9.))
                                .hover(|s| s.border(px(2.)).border_color(theme.orange)),
                        )
                    }),
            )
    }

    /// The first row of answers: Take Over, then Continue or Later. An agent
    /// that understands no answers but Later gets Take Over and Later; a
    /// display with no Take Over gets Continue, which then leads.
    fn help_buttons(&self, display: &Shown, theme: &Theme) -> gpui::Div {
        let id = display.id;
        let takeover = display.kind.capabilities().help_card_takeover;
        let answers = display.requests.help_answers();
        let request = display.requests.get(RequestKind::Help).map(|r| r.id);
        let (take_over, go_on, later) =
            (self.shell.clone(), self.shell.clone(), self.shell.clone());
        let tone = if takeover { Tone::Plain } else { Tone::Orange };
        buttons()
            .when(takeover, |row| {
                row.child(
                    card_button(
                        "help-take-over",
                        t("Take Over", "接手操作"),
                        Tone::Orange,
                        theme,
                    )
                    .flex_1()
                    .on_click(move |_, _, cx| {
                        tell(&take_over, cx, move |shell, cx| shell.open_for_help(id, cx));
                    }),
                )
            })
            .when(answers || !takeover, |row| {
                let go = card_button("help-continue", t("Continue", "继续"), tone, theme)
                    .map(|b| if takeover { b.px(px(16.)) } else { b.flex_1() });
                row.child(go.on_click(move |_, _, cx| {
                    tell(&go_on, cx, move |shell, cx| {
                        shell.answer_help(id, request, Answer::Continue, cx).ok();
                    });
                }))
            })
            .when(!answers, |row| {
                row.child(
                    card_button("help-later", t("Later", "稍后"), Tone::Plain, theme)
                        .px(px(16.))
                        .on_click(move |_, _, cx| {
                            tell(&later, cx, move |shell, cx| shell.card_later(id, cx));
                        }),
                )
            })
    }
}
