use super::Shell;
use crate::i18n::t;
use crate::mac::native;
use crate::mac::update;
use crate::model::DisplayId;
use crate::ui::displays::Displays;
use crate::ui::input_bar;
use crate::ui::recordings::Recordings;
use crate::ui::setup;
use crate::ui::stream::PASSES_FOR_NEW;
use agent_screen_model::glow::place::Cover;
use agent_screen_model::glow::{self, Glow};
use gpui::{
    App, AppContext, Context, Task, TitlebarOptions, WindowBounds, WindowKind, WindowOptions,
    point, px, size,
};
use std::time::Duration;

fn local_desktop_preview() -> bool {
    cfg!(debug_assertions)
        && agent_screen_mcp::endpoint::instance().as_deref() == Some("e2e")
        && std::env::var("AGENTSCREEN_LOCAL_DESKTOP_PREVIEW").as_deref() == Ok("1")
}

impl Shell {
    /// Show the Red Glow as the Input Queue, a Keyboard Borrow, a front
    /// hold and a preview call for (`agent_screen_model::glow`). Returns
    /// whether every user screen shows it, as a Keyboard Borrow or a front
    /// hold may run only then.
    pub(crate) fn sync_glow(&mut self, cx: &mut Context<Self>) -> bool {
        self.sync_glow_result(cx).cover == Cover::Users
    }

    pub(super) fn sync_glow_result(&mut self, cx: &mut Context<Self>) -> native::GlowShown {
        use agent_screen_model::input_queue::Status;
        let core = self.core.read(cx);
        let input = &core.input_queue;
        let facts = glow::Facts {
            grant_open: input.queue.grant().is_some(),
            loan: self.loan_running
                || input
                    .queue
                    .active()
                    .is_some_and(|r| matches!(r.status, Status::Running | Status::Stopping(_))),
            restoring: self.restoring,
            // From the workers: one can still type after its display ended.
            keyboard_borrow: crate::mac::ime::borrowing(),
            front_hold: input.hold().is_some(),
            input_locked: crate::mac::armed_hold::locked(),
            preview: self.glow.previewing(),
        };
        let shown = self.glow.show(facts);
        // Without the glow the user's input is theirs, whatever still runs
        // or returns.
        if !shown.covered()
            && let Some(id) = self.loan_lock_id.take()
        {
            crate::mac::real_input::hand_back(id);
        }
        if self.loan_running && self.core.read(cx).input_queue.queue.grant().is_some() {
            let mode_grant = self.core.read(cx).input_queue.queue.mode_grant();
            let is_auto =
                self.mode_opened && mode_grant == Some(agent_screen_model::autonomy::Mode::Auto);
            if !shown.covered() || (is_auto && shown.fresh) {
                tracing::warn!(
                    "red glow: sync during a loan was not ready (cover={:?}, fresh={}); revoking grant",
                    shown.cover,
                    shown.fresh
                );
                if !shown.covered() && mode_grant.is_some() {
                    self.glow_blocked(shown.cover, cx);
                }
                self.end_uncovered(cx);
            }
        }
        if shown.fresh {
            // Streams already running leave the new windows out too.
            self.streams.update(cx, |streams, cx| {
                streams.refresh_filters(PASSES_FOR_NEW, cx);
            });
        }
        if facts.keyboard_borrow || facts.input_locked || input_bar::previewing() {
            self.sync_bar(true, cx);
        } else if !facts.grant_open {
            self.sync_bar(false, cx);
        }
        shown
    }

    /// The displays change or changed: what runs, waits or returns under
    /// the glow goes on only if it still covers them.
    pub(super) fn recheck_glow(&mut self, cx: &mut Context<Self>) {
        let shown = self.sync_glow_result(cx);
        if !self.loan_running && self.end_if_uncovered(shown, cx) {
            self.drive_queue(cx);
        }
    }

    /// End a grant that waits between loans once the Red Glow no longer
    /// covers what it started under. One the mode opened doesn't stay open
    /// behind an armed hold with no glow: ending it lets the hold go and
    /// puts the front back, and the next try waits. One the user allowed
    /// waits for the glow, unless the lid closed or opened. Whether it ended.
    pub(super) fn end_if_uncovered(
        &mut self,
        shown: native::GlowShown,
        cx: &mut Context<Self>,
    ) -> bool {
        let queue = &self.core.read(cx).input_queue.queue;
        let by_mode = queue.mode_grant().is_some();
        let moved = shown.cover == Cover::Moved && queue.grant().is_some();
        if shown.covered() || !(by_mode || moved) {
            return false;
        }
        tracing::warn!(
            "input queue: the Red Glow is {:?}; the grant ends",
            shown.cover
        );
        if by_mode {
            self.glow_blocked(shown.cover, cx);
        }
        self.end_uncovered(cx);
        true
    }

    /// The mode's grant ends for want of the glow.
    fn glow_blocked(&mut self, cover: Cover, cx: &mut Context<Self>) {
        self.mode_blocked(cover.blocker(native::user_screen_can_glow()), cx);
    }

    /// End the open grant, as the Red Glow no longer covers what it started
    /// under. The user took nothing over, so the pointer and front go back,
    /// unless they touch them before the cleanup.
    fn end_uncovered(&self, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| {
            core.input_queue.stop();
            cx.notify();
        });
    }

    /// Preview the Red Glow in `glow`, or end the preview with Off. It ends
    /// by itself after `glow::PREVIEW_MS`.
    pub(super) fn preview_glow(&mut self, glow: Glow, cx: &mut Context<Self>) {
        self.preview_glow_for(glow, glow::PREVIEW_MS, cx);
    }

    /// As `preview_glow`, for `ms`.
    fn preview_glow_for(&mut self, glow: Glow, ms: u64, cx: &mut Context<Self>) {
        let number = self.glow.start_preview(glow);
        self.sync_glow(cx);
        if glow == Glow::Off {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(ms))
                .await;
            this.update(cx, |shell, cx| {
                if shell.glow.end_preview(number) {
                    shell.sync_glow(cx);
                    shell.push_setup(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// The user picked `mode` in Settings, the menu or a preview: Ask and
    /// Auto apply at once; YOLO opens Settings at the Autonomy row with its
    /// confirmation, the one place it is turned on (ADR 0025).
    pub(crate) fn choose_autonomy(
        &mut self,
        mode: agent_screen_model::autonomy::Mode,
        source: crate::autonomy::Source,
        cx: &mut Context<Self>,
    ) {
        use agent_screen_model::autonomy::Mode;
        use agent_screen_model::settings::Confirm;
        if mode == Mode::Yolo && crate::autonomy::mode() != Mode::Yolo {
            self.open_confirm(Confirm::Yolo, cx);
            return;
        }
        if self.confirm == Some(Confirm::Yolo) {
            self.confirm = None;
        }
        self.core
            .update(cx, |core, cx| core.choose_autonomy(mode, source, cx));
        self.push_setup(cx);
        self.drive_queue(cx);
    }

    /// Allow or disallow agents attaching to physical User Displays (ADR
    /// 0032): off applies at once; on opens Settings at the Autonomy pane
    /// with its confirmation, as No restrictions' does.
    pub(crate) fn choose_user_displays(
        &mut self,
        on: bool,
        source: crate::autonomy::Source,
        cx: &mut Context<Self>,
    ) {
        use agent_screen_model::settings::Confirm;
        if on && !crate::autonomy::user_displays() {
            self.open_confirm(Confirm::UserDisplays, cx);
            return;
        }
        if self.confirm == Some(Confirm::UserDisplays) {
            self.confirm = None;
        }
        self.core
            .update(cx, |core, cx| core.set_user_displays(on, source, cx));
        self.push_setup(cx);
        self.drive_queue(cx);
    }

    /// No restrictions (ADR 0032): off applies at once; on opens Settings
    /// at the Autonomy section with its confirmation, the one place it is
    /// turned on, as YOLO's.
    pub(crate) fn choose_unrestricted(
        &mut self,
        on: bool,
        source: crate::autonomy::Source,
        cx: &mut Context<Self>,
    ) {
        use agent_screen_model::settings::Confirm;
        if on && !crate::autonomy::unrestricted() {
            self.open_confirm(Confirm::Unrestricted, cx);
            return;
        }
        if self.confirm == Some(Confirm::Unrestricted) {
            self.confirm = None;
        }
        self.core
            .update(cx, |core, cx| core.set_unrestricted(on, source, cx));
        self.push_setup(cx);
        self.drive_queue(cx);
    }

    /// Turn On, in No restrictions' confirmation.
    pub(crate) fn confirm_unrestricted(
        &mut self,
        source: crate::autonomy::Source,
        cx: &mut Context<Self>,
    ) {
        if self.confirm != Some(agent_screen_model::settings::Confirm::Unrestricted) {
            return;
        }
        self.confirm = None;
        self.core
            .update(cx, |core, cx| core.set_unrestricted(true, source, cx));
        self.push_setup(cx);
        self.drive_queue(cx);
    }

    /// Whether Settings shows No restrictions' confirmation, for
    /// `debugShow`.
    pub(crate) fn unrestricted_confirming(&self) -> bool {
        self.confirm == Some(agent_screen_model::settings::Confirm::Unrestricted)
    }

    /// Turn On, in Allow agents on your screens' confirmation.
    pub(crate) fn confirm_user_displays(
        &mut self,
        source: crate::autonomy::Source,
        cx: &mut Context<Self>,
    ) {
        if self.confirm != Some(agent_screen_model::settings::Confirm::UserDisplays) {
            return;
        }
        self.confirm = None;
        self.core
            .update(cx, |core, cx| core.set_user_displays(true, source, cx));
        self.push_setup(cx);
        self.drive_queue(cx);
    }

    /// Whether Settings shows Allow agents on your screens' confirmation,
    /// for `debugShow`.
    pub(crate) fn user_displays_confirming(&self) -> bool {
        self.confirm == Some(agent_screen_model::settings::Confirm::UserDisplays)
    }

    /// Show `confirm` in Settings, at its pane, closing any other: Settings
    /// shows one question at a time. While permissions miss, the setup
    /// shows instead and nothing asks behind it.
    pub(crate) fn open_confirm(
        &mut self,
        confirm: agent_screen_model::settings::Confirm,
        cx: &mut Context<Self>,
    ) {
        if !self.setup_ready() {
            self.open_setup(cx);
            self.push_setup(cx);
            return;
        }
        self.confirm = Some(confirm);
        self.reset = setup::ResetStep::Idle;
        self.show_setup_pane(confirm.pane(), cx);
    }

    /// Cancel on any confirmation, or leaving its pane.
    pub(crate) fn close_confirm(&mut self, cx: &mut Context<Self>) {
        self.confirm = None;
        self.push_setup(cx);
    }

    /// Auto, Left or Right, as Settings' and the Displays window's
    /// selector sets it.
    pub(crate) fn choose_park(
        &mut self,
        choice: agent_screen_model::arrangement::ParkChoice,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = self
            .core
            .update(cx, |core, cx| core.choose_park(choice, cx));
        self.push_setup(cx);
        changed
    }

    /// The side setting and Universal Control's side, for the Displays
    /// window.
    pub(crate) fn park_state(
        &self,
        cx: &App,
    ) -> (
        agent_screen_model::arrangement::ParkSetting,
        Option<agent_screen_model::arrangement::Side>,
    ) {
        let core = self.core.read(cx);
        (core.park_setting(), core.uc_recommended)
    }

    /// A fresh read the Displays window made: Auto follows it at once.
    pub(crate) fn uc_read(
        &mut self,
        recommended: Option<agent_screen_model::arrangement::Side>,
        cx: &mut Context<Self>,
    ) {
        self.core
            .update(cx, |core, cx| core.follow_uc(recommended, cx));
    }

    /// Move the user's displays to `origins` in one display change, Agent
    /// Displays parked off the new arrangement in the same change.
    pub(crate) fn arrange(
        &mut self,
        tiles: Vec<agent_screen_model::display_drag::Tile>,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), crate::mac::display::ArrangeError>> {
        self.core.update(cx, |core, cx| core.arrange(tiles, cx))
    }

    /// The update channel, as Settings' segment sets it (ADR 0012).
    pub(crate) fn choose_update_channel(
        &mut self,
        channel: agent_screen_model::update::Channel,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = update::set_channel(channel);
        self.push_setup(cx);
        changed
    }

    /// Turn On YOLO, in the confirmation: the glow previews once for 2 s.
    pub(crate) fn confirm_yolo(&mut self, source: crate::autonomy::Source, cx: &mut Context<Self>) {
        if self.confirm != Some(agent_screen_model::settings::Confirm::Yolo) {
            return;
        }
        self.confirm = None;
        let changed = self.core.update(cx, |core, cx| {
            core.choose_autonomy(agent_screen_model::autonomy::Mode::Yolo, source, cx)
        });
        if changed {
            self.preview_glow_for(Glow::Live, 2_000, cx);
        }
        self.push_setup(cx);
        self.drive_queue(cx);
    }

    /// The screen locked, the Mac is going to sleep, or the session was
    /// switched out: a Keyboard Borrow stops, a front hold ends and any
    /// grant ends, the user's own included. The Autonomy Mode stays as the
    /// user chose it.
    pub(crate) fn session_paused(&mut self, why: &'static str, cx: &mut Context<Self>) {
        crate::mac::ime::stop_typing_revoked();
        let held = self.core.update(cx, |core, _| {
            let held = core.input_queue.hold().is_some();
            if held {
                core.input_queue.end_hold();
            }
            held
        });
        if self.core.read(cx).input_queue.queue.grant().is_some() {
            tracing::info!("input queue: {why}; the grant ends");
            self.revoke_input(cx);
        } else {
            tracing::info!("session: {why}");
            if held {
                self.drive_queue(cx);
            }
        }
    }

    /// Settings' "Show the Red Glow": Live for 3 s, with its caption.
    pub(crate) fn show_red_glow(&mut self, cx: &mut Context<Self>) {
        self.glow.caption_preview();
        self.preview_glow_for(Glow::Live, 3_000, cx);
        self.push_setup(cx);
    }

    /// What `debugGlow` reports of the shell: the state, the preview, how
    /// long the last Stop took to turn the glow off, and how long the last
    /// cleanup restored the pointer and front.
    pub(crate) fn glow_debug(&self) -> (Glow, Option<Glow>, Option<Duration>, Option<Duration>) {
        self.glow.report()
    }

    /// Stop, in Auto or YOLO, from the chord, the Input Bar or the menu: the
    /// grant and its loan end, a front hold ends, a Keyboard Borrow stops,
    /// the pointer and front come back unless the chord stopped it, and the
    /// mode is Ask (ADR 0025).
    pub(crate) fn stop_autonomy(
        &mut self,
        source: crate::autonomy::Source,
        cx: &mut Context<Self>,
    ) {
        let _ = crate::mac::viewer_input::portal::force_exit("stop_autonomy");
        crate::mac::ime::stop_typing();
        self.release_loan_lock();
        let switched = self.core.update(cx, |core, cx| {
            if core.input_queue.hold().is_some() {
                core.input_queue.end_hold();
            }
            core.stop_autonomy(source, cx)
        });
        if self.core.read(cx).input_queue.queue.grant().is_some() {
            self.core.update(cx, |core, cx| {
                core.input_queue.stop();
                cx.notify();
            });
            self.drive_queue(cx);
        }
        // The Input Bar says "Switched to Ask" for 3 s, only when the mode
        // changed: in Ask the chord only stops input on a User Display.
        if !switched {
            let granted = self.core.read(cx).input_queue.queue.grant().is_some();
            self.sync_bar(granted, cx);
            self.drive_queue(cx);
            self.push_setup(cx);
            return;
        }
        input_bar::note_switched();
        self.sync_bar(true, cx);
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(input_bar::SWITCHED_MS + 50))
                .await;
            this.update(cx, |shell, cx| {
                let granted = shell.core.read(cx).input_queue.queue.grant().is_some();
                shell.sync_bar(granted, cx);
            })
            .ok();
        })
        .detach();
        self.drive_queue(cx);
        self.push_setup(cx);
    }

    pub(super) fn lock_timed_out(&mut self, cx: &mut Context<Self>) {
        tracing::warn!(
            "input lock: dead-man timeout reached; ending active grant or borrow and restoring"
        );
        crate::mac::ime::stop_typing();
        self.release_loan_lock();
        let had_grant = self.core.update(cx, |core, cx| {
            let had = core.input_queue.queue.grant().is_some();
            if had {
                core.input_queue.stop();
            }
            if core.input_queue.hold().is_some() {
                core.input_queue.end_hold();
            }
            cx.notify();
            had
        });
        if had_grant {
            self.sync_glow(cx);
            self.sync_bar(false, cx);
        }
        self.drive_queue(cx);
    }

    /// Whether an inline confirmation is active for a pane other than `pane`.
    pub(crate) fn confirm_for_other_pane(&self, pane: agent_screen_model::settings::Pane) -> bool {
        self.confirm.is_some_and(|c| c.pane() != pane)
    }

    /// Whether Settings shows YOLO's confirmation, for `debugAutonomy`.
    pub(crate) fn yolo_confirming(&self) -> bool {
        self.confirm == Some(agent_screen_model::settings::Confirm::Yolo)
    }

    /// Open the Displays window, or show `preview` in it. From the menu
    /// and Settings it comes forward like Settings; from `debugShow` it
    /// opens without activating the app.
    pub(crate) fn open_displays(
        &mut self,
        preview: Option<&'static str>,
        activate: bool,
        cx: &mut Context<Self>,
    ) {
        let desktops = self.stage.is_none() && (activate || local_desktop_preview());
        if let Some(handle) = self.displays
            && handle
                .update(cx, |displays, window, cx| {
                    displays.show(preview, desktops, cx);
                    if activate {
                        window.activate_window();
                    }
                })
                .is_ok()
        {
            if activate {
                cx.set_activation_policy(gpui::ActivationPolicy::Regular);
                cx.activate(true);
            }
            return;
        }
        if self.dock_opens.displays.is_opening() {
            if activate {
                cx.set_activation_policy(gpui::ActivationPolicy::Regular);
            }
            let prev_activate = self.dock_opens.displays_pending.is_some_and(|(_, a)| a);
            self.dock_opens.displays_pending = Some((preview, prev_activate || activate));
            return;
        }
        if activate {
            cx.set_activation_policy(gpui::ActivationPolicy::Regular);
        }
        let (display_id, bounds) = self.window_home(
            size(
                px(crate::ui::displays::WIDTH),
                px(crate::ui::displays::HEIGHT),
            ),
            size(px(40.), px(80.)),
            cx,
        );
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            display_id,
            titlebar: Some(TitlebarOptions {
                title: Some(t("Displays", "显示器").into()),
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
        let weak = cx.entity().downgrade();
        let park = self.park_state(cx);
        self.dock_opens.displays_pending = None;
        let open = cx.open_window(options, move |window, cx| {
            cx.new(|cx| {
                let mut displays = Displays::new(weak, preview, desktops, window, cx);
                displays.set_park(park, cx);
                displays
            })
        });
        self.spawn_dock_open(
            |d| &mut d.displays,
            open,
            move |shell, handle, cx| {
                let pending = shell.dock_opens.displays_pending.take();
                shell.displays = Some(handle);
                let park = shell.park_state(cx);
                let should_activate = activate || pending.is_some_and(|(_, a)| a);
                handle
                    .update(cx, |displays, window, cx| {
                        if let Some((pending_preview, requested)) = pending {
                            displays.show(
                                pending_preview,
                                shell.stage.is_none() && (requested || local_desktop_preview()),
                                cx,
                            );
                        }
                        displays.set_park(park, cx);
                        super::show_dock_window(window, should_activate);
                    })
                    .ok();
                if should_activate {
                    cx.activate(true);
                }
            },
            |shell, error| {
                shell.dock_opens.displays_pending = None;
                tracing::warn!("displays window: {error}");
            },
            cx,
        );
    }

    /// A script's action in the Displays window's arrangement editor
    /// (`Displays::debug_arrange`). Err while the window is closed.
    pub(crate) fn displays_arrange(
        &mut self,
        action: &str,
        id: Option<DisplayId>,
        to: Option<(f64, f64)>,
        fail: bool,
        hold: bool,
        cx: &mut Context<Self>,
    ) -> Result<serde_json::Value, String> {
        let handle = self.displays.ok_or("the Displays window is closed")?;
        handle
            .update(cx, |displays, _, cx| {
                displays.debug_arrange(action, id, to, fail, hold, cx)
            })
            .map_err(|e| e.to_string())?
    }

    /// What the Displays window shows, or None while it is closed.
    pub(crate) fn displays_state(&self, cx: &mut Context<Self>) -> Option<serde_json::Value> {
        let handle = self.displays?;
        // GPUI stops the display link while the window is covered. Its
        // Metal layer belongs to the child of AppKit's content view.
        handle
            .update(cx, |displays, window, _| {
                if !window.is_visible()
                    && let Some(view) = native::ns_window(window).and_then(|ns| ns.contentView())
                {
                    window.refresh();
                    native::main_async(move || {
                        if view.window().is_some() {
                            for child in &view.subviews() {
                                if let Some(layer) = child.layer() {
                                    layer.display();
                                }
                            }
                        }
                    });
                }
                displays.debug_state()
            })
            .ok()
    }

    pub(super) fn open_recordings(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.recordings
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            cx.activate(true);
            return;
        }
        if self.dock_opens.recordings.is_opening() {
            return;
        }
        cx.set_activation_policy(gpui::ActivationPolicy::Regular);
        let (display_id, bounds) =
            self.window_home(size(px(1060.), px(680.)), size(px(0.), px(0.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            display_id,
            titlebar: Some(TitlebarOptions {
                title: Some(t("Recordings", "录制列表").into()),
                ..Default::default()
            }),
            window_min_size: Some(size(px(720.), px(440.))),
            focus: false,
            show: false,
            kind: WindowKind::Normal,
            ..Default::default()
        };
        let open = cx.open_window(options, |_, cx| cx.new(Recordings::new));
        self.spawn_dock_open(
            |d| &mut d.recordings,
            open,
            |shell, handle, cx| {
                shell.recordings = Some(handle);
                handle
                    .update(cx, |_, window, _| super::show_dock_window(window, true))
                    .ok();
                cx.activate(true);
            },
            |_, error| tracing::warn!("recordings window: {error}"),
            cx,
        );
    }
}
