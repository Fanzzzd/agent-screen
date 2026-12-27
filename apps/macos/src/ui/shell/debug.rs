use super::bootstrap::leave_dock;
use super::setup_clients::agents_test_home;
use super::setup_permissions::ListScan;
use super::{By, Dismissal, Shell};
use crate::dismissal;
use crate::i18n::t;
#[cfg(debug_assertions)]
use crate::mac::cg;
use crate::mac::native::{MenuAction, Native};
use crate::mac::permissions::{self, Permission};
use crate::mac::{assist, update};
use crate::model::DisplayId;
use crate::phone;
use crate::ui::cards;
use crate::ui::cards::help::HelpCard;
use crate::ui::input_bar;
use crate::ui::setup;
use crate::ui::viewer::WindowMenu;
use agent_screen_model::glow::Glow;
use agent_screen_model::request::{Answer, REPLY_CHARS};
use agent_screen_model::wallpaper::Choice;
use gpui::Context;

impl Shell {
    pub(crate) fn sidebar_debug(&self, cx: &gpui::App) -> Option<serde_json::Value> {
        self.viewer
            .as_ref()?
            .0
            .read_with(cx, |viewer, _| viewer.sidebar_debug())
            .ok()
    }

    /// Drive the UI from the control socket in debug builds, the way a
    /// click would.
    pub(crate) fn debug_show(
        &mut self,
        surface: &str,
        id: DisplayId,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        // A client row's button, as a click presses it:
        // `setup-agents-connect:<id>` or `setup-agents-disconnect:<id>`.
        // The e2e instance writes the configs under AGENTSCREEN_AGENTS_HOME.
        if (surface == "connect"
            || surface.starts_with("setup-agents-connect")
            || surface.starts_with("setup-agents-disconnect"))
            && agents_test_home().is_none()
        {
            return Err("Connect and Disconnect hooks write only under AGENTSCREEN_AGENTS_HOME: set it to a temporary home".into());
        }
        if let Some((action, id)) = surface.split_once(':')
            && action.starts_with("setup-agents-")
        {
            let client = agent_screen_mcp::install::client(id)
                .ok_or_else(|| format!("no client {id}"))?
                .id;
            match action {
                "setup-agents-connect" => self.connect_client(Some(client), cx),
                "setup-agents-disconnect" => self.disconnect_client(client, cx),
                _ => return Err(format!("unknown surface {surface}")),
            }
            return Ok(());
        }
        // Settings' wallpaper pictures, as a click picks them:
        // wallpaper-default, wallpaper-<built-in id>, wallpaper-custom.
        if let Some(choice) = surface.strip_prefix("wallpaper-").and_then(Choice::parse) {
            if choice == Choice::Custom && crate::mac::app::custom_wallpaper().is_none() {
                return Err("no picture of the user's: Choose… one first".into());
            }
            self.pick_wallpaper(choice, cx);
            return Ok(());
        }
        // The Give menu's search, typed as the user would.
        if let Some(query) = surface.strip_prefix("give-search:") {
            let (picker, _) = self.picker.clone().ok_or("no Give menu")?;
            return picker
                .update(cx, |picker, _, cx| {
                    if picker.display.is_none() {
                        return Err("the Give menu isn't open: debugShow give first".to_string());
                    }
                    picker.search(query, cx);
                    Ok(())
                })
                .map_err(|e| e.to_string())?;
        }
        if self.debug_show_input(surface, id, cx)
            || self.debug_show_setup_windows(surface, id, cx)
            || self.debug_show_setup_panes(surface, id, cx)
            || self.debug_show_setup_banners(surface, id, cx)
            || self.debug_show_cards(surface, id, cx)
            || self.debug_show_menus(surface, id, cx)?
            || self.debug_show_viewer(surface, id, cx)?
            || self.debug_show_phones(surface, id, cx)?
        {
            return Ok(());
        }
        Err(format!("unknown surface {surface}"))
    }

    fn debug_show_input(&mut self, surface: &str, id: DisplayId, cx: &mut Context<Self>) -> bool {
        match surface {
            "pretend-screen-off" | "pretend-ax-off" | "pretend-clear" => {
                use std::sync::atomic::Ordering;
                let bits = match surface {
                    "pretend-screen-off" => 1,
                    "pretend-ax-off" => 2,
                    _ => 0,
                };
                permissions::PRETEND_OFF.store(bits, Ordering::Relaxed);
                let now = permissions::status();
                self.check_permissions(now, None, ListScan::Skipped, cx);
            }
            // Held open, as a click holds it, so scripts can look at it.
            "peek" => {
                let effect = self.peek.pin();
                self.apply_peek_effect(effect, cx);
            }
            "input-queue" | "input-queue-menu" | "input-queue-drags" | "input-queue-click" => {
                self.hide_peek(cx);
                self.sync_card(cx);
            }
            // Allow for the preview drags waiting, which never run, and
            // show the second as running.
            "input-queue-running" => {
                self.hide_peek(cx);
                let approval = self.core.read(cx).input_queue.queue.approval();
                self.answer_input(approval, true, cx);
                cards::help::preview_running();
                self.core.update(cx, |_, cx| cx.notify());
                self.sync_card(cx);
            }
            // As the card's Allow.
            "input-queue-approved" | "input-queue-allow" => {
                self.hide_peek(cx);
                let approval = self.core.read(cx).input_queue.queue.approval();
                self.answer_input(approval, true, cx);
                self.sync_card(cx);
            }
            "input-bar-stop" => {
                self.glow.stop_pressed();
                input_bar::clear_preview();
                if self.core.read(cx).input_queue.queue.grant().is_some() {
                    self.revoke_input(cx);
                } else {
                    input_bar::stop_keyboard();
                    self.sync_glow(cx);
                }
            }
            "input-bar-keyboard" => {
                input_bar::preview_keyboard(Some(id));
                self.sync_glow(cx);
            }
            "input-bar-locked" => {
                input_bar::preview_locked(Some(id));
                self.sync_glow(cx);
            }
            "glow-live" => self.preview_glow(Glow::Live, cx),
            "glow-armed" => self.preview_glow(Glow::Armed, cx),
            "glow-off" => self.preview_glow(Glow::Off, cx),
            "input-queue-decline" => {
                let approval = self.core.read(cx).input_queue.queue.approval();
                self.answer_input(approval, false, cx);
                self.sync_card(cx);
            }
            "recordings" => self.open_recordings(cx),
            "recordings-close" => {
                self.dock_opens.recordings.cancel();
                if let Some(handle) = self.recordings.take() {
                    cx.defer(move |cx| {
                        handle
                            .update(cx, |_, window, _| window.remove_window())
                            .ok();
                    });
                }
                if !self.dock_windows_open() {
                    leave_dock(cx);
                }
            }
            // The Displays window, with the real displays or made-up data,
            // without activating the app. `displays-fix` opens How to Fix.
            "displays" => self.open_displays(None, false, cx),
            surface if crate::ui::displays::PREVIEWS.contains(&surface) => {
                let preview = crate::ui::displays::PREVIEWS
                    .into_iter()
                    .find(|p| *p == surface);
                self.open_displays(preview, false, cx);
            }
            "displays-close" => {
                self.dock_opens.displays.cancel();
                self.dock_opens.displays_pending = None;
                if let Some(handle) = self.displays.take() {
                    cx.defer(move |cx| {
                        handle
                            .update(cx, |_, window, _| window.remove_window())
                            .ok();
                    });
                }
                if !self.dock_windows_open() {
                    leave_dock(cx);
                }
            }
            _ => return false,
        }
        true
    }

    fn debug_show_setup_windows(
        &mut self,
        surface: &str,
        _id: DisplayId,
        cx: &mut Context<Self>,
    ) -> bool {
        match surface {
            "setup" | "settings" => self.open_setup(cx),
            "setup-close" => self.close_setup(cx),
            // The window closed as its red button closes it: only
            // `window_closed` hears of it.
            "setup-window-close" => {
                if let Some(handle) = self.setup {
                    cx.defer(move |cx| {
                        handle
                            .update(cx, |_, window, _| window.remove_window())
                            .ok();
                    });
                } else if self.dock_opens.setup.is_opening() {
                    self.dock_opens.setup.cancel();
                    self.dock_opens.setup_action = None;
                    self.forget_setup(cx);
                }
            }
            // A pane, as a click in the sidebar selects it, even while
            // permissions miss and the wizard would show.
            surface
                if surface
                    .strip_prefix("setup-pane-")
                    .is_some_and(|p| agent_screen_model::settings::Pane::parse(p).is_some()) =>
            {
                let pane = agent_screen_model::settings::Pane::parse(&surface[11..])
                    .expect("checked above");
                self.open_setup_then(
                    cx,
                    Some(Box::new(move |setup, cx| {
                        setup.panes_forced = true;
                        setup.wizard = None;
                        setup.go(pane, cx);
                    })),
                );
            }
            // The first-launch wizard at a step: 1 as with both permissions
            // missing, 2 with made-up clients, 3 with the test prompt.
            "setup-wizard-1" | "setup-wizard-2" | "setup-wizard-3" => {
                let step = surface.as_bytes()[13] - b'0';
                self.previews.setup = step == 1;
                self.previews.stuck = None;
                self.previews.agents = match step {
                    1 => None,
                    2 => Some("setup-agents-mixed"),
                    _ => Some("setup-agents-prompt"),
                };
                self.open_setup_then(
                    cx,
                    Some(Box::new(move |setup, cx| setup.show_wizard(step, cx))),
                );
            }
            // A confirmation in place, as its switch or button asks; Turn On
            // or Cancel go through the autonomy-* surfaces. Restart's comes
            // with an update as if downloaded, which never installs.
            _ => return false,
        }
        true
    }

    fn debug_show_setup_panes(
        &mut self,
        surface: &str,
        _id: DisplayId,
        cx: &mut Context<Self>,
    ) -> bool {
        match surface {
            "setup-confirm-userdisplays"
            | "setup-confirm-unrestricted"
            | "setup-confirm-yolo"
            | "setup-confirm-restart" => {
                use agent_screen_model::settings::Confirm;
                let confirm = match surface {
                    "setup-confirm-userdisplays" => Confirm::UserDisplays,
                    "setup-confirm-unrestricted" => Confirm::Unrestricted,
                    "setup-confirm-yolo" => Confirm::Yolo,
                    _ => {
                        self.previews.update = true;
                        Confirm::Restart
                    }
                };
                self.open_confirm(confirm, cx);
            }
            // Updates with an update as if downloaded: Restart to Update…
            // asks first and never installs.
            "setup-update-pending" => {
                self.previews.update = true;
                self.show_setup_pane(agent_screen_model::settings::Pane::Updates, cx);
            }
            // Overview's Needs You with made-up faults: broken clients,
            // notifications denied. Nothing is fixed.
            "setup-attention" => {
                self.previews.agents = Some("setup-agents-mixed");
                self.previews.notifications = true;
                self.show_setup_pane(agent_screen_model::settings::Pane::Overview, cx);
            }
            // A click on a row of Needs You: its pane, the row scrolled to
            // and highlighted.
            surface if surface.starts_with("setup-jump:") => {
                let row = surface["setup-jump:".len()..].to_string();
                let pane = match row.as_str() {
                    "notifications" => agent_screen_model::settings::Pane::Permissions,
                    r if r.starts_with("client-") => agent_screen_model::settings::Pane::Agents,
                    _ => agent_screen_model::settings::Pane::Displays,
                };
                self.open_setup_then(
                    cx,
                    Some(Box::new(move |setup, cx| {
                        setup.panes_forced = true;
                        setup.wizard = None;
                        setup.jump(pane, row, cx);
                    })),
                );
            }
            // Escape in Settings: closes an open question first.
            "setup-escape" => self.setup_escape(cx),
            // Settings scrolled to its end, as the user's scroll does: the
            // rows under the fold, such as the wallpapers, in a capture.
            "setup-scroll-end" => {
                if let Some(handle) = self.setup {
                    handle
                        .update(cx, |setup, _, cx| {
                            setup.scroll.scroll_to_bottom();
                            cx.notify();
                        })
                        .ok();
                }
            }
            // Tab in Settings, as the user's key moves the keyboard to the
            // next button and shows its ring.
            "setup-tab" => {
                if let Some(handle) = self.setup {
                    handle
                        .update(cx, |_, window, cx| window.focus_next(cx))
                        .ok();
                }
            }
            // The open setup window as with both permissions missing, the
            // first row explaining what to do in System Settings: the
            // tallest it gets.
            _ => return false,
        }
        true
    }

    fn debug_show_setup_banners(
        &mut self,
        surface: &str,
        _id: DisplayId,
        cx: &mut Context<Self>,
    ) -> bool {
        match surface {
            // The Move to Applications banner as from the disk image, at
            // each of its steps. Its buttons never copy in a preview.
            "setup-temp-location"
            | "setup-temp-location-replace"
            | "setup-temp-location-copying"
            | "setup-temp-location-failed" => {
                self.previews.location = true;
                self.moving = match surface {
                    "setup-temp-location-replace" => setup::MoveStep::AskReplace,
                    "setup-temp-location-copying" => setup::MoveStep::Copying,
                    "setup-temp-location-failed" => setup::MoveStep::Failed(
                        t("You can't write to Applications", "你无权写入“应用程序”").into(),
                    ),
                    _ => setup::MoveStep::Idle,
                };
                if self.setup.is_none() {
                    self.open_setup(cx);
                }
                self.push_setup(cx);
            }
            // Reset Permissions asking first, or after it failed. Reset &
            // Reopen does nothing in a preview.
            "setup-reset-confirm" | "setup-reset-failed" => {
                self.previews.reset = true;
                self.reset = if surface == "setup-reset-failed" {
                    setup::ResetStep::Failed("this copy has no bundle id; nothing was reset".into())
                } else {
                    setup::ResetStep::Confirm
                };
                self.confirm = None;
                self.show_setup_pane(agent_screen_model::settings::Pane::Permissions, cx);
            }
            // The Agents section with made-up rows: one of each state
            // (`mixed`), and the test prompt waiting or done. Its buttons
            // write nothing in a preview.
            "setup-agents-mixed" | "setup-agents-prompt" | "setup-agents-prompt-done" => {
                self.previews.agents = Some(match surface {
                    "setup-agents-mixed" => "setup-agents-mixed",
                    "setup-agents-prompt" => "setup-agents-prompt",
                    _ => "setup-agents-prompt-done",
                });
                self.show_setup_pane(agent_screen_model::settings::Pane::Agents, cx);
            }
            // Connect All Detected, as a click presses it.
            "setup-agents-connect-all" => self.connect_client(None, cx),
            "setup-waiting" | "setup-still-off" | "setup-duplicate" => {
                self.previews.setup = true;
                self.previews.stuck = match surface {
                    "setup-still-off" => Some(agent_screen_model::assist::StuckReason::StillOff),
                    "setup-duplicate" => Some(agent_screen_model::assist::StuckReason::Duplicate),
                    _ => None,
                };
                self.push_setup(cx);
            }
            _ => return false,
        }
        true
    }

    fn debug_show_cards(&mut self, surface: &str, id: DisplayId, cx: &mut Context<Self>) -> bool {
        match surface {
            // The pane and its drag/toggle helper, as Turn On… opens them.
            "assist-screen" | "grant-screen" => self.grant(Permission::ScreenRecording, cx),
            "assist-ax" | "grant-ax" => self.grant(Permission::Accessibility, cx),
            // The helper alone at the top-left corner of the main screen.
            "assist-preview"
            | "assist-preview-unlisted"
            | "assist-preview-still-off"
            | "assist-preview-duplicate" => assist::preview(
                Permission::Accessibility,
                match surface {
                    "assist-preview" | "assist-preview-unlisted" => assist::Step::Drag,
                    "assist-preview-duplicate" => assist::Step::Duplicate,
                    _ => assist::Step::StillOff,
                },
                40.0,
                60.0,
            ),
            "assist-hide" => assist::hide(),
            // The Help Card's buttons, as a click would press them.
            "card-later" => self.card_later(id, cx),
            "card-take-over" => self.open_for_help(id, cx),
            "card-open" => self.card_open(id, cx),
            "card-give" => {
                self.answer_window(id, None, None, true, cx);
            }
            "card-keep" => {
                self.answer_window(id, None, None, false, cx);
            }
            "card-continue" => {
                self.answer_control(id, true, cx);
            }
            "card-keep-control" => {
                self.answer_control(id, false, cx);
            }
            // The Help Card's Continue, Reply and Give a Window, as a click
            // presses them. Reply opens the card's field, without taking
            // the keyboard from the user's app; Give a Window opens the
            // Give menu from the card.
            "card-help-continue" => {
                if let Err(error) = self.answer_help(id, None, Answer::Continue, cx) {
                    tracing::info!("debugShow: the Help Card answer was refused: {error:?}");
                }
            }
            // `card-reply-long` opens it with a draft past the limit, which
            // shows its length.
            "card-reply" | "card-reply-long" => {
                let draft = (surface == "card-reply-long").then(|| {
                    let words = t("Use the work account. ", "用工作账号。");
                    words.repeat(REPLY_CHARS / words.chars().count() + 2)
                });
                if let Some((card, _)) = self.card.clone() {
                    card.update(cx, |card, window, cx| {
                        card.open_reply(id, draft, false, window, cx)
                    })
                    .ok();
                }
            }
            "card-reply-cancel" => {
                if let Some((card, _)) = self.card.clone() {
                    card.update(cx, HelpCard::close_reply).ok();
                }
            }
            "card-give-window" => {
                let button = crate::ui::kit::painted_button("help-give");
                self.card_give(id, button, cx);
            }
            _ => return false,
        }
        true
    }

    fn debug_show_menus(
        &mut self,
        surface: &str,
        id: DisplayId,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        match surface {
            // The Viewer's and Peek's Revoke, as a click presses it.
            "access-revoke" => self.revoke_access(id, cx),
            // The Viewer on a display, showing its Window Access line.
            "access" => self.open_viewer(id, By::User, cx),
            "connect" => self.menu(&MenuAction::ConnectAgents, cx),
            "wallpaper" => self.choose_wallpaper(cx),
            // The Bug Report Card with a report from no agent, and its
            // buttons as a click presses them. Nothing opens.
            "report-card" => self.preview_report(cx),
            "resumed-card" => self.agent_resumed(
                id,
                "The inbox shows, so the sign-in is done; I'll go on with the order.".into(),
                cx,
            ),
            "resumed-take-over" => {
                let front = self.notices.front().map_or(id, |n| n.display);
                self.resumed_take_over(front, cx);
            }
            "resumed-ok" => {
                let front = self.notices.front().map_or(id, |n| n.display);
                self.dismiss_resumed(front, cx);
            }
            // The Update card for a made-up update that never restarts
            // the app, and its buttons as a click presses them.
            "update-card" => self.preview_update("0.2.0", cx),
            "update-card-restart" => self.update_restart(cx),
            // Restart to Update in the menu, as a click picks it.
            "update-menu-restart" => self.install_update(cx),
            "add-device" => self.open_device_card(cx),
            "add-device-close" => self.dismiss_device_card(cx),
            "add-device-routes" | "add-device-mirror" | "add-device-switch"
            | "add-device-remove" => {
                let id = self.debug_phone.take().ok_or("phoneId required")?;
                if !self.device_card_wanted {
                    self.open_device_card(cx);
                }
                let (card, _) = self.device_card.as_ref().ok_or("no device card")?;
                card.update(cx, |c, _, cx| c.preview(surface, id, cx))
                    .map_err(|e| e.to_string())??;
                self.sync_device_card_size(cx);
            }
            "add-device-network" => self.toggle_network(cx),
            "add-device-add" => {
                let id = self.debug_phone.take().ok_or("phoneId required")?;
                let old = self.core.read(cx).catalog.active_for(&id).cloned();
                self.change_phone(&id, old.as_deref(), cx);
            }
            "add-device-drop" => {
                let id = self.debug_phone.take().ok_or("phoneId required")?;
                self.remove_phone(&id, cx);
            }
            // The crash card, with a sample crash, or its buttons as a click
            // presses them for the crash it shows. Report… puts the crash on
            // the Bug Report Card; nothing opens.
            "crash-card" => self.preview_crash_card(cx),
            "crash-card-report" | "crash-card-dismiss" => {
                if self.crash.is_none() {
                    return Err("no crash waits".into());
                }
                if surface == "crash-card-report" {
                    self.report_crash(cx);
                } else {
                    self.dismiss_crash(cx);
                }
            }
            "report-card-open" | "report-card-later" => {
                let id = self
                    .reports
                    .pending()
                    .map(|p| p.id)
                    .ok_or("no report waits")?;
                if surface == "report-card-open" {
                    self.allow_report(id, cx);
                } else {
                    self.decline_report(id, cx);
                }
            }
            "report-card-more" => self.toggle_report_details(cx),
            "report-card-off" => self.set_reports_automatic(false, cx),
            "report-card-on" => self.set_reports_automatic(true, cx),
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn debug_show_viewer(
        &mut self,
        surface: &str,
        id: DisplayId,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        match surface {
            "click" => self.native(
                Native::IconClicked {
                    right: false,
                    mouse: false,
                },
                cx,
            ),
            // The pointer entering (1) or leaving (0) the icon or Peek, as
            // AppKit and GPUI report it.
            "icon-hover" => self.native(Native::IconHover(id != 0), cx),
            "card-hover" => self.card_hover(id != 0, cx),
            "menu" => self.status_menu(cx),
            "display-menu" => self.display_menu(id, None, cx),
            "hide" => self.hide_peek(cx),
            "collapse" => self.close_viewer(By::User, cx),
            // The Control Request card Agent Screen opens when the user
            // leaves the Viewer during a Takeover (ADR 0027), the real way:
            // open, touch, collapse.
            "collapse-card" => {
                self.open_viewer(id, By::User, cx);
                self.core.update(cx, |core, cx| core.user_touched(id, cx));
                self.close_viewer(By::User, cx);
            }
            "create" => self.create_display(cx),
            // The paused state as a display landing on the user's screen
            // leaves it, in this instance only, with the menu that says so.
            #[cfg(debug_assertions)]
            "displays-paused" => {
                crate::mac::display::debug_pause_new_displays();
                self.status_menu(cx);
            }
            "allow-displays" => self.menu(&MenuAction::AllowNewDisplays, cx),
            "dismiss" => self.dismiss(Dismissal::Display(id), cx),
            // The Dismiss sheet's confirm, with the plan as it stands.
            "dismiss-confirm" => {
                let items = self
                    .core
                    .read(cx)
                    .displays
                    .get(id)
                    .map(dismissal::plan)
                    .ok_or("no such display")?;
                self.dismiss_now(id, items, cx);
            }
            "primary" => self.primary(id, cx),
            "give" => self.window_menu(id, WindowMenu::Give, None, cx),
            "give-close" => self.close_picker(true, cx),
            "take-back" => self.window_menu(id, WindowMenu::TakeBack, None, cx),
            "help" => self.open_for_help(id, cx),
            "answer" => {
                let Some((viewer, _)) = self.viewer.clone() else {
                    return Err("no Viewer".into());
                };
                viewer
                    .update(cx, |viewer, _, cx| viewer.answer(id != 0, cx))
                    .ok();
            }
            "focus" => self.take_keyboard(),
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn debug_show_phones(
        &mut self,
        surface: &str,
        id: DisplayId,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        match surface {
            "viewer" => self.open_viewer(id, By::User, cx),
            "phone-peek" => {
                let effect = self.peek.pin();
                self.apply_peek_effect(effect, cx);
                self.refresh_phones(cx);
            }
            surface if surface == "phone-viewer" || surface.starts_with("phone-setup-") => {
                // `phone-setup-<code>` shows that Setup screen in place of
                // the picture, even on a connected phone.
                let setup_preview = match surface.strip_prefix("phone-setup-") {
                    Some(code) => Some(
                        phone::setup::preview_plan(code)
                            .ok_or_else(|| format!("no phone setup screen {code}"))?,
                    ),
                    None => None,
                };
                let phone_id = match self.debug_phone.take() {
                    Some(id) if self.core.read(cx).phones.get(&id).is_some() => id,
                    Some(id) => return Err(format!("no connected phone {id}")),
                    None => self
                        .core
                        .read(cx)
                        .phones
                        .shown()
                        .first()
                        .map(|p| p.info.id.clone())
                        .ok_or("no connected phone")?,
                };
                self.open_phone_viewer(phone_id, None, cx);
                if let Some((viewer, _)) = self.viewer.clone() {
                    viewer
                        .update(cx, |v, _, cx| {
                            v.set_phone_setup_preview(setup_preview, cx);
                        })
                        .ok();
                }
            }
            "phone-request" | "phone-card" => {
                self.hide_peek(cx);
                self.sync_card(cx);
            }
            // The buttons of a phone's Help and Control Request cards, for
            // `phoneId`, as the user's click runs them.
            "phone-help-take-over"
            | "phone-help-continue"
            | "phone-help-later"
            | "phone-control-continue"
            | "phone-control-keep" => {
                let phone_id = self
                    .debug_phone
                    .take()
                    .filter(|id| self.core.read(cx).phones.get(id).is_some())
                    .ok_or("phoneId names no connected phone")?;
                match surface {
                    "phone-help-take-over" => self.phone_open_for_help(&phone_id, cx),
                    "phone-help-continue" => self.phone_continue(&phone_id, cx),
                    "phone-help-later" => self.phone_help_later(&phone_id, cx),
                    "phone-control-continue" => self.phone_hand_back(&phone_id, cx),
                    _ => self.phone_keep_control(&phone_id, cx),
                }
            }
            // The input method's marked text over the display image, as
            // while the user composes; `debugViewerInput` mark and commit
            // drive the real input method calls.
            "marked" => {
                self.open_viewer(id, By::User, cx);
                if let Some((viewer, _)) = self.viewer.clone() {
                    viewer
                        .update(cx, |viewer, _, cx| viewer.show_marked("nǐ hǎo", cx))
                        .ok();
                }
            }
            "stage" => {
                if id != 0 {
                    self.check_stage(id, cx)?;
                }
                #[cfg(debug_assertions)]
                if let Some(old) = self.stage {
                    cg::clear_user_stage(old);
                }
                self.stage = (id != 0).then_some(id);
                let uses = self.display_uses(cx);
                update::set_agents_lose(agent_screen_model::update::agents_lose(&uses));
            }
            "select" => self.select(id, cx),
            "quit" => self.dismiss(Dismissal::App, cx),
            "reopen" => self.relaunch(cx),
            surface => return Ok(self.debug_update_surface(surface, cx)),
        }
        Ok(true)
    }
}
