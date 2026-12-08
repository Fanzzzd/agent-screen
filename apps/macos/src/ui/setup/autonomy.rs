//! Autonomy: the mode (ADR 0025), and the two elevated options (ADR 0032).
//! YOLO, Allow agents on your screens and No restrictions ask inline
//! before they turn on and turn off at once.

use super::widgets::{self, Frame};
use super::{Blocks, Setup};
use crate::autonomy::Source;
use crate::i18n::t;
use crate::ui::shell::tell;
use crate::ui::theme::Theme;
use agent_screen_model::autonomy::{Mode, YoloEnd};
use agent_screen_model::settings::{Confirm, RiskyPress, press_risky};
use gpui::{AnyElement, IntoElement, ParentElement, Styled, div, prelude::FluentBuilder, px};

/// The mode's name, in the menu and Peek.
pub fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Ask => t("Ask", "询问"),
        Mode::Auto => t("Auto", "自动"),
        Mode::Yolo => "YOLO",
    }
}

/// The line under the segments, for the chosen mode.
pub(super) fn mode_line(mode: Mode) -> &'static str {
    match mode {
        Mode::Ask => t(
            "Agents ask before they take a window, your mouse or your keyboard.",
            "agent 取用窗口、鼠标或键盘前先询问",
        ),
        Mode::Auto => t(
            "Agents take windows you aren’t using and use your mouse and keyboard while they rest. Touch either to stop.",
            "agent 取用你没在用的窗口，在鼠标和键盘空闲时使用，一碰即停",
        ),
        Mode::Yolo => t(
            "Agents take windows, your mouse and your keyboard at once, even while you use them. ⌃⌥⌘. stops them.",
            "agent 立即占用窗口、鼠标和键盘，你正在用也不等；按 ⌃⌥⌘. 停止",
        ),
    }
}

/// Why YOLO turned itself off, until the next change of mode.
pub fn yolo_ended_line(why: YoloEnd) -> &'static str {
    match why {
        YoloEnd::Locked => t(
            "YOLO turned off when your Mac locked.",
            "Mac 锁定后 YOLO 已关闭",
        ),
        YoloEnd::Slept => t(
            "YOLO turned off when your Mac slept.",
            "Mac 睡眠后 YOLO 已关闭",
        ),
        YoloEnd::SwitchedOut => t(
            "YOLO turned off when you switched users.",
            "切换用户后 YOLO 已关闭",
        ),
        YoloEnd::Restarted => t(
            "YOLO turned off when Agent Screen restarted.",
            "Agent Screen 重启后 YOLO 已关闭",
        ),
        // Stop is the user's own act: no line.
        YoloEnd::Stopped => "",
    }
}

impl Setup {
    pub(super) fn autonomy_pane(&self, blocks: &mut Blocks, theme: &Theme) {
        blocks.add(Some(widgets::pane_header(t("Autonomy", "自主模式"), None)));
        blocks.add(widgets::section(
            t("Mode", "模式"),
            None,
            vec![self.autonomy_row(theme)],
            Some(t(
                "One mode covers every agent session. You can also change it from the menu bar.",
                "一个模式适用于所有 agent 会话，也可在菜单栏中切换。",
            )),
            Frame::default(),
            theme,
        ));
        // A plain card while both are off; orange or red once one is on.
        let frame = if self.unrestricted {
            Frame {
                title_color: Some(theme.red),
                tint: Some((theme.red, 0.07, 0.45)),
            }
        } else if self.user_displays {
            Frame {
                title_color: Some(theme.orange),
                tint: Some((theme.orange, 0.06, 0.4)),
            }
        } else {
            Frame::default()
        };
        blocks.add(widgets::section(
            t("Elevated Access", "高权限选项"),
            None,
            vec![self.user_displays_row(theme), self.unrestricted_row(theme)],
            None,
            frame,
            theme,
        ));
        blocks.add(widgets::section(
            t("What Still Asks", "仍需确认的场景"),
            None,
            vec![self.rules_matrix(theme)],
            None,
            Frame::default(),
            theme,
        ));
    }

    /// Compact summary of which crossings still require a click or stay blocked
    /// across Ask, Auto and YOLO (#414).
    fn rules_matrix(&self, theme: &Theme) -> AnyElement {
        let unrestricted = self.unrestricted;
        let ask = t("Asks", "询问");
        let auto_go = t("Runs", "自动");
        let blocked = t("Blocked", "已阻止");
        let guarded = if unrestricted { auto_go } else { ask };
        let password_ask = if unrestricted { ask } else { blocked };
        let password_auto = if unrestricted { auto_go } else { blocked };
        let rows: [(&str, &str, &str, &str); 4] = [
            (
                t("Windows waiting for review", "待查看窗口"),
                ask,
                ask,
                auto_go,
            ),
            (t("Protected apps", "受保护的 app"), ask, guarded, guarded),
            (t("macOS prompts", "系统弹窗"), ask, guarded, guarded),
            (
                t("Password fields", "密码框"),
                password_ask,
                password_auto,
                password_auto,
            ),
        ];
        let header = div()
            .flex()
            .items_center()
            .pb(px(6.))
            .border_b_1()
            .border_color(theme.hairline)
            .text_size(px(11.))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(theme.secondary)
            .child(div().flex_1().child(t("Rule", "规则")))
            .child(div().w(px(56.)).text_right().child(t("Ask", "询问")))
            .child(div().w(px(56.)).text_right().child(t("Auto", "自动")))
            .child(div().w(px(56.)).text_right().child("YOLO"));
        let mut table = div()
            .px(px(14.))
            .py(px(10.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(header);
        for (label, c_ask, c_auto, c_yolo) in rows {
            table = table.child(
                div()
                    .flex()
                    .items_center()
                    .text_size(px(11.5))
                    .child(div().flex_1().text_color(theme.label).child(label))
                    .child(
                        div()
                            .w(px(56.))
                            .text_right()
                            .text_color(theme.secondary)
                            .child(c_ask),
                    )
                    .child(
                        div()
                            .w(px(56.))
                            .text_right()
                            .text_color(if c_auto == auto_go {
                                theme.accent
                            } else {
                                theme.secondary
                            })
                            .child(c_auto),
                    )
                    .child(
                        div()
                            .w(px(56.))
                            .text_right()
                            .text_color(if c_yolo == auto_go {
                                theme.red
                            } else {
                                theme.secondary
                            })
                            .child(c_yolo),
                    ),
            );
        }
        table.into_any_element()
    }

    /// Ask, Auto and YOLO in one control, the chosen mode's line, why YOLO
    /// last ended, "Show the Red Glow", and YOLO's confirmation in place.
    fn autonomy_row(&self, theme: &Theme) -> AnyElement {
        let shell = self.shell.clone();
        let control = widgets::segmented(
            "setup-autonomy",
            [
                (Mode::Ask, Mode::Ask.as_str(), t("Ask", "询问")),
                (Mode::Auto, Mode::Auto.as_str(), t("Auto", "自动")),
                (Mode::Yolo, Mode::Yolo.as_str(), "YOLO"),
            ],
            self.autonomy,
            Some(Mode::Yolo),
            14.,
            theme,
            move |mode, cx| {
                tell(&shell, cx, move |shell, cx| {
                    shell.choose_autonomy(mode, Source::Settings, cx)
                })
            },
        );
        let glow = {
            let shell = self.shell.clone();
            widgets::link(
                "setup-autonomy-glow",
                t("Show the Red Glow", "预览红光"),
                theme,
                move |cx| tell(&shell, cx, |shell, cx| shell.show_red_glow(cx)),
            )
        };
        let ended = self
            .yolo_ended
            .filter(|_| self.autonomy != Mode::Yolo)
            .map(yolo_ended_line)
            .filter(|line| !line.is_empty());
        let confirm = (self.confirm == Some(Confirm::Yolo)).then(|| {
            let (go, cancel) = (self.shell.clone(), self.shell.clone());
            widgets::confirm_box(
                "setup-autonomy-yolo",
                theme.red,
                t("Turn on YOLO?", "开启 YOLO？"),
                t(
                    "Agents won’t wait for you. Password fields, system prompts and protected apps stay out. YOLO turns off when your Mac locks or sleeps.",
                    "agent 不再等你。密码框、系统提示和受保护的 app 除外。Mac 锁定或睡眠后 YOLO 自动关闭",
                ),
                t("Turn On YOLO", "开启 YOLO"),
                false,
                theme,
                move |cx| tell(&cancel, cx, |shell, cx| shell.cancel_yolo(cx)),
                move |cx| tell(&go, cx, |shell, cx| shell.confirm_yolo(Source::Settings, cx)),
            )
        });
        div()
            .px(px(14.))
            .py(px(12.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(control)
                    .child(glow),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(theme.secondary)
                    .child(mode_line(self.autonomy)),
            )
            .when_some(ended, |d, line| {
                d.child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme.secondary)
                        .child(line),
                )
            })
            // Launch reset a setting whose seal didn't check (ADR 0036).
            .when_some(crate::autonomy::seal_notice(), |d, notice| {
                d.child(
                    div()
                        .text_size(px(11.))
                        .text_color(theme.orange)
                        .child(notice.line()),
                )
            })
            .when(self.glow_caption, |d| {
                d.child(div().text_size(px(11.)).text_color(theme.red).child(t(
                    "This glow means an agent has your mouse or keyboard.",
                    "出现红光表示 agent 正在用你的鼠标或键盘",
                )))
            })
            .children(confirm)
            .into_any_element()
    }

    /// Allow agents on your screens (ADR 0032): orange while on.
    fn user_displays_row(&self, theme: &Theme) -> AnyElement {
        let on = self.user_displays;
        let shell = self.shell.clone();
        let toggle = widgets::toggle(
            "setup-user-displays",
            t("Allow agents on your screens", "允许 agent 使用你的屏幕"),
            on,
            theme.orange,
            theme,
            move |cx| {
                tell(&shell, cx, move |shell, cx| match press_risky(on) {
                    RiskyPress::TurnOff => shell.choose_user_displays(false, Source::Settings, cx),
                    RiskyPress::Ask => shell.choose_user_displays(true, Source::Settings, cx),
                })
            },
        );
        let confirm = (self.confirm == Some(Confirm::UserDisplays) && !on).then(|| {
            let (go, cancel) = (self.shell.clone(), self.shell.clone());
            widgets::confirm_box(
                "setup-user-displays",
                theme.orange,
                t(
                    "Turn on Allow agents on your screens?",
                    "开启“允许 agent 使用你的屏幕”？",
                ),
                t(
                    "Agents may then use your main and external displays via use_display, still under Autonomy Mode. Their input waits in the Input Queue. Turning it off stops this at once.",
                    "Agent 将可通过 use_display 使用你的主屏与副屏，仍受自主模式约束，输入经过输入队列。关闭后立即停止。",
                ),
                t("Turn On", "开启"),
                true,
                theme,
                move |cx| tell(&cancel, cx, |shell, cx| shell.close_confirm(cx)),
                move |cx| {
                    tell(&go, cx, |shell, cx| {
                        shell.confirm_user_displays(Source::Settings, cx)
                    })
                },
            )
        });
        div()
            .flex()
            .flex_col()
            .child(
                widgets::row()
                    .title(t("Allow agents on your screens", "允许 agent 使用你的屏幕"))
                    .detail(t(
                        "Agents can use your main and external displays via use_display under Autonomy Mode",
                        "Agent 可在自主模式约束下通过 use_display 使用你的主屏与副屏",
                    ))
                    .action(toggle)
                    .render(theme, false),
            )
            .children(confirm)
            .into_any_element()
    }

    /// No restrictions (ADR 0032): red while on, and it says it stays on.
    fn unrestricted_row(&self, theme: &Theme) -> AnyElement {
        let on = self.unrestricted;
        let shell = self.shell.clone();
        let toggle = widgets::toggle(
            "setup-unrestricted",
            t("No restrictions", "不拦截任何弹窗与 app"),
            on,
            theme.red,
            theme,
            move |cx| {
                tell(&shell, cx, move |shell, cx| {
                    shell.choose_unrestricted(
                        press_risky(on) == RiskyPress::Ask,
                        Source::Settings,
                        cx,
                    )
                })
            },
        );
        let confirm = (self.confirm == Some(Confirm::Unrestricted) && !on).then(|| {
            let (go, cancel) = (self.shell.clone(), self.shell.clone());
            widgets::confirm_box(
                "setup-unrestricted",
                theme.red,
                t(
                    "Turn on No restrictions?",
                    "开启“不拦截任何弹窗与 app”？",
                ),
                t(
                    "Agents may then use System Settings, password managers and other protected apps, click macOS prompts, type into password fields and Secure Input, and take kept windows. Ask mode and a locked screen still stop them. This is dangerous, and it stays on until you turn it off.",
                    "agent 将可以使用系统设置、密码管理器等受保护的 app，点击系统弹窗，在密码框和安全输入中输入，并取用保留窗口。询问模式和锁屏仍会拦住它们。此项有风险，开启后一直有效，直到你关闭",
                ),
                t("Turn On", "开启"),
                true,
                theme,
                move |cx| tell(&cancel, cx, |shell, cx| shell.cancel_unrestricted(cx)),
                move |cx| {
                    tell(&go, cx, |shell, cx| {
                        shell.confirm_unrestricted(Source::Settings, cx)
                    })
                },
            )
        });
        let mut row = widgets::row()
            .title(t("No restrictions", "不拦截任何弹窗与 app"))
            .detail(if on {
                t(
                    "Agent Screen doesn’t stop agents at protected apps, macOS prompts, password fields or kept windows",
                    "Agent Screen 不再拦截受保护的 app、系统弹窗、密码框和保留窗口",
                )
            } else {
                t(
                    "Lets agents past protected apps, macOS prompts, password fields and kept windows",
                    "允许 agent 越过受保护的 app、系统弹窗、密码框和保留窗口",
                )
            })
            .action(toggle);
        if on {
            row = row.note(
                t("Stays on until you turn it off", "你关闭前一直开启"),
                theme.red,
            );
        }
        div()
            .flex()
            .flex_col()
            .child(row.render(theme, false))
            .children(confirm)
            .into_any_element()
    }
}
