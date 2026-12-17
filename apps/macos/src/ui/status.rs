//! What the user reads about a display's state. Peek and the Viewer show the
//! same words.

use super::theme::Theme;
use crate::i18n::{Lang, t};
use crate::model::{Display, EndReason};
use agent_screen_model::access::Access;
use gpui::{Hsla, IntoElement, ParentElement, Styled, div, px, svg};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Manual,
    Agent,
    Help,
    Takeover,
    Review,
    Disconnected,
}

#[derive(Clone)]
pub(crate) struct Status {
    pub kind: Kind,
    /// Short form for Peek: "需要帮助：输入验证码".
    pub short: String,
    /// Long form for the Viewer header.
    pub long: String,
    pub icon: Option<&'static str>,
    pub color: Hsla,
}

impl Status {
    pub(crate) fn of<H>(display: &Display<H>, window_count: usize, theme: &Theme) -> Self {
        let agent = display.agent_name();
        let windows = match (crate::i18n::lang(), window_count) {
            (Lang::En, 1) => "1 window".to_string(),
            _ => tf!("{window_count} windows", "{window_count} 个窗口"),
        };
        if display.keyboard_borrowed() && !display.is_ended() {
            return Self {
                kind: Kind::Agent,
                short: t("Using your keyboard", "正在用你的键盘").into(),
                long: tf!(
                    "{agent} is typing through your input method. Your keys go to its app until it’s done.",
                    "{agent} 正在通过你的输入法输入，完成前你的按键会进入它的 app"
                ),
                icon: Some("icons/alert.svg"),
                color: theme.orange,
            };
        }
        match display.ended {
            Some(EndReason::Disconnected) => Self {
                kind: Kind::Disconnected,
                short: tf!("Disconnected · {windows}", "已断开 · {windows}"),
                long: tf!(
                    "{agent} disconnected. Its windows are still here.",
                    "{agent} 已断开连接，窗口仍在这里"
                ),
                icon: Some("icons/alert.svg"),
                color: theme.secondary,
            },
            Some(EndReason::Finished | EndReason::ClosedByUser) => Self {
                kind: Kind::Review,
                short: tf!("Needs Review · {windows}", "待查看 · {windows}"),
                long: tf!(
                    "{agent} stopped. Its windows wait for your review.",
                    "{agent} 已停止操作，窗口等你查看"
                ),
                icon: Some("icons/tray.svg"),
                color: theme.secondary,
            },
            None if display.takeover => Self {
                kind: Kind::Takeover,
                short: t("You’re in control", "你在操作").into(),
                // The reason stays up while the user answers it.
                long: match display.requests.help().map(|(reason, _)| reason) {
                    Some(reason) => tf!(
                        "You’re in control. {agent} asked: {reason}",
                        "你在操作。{agent} 请你：{reason}"
                    ),
                    None => tf!(
                        "You’re in control. {agent} is waiting to continue.",
                        "你在操作，{agent} 在等你交还"
                    ),
                },
                icon: None,
                color: theme.accent,
            },
            None => match (
                display.requests.help().map(|(reason, _)| reason),
                &display.owner,
            ) {
                (Some(reason), _) => Self {
                    kind: Kind::Help,
                    short: tf!("Needs help: {reason}", "需要帮助：{reason}"),
                    long: tf!("Needs your help: {reason}", "需要你帮助：{reason}"),
                    icon: Some("icons/hand.svg"),
                    color: theme.orange,
                },
                (None, None) => Self {
                    kind: Kind::Manual,
                    short: t("Created by you", "你新建的").into(),
                    long: t(
                        "Created by you. No agent is using it.",
                        "你新建的显示器，未被 agent 使用",
                    )
                    .into(),
                    icon: None,
                    color: theme.secondary,
                },
                (None, Some(_)) => {
                    let line = match intent_detail(display.purpose.as_deref(), display.expect_secs)
                    {
                        Some(detail) => tf!(
                            "Controlled by {agent} ({detail})",
                            "由 {agent} 控制（{detail}）"
                        ),
                        None => tf!("Controlled by {agent}", "由 {agent} 控制"),
                    };
                    Self {
                        kind: Kind::Agent,
                        short: line.clone(),
                        long: line,
                        icon: None,
                        color: theme.secondary,
                    }
                }
            },
        }
    }

    /// The status line: its icon, then the text, truncated at the end.
    pub(crate) fn line(&self, text: &str, size: f32) -> impl IntoElement + use<> {
        let icon = self.icon.map(|path| {
            svg()
                .path(path)
                .size(px(size))
                .flex_none()
                .text_color(self.color)
        });
        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .min_w_0()
            .text_size(px(size))
            .text_color(self.color)
            .children(icon)
            .child(div().min_w_0().truncate().child(text.to_string()))
    }
}

/// What the Viewer and Peek say about the session's Window Access, while
/// it has one: what it covers, and whether a Takeover pauses it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AccessLine {
    /// Peek's pill: "Your windows" or "Paused".
    pub short: String,
    /// The Viewer's line and Peek's hint.
    pub long: String,
    pub paused: bool,
}

/// What a display's tile and the Viewer header offer while its agent
/// waits: "Let the agent continue" for an action waiting on the user's
/// front app, Hand Over and Keep for a Window Request waiting in Auto, and
/// "Let the agent continue" for real input waiting in Auto, which is the
/// user's Allow (ADR 0025).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Wait {
    #[default]
    None,
    Front,
    /// Carries the rendered `WindowWait.serial` so a stale button click cannot
    /// answer a replacement request (#414).
    Window(u64),
    Hands,
}

/// A wait the Autonomy Mode has, for the status line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ModeWait {
    /// A Window Request in Auto waits for the user's `app` window.
    Window(String),
    /// Real input in Auto has waited 30 s for the user's hands.
    Hands,
}

/// The display's status with its agent's waits, and what its tile and the
/// Viewer offer for them: a front request's line first, then the mode's.
pub(crate) fn with_waits(
    core: &crate::core::Core,
    id: crate::model::DisplayId,
    status: Status,
) -> (Status, Wait) {
    let Some(display) = core.displays.get(id) else {
        return (status, Wait::None);
    };
    let agent = display.agent_name().to_string();
    let working = status.kind == Kind::Agent;
    if let Some(app) = core.input_queue.waiting_line(id) {
        let wait = if working { Wait::Front } else { Wait::None };
        return (status.waiting_for(&agent, Some(app)), wait);
    }
    let wait_serial = core.window_waits.get(&id).map(|w| w.serial);
    let mode = match core.window_waits.get(&id) {
        Some(w) => Some(ModeWait::Window(w.window.app.clone())),
        None if core.input_queue.hands_line(id) => Some(ModeWait::Hands),
        None => None,
    };
    if mode.is_none()
        && working
        && let Some(line) = turn_line(core, id)
    {
        return (
            Status {
                short: line.clone(),
                long: line,
                ..status
            },
            Wait::None,
        );
    }
    let wait = match (&mode, wait_serial) {
        (Some(ModeWait::Window(_)), Some(serial)) if working => Wait::Window(serial),
        (Some(ModeWait::Hands), _) if working => Wait::Hands,
        _ => Wait::None,
    };
    (status.waiting_by_mode(&agent, mode), wait)
}

pub(super) fn intent_detail(purpose: Option<&str>, expect_secs: Option<u64>) -> Option<String> {
    match (purpose, expect_secs) {
        (Some(p), Some(s)) => Some(tf!("{p}, ~{s}s", "{p}，约 {s} 秒")),
        (Some(p), None) => Some(p.to_string()),
        (None, Some(s)) => Some(tf!("~{s}s", "约 {s} 秒")),
        (None, None) => None,
    }
}

/// The tile's Window Turn line (ADR 0030, #412): the next live waiter for a
/// window this display has (honoring short-visit ordering and showing declared
/// purpose/duration), or a window of this display's that is with another
/// session for now. None when neither.
pub(crate) fn turn_line(core: &crate::core::Core, id: crate::model::DisplayId) -> Option<String> {
    turn_line_in(&core.displays, id, core.elapsed_ms())
}

pub(crate) fn turn_line_in<H>(
    displays: &agent_screen_model::model::Displays<H>,
    id: crate::model::DisplayId,
    now_ms: u64,
) -> Option<String> {
    let agent = |d: crate::model::DisplayId| {
        displays
            .get(d)
            .map(|d| d.agent_name().to_string())
            .unwrap_or_default()
    };
    let turns = &displays.turns;
    if let Some((slot, waiter)) = turns.slots().find_map(|(_, s)| {
        if s.holder != id {
            return None;
        }
        let waiter = displays.next_waiter(s, now_ms)?;
        Some((s, waiter))
    }) {
        let (peer, app) = (agent(waiter.display), slot.app.clone());
        return Some(
            match intent_detail(waiter.purpose.as_deref(), waiter.expect_secs) {
                Some(detail) => tf!(
                    "{peer} is waiting for {app} ({detail})",
                    "{peer} 在等{app}（{detail}）"
                ),
                None => tf!("{peer} is waiting for {app}", "{peer} 在等{app}"),
            },
        );
    }
    turns.slots().find_map(|(_, s)| {
        let away = s.away.as_ref()?;
        (away.from == id && s.holder != id).then(|| {
            let (peer, app) = (agent(s.holder), s.app.clone());
            match s.purpose.as_deref() {
                Some(purpose) => tf!(
                    "{app} is with {peer} ({purpose})",
                    "{app}在 {peer} 那里（{purpose}）"
                ),
                None => tf!("{app} is with {peer}", "{app}在 {peer} 那里"),
            }
        })
    })
}

impl Status {
    /// The Autonomy Mode's wait, below Takeover and Help and above
    /// "Controlled by": only while the agent works there.
    pub(crate) fn waiting_by_mode(self, agent: &str, wait: Option<ModeWait>) -> Self {
        match wait {
            Some(ModeWait::Window(app)) if self.kind == Kind::Agent => Self {
                short: tf!("Waiting for {app} · in use", "等待 {app} · 你在用"),
                long: tf!(
                    "{agent} waits for your {app} window. It moves once you stop using it.",
                    "{agent} 在等你的 {app} 窗口，你不用时自动交给它"
                ),
                ..self
            },
            Some(ModeWait::Hands) if self.kind == Kind::Agent => Self {
                short: t("Waiting for your mouse", "等待鼠标空闲").into(),
                long: tf!(
                    "{agent} waits to use your mouse. It starts once you leave it alone for 5 seconds.",
                    "{agent} 在等待使用你的鼠标，空闲 5 秒后开始"
                ),
                ..self
            },
            _ => self,
        }
    }

    /// An action of `agent`'s on this display has waited a while in the
    /// Input Queue for the user to leave `app`, whose window of theirs has
    /// focus: the card says so, quietly. Only while the agent works there.
    pub(crate) fn waiting_for(self, agent: &str, app: Option<String>) -> Self {
        match app {
            Some(app) if self.kind == Kind::Agent => Self {
                short: tf!("Waits for you to leave {app}", "等你离开 {app}"),
                long: tf!(
                    "{agent} waits for you to leave {app}, then continues in its window there.",
                    "{agent} 等你离开 {app} 后，在它的窗口里继续"
                ),
                ..self
            },
            _ => self,
        }
    }
}

impl AccessLine {
    /// `access` is the session's, which covers all its displays.
    pub(crate) fn of<H>(display: &Display<H>, access: Option<&Access>) -> Option<Self> {
        let access = access.filter(|a| a.scope.is_some())?;
        if !display.is_live() {
            return None;
        }
        let agent = display.agent_name();
        let apps = match access.app_names() {
            None => t("all apps", "所有 app").to_string(),
            Some(names) => names.join(t(", ", "、")),
        };
        let paused = display.access_paused();
        let long = if paused {
            tf!(
                "{agent} may take windows from {apps}. Paused while you’re in control.",
                "{agent} 可取用 {apps} 的窗口。你操作期间暂停"
            )
        } else {
            tf!(
                "{agent} may take windows from {apps} without asking.",
                "{agent} 可直接取用 {apps} 的窗口"
            )
        };
        let short = if paused {
            t("Window access paused", "窗口授权已暂停")
        } else {
            t("Takes your windows", "可取用你的窗口")
        }
        .to_string();
        Some(Self {
            short,
            long,
            paused,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DEFAULT_SIZE, Displays, Owner};

    fn display(owner: bool) -> Displays<()> {
        let mut d = Displays::default();
        let owner = owner.then(|| Owner {
            session_key: "s".into(),
            client: "Codex".into(),
            title: "订机票".into(),
            connection: 1,
        });
        d.add(7, "Agent Screen 1".into(), DEFAULT_SIZE, owner, ());
        d
    }

    fn status(d: &Displays<()>, windows: usize) -> Status {
        Status::of(
            d.get(7).unwrap(),
            windows,
            &super::super::theme::palette(true),
        )
    }

    #[test]
    fn copy_follows_the_display_state() {
        crate::i18n::set_for_test(Lang::ZhHans);
        let manual = display(false);
        assert_eq!(status(&manual, 0).short, "你新建的");

        let mut d = display(true);
        assert_eq!(status(&d, 0).long, "由 Codex 控制");

        d.request_help(7, "输入验证码".into(), Vec::new(), true)
            .unwrap();
        let help = status(&d, 0);
        assert_eq!(
            (help.kind, help.short.as_str()),
            (Kind::Help, "需要帮助：输入验证码")
        );

        // A Takeover outranks the Help Request it answers, and keeps its reason.
        d.begin_takeover(7);
        assert_eq!(status(&d, 0).long, "你在操作。Codex 请你：输入验证码");
        d.withdraw_help(7);
        assert_eq!(status(&d, 0).long, "你在操作，Codex 在等你交还");

        d.end_takeover(7);
        d.end(7, EndReason::Finished);
        assert_eq!(status(&d, 2).short, "待查看 · 2 个窗口");

        let mut lost = display(true);
        lost.end(7, EndReason::Disconnected);
        assert_eq!(status(&lost, 1).long, "Codex 已断开连接，窗口仍在这里");
    }

    #[test]
    fn the_access_line_names_the_scope_and_the_pause() {
        use agent_screen_model::access::AppId;
        crate::i18n::set_for_test(Lang::ZhHans);
        let mut d = display(true);
        assert_eq!(
            AccessLine::of(d.get(7).unwrap(), d.access(7)),
            None,
            "no grant"
        );
        let access = d.access_mut(7).unwrap();
        access.grant_apps([
            AppId {
                bundle_id: "com.apple.Safari".into(),
                name: "Safari".into(),
            },
            AppId {
                bundle_id: "com.utmapp.UTM".into(),
                name: "UTM".into(),
            },
        ]);
        let line = AccessLine::of(d.get(7).unwrap(), d.access(7)).unwrap();
        assert_eq!(line.long, "Codex 可直接取用 Safari、UTM 的窗口");
        assert!(!line.paused);
        d.begin_takeover(7);
        let line = AccessLine::of(d.get(7).unwrap(), d.access(7)).unwrap();
        assert!(line.paused);
        assert_eq!(line.short, "窗口授权已暂停");
        crate::i18n::set_for_test(Lang::En);
        d.end_takeover(7);
        d.access_mut(7).unwrap().grant_all();
        assert_eq!(
            AccessLine::of(d.get(7).unwrap(), d.access(7)).unwrap().long,
            "Codex may take windows from all apps without asking."
        );
        d.end(7, EndReason::Finished);
        assert_eq!(
            AccessLine::of(d.get(7).unwrap(), d.access(7)),
            None,
            "ends with the display"
        );
    }

    #[test]
    fn english_copy_counts_windows() {
        crate::i18n::set_for_test(Lang::En);
        let mut d = display(true);
        assert_eq!(status(&d, 0).long, "Controlled by Codex");
        d.end(7, EndReason::Finished);
        assert_eq!(status(&d, 1).short, "Needs Review · 1 window");
        assert_eq!(status(&d, 2).short, "Needs Review · 2 windows");
    }

    #[test]
    fn turn_line_orders_short_waiter_first_and_shows_intent() {
        use agent_screen_model::window_turn::Intent;
        let mut d = display(true);
        d.add(
            8,
            "Display 8".into(),
            (1280.0, 800.0),
            Some(Owner {
                session_key: "s2".into(),
                client: "Cursor".into(),
                title: "Long".into(),
                connection: 2,
            }),
            (),
        );
        d.add(
            9,
            "Display 9".into(),
            (1280.0, 800.0),
            Some(Owner {
                session_key: "s3".into(),
                client: "Claude".into(),
                title: "Short".into(),
                connection: 3,
            }),
            (),
        );
        // Long waiter joins first, then short waiter joins.
        d.turn_join_with_intent(
            42,
            7,
            100,
            "Outlook",
            8,
            Intent::from_raw(Some("batch export"), Some(120)),
            1_000,
        );
        d.turn_join_with_intent(
            42,
            7,
            100,
            "Outlook",
            9,
            Intent::from_raw(Some("1 Dock click"), Some(5)),
            2_000,
        );

        crate::i18n::set_for_test(Lang::En);
        assert_eq!(
            turn_line_in(&d, 7, 3_000).as_deref(),
            Some("Claude is waiting for Outlook (1 Dock click, ~5s)")
        );
        // After 60 s starvation floor, earlier long waiter takes priority.
        assert_eq!(
            turn_line_in(&d, 7, 62_000).as_deref(),
            Some("Cursor is waiting for Outlook (batch export, ~120s)")
        );

        crate::i18n::set_for_test(Lang::ZhHans);
        assert_eq!(
            turn_line_in(&d, 7, 3_000).as_deref(),
            Some("Claude 在等Outlook（1 Dock click，约 5 秒）")
        );

        // User Display intent also shows on the display's own status line.
        d.get_mut(7).unwrap().purpose = Some("1 Dock click".into());
        d.get_mut(7).unwrap().expect_secs = Some(10);
        assert_eq!(
            status(&d, 0).short,
            "由 Codex 控制（1 Dock click，约 10 秒）"
        );
        crate::i18n::set_for_test(Lang::En);
        assert_eq!(
            status(&d, 0).short,
            "Controlled by Codex (1 Dock click, ~10s)"
        );
    }
}
