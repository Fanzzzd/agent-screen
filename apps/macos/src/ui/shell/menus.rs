use super::{AutonomyItems, Shell, open_with, shown_client};
use crate::i18n::t;
use crate::mac::aerospace;
use crate::mac::native::{self, MenuAction};
use crate::mac::{menubar, update};
use crate::model::{EndReason, WindowTarget};
use crate::ui::peek;
use gpui::{App, AppContext, Context};
use objc2_app_kit::NSEventModifierFlags;

/// "Safari — Flights", or just the app when the title adds nothing.
pub(super) fn name(app: &str, title: &str) -> String {
    crate::ui::window_picker::window_label(app, title)
}

impl Shell {
    /// The icon's frame, or None when it is not visible. Menu bar managers
    /// such as Ice park hidden items far off-screen, the notch hides
    /// overflowing ones, and while an app on an Agent Display is frontmost,
    /// macOS draws the icon in that display's menu bar.
    /// Which picture the menu bar icon shows.
    pub(crate) fn icon_state(&self) -> &'static str {
        self.icon.state()
    }

    pub(crate) fn icon_tint(&self) -> Option<&'static str> {
        self.icon.tint()
    }

    /// The update the icon's tooltip names, for `debugIcon`.
    pub(crate) fn icon_update(&self) -> Option<String> {
        self.icon.update()
    }

    fn status_menu_setup(&self, menu: &native::Menu) {
        let missing = self.permissions.missing();
        if !missing.is_empty() {
            let names: Vec<&str> = missing.iter().map(|p| p.name()).collect();
            menu.action(
                &tf!(
                    "Finish Setup: Allow {}…",
                    "完成设置：还差{}…",
                    names.join(t(" and ", "、"))
                ),
                MenuAction::OpenSettings,
            );
            menu.separator();
        } else if self.permissions.reopen {
            menu.action(
                t(
                    "Finish Setup: Reopen Agent Screen…",
                    "完成设置：重新打开 Agent Screen…",
                ),
                MenuAction::OpenSettings,
            );
            menu.separator();
        }
        // A workspace on an agent's display is gone from the user's screen:
        // that can't wait for Settings.
        if !self.conflicts.is_empty() {
            let workspaces: Vec<&str> = self.conflicts.iter().map(|(w, _)| w.as_str()).collect();
            let fix = menu.action(
                &tf!(
                    "AeroSpace Put Workspace {} on an Agent Display…",
                    "AeroSpace 把工作区 {} 放到了 Agent 显示器上…",
                    workspaces.join(", ")
                ),
                MenuAction::OpenAeroSpaceConfig,
            );
            fix.setToolTip(Some(&objc2_foundation::NSString::from_str(t(
                "Agent displays take monitor numbers in workspace-to-monitor-force-assignment. Use monitor names instead, like 2 = 'DELL'.",
                "Agent 显示器会占用 workspace-to-monitor-force-assignment 里的显示器编号。改用显示器名称，例如 2 = 'DELL'。",
            ))));
            menu.separator();
        }
        // Setup worked on the agent's side too: its session has the tools.
        match self.agents_ready() {
            Some(agent) => menu.disabled(&tf!(
                "{agent} loaded Agent Screen's tools",
                "{agent} 已加载 Agent Screen 的工具"
            )),
            None => match &self.tools_last {
                Some((client, at)) => {
                    let client = shown_client(client);
                    let day = crate::i18n::day(*at);
                    menu.disabled(&tf!(
                        "{client} last loaded the tools on {day}",
                        "{client} 上次于 {day}加载工具"
                    ))
                }
                None => menu.disabled(t(
                    "No agent has loaded the tools yet",
                    "尚无 agent 加载工具",
                )),
            },
        };
        menu.separator();
    }

    pub(super) fn status_menu(&self, cx: &App) {
        let menu = native::Menu::new("Agent Screen");
        self.status_menu_setup(&menu);
        let core = self.core.read(cx);
        let ordered = peek::ordered(core);
        let user_displays: Vec<_> = core.displays.user_displays().collect();
        if !ordered.is_empty() || !user_displays.is_empty() {
            for id in ordered {
                if core.displays.get(id).is_some()
                    && let Some(sub) = Self::build_display_menu(core, id)
                {
                    menu.submenu(&peek::label(core, id), sub);
                }
            }
            for display in user_displays {
                let label = display.label();
                let sub = native::Menu::new(&label);
                sub.action(
                    t("Detach", "断开连接"),
                    MenuAction::DetachUserDisplay {
                        display: display.id,
                    },
                );
                menu.submenu(&label, sub);
            }
            menu.separator();
        }
        // What to do with displays and their videos, then the app itself.
        // A display that landed on the user's screen pauses new ones; the
        // user may allow them sooner than the pause ends.
        if crate::mac::display::paused_by_mirror() {
            menu.disabled(t(
                "New displays paused: macOS put the last one on your screen",
                "已暂停新建：macOS 把上一块显示器叠在了你的屏幕上",
            ));
            menu.action(
                t("Allow New Displays", "允许新建显示器"),
                MenuAction::AllowNewDisplays,
            );
        }
        self.autonomy_menu(&menu, cx);
        let create = menu.action(t("New Display", "新建显示器"), MenuAction::CreateDisplay);
        native::set_key_equivalent(&create, "n", NSEventModifierFlags::Command);
        menu.action(t("Add Device…", "添加设备…"), MenuAction::AddDevice);
        menu.action(t("Recordings…", "录制列表…"), MenuAction::OpenRecordings);
        menu.action(t("Displays…", "显示器…"), MenuAction::OpenDisplays);
        menu.separator();
        // Agents, wallpaper, AeroSpace and the optional helpers.
        let settings = menu.action(t("Settings…", "设置…"), MenuAction::OpenSettings);
        native::set_key_equivalent(&settings, ",", NSEventModifierFlags::Command);
        menu.action(
            t("Report a Problem…", "报告问题…"),
            MenuAction::ReportProblem,
        );
        menu.submenu(
            t("Agent Bug Reports", "Agent 问题报告"),
            self.reports_menu(),
        );
        if let Some(version) = update::pending() {
            menu.action(
                &tf!("Restart to Update to {version}…", "重启以更新到 {version}…"),
                MenuAction::InstallUpdate,
            );
        } else if update::available() {
            // While a download the user asked for goes on, this shows it.
            let title = update::follow::stage()
                .as_ref()
                .and_then(crate::ui::cards::update::progress)
                .unwrap_or_else(|| t("Check for Updates…", "检查更新…").to_string());
            menu.action(&title, MenuAction::CheckForUpdates);
        }
        menu.separator();
        let quit = menu.action(
            t("Quit Agent Screen", "退出 Agent Screen"),
            MenuAction::Quit,
        );
        native::set_key_equivalent(&quit, "q", NSEventModifierFlags::Command);
        self.icon.pop_up(menu.into_native());
    }

    pub(super) fn menu(&mut self, action: &MenuAction, cx: &mut Context<Self>) {
        match *action {
            MenuAction::CreateDisplay => self.create_display(cx),
            MenuAction::AddDevice => self.open_device_card(cx),
            MenuAction::AllowNewDisplays => crate::mac::display::allow_new_displays(),
            MenuAction::OpenSettings => self.open_setup(cx),
            MenuAction::OpenRecordings => self.open_recordings(cx),
            MenuAction::OpenDisplays => self.open_displays(None, true, cx),
            MenuAction::ReportProblem => Self::report_problem(cx),
            MenuAction::OpenReported { index } => {
                if let Some(report) = self.reports.reported().nth(index) {
                    crate::reports::open(&report.url);
                }
            }
            MenuAction::ToggleReports => {
                let on = !self.reports.automatic;
                self.set_reports_automatic(on, cx);
            }
            MenuAction::ToggleTransit => {
                let on = !self.core.read(cx).displays.transit.enabled;
                self.set_transit(on, cx);
            }
            MenuAction::StopAutonomy => self.stop_autonomy(crate::autonomy::Source::Menu, cx),
            MenuAction::ChooseAutonomy { mode } => {
                self.choose_autonomy(mode, crate::autonomy::Source::Menu, cx);
            }
            MenuAction::ToggleUserDisplays => {
                let on = !crate::autonomy::user_displays();
                self.choose_user_displays(on, crate::autonomy::Source::Menu, cx);
            }
            MenuAction::ToggleUnrestricted => {
                let on = !crate::autonomy::unrestricted();
                self.choose_unrestricted(on, crate::autonomy::Source::Menu, cx);
            }
            MenuAction::DetachUserDisplay { display } => {
                self.core.update(cx, |core, cx| {
                    core.end(display, EndReason::ClosedByUser, cx);
                });
            }
            MenuAction::CheckForUpdates => self.check_for_updates(cx),
            MenuAction::InstallUpdate => self.install_update(cx),
            MenuAction::OpenAeroSpaceConfig => {
                let pinned: Vec<String> = self
                    .conflicts
                    .iter()
                    .map(|(workspace, _)| workspace.clone())
                    .collect();
                let go = native::confirm(
                    t(
                        "A workspace is pinned to a monitor number",
                        "有工作区被固定到了显示器编号",
                    ),
                    &tf!(
                        "Your AeroSpace config assigns workspace {} to a monitor by number, in workspace-to-monitor-force-assignment. Agent displays count as monitors and take those numbers, so the workspace lands on an agent's display and Agent Screen can't move it. Use the monitor's name instead, like 2 = 'DELL', or install Agent Screen's AeroSpace and add ignored-monitors.",
                        "你的 AeroSpace 配置在 workspace-to-monitor-force-assignment 中按编号把工作区 {} 分配给了某块显示器。Agent 显示器也计入编号，因此该工作区落到了 agent 的显示器上，Agent Screen 无法移动它。请改用显示器名称，例如 2 = 'DELL'；或安装 Agent Screen 版 AeroSpace 并添加 ignored-monitors。",
                        pinned.join(", ")
                    ),
                    t("Open Config", "打开配置"),
                );
                if go && let Some(config) = aerospace::config_path() {
                    open_with(&[config.as_os_str()]);
                }
            }
            MenuAction::IgnoreInAeroSpace => self.ignore_in_aerospace(cx),
            MenuAction::ConnectAgents => {
                self.show_setup_pane(agent_screen_model::settings::Pane::Agents, cx);
                if self.agents.is_some() {
                    self.connect_client(None, cx);
                } else {
                    self.connect_after_probe = true;
                }
            }
            MenuAction::ChooseWallpaper => self.choose_wallpaper(cx),
            MenuAction::Quit => self.quit(cx),
            MenuAction::OpenDisplay { display } => self.select(display, cx),
            MenuAction::CopyWebLink { display } => {
                if let Some(url) = crate::web::preview_url(display) {
                    native::copy(&url);
                }
            }
            MenuAction::DismissDisplay { display } => self.dismiss(display, cx),
            MenuAction::TakeBack {
                display,
                pid,
                window,
            } => self.take_back_for_user(
                vec![WindowTarget {
                    pid,
                    window_id: window,
                }],
                display,
                cx,
            ),
            MenuAction::PressProxy { index } => {
                let Some(element) = menubar::chosen(index) else {
                    return;
                };
                // A menu command acts on the app's key window: make that the
                // display's window of the app first, not the user's own in a
                // shared app. Leaving the Viewer hands it back.
                let pid = self.viewer.as_ref().and_then(|(viewer, _)| {
                    viewer.read(cx).ok()?.menu_bar.as_ref().map(|bar| bar.pid)
                });
                let forwarder = self
                    .viewer_display
                    .map(|id| (id, self.core.update(cx, |core, _| core.forwarder(id))));
                cx.background_spawn(async move {
                    let (Some(pid), Some((id, forwarder))) = (pid, forwarder) else {
                        return;
                    };
                    if forwarder
                        .focus_app(pid, crate::mac::cg::display_bounds(id))
                        .await
                    {
                        element.perform("AXPress");
                    } else {
                        tracing::info!(
                            "menu strip: no window of the app on the display, not pressed"
                        );
                    }
                })
                .detach();
            }
        }
    }

    /// Above New Display: Stop and Switch to Ask while the mode is Auto or
    /// YOLO, then the Autonomy submenu (ADR 0025).
    fn autonomy_menu(&self, menu: &native::Menu, cx: &App) {
        let items = self.autonomy_items(cx);
        if let Some(stop) = &items.stop {
            let stop = menu.action(stop, MenuAction::StopAutonomy);
            native::set_key_equivalent(
                &stop,
                ".",
                NSEventModifierFlags::Command
                    | NSEventModifierFlags::Option
                    | NSEventModifierFlags::Control,
            );
        }
        let sub = native::Menu::new("Autonomy");
        for (mode, title, checked) in &items.modes {
            let item = sub.action(title, MenuAction::ChooseAutonomy { mode: *mode });
            if *checked {
                native::set_checked(&item);
            }
        }
        sub.separator();
        // Off, both open Settings' confirmation, as YOLO… does.
        let screens = sub.action(
            if items.user_displays {
                t("Allow agents on your screens", "允许 agent 使用你的屏幕")
            } else {
                t("Allow agents on your screens…", "允许 agent 使用你的屏幕…")
            },
            MenuAction::ToggleUserDisplays,
        );
        if items.user_displays {
            native::set_checked(&screens);
        }
        let free = sub.action(
            if items.unrestricted {
                t("No restrictions", "不拦截任何弹窗与 app")
            } else {
                t("No restrictions…", "不拦截任何弹窗与 app…")
            },
            MenuAction::ToggleUnrestricted,
        );
        if items.unrestricted {
            native::set_checked(&free);
        }
        menu.submenu(&items.title, sub);
        menu.separator();
    }

    pub(crate) fn autonomy_items(&self, cx: &App) -> AutonomyItems {
        use agent_screen_model::autonomy::Mode;
        let autonomy = &self.core.read(cx).autonomy;
        let current = autonomy.mode();
        let mode = crate::ui::setup::mode_name(current);
        AutonomyItems {
            stop: current
                .acts()
                .then(|| t("Stop and Switch to Ask", "停止并切换到询问").to_string()),
            title: tf!("Autonomy: {mode}", "自主模式：{mode}"),
            modes: [
                (Mode::Ask, t("Ask", "询问")),
                (Mode::Auto, t("Auto", "自动")),
                (Mode::Yolo, t("YOLO…", "YOLO…")),
            ]
            .map(|(mode, title)| (mode, title.to_string(), mode == current))
            .into(),
            user_displays: autonomy.setting.user_displays,
            unrestricted: autonomy.setting.unrestricted,
        }
    }

    /// The menu's Agent Bug Reports: what waits, what was opened, and the
    /// setting.
    fn reports_menu(&self) -> native::Menu {
        fn short(title: &str) -> String {
            if title.chars().count() <= 60 {
                return title.to_string();
            }
            title.chars().take(59).collect::<String>() + "…"
        }
        let menu = native::Menu::new("Agent Bug Reports");
        if let Some(waiting) = self.reports.pending() {
            menu.disabled(&tf!(
                "Waiting for Your OK: {}",
                "等你确认：{}",
                short(&waiting.filing.title)
            ));
        }
        for (index, report) in self.reports.reported().enumerate() {
            menu.action(
                &tf!("Reported: {}", "已报告：{}", short(&report.title)),
                MenuAction::OpenReported { index },
            );
        }
        if self.reports.pending().is_some() || self.reports.reported().next().is_some() {
            menu.separator();
        }
        menu.action(
            if self.reports.automatic {
                t("Turn Off Agent Bug Reports", "关闭 Agent 问题报告")
            } else {
                t("Turn On Agent Bug Reports", "开启 Agent 问题报告")
            },
            MenuAction::ToggleReports,
        );
        menu
    }

    /// Each Agent Display and Phone Display, as the update's install gate
    /// sees it (ADR 0012). Spares aren't in the list: they block nothing.
    pub(super) fn display_uses(&self, cx: &App) -> Vec<agent_screen_model::update::DisplayUse> {
        use agent_screen_model::update::Agent;
        let viewing = self.viewer_open.then_some(self.viewer_display).flatten();
        let viewing_phone = self
            .viewer_open
            .then_some(self.viewer_phone.as_ref())
            .flatten();
        // A test's stage stands in for the user's screen: no agent uses it.
        // Only the display a script made for it counts, never a real one.
        let stage = self.test_stage(cx);
        let core = self.core.read(cx);
        let displays = core
            .displays
            .list
            .iter()
            .filter(|d| Some(d.id) != stage)
            .map(|d| agent_screen_model::update::DisplayUse {
                agent: d.is_live().then_some(if d.is_virtual() {
                    Agent::Display(d.lifetime)
                } else {
                    Agent::Screen(d.lifetime)
                }),
                user_made: d.owner.is_none() && !d.is_ended(),
                viewed: viewing == Some(d.id),
                review: d.is_ended(),
            });
        let phones =
            core.phones
                .devices
                .iter()
                .map(|(id, p)| agent_screen_model::update::DisplayUse {
                    agent: p.is_live().then_some(Agent::Phone(p.attachment_id)),
                    viewed: viewing_phone == Some(id),
                    ..Default::default()
                });
        displays.chain(phones).collect()
    }
}
