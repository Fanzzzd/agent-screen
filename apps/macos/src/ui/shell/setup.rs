use super::bootstrap::leave_dock;
use super::{Shell, shown_client};
use crate::core::Core;
use crate::i18n::t;
use crate::mac::permissions::{self, Permission};
use crate::mac::{assist, notify, update};
use crate::ui::setup::{self, Setup};
use gpui::{
    App, AppContext, Context, TitlebarOptions, WindowBounds, WindowKind, WindowOptions, point, px,
    size,
};

impl Shell {
    /// Permissions on and no restart pending, as Settings shows them: its
    /// panes rather than the setup.
    pub(super) fn setup_ready(&self) -> bool {
        !self.previews.setup && self.permissions.complete() && !self.restart
    }

    /// Open Settings at `pane`.
    pub(crate) fn show_setup_pane(
        &mut self,
        pane: agent_screen_model::settings::Pane,
        cx: &mut Context<Self>,
    ) {
        self.open_setup_then(
            cx,
            Some(Box::new(move |setup, cx| setup.show_pane(pane, cx))),
        );
    }

    /// Escape in Settings: an open question closes first, then the window.
    pub(crate) fn setup_escape(&mut self, cx: &mut Context<Self>) {
        use agent_screen_model::settings::{Escape, escape};
        let open = self.confirm.is_some()
            || self.reset != setup::ResetStep::Idle
            || self.moving == setup::MoveStep::AskReplace;
        match escape(open) {
            Escape::CloseConfirm => {
                self.confirm = None;
                if self.reset != setup::ResetStep::Idle {
                    self.reset = setup::ResetStep::Idle;
                }
                if self.moving == setup::MoveStep::AskReplace {
                    self.moving = setup::MoveStep::Idle;
                }
                self.push_setup(cx);
            }
            Escape::CloseWindow => self.close_setup(cx),
        }
    }

    /// Settings' Restart to Update…: installs at once, or while agents use
    /// displays asks first in place; `anyway` is that question's Restart
    /// Anyway. A preview never installs.
    pub(crate) fn settings_restart(&mut self, anyway: bool, cx: &mut Context<Self>) {
        use agent_screen_model::settings::Confirm;
        let agents = agent_screen_model::update::agents_using(&self.display_uses(cx));
        if !anyway && (agents > 0 || self.previews.update) {
            self.open_confirm(Confirm::Restart, cx);
            return;
        }
        self.confirm = None;
        if self.previews.update {
            tracing::info!("update: preview, nothing installed");
            self.push_setup(cx);
            return;
        }
        tracing::info!("update: the user chose Restart to Update in Settings");
        update::install();
    }

    /// Settings came to the front: fixes made in System Settings, Finder
    /// or a config file show without a click.
    pub(crate) fn settings_became_key(&mut self, cx: &mut Context<Self>) {
        notify::check();
        self.core.update(cx, Core::read_uc);
        Self::probe_agents(cx);
        Self::check_aerospace(cx);
    }

    /// Whether a window that puts Agent Screen in the Dock is open:
    /// Settings, Recordings or Displays.
    pub(super) fn dock_windows_open(&self) -> bool {
        self.setup.is_some()
            || self.recordings.is_some()
            || self.displays.is_some()
            || self.dock_opens.any()
    }

    pub(crate) fn open_setup(&mut self, cx: &mut Context<Self>) {
        self.open_setup_then(cx, None);
    }

    pub(super) fn open_setup_then(
        &mut self,
        cx: &mut Context<Self>,
        after: Option<super::SetupAction>,
    ) {
        if let Some(handle) = self.setup
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            if let Some(after) = after {
                self.push_setup(cx);
                handle.update(cx, |setup, _, cx| after(setup, cx)).ok();
            }
            cx.activate(true);
            return;
        }
        if let Some(after) = after {
            self.dock_opens.setup_action = Some(after);
        }
        if self.dock_opens.setup.is_opening() {
            return;
        }
        // In the Dock and the app switcher while the window is open, so it
        // can be found behind other windows.
        cx.set_activation_policy(gpui::ActivationPolicy::Regular);
        let weak = cx.entity().downgrade();
        let status = self.permissions;
        let (display_id, bounds) = self.window_home(
            size(px(setup::WIDTH), px(setup::HEIGHT)),
            size(px(0.), px(0.)),
            cx,
        );
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            display_id,
            titlebar: Some(TitlebarOptions {
                title: Some(t("Agent Screen Settings", "Agent Screen 设置").into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(14.), px(14.))),
            }),
            focus: false,
            show: false,
            kind: WindowKind::Normal,
            is_resizable: false,
            is_minimizable: false,
            ..Default::default()
        };
        let (generation, tx) = self.dock_opens.setup.begin();
        let open = cx.open_window(options, move |window, cx| {
            cx.new(|cx| Setup::new(weak, status, window, cx))
        });
        cx.spawn(async move |this, cx| {
            let opened = open.await;
            this.update(cx, |shell, cx| {
                if !shell.dock_opens.setup.finish(generation) {
                    if let Ok(handle) = opened {
                        cx.defer(move |cx| {
                            handle
                                .update(cx, |_, window, _| window.remove_window())
                                .ok();
                        });
                    }
                    return;
                }
                match opened {
                    Ok(handle) => {
                        shell.setup = Some(handle);
                        shell.push_setup(cx);
                        Self::probe_agents(cx);
                        Self::check_aerospace(cx);
                        let action = shell.dock_opens.setup_action.take();
                        handle
                            .update(cx, |setup, window, cx| {
                                if let Some(action) = action {
                                    action(setup, cx);
                                }
                                super::show_dock_window(window, true);
                            })
                            .ok();
                        cx.activate(true);
                    }
                    Err(error) => {
                        shell.dock_opens.setup_action = None;
                        if !shell.dock_windows_open() {
                            leave_dock(cx);
                        }
                        tracing::info!("setup window: {error}");
                    }
                }
            })
            .ok();
            tx.send(()).ok();
        })
        .detach();
    }

    /// An agent's call failed for want of `state`'s permissions or a
    /// reopen: show the setup window, once per state, so closing it sticks.
    pub(crate) fn setup_for_agent(
        &mut self,
        state: (Vec<Permission>, bool),
        cx: &mut Context<Self>,
    ) {
        if self.setup_shown_for.as_ref() == Some(&state) {
            return;
        }
        self.setup_shown_for = Some(state);
        let open = self
            .setup
            .is_some_and(|h| h.update(cx, |_, _, _| ()).is_ok());
        if !open {
            self.open_setup(cx);
        }
    }

    pub(crate) fn close_setup(&mut self, cx: &mut Context<Self>) {
        self.dock_opens.setup.cancel();
        self.dock_opens.setup_action = None;
        if let Some(handle) = self.setup.take() {
            // After this update: closing it tells `window_closed`, which
            // needs the shell.
            cx.defer(move |cx| {
                handle
                    .update(cx, |_, window, _| window.remove_window())
                    .ok();
            });
        }
        self.forget_setup(cx);
    }

    /// What an open Settings window kept, cleared however it closed:
    /// previews, an open confirmation or reset, a copied snippet.
    pub(super) fn forget_setup(&mut self, cx: &mut Context<Self>) {
        self.perm_wait.clear();
        self.previews.setup = false;
        if self.previews.location {
            self.previews.location = false;
            self.moving = setup::MoveStep::Idle;
        }
        self.previews.reset = false;
        self.reset = setup::ResetStep::Idle;
        self.previews.agents = None;
        self.previews.update = false;
        self.previews.notifications = false;
        self.confirm = None;
        self.snippet_copied = None;
        assist::hide();
        if !self.dock_windows_open() {
            leave_dock(cx);
        }
    }

    /// The Agent Displays Settings' Overview lists, in Peek's order and
    /// words.
    fn settings_displays(&self, cx: &App) -> Vec<setup::LiveDisplay> {
        self.settings_displays_of(self.core.read(cx))
    }

    pub(super) fn settings_displays_of(&self, core: &Core) -> Vec<setup::LiveDisplay> {
        use crate::ui::status::{Kind, Status};
        // Status picks colors from a palette; Settings picks its own by
        // the window's appearance, so only which color matters here.
        let palette = crate::ui::theme::palette(true);
        crate::ui::peek::ordered(core)
            .into_iter()
            .filter(|id| core.displays.transit.display != Some(*id))
            .filter_map(|id| {
                let display = core.displays.get(id)?;
                let count = self.window_counts.get(&id).copied().unwrap_or(0);
                let status = Status::of(display, count, &palette);
                let tone = match status.kind {
                    Kind::Agent if status.color == palette.orange => setup::StatusTone::Orange,
                    Kind::Agent => setup::StatusTone::Green,
                    Kind::Help | Kind::Review => setup::StatusTone::Orange,
                    Kind::Takeover => setup::StatusTone::Accent,
                    Kind::Manual | Kind::Disconnected => setup::StatusTone::Secondary,
                };
                Some(setup::LiveDisplay {
                    label: crate::ui::peek::label(core, id),
                    status: status.short,
                    tone,
                })
            })
            .collect()
    }

    fn setup_agents(&mut self, ready: bool) -> setup::Agents {
        let rows = match self.previews.agents {
            Some(surface) => Some(setup::preview_rows(surface)),
            None => self.agent_rows(),
        };
        let configured = rows
            .iter()
            .flatten()
            .any(|r| matches!(r.pill, setup::Pill::Live | setup::Pill::Configured));
        let prompt = match self.previews.agents {
            Some("setup-agents-prompt") => setup::Prompt::Waiting {
                copied: self.prompt_copied,
            },
            Some("setup-agents-prompt-done") => setup::Prompt::Done("Claude Code".into()),
            Some(_) => setup::Prompt::Hidden,
            None => self.test_prompt(ready, configured),
        };
        setup::Agents {
            rows,
            busy: self.agents_busy,
            copied: self.snippet_copied,
            prompt,
            prompt_copied: self.prompt_copied,
        }
    }

    fn setup_update_state(&mut self, cx: &Context<Self>) -> setup::UpdateState {
        let update_state = setup::UpdateState {
            available: update::available() || self.previews.update,
            pending: if self.previews.update {
                Some("0.2.0".into())
            } else {
                update::pending()
            },
            agents_using: agent_screen_model::update::agents_using(&self.display_uses(cx)),
        };
        if update_state.pending.is_none()
            && self.confirm == Some(agent_screen_model::settings::Confirm::Restart)
        {
            self.confirm = None;
        }
        update_state
    }

    pub(super) fn push_setup(&mut self, cx: &mut Context<Self>) {
        let (status, waiting, restart) = if self.previews.setup {
            let none = permissions::Status {
                screen: false,
                accessibility: false,
            };
            (none, Some(Permission::ALL[0]), false)
        } else {
            (self.permissions, self.perm_wait.permission, self.restart)
        };
        let stuck_reason = if self.previews.setup {
            self.previews.stuck
        } else {
            self.perm_wait.stuck.reason()
        };
        let had_missing_before = !self.previews.setup && self.had_missing_before();
        let agent = self.agents_ready();
        let earlier = self
            .tools_last
            .as_ref()
            .map(|(client, at)| (shown_client(client), crate::i18n::day(*at)));
        let Some(handle) = self.setup else { return };
        let ready = status.complete() && !restart;
        let agents = self.setup_agents(ready);
        let registered = self.registered.clone();
        let notifications = if self.previews.notifications {
            notify::Auth::Denied
        } else {
            self.notifications
        };
        let colorsync = (
            self.colorsync,
            self.colorsync_busy,
            self.colorsync_error.clone(),
        );
        let aerospace = self.aerospace;
        let pinned: Vec<String> = self.conflicts.iter().map(|(w, _)| w.clone()).collect();
        let wallpaper = (
            crate::mac::app::custom_wallpaper(),
            crate::mac::app::wallpaper_choice(),
        );
        let park = self.park_state(cx);
        let update_channel = update::channel();
        let reports_on = self.reports.automatic;
        let transit_on = self.core.read(cx).displays.transit.enabled;
        let temporary = if self.previews.location {
            Some(agent_screen_model::location::Temporary::DiskImage)
        } else {
            self.location.temporary()
        };
        let moving = self.moving.clone();
        let reset = self.reset.clone();
        let autonomy = {
            let a = &self.core.read(cx).autonomy;
            (a.mode(), a.setting.user_displays, a.setting.unrestricted)
        };
        let update_state = self.setup_update_state(cx);
        let confirm = self.confirm;
        self.settings_displays = self.settings_displays(cx);
        let displays = self.settings_displays.clone();
        let glow_caption = self.glow.caption_shown();
        if handle
            .update(cx, |setup, _, cx| {
                (setup.autonomy, setup.user_displays, setup.unrestricted) = autonomy;
                setup.confirm = confirm;
                setup.update = update_state;
                setup.displays = displays;
                setup.glow_caption = glow_caption;
                setup.aerospace = aerospace;
                setup.pinned = pinned;
                (setup.wallpaper, setup.wallpaper_choice) = wallpaper;
                (setup.park, setup.uc_recommended) = park;
                setup.update_channel = update_channel;
                setup.reports_on = reports_on;
                setup.transit_on = transit_on;
                setup.app_notes = crate::app_notes::all();
                setup.temporary = temporary;
                setup.moving = moving;
                setup.reset = reset;
                setup.had_missing_before = had_missing_before;
                setup.status = status;
                setup.notifications = notifications;
                (setup.colorsync, setup.colorsync_busy, setup.colorsync_error) = colorsync;
                setup.waiting = waiting;
                setup.stuck_reason = stuck_reason;
                setup.restart = restart;
                setup.agent = agent;
                setup.earlier = earlier;
                setup.agents = agents;
                setup.registered = registered;
                setup.settle();
                cx.notify();
            })
            .is_err()
        {
            // The user closed it with its close button.
            self.setup = None;
            self.perm_wait.clear();
            assist::hide();
        }
    }

    pub(super) fn activate_setup_window(&self, cx: &mut Context<Self>) {
        if let Some(handle) = self.setup {
            handle
                .update(cx, |_, window, _| window.activate_window())
                .ok();
            cx.activate(true);
        }
    }
}
