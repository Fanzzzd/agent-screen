use super::bootstrap::{TIDIED, leave_dock};
use super::{By, Shell, contains};
use crate::core::Core;
use crate::mac::native::{self, Native};
use crate::mac::notify::Note;
use crate::mac::{notify, update, windows};
use crate::model::{DisplayId, EndReason};
use crate::ui::cards;
use crate::ui::peek;
use crate::ui::pointer;
use crate::ui::stream::Streams;
use agent_screen_model::request::{Ask, Kind};
use agent_screen_model::{card, peek as peek_intent};
use gpui::{App, AppContext, Bounds, Context, size};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};

fn review_lifetime<H>(
    display: &crate::model::Display<H>,
    opening: Option<crate::transit::Opening>,
) -> Option<u64> {
    let checking = crate::transit::Opening::Checking(display.id, display.lifetime);
    (display.owner.is_some()
        && display.ended.is_some_and(EndReason::returns_handovers)
        && opening != Some(checking))
    .then_some(display.lifetime)
}

impl Shell {
    pub(super) fn native(&mut self, event: Native, cx: &mut Context<Self>) {
        if TIDIED.with(Cell::get) {
            self.peek.stop();
        }
        if self.peek.stopped()
            && matches!(
                &event,
                Native::IconHover(_) | Native::IconPressed { .. } | Native::IconClicked { .. }
            )
        {
            return;
        }
        match event {
            event @ Native::IconPressed { .. } => {
                let pointer = self.peek_pointer();
                self.peek.activate(&event, pointer);
                self.schedule_peek_timer(cx);
            }
            Native::IconHover(over) => {
                // Before the menu opens; AeroSpace may have changed since.
                if self.peek.hover_icon(over) {
                    Self::check_aerospace(cx);
                }
                self.hover_changed(cx);
            }
            Native::IconClicked { right: true, .. } => {
                self.peek.release();
                self.hide_peek(cx);
                self.status_menu(cx);
            }
            Native::IconClicked { right: false, .. } if !self.permissions.complete() => {
                self.hide_peek(cx);
                self.open_setup(cx);
            }
            event @ Native::IconClicked { right: false, .. } => self.icon_clicked(&event, cx),
            Native::MouseDown { x, y } => self.mouse_down((x, y), cx),
            Native::LeftDown { x, y } => self.drag_began((x, y)),
            Native::LeftDragged { x, y } => self.drag_moved((x, y), cx),
            Native::LeftUp { x, y } => {
                if !self.icon.frame().is_some_and(|f| contains(f, (x, y))) {
                    self.peek.release();
                    self.hover_changed(cx);
                }
                self.drag_ended((x, y), cx);
            }
            Native::Menu(action) => self.menu(&action, cx),
            Native::UserTookInput => self.user_took_input(cx),
            Native::SessionPaused(why) => {
                crate::mac::viewer_input::finish_resize();
                self.session_paused(why, cx);
            }
            Native::StopChord => self.stop_autonomy(crate::autonomy::Source::Chord, cx),
            Native::LockTimedOut => self.lock_timed_out(cx),
            Native::LockModsChanged => self.repaint_bar(cx),
            Native::NotificationClicked {
                display,
                request,
                action,
            } => self.notification_action(display, request, action, cx),
            Native::InputQueueOpened => {
                self.hide_peek(cx);
                self.sync_card(cx);
            }
            Native::NotificationAuth(auth) => self.notification_auth(auth, cx),
            Native::UserInput => self.core.update(cx, Core::user_input),
            Native::LauncherTyped => self.launcher_typed(cx),
            Native::Activated { pid, previous, at } => self.activated(pid, previous, at, cx),
            Native::UserClicked { x, y } => self.user_clicked((x, y), cx).detach(),
            Native::UpdateReady { followed } => self.update_ready(followed, cx),
            Native::DisplaysLost => self.core.update(cx, Core::displays_lost),
            Native::UpdateChanged => self.update_changed(cx),
            Native::ViewerResized => self.viewer_resized(cx),
            Native::MenuBarClick { display, x } => self.menu_bar(display, x, cx),
            // A press in the Viewer: it takes the keyboard, as a click there
            // does.
            Native::PressOutsideMenu => {
                self.picker_from_viewer = true;
                self.close_picker(true, cx);
            }
            Native::ScreensChanged => self.screens_changed(cx),
            Native::SpaceChanged => {
                self.space_epoch
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                crate::mac::viewer_input::refresh_spaces();
                self.gather_stray_spaces(cx);
            }
            Native::ColorsChanged => {
                crate::ui::theme::set_accent(native::accent());
                self.repaint(cx);
            }
        }
    }

    fn icon_clicked(&mut self, event: &Native, cx: &mut Context<Self>) {
        let pointer = self.peek_pointer();
        let effect = self.peek.activate(event, pointer);
        self.apply_peek_effect(effect, cx);
        // A deliberate open/pin can take keys; hover never does.
        if effect == peek_intent::Effect::Show
            && self.peek.shown()
            && let Some((peek, window)) = self.peek.window()
        {
            native::make_key(&window);
            peek.update(cx, |peek, window, cx| {
                peek.focused = None;
                peek.keys = true;
                window.focus(&peek.focus, cx);
                cx.notify();
            })
            .ok();
        }
    }

    fn mouse_down(&mut self, (x, y): (f64, f64), cx: &mut Context<Self>) {
        // The status button captures its own down. A monitor must
        // never dismiss it before that same gesture's release.
        let on_icon = self.icon.frame().is_some_and(|f| contains(f, (x, y)));
        let on_card = self
            .peek
            .panel()
            .filter(|_| self.peek.shown())
            .is_some_and(|w| contains(native::frame(w), (x, y)));
        let pointer = self.peek_pointer();
        let effect = self.peek.press_outside(
            pointer,
            peek_intent::Pointer {
                icon: on_icon,
                peek: on_card,
            },
        );
        self.apply_peek_effect(effect, cx);
        if self.device_card_shown {
            let on_device_card = self
                .device_card
                .as_ref()
                .is_some_and(|(_, w)| contains(native::frame(w), (x, y)));
            if !on_icon && !on_device_card {
                self.dismiss_device_card(cx);
            }
        }
    }

    fn screens_changed(&mut self, cx: &mut Context<Self>) {
        crate::mac::viewer_input::finish_resize();
        crate::mac::viewer_input::refresh_spaces();
        self.refit_viewer(cx);
        self.space_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let shown = self.sync_glow_result(cx);
        if !self.loan_running
            && !shown.covered
            && self.core.read(cx).input_queue.queue.mode_grant().is_some()
        {
            tracing::warn!("autonomy: the Red Glow lost coverage on screen change; ending grant");
            self.mode_blocked(agent_screen_model::autonomy::Blocker::Glow, cx);
            self.revoke_input(cx);
        }
        self.core.update(cx, |core, cx| {
            core.displays_changed(cx);
            core.hold_modes(cx);
            core.relabel();
            core.read_uc(cx);
        });
        self.streams.update(cx, Streams::restart_misrouted);
        self.schedule_guard(cx);
        self.schedule_regather(cx);
    }

    /// The displays changed: refresh what shows them.
    /// Redraw both panels, as after a system color change.
    pub(super) fn repaint(&self, cx: &mut Context<Self>) {
        if let Some(peek) = self.peek.handle() {
            peek.update(cx, |_, _, cx| cx.notify()).ok();
        }
        if let Some((viewer, _)) = &self.viewer {
            viewer.update(cx, |_, _, cx| cx.notify()).ok();
        }
    }

    pub(super) fn sync(&mut self, cx: &mut Context<Self>) {
        self.sync_input_and_settings(cx);
        let core = self.core.read(cx);
        // Take Back, closing a display and its grace running out change the
        // model outside a control request: the ledger follows them too.
        crate::control::server::keep_ledger(&core.displays);
        let all_ids: HashSet<DisplayId> = core.displays.list.iter().map(|d| d.id).collect();
        let ids: HashSet<DisplayId> = core.displays.virtual_displays().map(|d| d.id).collect();
        let asking_count = card::asking_count(
            &core.displays,
            core.input_queue.approval_count() + core.input_queue.waiting_count(),
        ) + core.phones.asking_count();
        if asking_count != self.asking_count {
            self.asking_count = asking_count;
            self.icon.set_asking_count(asking_count);
        }
        let working = core.displays.list.iter().any(|d| !d.is_ended())
            || core
                .phones
                .devices
                .values()
                .any(agent_screen_model::phone::PhoneSession::is_live);
        if working != self.working {
            self.working = working;
            self.icon.set_working(working);
        }
        let viewer_phone_gone = self.viewer_open
            && self.viewer_phone.as_ref().is_some_and(|pid| {
                !core.phones.devices.contains_key(pid) || core.phones.is_dismissed(pid)
            });
        // Red while YOLO is on (ADR 0025); Settings follows the mode.
        let yolo = core.autonomy.mode() == agent_screen_model::autonomy::Mode::Yolo;
        if self.glow.icon_yolo_changed(yolo) {
            self.icon.set_yolo(yolo);
        }
        let seen = (
            core.autonomy.mode(),
            core.autonomy.setting.user_displays,
            core.autonomy.setting.unrestricted,
        );
        let push_setup = self.setup.is_some()
            && (self.autonomy_seen != Some(seen)
                || self.settings_displays != self.settings_displays_of(core));
        self.autonomy_seen = Some(seen);
        self.review_lifetimes = self.notify_displays(core, cx);
        let gone_all: Vec<DisplayId> = self.known_all.difference(&all_ids).copied().collect();
        for id in &gone_all {
            notify::update(*id, "", "", None);
            pointer::forget(*id);
        }
        self.known_all = all_ids;
        let gone: Vec<DisplayId> = self.known.difference(&ids).copied().collect();
        let added = !ids.is_subset(&self.known);
        let ended: HashSet<DisplayId> = core
            .displays
            .virtual_displays()
            .filter(|d| d.is_ended())
            .map(|d| d.id)
            .collect();
        // A virtual display that ends is a display change too for AeroSpace.
        let newly_ended = ended.difference(&self.ended).count() > 0;
        self.ended = ended;
        self.known.clone_from(&ids);
        for id in &gone {
            self.streams.update(cx, |s, cx| s.drop_display(*id, cx));
        }
        // The Give menu goes with its display, and when it ends.
        if let Some(id) = self.picker_display(cx)
            && (!ids.contains(&id) || self.ended.contains(&id))
        {
            self.close_picker(false, cx);
        }
        if let Some(id) = self.viewer_display
            && !ids.contains(&id)
        {
            // The Viewer moves on to the next display, or collapses.
            self.viewer_display = None;
            let left = peek::ordered(self.core.read(cx));
            let next = self
                .viewer_kept
                .next
                .take()
                .filter(|(closed, next)| *closed == id && left.contains(next))
                .map(|(_, next)| next)
                .or_else(|| left.first().copied());
            match next {
                Some(next) if self.viewer_open => self.open_viewer(next, By::App, cx),
                _ => self.close_viewer(By::App, cx),
            }
        }
        if viewer_phone_gone {
            self.close_viewer(By::App, cx);
        }
        if newly_ended {
            self.schedule_guard(cx);
        }
        if !gone.is_empty() || added {
            self.schedule_guard(cx);
            // Screens just changed under the pointer; let them settle.
            self.settle_hover(cx);
            if self.peek.shown() {
                self.show_peek(cx);
            }
            // The once-a-second recount covers windows moving; agent
            // clicks and moves notify far more often.
            self.refresh_counts(cx);
        }
        if push_setup {
            self.push_setup(cx);
        }
        self.sync_card(cx);
    }

    fn sync_input_and_settings(&mut self, cx: &mut Context<Self>) {
        // A grant that just ended, as after a loan that left its session
        // done, puts the pointer and front app back now, and a request
        // made during a grant starts now, not at the next once-a-second
        // tick.
        let queue = &self.core.read(cx).input_queue;
        if !self.loan_running
            && !self.restoring
            && (queue.ending().is_some() || queue.queue.ready())
        {
            cx.spawn(async move |this, cx| {
                this.update(cx, Self::drive_queue).ok();
            })
            .detach();
        }
        let helper = self.core.read(cx).colorsync_helper();
        if helper.is_some() && helper != self.colorsync {
            self.colorsync = helper;
            self.push_setup(cx);
        }
        let park = {
            let core = self.core.read(cx);
            (core.park_setting(), core.uc_recommended)
        };
        // An agent changed an App Note (ADR 0037).
        let notes = crate::state::store().app_notes_revision();
        if notes != self.app_notes_seen {
            self.app_notes_seen = notes;
            self.push_setup(cx);
        }
        if park != self.park_seen {
            self.park_seen = park;
            self.push_setup(cx);
            if let Some(handle) = self.displays {
                handle.update(cx, |d, _, cx| d.set_park(park, cx)).ok();
            }
        }
        // Sparkle's delegate asks this count on the main thread,
        // whenever the user clicks it: keep it current, not only while an
        // update waits (ADR 0012).
        let uses = self.display_uses(cx);
        update::set_agents_lose(agent_screen_model::update::agents_lose(&uses));
    }

    fn notify_displays(&self, core: &Core, cx: &Context<Self>) -> HashMap<DisplayId, u64> {
        let mut reviews = HashMap::new();
        for display in &core.displays.list {
            let task = display.owner.as_ref().map_or("", |o| o.title.as_str());
            let input = core.input_queue.queue.waiting().find(|r| {
                r.owner.display == display.id
                    && display.is_live()
                    && !display.takeover
                    && core.input_queue.asks(r.id)
            });
            if let Some(input) = input {
                notify::update(
                    display.id,
                    display.agent_name(),
                    task,
                    Some(Note::Input(cards::help::request_text(
                        &core.input_queue,
                        input,
                    ))),
                );
            } else {
                notify::withdraw_input(display.id);
            }
            // One for each open request, put off or not, and a Help
            // Request's in a Takeover too, where only the card steps aside.
            let open = |kind| display.open_request(kind).map(|r| (r.id, &r.ask));
            match open(Kind::Help) {
                Some((
                    request,
                    Ask::Help {
                        reason, answers, ..
                    },
                )) => notify::update(
                    display.id,
                    display.agent_name(),
                    task,
                    Some(Note::Help {
                        reason: reason.clone(),
                        request,
                        // In a Takeover only the hand-back answers it.
                        answers: *answers && !display.takeover,
                        takeover: display.kind.capabilities().allows_takeover,
                    }),
                ),
                _ => notify::withdraw_help(display.id),
            }
            match open(Kind::Window) {
                Some((_, Ask::Window { window, held })) => notify::update(
                    display.id,
                    display.agent_name(),
                    task,
                    Some(Note::Window {
                        app: window.app.clone(),
                        holder: held.as_ref().map(|h| (h.label.clone(), h.place)),
                    }),
                ),
                _ => notify::withdraw_window(display.id),
            }
            match open(Kind::Control) {
                // The ask from the user leaving the Viewer is only the card:
                // they were just there.
                Some((
                    _,
                    Ask::Control {
                        reason,
                        left: false,
                    },
                )) => notify::update(
                    display.id,
                    display.agent_name(),
                    task,
                    Some(Note::Control(reason.clone())),
                ),
                _ => notify::withdraw_control(display.id),
            }
            let id = display.id;
            let review = review_lifetime(display, core.transit_opening);
            let previous = self.review_lifetimes.get(&id).copied();
            if previous.is_some() && previous != review {
                notify::withdraw_review(id);
            }
            if let Some(lifetime) = review {
                reviews.insert(id, lifetime);
                if previous == review {
                    continue;
                }
                let agent = display.agent_name().to_string();
                let task = task.to_string();
                let disconnected = display.ended == Some(EndReason::Disconnected);
                cx.spawn(async move |this, cx| {
                    let windows = cx
                        .background_spawn(async move { windows::on_display(id).len() })
                        .await;
                    if windows > 0
                        && this
                            .read_with(cx, |shell, cx| {
                                let core = shell.core.read(cx);
                                core.displays
                                    .get(id)
                                    .and_then(|d| review_lifetime(d, core.transit_opening))
                                    == Some(lifetime)
                            })
                            .unwrap_or(false)
                    {
                        let note = if disconnected {
                            Note::Disconnected { windows }
                        } else {
                            Note::Review { windows }
                        };
                        notify::update(id, &agent, &task, Some(note));
                    }
                })
                .detach();
            }
        }
        reviews
    }

    /// Record whether every display shares one Space ("Displays have
    /// separate Spaces" off), off the main thread. Only the log hears it:
    /// the Space gather moves stray windows either way.
    pub(super) fn check_spaces(cx: &mut Context<Self>) {
        cx.background_executor()
            .spawn(async {
                let shared = crate::mac::spaces::shared();
                tracing::info!("spaces: displays share one Space: {shared}");
            })
            .detach();
    }

    /// Where Settings, Recordings or the Displays window opens: centered
    /// on the stage while a test set one, out of the user's sight, or on
    /// the main screen. `wanted` shrinks to leave `room` free on that screen.
    pub(super) fn window_home(
        &self,
        wanted: gpui::Size<gpui::Pixels>,
        room: gpui::Size<gpui::Pixels>,
        cx: &App,
    ) -> (Option<gpui::DisplayId>, Bounds<gpui::Pixels>) {
        let display = self
            .stage
            .map(|id| gpui::DisplayId::new(u64::from(id)))
            .filter(|id| cx.find_display(*id).is_some());
        let screen = display
            .and_then(|id| cx.find_display(id))
            .or_else(|| cx.primary_display())
            .map(|d| d.bounds().size);
        let fitted = screen.map_or(wanted, |screen| {
            size(
                wanted.width.min(screen.width - room.width),
                wanted.height.min(screen.height - room.height),
            )
        });
        (display, Bounds::centered(display, fitted, cx))
    }

    #[cfg(debug_assertions)]
    /// Tests: close every window and panel the shell shows, and drop what
    /// previews put up, so the next ones open anew in the language and
    /// appearance `debugLocale` and `debugAppearance` set: an open window
    /// keeps its title. Real requests stay, and their cards come back on
    /// the next sync.
    pub(crate) fn close_all_for_snapshot(&mut self, cx: &mut Context<Self>) {
        self.hide_peek(cx);
        if self.viewer_open {
            self.close_viewer(By::User, cx);
        }
        self.close_picker(true, cx);
        self.close_setup(cx);
        self.dock_opens.recordings.cancel();
        self.dock_opens.displays.cancel();
        self.dock_opens.displays_pending = None;
        for handle in [
            self.recordings.take().map(gpui::AnyWindowHandle::from),
            self.displays.take().map(gpui::AnyWindowHandle::from),
        ]
        .into_iter()
        .flatten()
        {
            cx.defer(move |cx| {
                handle
                    .update(cx, |_, window, _| window.remove_window())
                    .ok();
            });
        }
        self.dismiss_device_card(cx);
        if self.previews.crash {
            self.dismiss_crash(cx);
        }
        for id in self.previews.reports.clone() {
            self.decline_report(id, cx);
        }
        while let Some(display) = self.notices.front().map(|n| n.display) {
            self.notices.dismiss(display);
        }
        self.update_close(cx);
        if !self.dock_windows_open() {
            leave_dock(cx);
        }
        self.reset_help_card(cx);
        self.sync_card(cx);
    }

    /// The setup window closed with its close button.
    pub(super) fn window_closed(&mut self, id: gpui::WindowId, cx: &mut Context<Self>) {
        if self.peek.handle().is_some_and(|h| h.window_id() == id) {
            self.peek.detach();
            for id in self.known.iter().copied() {
                self.streams
                    .update(cx, |s, cx| s.want(id, "peek", 0, (0, 0), cx));
            }
            self.sync_card(cx);
        }
        if self.setup.is_some_and(|h| h.window_id() == id) {
            self.setup = None;
            self.forget_setup(cx);
        }
        if self.recordings.is_some_and(|h| h.window_id() == id) {
            self.recordings = None;
            if !self.dock_windows_open() {
                leave_dock(cx);
            }
        }
        if self.displays.is_some_and(|h| h.window_id() == id) {
            self.displays = None;
            if !self.dock_windows_open() {
                leave_dock(cx);
            }
        }
    }
}

#[test]
fn review_waits_for_the_probe_and_expires_on_display_reuse() {
    use crate::model::{DEFAULT_SIZE, Displays, Owner};
    use crate::transit::Opening;

    let mut displays = Displays::default();
    let owner = Owner {
        session_key: "session".into(),
        client: "Codex".into(),
        title: "Task".into(),
        connection: 1,
    };
    displays.add(7, "Source".into(), DEFAULT_SIZE, Some(owner.clone()), ());
    assert!(displays.end(7, EndReason::Disconnected));
    let display = displays.get(7).unwrap();
    let lifetime = display.lifetime;
    let pending = Some(Opening::Checking(7, lifetime));
    assert_eq!(review_lifetime(display, pending), None);
    assert_eq!(review_lifetime(display, None), Some(lifetime));
    displays.remove(7);
    displays.add(7, "Transit".into(), DEFAULT_SIZE, None, ());
    assert_eq!(review_lifetime(displays.get(7).unwrap(), None), None);
    displays.remove(7);
    displays.add(7, "Next".into(), DEFAULT_SIZE, Some(owner), ());
    assert!(displays.end(7, EndReason::Finished));
    let next = displays.get(7).unwrap();
    assert_ne!(next.lifetime, lifetime);
    assert_eq!(review_lifetime(next, pending), Some(next.lifetime));
}
