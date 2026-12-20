use super::Shell;
use super::bootstrap::watch_input;
use crate::core::Core;
use crate::i18n::t;
use crate::mac::permissions::{self, Permission};
use crate::mac::{assist, notify};
use crate::ui::setup;
use agent_screen_model::wallpaper::Choice;
use gpui::{AppContext, Context};

/// What the Screen Recording list scan found on one watcher tick.
#[derive(Clone, Copy)]
pub(super) enum ListScan {
    /// No scan ran: its conditions did not hold.
    Skipped,
    /// A scan ran: the list it read, or `None` when it could not be read.
    Done(Option<agent_screen_model::assist::ListSnapshot>),
}

fn step_for_stuck(reason: agent_screen_model::assist::StuckReason) -> assist::Step {
    match reason {
        agent_screen_model::assist::StuckReason::Duplicate => assist::Step::Duplicate,
        agent_screen_model::assist::StuckReason::StillOff => assist::Step::StillOff,
    }
}

impl Shell {
    /// While the setup window asks for a reopen, look every 2 s whether
    /// macOS applied the grant late after all.
    fn recheck_capture(&mut self, cx: &mut Context<Self>) {
        if !self.restart || self.setup.is_none() || self.rechecking {
            return;
        }
        self.rechecking = true;
        cx.spawn(async move |shell, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(2))
                .await;
            let works = cx
                .background_spawn(async { crate::mac::screenshot::can_capture() })
                .await;
            shell
                .update(cx, |shell, cx| {
                    shell.rechecking = false;
                    if works && shell.restart {
                        permissions::NEEDS_REOPEN
                            .store(false, std::sync::atomic::Ordering::Relaxed);
                        shell.capture_works(cx);
                    }
                })
                .ok();
        })
        .detach();
    }

    /// Capture works after all: no reopen needed.
    pub(crate) fn capture_works(&mut self, cx: &mut Context<Self>) {
        self.restart = false;
        self.push_setup(cx);
    }

    /// macOS said whether Agent Screen may notify. People who finished setup
    /// before notifications existed get macOS's prompt once, at launch.
    pub(super) fn notification_auth(&mut self, auth: notify::Auth, cx: &mut Context<Self>) {
        let first = self.notifications == notify::Auth::Unknown;
        if auth == self.notifications {
            return;
        }
        self.notifications = auth;
        if first && auth == notify::Auth::NotAsked && self.permissions.complete() {
            notify::request();
        }
        self.push_setup(cx);
    }

    /// Ask for a picture for Agent Displays with an Open panel.
    pub(crate) fn choose_wallpaper(&mut self, cx: &mut Context<Self>) {
        let Some(mtm) = objc2::MainThreadMarker::new() else {
            return;
        };
        let panel = objc2_app_kit::NSOpenPanel::openPanel(mtm);
        panel.setCanChooseFiles(true);
        panel.setCanChooseDirectories(false);
        panel.setAllowsMultipleSelection(false);
        panel.setMessage(Some(&objc2_foundation::NSString::from_str(t(
            "Choose a picture for agents' displays. You see it in the Viewer and in recordings; agents' screenshots leave it out.",
            "为 agent 的显示器选择壁纸。它显示在 Viewer 和录制中，agent 截图中不含。",
        ))));
        let types: Vec<objc2::rc::Retained<objc2_foundation::NSString>> =
            ["png", "jpg", "jpeg", "heic", "tiff", "gif", "webp"]
                .iter()
                .map(|e| objc2_foundation::NSString::from_str(e))
                .collect();
        let types = objc2_foundation::NSArray::from_retained_slice(&types);
        // allowedContentTypes needs UTType; the file-type list still works.
        // SAFETY: `panel` is a live NSOpenPanel and `types` an NSArray of NSString; `setAllowedFileTypes:` takes such an array and returns void.
        let _: () = unsafe { objc2::msg_send![&panel, setAllowedFileTypes: &*types] };
        cx.activate(true);
        let modal = crate::mac::hang::Modal::open();
        let chosen = panel.runModal();
        drop(modal);
        if chosen != objc2_app_kit::NSModalResponseOK {
            return;
        }
        let Some(path) = panel.URL().and_then(|url| url.path()) else {
            return;
        };
        let picture = std::path::PathBuf::from(path.to_string());
        if let Err(error) = crate::mac::app::set_custom_wallpaper(&picture) {
            tracing::warn!("wallpaper: {error}");
            return;
        }
        tracing::info!("Agent Display wallpaper: {}", picture.display());
        self.show_wallpaper(cx);
    }

    /// Settings' wallpaper pictures: keep `choice` for Agent Displays and
    /// show it on the displays there are.
    pub(crate) fn pick_wallpaper(&mut self, choice: Choice, cx: &mut Context<Self>) {
        if let Err(error) = crate::mac::app::choose_wallpaper(choice) {
            tracing::warn!("wallpaper: {error}");
            return;
        }
        tracing::info!("Agent Display wallpaper: {}", choice.as_str());
        self.show_wallpaper(cx);
    }

    /// Settings shows the choice now; the displays get it once the user
    /// stops clicking through pictures, one display per main-thread turn,
    /// as macOS can take a while to set each (`label_display`).
    fn show_wallpaper(&mut self, cx: &mut Context<Self>) {
        self.push_setup(cx);
        self.wallpaper_turn = self.wallpaper_turn.wrapping_add(1);
        let turn = self.wallpaper_turn;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;
            let Ok(ids) = this.update(cx, |shell, cx| {
                (shell.wallpaper_turn == turn).then(|| shell.core.read(cx).virtual_ids())
            }) else {
                return;
            };
            for id in ids.into_iter().flatten() {
                let current = this.update(cx, |shell, _| {
                    if shell.wallpaper_turn != turn {
                        return false;
                    }
                    if let Some(mtm) = objc2::MainThreadMarker::new() {
                        let shown = crate::mac::app::label_display(id, mtm);
                        tracing::debug!("display {id}: desktop picture {shown}");
                    }
                    true
                });
                if !matches!(current, Ok(true)) {
                    return;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(16))
                    .await;
            }
        })
        .detach();
    }

    /// The setup window's button for the ColorSync helper: macOS's
    /// administrator prompt, then a run (ADR 0009).
    pub(crate) fn set_up_colorsync(&mut self, cx: &mut Context<Self>) {
        if self.colorsync_busy {
            return;
        }
        self.colorsync_busy = true;
        self.colorsync_error = None;
        self.push_setup(cx);
        let prompt = t(
            "Agent Screen wants to keep macOS's list of displays short, so your Mac doesn't stutter when displays change.",
            "Agent Screen 要精简 macOS 的显示器列表，让 Mac 在显示器变化时不卡顿。",
        );
        cx.spawn(async move |shell, cx| {
            let (result, helper) = cx
                .background_executor()
                .spawn(async move {
                    let result = crate::mac::colorsync::set_up(prompt);
                    (result, crate::mac::colorsync::helper())
                })
                .await;
            shell
                .update(cx, |shell, cx| {
                    shell.colorsync_busy = false;
                    shell.colorsync = Some(helper);
                    match result {
                        Ok(()) => {
                            crate::lifecycle::line("colorsync helper set up");
                            shell.core.update(cx, Core::reclaim_soon);
                        }
                        Err(error) if error == "cancelled" => {}
                        Err(error) => {
                            tracing::warn!("setting up the ColorSync helper: {error}");
                            shell.colorsync_error = Some(error);
                        }
                    }
                    shell.push_setup(cx);
                })
                .ok();
        })
        .detach();
    }

    /// The setup window's button for notifications: macOS's prompt, or its
    /// Notifications pane once the user has answered.
    pub(crate) fn allow_notifications(&mut self) {
        match self.notifications {
            notify::Auth::Denied => {
                permissions::open_settings_url(
                    "x-apple.systempreferences:com.apple.Notifications-Settings.extension",
                );
            }
            _ => notify::request(),
        }
    }

    /// Record any permission observed granted so a future missing permission
    /// signals a likely stale or revoked TCC entry.
    pub(super) fn record_permissions_seen(&mut self, status: permissions::Status) {
        let mut seen = self.permissions_seen;
        seen.screen |= status.screen;
        seen.accessibility |= status.accessibility;
        if seen != self.permissions_seen {
            self.permissions_seen = seen;
            let _ = crate::state::store().put(&seen);
        }
    }

    fn had_before(&self, p: Permission) -> bool {
        match p {
            Permission::ScreenRecording => self.permissions_seen.screen,
            Permission::Accessibility => self.permissions_seen.accessibility,
        }
    }

    pub(super) fn had_missing_before(&self) -> bool {
        self.permissions
            .missing()
            .into_iter()
            .any(|p| self.had_before(p))
    }

    /// The user clicked 开启… for `p`: open its System Settings pane with the
    /// helper pinned to it, without invoking macOS's separate consent alert.
    pub(crate) fn grant(&mut self, p: Permission, cx: &mut Context<Self>) {
        self.perm_wait.return_focus.cancel();
        let preflight = permissions::tcc_preflight_raw(p);
        tracing::info!("{p:?}: opening System Settings (preflight={preflight:?})");
        let now_ms = assist::now_ms();
        self.perm_wait.since_ms = now_ms;
        self.perm_wait.last_list = None;
        self.perm_wait.last_list_scan_ms = 0;
        permissions::open_pane(p);
        assist::show(p);
        if self.perm_wait.permission != Some(p) {
            self.perm_wait.permission = Some(p);
            self.perm_wait.stuck.begin(now_ms);
        } else {
            self.perm_wait.stuck.reopen(self.had_before(p), now_ms);
            if let Some(reason) = self.perm_wait.stuck.reason() {
                assist::set_content(p, step_for_stuck(reason));
            }
        }
        self.push_setup(cx);
    }

    /// Detect when a waited-for permission is blocked by duplicate entries,
    /// an already-ON stale entry, or a failed drag-drop (#280).
    fn check_still_off(
        &mut self,
        now: permissions::Status,
        settings: Option<assist::Settings>,
        list_scan: ListScan,
    ) {
        let Some(p) = self.perm_wait.permission else {
            return;
        };
        if now.has(p) {
            return;
        }
        let Some(settings) = settings else { return };
        if !settings.front || !settings.running {
            self.perm_wait.last_list = None;
        } else if let ListScan::Done(scanned) = list_scan {
            self.perm_wait.last_list = scanned;
            self.perm_wait.last_list_scan_ms = assist::now_ms();
        }
        if let Some(reason) = self.perm_wait.stuck.tick(
            settings.running,
            settings.front,
            settings.has_sheet,
            assist::last_drop_ms(),
            self.perm_wait.last_list,
            assist::now_ms(),
        ) {
            tracing::info!(
                "{p:?} still off after opening System Settings ({reason:?}, list={:?}); suggesting reset",
                self.perm_wait.last_list,
            );
            if assist::is_shown() {
                assist::set_content(p, step_for_stuck(reason));
            }
        }
    }

    pub(crate) fn relaunch(&mut self, cx: &mut Context<Self>) {
        permissions::relaunch();
        self.quit(cx);
    }

    /// Move to Applications: copy the bundle there off the main thread,
    /// then open the copy at Settings and quit. With an Agent Screen there
    /// already, the banner asks first; `replace` is its answer.
    pub(crate) fn move_to_applications(&mut self, replace: bool, cx: &mut Context<Self>) {
        use crate::mac::relocate::{self, MoveError};
        if self.moving == setup::MoveStep::Copying {
            return;
        }
        // A preview never copies: the test app is a development build.
        if self.previews.location || self.location.temporary().is_none() {
            self.moving = if replace {
                setup::MoveStep::Copying
            } else {
                setup::MoveStep::AskReplace
            };
            self.push_setup(cx);
            return;
        }
        let Some(source) = relocate::bundle() else {
            return;
        };
        self.moving = setup::MoveStep::Copying;
        self.push_setup(cx);
        cx.spawn(async move |shell, cx| {
            let moved = cx
                .background_spawn(async move {
                    relocate::move_to(&source, std::path::Path::new("/Applications"), replace)
                })
                .await;
            shell
                .update(cx, |shell, cx| match moved {
                    Ok(dest) => {
                        permissions::relaunch_bundle(&dest);
                        shell.quit(cx);
                    }
                    Err(MoveError::Exists(_)) => {
                        shell.moving = setup::MoveStep::AskReplace;
                        shell.push_setup(cx);
                    }
                    Err(MoveError::Failed(error)) => {
                        tracing::warn!("move to Applications: {error}");
                        shell.moving = setup::MoveStep::Failed(error);
                        shell.push_setup(cx);
                    }
                })
                .ok();
        })
        .detach();
    }

    /// Reset Permissions… or the stuck row's button: ask first, in the
    /// Permissions section (or in place while on Wizard Step 1).
    pub(crate) fn ask_reset(&mut self, cx: &mut Context<Self>) {
        self.reset = setup::ResetStep::Confirm;
        self.confirm = None;
        let in_wizard_step_1 = self.setup.is_some_and(|handle| {
            handle
                .update(cx, |setup, _, _| setup.on_wizard_step_one())
                .unwrap_or(false)
        });
        if self.setup.is_some() && !in_wizard_step_1 {
            self.show_setup_pane(agent_screen_model::settings::Pane::Permissions, cx);
        }
        self.push_setup(cx);
    }

    /// `AgentScreen permissions reset` from Terminal: Settings in front,
    /// asking, as its own Reset Permissions… does.
    pub(crate) fn ask_reset_in_settings(&mut self, cx: &mut Context<Self>) {
        self.reset = setup::ResetStep::Confirm;
        self.confirm = None;
        self.open_setup_then(
            cx,
            Some(Box::new(|setup, cx| {
                if !setup.on_wizard_step_one() {
                    setup.show_pane(agent_screen_model::settings::Pane::Permissions, cx);
                }
            })),
        );
        self.push_setup(cx);
    }

    pub(crate) fn cancel_reset(&mut self, cx: &mut Context<Self>) {
        self.reset = setup::ResetStep::Idle;
        self.push_setup(cx);
    }

    /// Reset & Reopen: start the helper that clears this bundle's privacy
    /// entries once the app has quit and opens it at Settings, then quit,
    /// which ends every Agent Display. A preview never resets.
    pub(crate) fn reset_permissions(&mut self, cx: &mut Context<Self>) {
        if self.previews.reset || self.previews.setup || self.previews.location {
            tracing::info!("reset permissions: preview, nothing reset");
            return;
        }
        match permissions::reset_and_relaunch() {
            Ok(()) => self.quit(cx),
            Err(error) => {
                tracing::warn!("reset permissions: {error}");
                self.reset = setup::ResetStep::Failed(error);
                self.push_setup(cx);
            }
        }
    }

    pub(crate) fn cancel_move(&mut self, cx: &mut Context<Self>) {
        self.moving = setup::MoveStep::Idle;
        self.push_setup(cx);
    }

    pub(super) fn check_permissions(
        &mut self,
        now: permissions::Status,
        settings: Option<assist::Settings>,
        list_scan: ListScan,
        cx: &mut Context<Self>,
    ) {
        if let Some(settings) = settings
            && assist::is_shown()
            && !assist::tick(settings)
        {
            // System Settings quit.
            assist::hide();
        }
        if let Some(settings) = settings
            && self.perm_wait.return_focus.tick(
                settings.running,
                settings.front,
                settings.has_sheet,
                assist::now_ms(),
            )
        {
            self.activate_setup_window(cx);
        }
        let before = self.permissions;
        if self.setup.is_some() {
            // The user may answer in System Settings.
            notify::check();
        }
        self.check_still_off(now, settings, list_scan);
        if now == before {
            self.recheck_capture(cx);
            self.push_setup(cx);
            return;
        }
        self.permissions = now;
        self.record_permissions_seen(now);
        if now.accessibility {
            watch_input();
        }
        self.icon.set_needs_setup(!now.complete());
        // The Viewer covers its picture while Screen Recording is off.
        self.repaint(cx);
        if let Some(p) = self.perm_wait.permission.filter(|&p| now.has(p)) {
            // Granted: hide helper at once, then return to Settings once any
            // System Settings modal sheet ("Quit & Reopen / Later") is gone.
            self.perm_wait.clear();
            assist::hide();
            let expect_sheet =
                p == Permission::ScreenRecording && !permissions::screen_recording_at_launch();
            let has_sheet = settings.is_some_and(|s| s.has_sheet);
            if expect_sheet || has_sheet {
                self.perm_wait
                    .return_focus
                    .arm(assist::now_ms(), expect_sheet);
            } else {
                self.activate_setup_window(cx);
            }
        }
        if now.screen && !before.screen && !permissions::screen_recording_at_launch() {
            tracing::info!(
                "ScreenRecording granted mid-session (preflight={:?})",
                permissions::tcc_preflight_raw(Permission::ScreenRecording)
            );
            // macOS may apply Screen Recording only to a new process.
            cx.spawn(async move |shell, cx| {
                let works = cx
                    .background_executor()
                    .spawn(async { crate::mac::screenshot::can_capture() })
                    .await;
                shell
                    .update(cx, |shell, cx| {
                        shell.restart = !works;
                        permissions::NEEDS_REOPEN
                            .store(!works, std::sync::atomic::Ordering::Relaxed);
                        shell.push_setup(cx);
                    })
                    .ok();
            })
            .detach();
        }
        if !now.complete() && before.complete() {
            tracing::info!("permission turned off: {:?}", now.missing());
        }
        self.push_setup(cx);
    }
}
