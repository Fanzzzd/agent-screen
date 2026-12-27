//! Agent Displays: where they park, what they wear, what keeps the Mac
//! working well with them, and the Transit Display's experiment.

use super::widgets::{self, Frame};
use super::{Blocks, Setup};
use crate::i18n::t;
use crate::mac::aerospace::Ignoring;
use crate::mac::native::{self, MenuAction, Native};
use crate::ui::kit::{Keyboard, corner_mask, key_button};
use crate::ui::shell::{Shell, tell};
use crate::ui::theme::Theme;
use agent_screen_model::arrangement::{ParkChoice, ParkMode, ParkSetting, Side};
use agent_screen_model::wallpaper::{self, Choice};
use gpui::{
    AnyElement, FontWeight, InteractiveElement, IntoElement, MouseButton, ObjectFit, ParentElement,
    Role, StatefulInteractiveElement, Styled, StyledImage, WeakEntity, div, img,
    prelude::FluentBuilder, px,
};

fn side_name(side: Side) -> &'static str {
    match side {
        Side::Left => t("left", "左侧"),
        Side::Right => t("right", "右侧"),
    }
}

/// What the side setting does now, in one line, and whether it warns:
/// the user's own pick is the side a Mac linked by Universal Control is
/// on.
pub(crate) fn park_detail(park: ParkSetting, recommended: Option<Side>) -> (String, bool) {
    let side = side_name(park.side);
    match (park.mode, recommended) {
        (ParkMode::Auto, Some(_)) => {
            let peer = side_name(park.side.other());
            (
                tf!(
                    "Auto: {side}, away from the Mac linked on the {peer}",
                    "自动：{side}，避开{peer}链接的 Mac"
                ),
                false,
            )
        }
        (ParkMode::Auto, None) => (
            tf!(
                "Auto: {side}, until a Mac is linked on one side",
                "自动：{side}，有 Mac 链接在某一侧时自动避开"
            ),
            false,
        ),
        (ParkMode::Manual, Some(other)) if other != park.side => {
            let peer = side_name(park.side);
            (
                tf!(
                    "A Mac is linked on the {peer}. Choose Auto to keep that edge free",
                    "{peer}链接了一台 Mac。选“自动”可空出这条边"
                ),
                true,
            )
        }
        (ParkMode::Manual, _) => (
            t(
                "Displays in use move when they end",
                "使用中的显示器结束后再移过去",
            )
            .into(),
            false,
        ),
    }
}

/// The Auto / Left / Right selector, in Settings and the Displays window.
/// `live` false shows it and moves nothing, for a made-up preview.
pub(crate) fn park_segments(
    prefix: &'static str,
    park: ParkSetting,
    shell: &WeakEntity<Shell>,
    live: bool,
    theme: &Theme,
) -> gpui::Div {
    let shell = shell.clone();
    widgets::segmented(
        prefix,
        ParkChoice::ALL.map(|choice| {
            let label = match choice {
                ParkChoice::Auto => t("Auto", "自动"),
                ParkChoice::Side(Side::Left) => t("Left", "左侧"),
                ParkChoice::Side(Side::Right) => t("Right", "右侧"),
            };
            (choice, choice.as_str(), label)
        }),
        park.choice(),
        None,
        12.,
        theme,
        move |choice, cx| {
            if live {
                tell(&shell, cx, move |shell, cx| {
                    shell.choose_park(choice, cx);
                });
            }
        },
    )
}

impl Setup {
    pub(super) fn displays_pane(&self, blocks: &mut Blocks, theme: &Theme) {
        blocks.add(Some(widgets::pane_header(
            t("Agent Displays", "Agent 显示器"),
            None,
        )));
        blocks.add_with(
            widgets::section(
                t("Arrangement", "排布"),
                None,
                vec![self.side_row(theme), Self::screens_row(theme)],
                None,
                Frame::default(),
                theme,
            ),
            ["park".to_string()],
        );
        blocks.add(widgets::section(
            t("Appearance", "外观"),
            None,
            vec![self.wallpaper_row(theme)],
            None,
            Frame::default(),
            theme,
        ));
        let mut system = vec![self.colorsync_row(theme)];
        if self.aerospace.is_some() || !self.pinned.is_empty() {
            system.push(self.aerospace_row(theme));
        }
        if let Some(status) = self.omniwm {
            system.push(self.omniwm_row(status, theme));
        }
        blocks.add_with(
            widgets::section(
                t("System", "系统与性能"),
                None,
                system,
                None,
                Frame::default(),
                theme,
            ),
            ["colorsync", "aerospace", "omniwm"].map(String::from),
        );
        blocks.add(widgets::section(
            t("Experimental", "实验性"),
            None,
            vec![self.transit_row(theme)],
            None,
            Frame::default(),
            theme,
        ));
    }

    /// Which side of the user's screens Agent Displays park on (ADR 0026).
    fn side_row(&self, theme: &Theme) -> AnyElement {
        let (detail, warn) = park_detail(self.park, self.uc_recommended);
        let control =
            park_segments("setup-displays", self.park, &self.shell, true, theme).into_any_element();
        let row = widgets::row()
            .title(t("Side of Your Screens", "放在屏幕哪一侧"))
            .action(control)
            .flash(self.flashing("park"));
        if warn {
            row.note(detail, theme.orange)
        } else {
            row.detail(detail)
        }
        .render(theme, false)
    }

    /// Opens the Displays window: the user's own screens and where
    /// Universal Control links another Mac.
    fn screens_row(theme: &Theme) -> AnyElement {
        widgets::row()
            .title(t("Your Screens", "你的屏幕"))
            .detail(t(
                "Where Universal Control links another Mac",
                "通用控制把另一台 Mac 链接在哪里",
            ))
            .action(
                key_button(
                    "setup-screens",
                    t("Show…", "查看…"),
                    None,
                    theme,
                    |_| native::send(Native::Menu(MenuAction::OpenDisplays)),
                )
                .into_any_element(),
            )
            .render(theme, false)
    }

    /// The picture Agent Displays show: Agent Screen's own, a built-in
    /// one, or the user's, each a thumbnail under the row.
    fn wallpaper_row(&self, theme: &Theme) -> AnyElement {
        let detail = match self.wallpaper_choice {
            Choice::Default => t(
                "Names each display. Not in screenshots",
                "标出每块显示器，截图中不含",
            ),
            Choice::BuiltIn(_) => t(
                "Built-in picture. Not in screenshots",
                "内置图片，截图中不含",
            ),
            Choice::Custom => t("Your picture. Not in screenshots", "你选的图片，截图中不含"),
        };
        let choose = key_button(
            "setup-wallpaper",
            t("Choose…", "选择…"),
            None,
            theme,
            |_| native::send(Native::Menu(MenuAction::ChooseWallpaper)),
        )
        .into_any_element();
        let tiles = Choice::all(self.wallpaper.is_some())
            .into_iter()
            .map(|choice| self.wallpaper_tile(choice, theme));
        div()
            .flex()
            .flex_col()
            .child(
                widgets::row()
                    .title(t("Wallpaper", "壁纸"))
                    .detail(detail)
                    .action(choose)
                    .render(theme, false),
            )
            .child(
                div()
                    .flex()
                    .gap(px(6.))
                    .px(px(14.))
                    .pb(px(12.))
                    .children(tiles),
            )
            .into_any_element()
    }

    /// One wallpaper thumbnail with its name; a click picks it.
    fn wallpaper_tile(&self, choice: Choice, theme: &Theme) -> AnyElement {
        let label = match choice {
            Choice::Default => t("Default", "默认"),
            Choice::Custom => t("Yours", "自选"),
            Choice::BuiltIn(id) => wallpaper::BUILT_IN
                .iter()
                .find(|b| b.id == id)
                .map_or(id, |b| t(b.en, b.zh)),
        };
        let picture = match choice {
            // Agent Screen's own in small: its color, a name over a line.
            Choice::Default => {
                let (r, g, b) = agent_screen_model::display_picture::BACKGROUND;
                let rgb = (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
                let bar = |w: f32, h: f32, alpha: f32| {
                    div()
                        .w(px(w))
                        .h(px(h))
                        .rounded(px(1.))
                        .bg(gpui::white().opacity(alpha))
                };
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(3.))
                    .bg(gpui::rgb(rgb))
                    .child(bar(24., 4., 0.95))
                    .child(bar(32., 2., 0.6))
                    .into_any_element()
            }
            Choice::BuiltIn(id) => match self.thumbs.iter().find(|(i, _)| *i == id) {
                Some((_, image)) => img(image.clone())
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .into_any_element(),
                None => div().into_any_element(),
            },
            Choice::Custom => match self.wallpaper.clone() {
                Some(path) => img(path)
                    .size_full()
                    .object_fit(ObjectFit::Cover)
                    .into_any_element(),
                None => div().into_any_element(),
            },
        };
        let chosen = self.wallpaper_choice == choice;
        let frame = if chosen {
            theme.accent
        } else {
            theme.card.blend(theme.control).blend(theme.card_border)
        };
        let shell = self.shell.clone();
        div()
            .id(gpui::ElementId::Name(
                format!("setup-wallpaper-{}", choice.as_str()).into(),
            ))
            .role(Role::Button)
            .aria_label(label)
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(4.))
            .rounded(px(7.))
            .child(
                div().h(px(36.)).rounded(px(6.)).p(px(2.)).bg(frame).child(
                    div()
                        .relative()
                        .size_full()
                        .overflow_hidden()
                        .child(picture)
                        .child(corner_mask(4., frame)),
                ),
            )
            .child(
                div()
                    .text_size(px(10.5))
                    .text_center()
                    .truncate()
                    .when(chosen, |d| {
                        d.text_color(theme.label).font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!chosen, |d| d.text_color(theme.secondary))
                    .child(label),
            )
            .active(|s| s.opacity(0.7))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .keyboard(
                move |cx| {
                    tell(&shell, cx, move |shell, cx| {
                        shell.pick_wallpaper(choice, cx);
                    });
                },
                theme,
            )
            .into_any_element()
    }

    /// The ColorSync helper (ADR 0009): a system component, so a check or
    /// a button.
    pub(super) fn colorsync_action(&self, theme: &Theme) -> AnyElement {
        use crate::mac::colorsync::Helper;
        let shell = self.shell.clone();
        if self.colorsync == Some(Helper::Ready) {
            widgets::done(t("On", "已开启"), theme)
        } else if self.colorsync_busy {
            widgets::busy(t("Waiting for your password…", "等待输入密码…"), theme)
        } else {
            let (label, fix) = if self.colorsync_error.is_some() {
                (t("Retry…", "重试…"), true)
            } else if self.colorsync == Some(Helper::Outdated) {
                (t("Update…", "更新…"), true)
            } else {
                (t("Install…", "安装…"), false)
            };
            key_button(
                "setup-colorsync",
                label,
                fix.then_some(theme.orange),
                theme,
                move |cx| tell(&shell, cx, Shell::set_up_colorsync),
            )
            .into_any_element()
        }
    }

    fn colorsync_summary(&self) -> &'static str {
        if self.colorsync == Some(crate::mac::colorsync::Helper::Ready) {
            t(
                "Keeps many displays from making your Mac stutter",
                "多块显示器时保持系统流畅",
            )
        } else {
            t(
                "Prevents stutter. Needs admin password once",
                "防止卡顿。需输入一次管理员密码",
            )
        }
    }

    pub(super) fn colorsync_detail(&self) -> String {
        match &self.colorsync_error {
            Some(error) => tf!("Didn't work: {error}", "未成功：{error}"),
            None => self.colorsync_summary().into(),
        }
    }

    fn colorsync_row(&self, theme: &Theme) -> AnyElement {
        let mut row = widgets::row()
            .title(t("Smooth Display Changes", "流畅切换显示器"))
            .detail(self.colorsync_summary())
            .action(self.colorsync_action(theme))
            .flash(self.flashing("colorsync"));
        if let Some(error) = &self.colorsync_error {
            row = row.note(tf!("Didn't work: {error}", "未成功：{error}"), theme.orange);
        }
        row.render(theme, false)
    }

    pub(super) fn aerospace_action(&self, theme: &Theme) -> AnyElement {
        if !self.pinned.is_empty() {
            key_button(
                "setup-aerospace-config",
                t("Open Config…", "打开配置…"),
                Some(theme.orange),
                theme,
                |_| native::send(Native::Menu(MenuAction::OpenAeroSpaceConfig)),
            )
            .into_any_element()
        } else if self.aerospace == Some(Ignoring::Yes) {
            widgets::done(t("On", "已开启"), theme)
        } else {
            key_button(
                "setup-aerospace",
                t("Set Up…", "配置…"),
                super::aerospace_unset(self.aerospace).then_some(theme.orange),
                theme,
                |_| native::send(Native::Menu(MenuAction::IgnoreInAeroSpace)),
            )
            .into_any_element()
        }
    }

    fn aerospace_summary(&self) -> &'static str {
        if self.aerospace == Some(Ignoring::Yes) {
            t(
                "Leaves Agent Screen's displays alone",
                "忽略 Agent Screen 的显示器",
            )
        } else {
            t(
                "Otherwise it puts your workspaces on agents' displays",
                "否则会把你的工作区放到 agent 的显示器上",
            )
        }
    }

    pub(super) fn aerospace_detail(&self) -> String {
        if !self.pinned.is_empty() {
            self.pinned_line()
        } else {
            self.aerospace_summary().into()
        }
    }

    fn pinned_line(&self) -> String {
        tf!(
            "Workspace {} is pinned to a monitor number an agent uses",
            "工作区 {} 固定的显示器编号已被 agent 占用",
            self.pinned.join(", ")
        )
    }

    /// AeroSpace, when it runs: whether it leaves Agent Displays alone.
    fn aerospace_row(&self, theme: &Theme) -> AnyElement {
        let mut row = widgets::row()
            .title(t(
                "Keep AeroSpace Off Agent Displays",
                "让 AeroSpace 忽略 Agent 显示器",
            ))
            .detail(self.aerospace_summary())
            .action(self.aerospace_action(theme))
            .flash(self.flashing("aerospace"));
        if !self.pinned.is_empty() {
            row = row.note(self.pinned_line(), theme.orange);
        }
        row.render(theme, false)
    }

    /// `OmniWM`'s generic External Claims setting: whether it leaves Agent
    /// Displays and their windows alone.
    fn omniwm_row(&self, status: crate::mac::omniwm::Status, theme: &Theme) -> AnyElement {
        use crate::mac::omniwm::Status;
        let (detail, action) = match status {
            Status::Ready => (
                t(
                    "External Claims is on. OmniWM leaves these displays and their windows alone.",
                    "外部声明已开启。OmniWM 不会管理这些显示器和其中的窗口。",
                ),
                widgets::done(t("On", "已开启"), theme),
            ),
            Status::Off => (
                t(
                    "Turn on External Claims in OmniWM's Advanced settings.",
                    "请在 OmniWM 的高级设置中开启外部声明。",
                ),
                widgets::state(t("Off", "未开启"), theme.orange),
            ),
            Status::Unsupported => (
                t(
                    "This OmniWM build does not support External Claims.",
                    "此版本的 OmniWM 不支持外部声明。",
                ),
                widgets::state(t("Off", "未开启"), theme.orange),
            ),
        };
        widgets::row()
            .title(t(
                "Keep OmniWM Off Agent Displays",
                "让 OmniWM 忽略 Agent 显示器",
            ))
            .detail(detail)
            .action(action)
            .flash(self.flashing("omniwm"))
            .render(theme, false)
    }

    /// The Transit Display's experimental setting (ADR 0031): a Handover
    /// whose agent stopped waits there, out of sight, until the user
    /// clicks its app.
    fn transit_row(&self, theme: &Theme) -> AnyElement {
        widgets::row()
            .title(t(
                "Returned Windows Wait in Transit",
                "归还的窗口先放中转区",
            ))
            .detail(t(
                "Click the app in the Dock to get its window.",
                "点 Dock 里的 app 即可取回窗口。",
            ))
            .action(widgets::toggle(
                "setup-transit",
                t("Returned Windows Wait in Transit", "归还的窗口先放中转区"),
                self.transit_on,
                theme.accent,
                theme,
                |_| native::send(Native::Menu(MenuAction::ToggleTransit)),
            ))
            .render(theme, false)
    }
}
