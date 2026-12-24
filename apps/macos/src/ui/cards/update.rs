//! The Update card: drops from the menu bar icon, in the Help Card's
//! family (ADR 0012). It follows an update the user asked for from the check
//! to the restart, and stays until the user closes it. An update that came
//! by itself shows once per version, when it is downloaded, with Restart to
//! Update and Later. Restart to Update installs at once, or, while agents
//! use displays, says in one line what restarting ends and asks again. The
//! card waits while the Help Card, the Resumed card, the Bug Report Card or
//! Peek shows.

use crate::i18n::t;
use crate::mac::update::follow::{self, Followed};
use crate::ui::kit::{
    self, BUTTONS, GAP, PADDING, RADIUS, REASON, TITLE, Tone, button_row, card_button, dialog,
    label_row, reason_text, title_row,
};
use crate::ui::shell::{Shell, tell};
use crate::ui::theme::{self, Theme};
use agent_screen_model::update::{Stage, release_url};
use gpui::{
    AnyElement, Context, Div, InteractiveElement, IntoElement, ParentElement, Render, Stateful,
    StatefulInteractiveElement, Styled, WeakEntity, Window, div, prelude::FluentBuilder, px,
};

/// The card's height: fixed, so the panel can be placed before it paints.
pub(crate) fn height() -> f32 {
    PADDING * 2. + TITLE + REASON + BUTTONS + GAP * 2.
}

/// What the card shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Shown {
    /// The update the user follows.
    Followed(Followed),
    /// An update is downloaded and waits.
    Ready {
        version: String,
        /// Restart to Update was pressed while agents use this many displays.
        warn: Option<usize>,
    },
}

/// Decimal megabytes with one digit after the point.
fn megabytes(bytes: u64) -> String {
    let tenths = bytes / 100_000;
    format!("{}.{}", tenths / 10, tenths % 10)
}

/// How far a download is, for the card's right edge.
fn amount(received: u64, total: Option<u64>) -> Option<String> {
    let got = megabytes(received);
    match total.map(megabytes) {
        Some(total) => Some(tf!("{got} of {total} MB", "{got} / {total} MB")),
        None if received > 0 => Some(format!("{got} MB")),
        None => None,
    }
}

/// The menu's line for work that goes on without the card.
pub(crate) fn progress(stage: &Stage) -> Option<String> {
    match stage {
        Stage::Downloading { version, .. } => Some(match stage.percent() {
            Some(percent) => tf!(
                "Downloading {version}, {percent}%…",
                "正在下载 {version}，{percent}%…"
            ),
            None => tf!("Downloading {version}…", "正在下载 {version}…"),
        }),
        Stage::Preparing { version } => Some(tf!("Preparing {version}…", "正在准备 {version}…")),
        _ => None,
    }
}

/// One line on `stage` for Settings.
pub(crate) fn status(stage: &Stage) -> String {
    progress(stage).unwrap_or_else(|| match stage {
        Stage::Available { version } => tf!(
            "Agent Screen {version} is available.",
            "有新版本 Agent Screen {version}。"
        ),
        Stage::Failed { why } => why.clone(),
        _ => title(stage).to_string(),
    })
}

fn title(stage: &Stage) -> &'static str {
    match stage {
        Stage::Checking => t("Checking for updates…", "正在检查更新…"),
        Stage::UpToDate => t("Agent Screen is up to date.", "已是最新版本。"),
        Stage::Available { .. } => t("An update is available.", "有新版本。"),
        Stage::Downloading { .. } => t("Downloading the update…", "正在下载更新…"),
        Stage::Preparing { .. } => t("Preparing the update…", "正在准备更新…"),
        Stage::Restarting { .. } => t("Restarting to update…", "正在重启以更新…"),
        Stage::Failed { .. } => t("The update didn't go through.", "更新未完成。"),
    }
}

pub(crate) struct UpdateCard {
    shell: WeakEntity<Shell>,
    pub shown: Option<Shown>,
}

impl UpdateCard {
    pub(crate) fn new(shell: WeakEntity<Shell>) -> Self {
        Self { shell, shown: None }
    }
}

/// A nightly's version, such as `0.1.63-nightly.20261223.270`, leaves the
/// title no room for the app's name.
fn is_long(version: &str) -> bool {
    version.contains('-')
}

/// The one line Restart to Update shows while agents use `n` displays.
pub(crate) fn warning(n: usize) -> String {
    if n == 1 {
        t(
            "Restarting disconnects the phone or screen an agent uses.",
            "重启会断开 agent 正在使用的手机或屏幕。",
        )
        .to_string()
    } else {
        tf!(
            "Restarting disconnects {n} phones or screens agents use.",
            "重启会断开 agent 正在使用的 {n} 个手机或屏幕。"
        )
    }
}

impl Render for UpdateCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // One outline, the card's border, and one shadow, the card's own
        // (`native::own_shadow`).
        theme::shadowed(kit::Panel::Floating, RADIUS, self.card(window, cx))
    }
}

impl UpdateCard {
    fn card(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::theme(window);
        if self.shown.is_some() {
            kit::forget_painted();
        }
        match self.shown.clone() {
            None => div().id("update-card"),
            Some(Shown::Ready { version, warn }) => self.ready(&version, warn, &theme),
            Some(Shown::Followed(followed)) => self.followed(&followed, &theme),
        }
    }

    fn ready(&self, version: &str, warn: Option<usize>, theme: &Theme) -> Stateful<Div> {
        let title = if is_long(version) {
            tf!("{version} is ready.", "{version} 已就绪。")
        } else {
            tf!(
                "Agent Screen {version} is ready.",
                "Agent Screen {version} 已就绪。"
            )
        };
        let line = match warn {
            Some(n) => div()
                .h(px(REASON))
                .flex_none()
                .text_size(px(12.5))
                .line_height(px(18.))
                .line_clamp(1)
                .text_ellipsis()
                .text_color(theme.orange)
                .child(warning(n))
                .into_any_element(),
            None => note(
                t(
                    "Restart now and Agent Displays stay open, or it installs by itself once none is in use or waiting for review.",
                    "现在重启即可更新，Agent 显示器会保留。否则会在没有显示器使用中或待查看时自动安装。",
                )
                .into(),
                theme,
            ),
        };
        let restart = if warn.is_some() {
            t("Restart Anyway", "仍然重启")
        } else {
            t("Restart to Update", "重启以更新")
        };
        dialog("update-card", title.clone(), false, theme)
            .child(title_row("icons/check.svg", theme.accent, title, None))
            .child(line)
            .child(
                button_row()
                    .child(self.wide(
                        "update-restart",
                        restart,
                        Tone::Accent,
                        theme,
                        Shell::update_restart,
                    ))
                    .child(self.later(t("Later", "稍后"), theme)),
            )
    }

    fn followed(&self, followed: &Followed, theme: &Theme) -> Stateful<Div> {
        let stage = &followed.stage;
        let running = agent_screen_mcp::diagnostics::release_version(env!("CARGO_PKG_VERSION"));
        let line = match stage {
            Stage::Checking => note(
                tf!("You have version {running}.", "当前版本 {running}。"),
                theme,
            ),
            Stage::UpToDate => note(
                tf!(
                    "Version {running} is the newest one.",
                    "版本 {running} 已是最新。"
                ),
                theme,
            ),
            Stage::Available { version } => note(
                tf!(
                    "Version {version} is out. You have {running}.",
                    "新版本 {version}，当前版本 {running}。"
                ),
                theme,
            ),
            // One that began by itself, whose size and progress nobody tells.
            Stage::Downloading { version, .. } if !followed.cancels => note(
                tf!(
                    "Version {version} downloads in the background.",
                    "正在后台下载版本 {version}。"
                ),
                theme,
            ),
            Stage::Downloading {
                version,
                received,
                total,
            } => bar(
                stage.percent(),
                version.clone(),
                amount(*received, *total),
                theme,
            ),
            Stage::Preparing { version } => bar(Some(100), version.clone(), None, theme),
            Stage::Restarting { version } => note(
                tf!(
                    "Agent Screen closes and opens again as {version}.",
                    "Agent Screen 会关闭，再以 {version} 重新打开。"
                ),
                theme,
            ),
            Stage::Failed { why } => note(why.clone(), theme),
        };
        let (icon, color) = match stage {
            Stage::Failed { .. } => ("icons/alert.svg", theme.orange),
            Stage::UpToDate => ("icons/check.svg", theme.accent),
            _ => ("icons/update.svg", theme.accent),
        };
        let title = title(stage).to_string();
        dialog("update-card", title.clone(), false, theme)
            .child(title_row(icon, color, title, None))
            .child(line)
            .child(self.buttons(followed, theme))
    }

    fn buttons(&self, followed: &Followed, theme: &Theme) -> Div {
        let row = button_row();
        let cancel = || {
            self.wide(
                "update-cancel",
                t("Cancel", "取消"),
                Tone::Plain,
                theme,
                |_, _| follow::cancel(),
            )
        };
        let close = |title| {
            self.wide(
                "update-later",
                title,
                Tone::Plain,
                theme,
                Shell::update_close,
            )
        };
        let hide = || close(t("Hide", "隐藏"));
        match &followed.stage {
            Stage::Checking => row.child(cancel()),
            Stage::Downloading { .. } => row
                .child(hide())
                .when(followed.cancels, |row| row.child(cancel())),
            Stage::Preparing { .. } | Stage::Restarting { .. } => row.child(hide()),
            Stage::UpToDate => row.child(close(t("OK", "好"))),
            Stage::Available { version } => {
                let page = release_url(version);
                row.child(self.wide(
                    "update-accept",
                    t("Update", "更新"),
                    Tone::Accent,
                    theme,
                    |_, _| follow::accept(),
                ))
                .child(
                    card_button(
                        "update-notes",
                        t("What's New", "更新内容"),
                        Tone::Plain,
                        theme,
                    )
                    .px(px(14.))
                    .on_click(move |_, _, _| crate::reports::open(&page)),
                )
                .child(self.later(t("Later", "稍后"), theme))
            }
            Stage::Failed { .. } => row
                .child(self.wide(
                    "update-retry",
                    t("Try Again", "重试"),
                    Tone::Accent,
                    theme,
                    Shell::check_for_updates,
                ))
                .child(self.later(t("Close", "关闭"), theme)),
        }
    }

    /// A button that takes the room the others leave.
    fn wide(
        &self,
        id: &'static str,
        title: &'static str,
        tone: Tone,
        theme: &Theme,
        press: impl Fn(&mut Shell, &mut Context<Shell>) + Copy + 'static,
    ) -> Stateful<Div> {
        self.on_press(card_button(id, title, tone, theme).flex_1(), press)
    }

    /// The button that closes the card.
    fn later(&self, title: &'static str, theme: &Theme) -> Stateful<Div> {
        let button = card_button("update-later", title, Tone::Plain, theme).px(px(14.));
        self.on_press(button, Shell::update_close)
    }

    /// Run `press` on a click, unless the card moved on since it painted.
    fn on_press(
        &self,
        button: Stateful<Div>,
        press: impl Fn(&mut Shell, &mut Context<Shell>) + Copy + 'static,
    ) -> Stateful<Div> {
        let shell = self.shell.clone();
        let painted = match &self.shown {
            Some(Shown::Followed(followed)) => Some(followed.stage.clone()),
            _ => None,
        };
        button.on_click(move |_, _, cx| {
            if follow::still_shows(painted.as_ref()) {
                tell(&shell, cx, press);
            }
        })
    }
}

fn note(text: String, theme: &Theme) -> AnyElement {
    reason_text("update-reason", text, kit::zh())
        .h(px(REASON))
        .text_color(theme.secondary)
        .into_any_element()
}

/// The download's bar over its version and `amount`, as tall as a note.
fn bar(percent: Option<u8>, version: String, amount: Option<String>, theme: &Theme) -> AnyElement {
    div()
        .h(px(REASON))
        .flex_none()
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(6.))
        .child(kit::progress_bar(
            f32::from(percent.unwrap_or(0)) / 100.,
            theme,
        ))
        .child(label_row(version, amount, theme))
        .into_any_element()
}
