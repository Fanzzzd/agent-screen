//! Settings' sidebar of seven panes, the Move to Applications banner above every pane, and the jumps between panes.

use super::{MoveStep, SIDEBAR, Setup, local, mode_name, widgets};
use crate::i18n::t;
use crate::ui::kit::{self, key_button};
use crate::ui::shell::tell;
use crate::ui::theme::Theme;
use agent_screen_model::autonomy::Mode;
use agent_screen_model::location::Temporary;
use agent_screen_model::settings::{self as rules, Pane};
use gpui::{
    AnyElement, App, FontWeight, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    Role, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px, svg,
};

/// The pane's badge in the sidebar: a dot, or the count of what needs
/// the user.
fn nav_mark(mark: rules::Mark, theme: &Theme) -> Option<AnyElement> {
    match mark {
        rules::Mark::None => None,
        rules::Mark::Orange => Some(widgets::dot(7., theme.orange).into_any_element()),
        rules::Mark::Red => Some(widgets::dot(7., theme.red).into_any_element()),
        rules::Mark::Count(n) => Some(
            div()
                .flex_none()
                .min_w(px(17.))
                .h(px(17.))
                .px(px(5.))
                .rounded_full()
                .bg(theme.orange.opacity(0.9))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(gpui::white())
                .child(n.to_string())
                .into_any_element(),
        ),
    }
}

impl Setup {
    /// The jump action for a row of Needs You.
    pub(super) fn jump_to(&self, pane: Pane, row: String) -> impl Fn(&mut App) + 'static {
        let this = self.this.clone();
        move |cx| {
            let row = row.clone();
            local(&this, cx, move |setup, cx| setup.jump(pane, row, cx));
        }
    }

    pub(super) fn go_to(&self, pane: Pane) -> impl Fn(&mut App) + 'static {
        let this = self.this.clone();
        move |cx| local(&this, cx, move |setup, cx| setup.go(pane, cx))
    }

    /// The seven panes, each with its mark, and the version at the foot.
    pub(super) fn sidebar(&self, theme: &Theme) -> AnyElement {
        let facts = self.facts();
        let pairs = self.pairs();
        let this = self.this.clone();
        let items = Pane::ALL.map(|pane| {
            let (icon, label) = match pane {
                Pane::Overview => ("icons/overview.svg", t("Overview", "概览")),
                Pane::Permissions => ("icons/lock.svg", t("Permissions", "权限")),
                Pane::Autonomy => ("icons/autonomy.svg", t("Autonomy", "自主模式")),
                Pane::Agents => ("icons/clients.svg", "Agent"),
                Pane::Displays => ("icons/display.svg", t("Agent Displays", "Agent 显示器")),
                Pane::AppNotes => ("icons/note.svg", t("App Notes", "应用笔记")),
                Pane::Updates => ("icons/update.svg", t("Updates", "更新")),
            };
            let on = self.pane == pane;
            let mark = nav_mark(rules::mark(pane, &facts, &pairs), theme);
            let trailing = (pane == Pane::Autonomy).then(|| {
                let yolo = self.autonomy == Mode::Yolo;
                div()
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(if yolo { theme.red } else { theme.secondary })
                    .when(yolo, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .child(mode_name(self.autonomy))
            });
            let go = self.go_to(pane);
            div()
                .id(gpui::ElementId::Name(
                    format!("setup-nav-{}", pane.as_str()).into(),
                ))
                .role(Role::Tab)
                .aria_label(label)
                .h(px(30.))
                .px(px(8.))
                .rounded(px(7.))
                .flex()
                .items_center()
                .gap(px(9.))
                .when(on, |d| d.bg(theme.sidebar_selected))
                .when(!on, |d| d.hover(|s| s.bg(theme.control)))
                .active(|s| s.opacity(0.7))
                .on_click(move |_, _, cx| go(cx))
                .child(
                    svg()
                        .path(icon)
                        .flex_none()
                        .size(px(16.))
                        .text_color(if on { theme.accent } else { theme.secondary }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(label),
                )
                .children(mark)
                .children(trailing)
        });
        let ring = theme.accent;
        let version = env!("CARGO_PKG_VERSION");
        div()
            .w(px(SIDEBAR))
            .flex_none()
            .h_full()
            .bg(theme.sidebar)
            .border_r_1()
            .border_color(theme.card_border)
            .flex()
            .flex_col()
            .pt(px(48.))
            .px(px(10.))
            .pb(px(14.))
            .text_color(theme.label)
            .child(
                // One stop for Tab; ↑ and ↓ move between panes.
                div()
                    .id("setup-nav")
                    .role(Role::TabList)
                    .tab_index(0)
                    .rounded(px(9.))
                    .focus_visible(move |s| s.shadow(vec![kit::ring_shadow(ring)]))
                    .on_key_down(move |e: &KeyDownEvent, _, cx| {
                        let down = match e.keystroke.key.as_str() {
                            "down" => true,
                            "up" => false,
                            _ => return,
                        };
                        local(&this, cx, move |setup, cx| {
                            let next = setup.pane.step(down);
                            setup.go(next, cx);
                        });
                        cx.stop_propagation();
                    })
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .children(items),
            )
            .child(
                div()
                    .mt_auto()
                    .px(px(8.))
                    .text_size(px(11.))
                    .text_color(theme.secondary)
                    .truncate()
                    .child(tf!("Version {version}", "版本 {version}")),
            )
            .into_any_element()
    }

    /// The bundle runs from a temporary place: what breaks, and Move to
    /// Applications, which copies it there and opens the copy. It stays
    /// above every pane.
    pub(super) fn location_banner(&self, why: Temporary, theme: &Theme) -> impl IntoElement {
        let shell = self.shell.clone();
        let detail = match why {
            Temporary::DiskImage => t(
                "Running from the disk image: permissions and agents set up here break once it moves",
                "当前从磁盘映像运行，移动后此处设置的权限和 agent 会失效",
            ),
            Temporary::Downloads => t(
                "Running from Downloads: permissions and agents set up here break once it moves",
                "当前从“下载”运行，移动后此处设置的权限和 agent 会失效",
            ),
            Temporary::Translocated => t(
                "macOS runs a temporary copy: permissions and agents set up here won't last",
                "macOS 正在运行临时副本，此处设置的权限和 agent 不会保留",
            ),
        };
        let note = match &self.moving {
            MoveStep::AskReplace => Some((
                t(
                    "Replace the Agent Screen in Applications?",
                    "替换“应用程序”中的 Agent Screen？",
                )
                .to_string(),
                theme.label,
            )),
            MoveStep::Failed(error) => Some((
                tf!(
                    "Didn't work: {error}. Drag it to Applications in Finder instead.",
                    "未成功：{error}。请在访达中将它拖到“应用程序”。"
                ),
                theme.orange,
            )),
            _ => None,
        };
        let action = match &self.moving {
            MoveStep::Copying => widgets::busy(t("Copying…", "正在拷贝…"), theme),
            MoveStep::AskReplace => {
                let cancel = shell.clone();
                div()
                    .flex()
                    .flex_none()
                    .gap(px(8.))
                    .child(key_button(
                        "setup-move-cancel",
                        t("Cancel", "取消"),
                        None,
                        theme,
                        move |cx| tell(&cancel, cx, super::super::shell::Shell::cancel_move),
                    ))
                    .child(key_button(
                        "setup-move-replace",
                        t("Replace", "替换"),
                        Some(theme.orange),
                        theme,
                        move |cx| {
                            tell(&shell, cx, |shell, cx| shell.move_to_applications(true, cx));
                        },
                    ))
                    .into_any_element()
            }
            step => key_button(
                "setup-move",
                if matches!(step, MoveStep::Failed(_)) {
                    t("Try Again", "重试")
                } else {
                    t("Move to Applications…", "移至应用程序…")
                },
                Some(theme.orange),
                theme,
                move |cx| {
                    tell(&shell, cx, |shell, cx| {
                        shell.move_to_applications(false, cx);
                    });
                },
            )
            .into_any_element(),
        };
        div()
            .rounded(px(12.))
            .bg(theme.orange.opacity(0.12))
            .border_1()
            .border_color(theme.orange.opacity(0.35))
            .child(
                widgets::row()
                    .title(t("Move to Applications First", "请先移至“应用程序”"))
                    .detail(detail)
                    .note_opt(note)
                    .action(action)
                    .render(theme, false),
            )
    }
}
