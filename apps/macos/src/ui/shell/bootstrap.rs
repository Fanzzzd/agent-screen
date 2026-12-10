mod watchers;

use self::watchers::{spawn_housekeeping_loop, spawn_permission_watcher};
use super::{CURRENT, PermissionWait, Shell, cursor_guard, main_screen_name};
use crate::core::Core;
use crate::dismissal::{self, Item};
use crate::mac::native::{self, Native, StatusIcon};
use crate::mac::permissions::{self, Permission};
use crate::mac::{notify, update, viewer_input};
use crate::phone;
use crate::phone::stream::PhoneStreams;
use crate::ui::cards::crash::CrashCard;
use crate::ui::cards::help::HelpCard;
use crate::ui::cards::report::ReportCard;
use crate::ui::cards::resumed::ResumedCard;
use crate::ui::cards::update::UpdateCard;
use crate::ui::device_card::DeviceCard;
use crate::ui::input_bar::InputBar;
use crate::ui::peek::{self, Peek};
use crate::ui::setup;
use crate::ui::stream::Streams;
use crate::ui::viewer::Viewer;
use crate::ui::window_picker::WindowPicker;
use agent_screen_model::glow::{self, Glow};
use agent_screen_model::peek as peek_intent;
use agent_screen_model::takeover_end::Notices;
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    App, AppContext, AsyncApp, Bounds, Context, Entity, WeakEntity, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions, point, px, size,
};
use objc2::MainThreadMarker;
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

thread_local! {
    /// Windows already went back before quitting.
    pub(super) static TIDIED: Cell<bool> = const { Cell::new(false) };
}

/// Back to a menu bar app, out of the Dock. A regular app also takes part
/// in each display's menu bar: with six displays, display changes kept its
/// main thread busy in AppKit's menu bar code too, up to 880 ms at a time.
pub(super) fn leave_dock(cx: &mut App) {
    cx.set_activation_policy(gpui::ActivationPolicy::Accessory);
}

pub(super) fn panel_options() -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(px(400.), px(200.)),
        ))),
        titlebar: None,
        kind: WindowKind::PopUp,
        focus: false,
        show: false,
        is_movable: true,
        window_background: WindowBackgroundAppearance::Transparent,
        // Panels are never the key window, and GPUI holds an inactive
        // window's animations to 30 fps.
        inactive_frame_interval: None,
        ..Default::default()
    }
}

/// Watch the user's HID input and take the Viewer's presses (ADR 0014),
/// once Accessibility is on: at launch, or as soon as the user turns it
/// on. Without it, a tap that listens to keys makes macOS ask for Input
/// Monitoring ("Keystroke Receiving") at launch. The press tap can't be
/// made without Accessibility anyway.
pub(super) fn watch_input() {
    static WATCHING: std::sync::Once = std::sync::Once::new();
    WATCHING.call_once(|| {
        crate::mac::real_input::watch();
        // After real_input::watch, before private_press: a tap inserted later
        // runs first, so Viewer private presses stay first (ADR 0014).
        crate::mac::cursor_guard::install_tap();
        viewer_input::install_private_press();
    });
}

/// Start the shell: the menu bar icon, Peek, the Viewer and the guards.
pub fn start(core: Entity<Core>, cx: &mut App) -> anyhow::Result<Entity<Shell>> {
    let mtm = MainThreadMarker::new().expect("main thread");
    let (events, mut native_events) = mpsc::unbounded::<Native>();
    native::set_sender(events);
    let icon = StatusIcon::install(mtm);
    native::watch_mouse();
    if crate::mac::ax::is_trusted() {
        watch_input();
    }
    native::watch_screens();
    native::watch_activations();
    crate::mac::activity::watch_session();
    crate::autonomy::sync_monitor(crate::autonomy::mode());
    crate::mac::cg::watch_display_changes();
    crate::mac::hang::watch();
    native::watch_colors();
    let accent = native::accent();
    crate::ui::theme::set_accent(accent);
    viewer_input::install();
    notify::install();
    notify::check();
    native::debug_appearance();

    let streams = Streams::new(cx);
    let phone_streams = cx.new(|_| PhoneStreams::new());
    phone::stream::set_global(&phone_streams);
    phone::reap_leftovers();
    let shell = cx.new(|cx| {
        cx.observe(&core, |shell: &mut Shell, _, cx| shell.sync(cx))
            .detach();
        Shell::new(core.clone(), streams.clone(), phone_streams.clone(), icon)
    });
    // The Dock icon goes with the setup window.
    cx.on_window_closed({
        let shell = shell.downgrade();
        move |cx, id| {
            let _ = shell.update(cx, |shell, cx| shell.window_closed(id, cx));
        }
    })
    .detach();
    let weak = shell.downgrade();
    CURRENT.with(|c| *c.borrow_mut() = Some(shell.clone()));

    open_panels(&shell, &weak, &core, &streams, &phone_streams, cx)?;

    cx.spawn(async move |cx: &mut AsyncApp| {
        while let Some(event) = native_events.next().await {
            if weak
                .update(cx, |shell, cx| shell.native(event, cx))
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
    install_quit_handlers(&core, mtm, cx);
    cursor_guard(core, cx);
    // Permissions: the icon shows what's missing, and the setup window
    // opens by itself at launch. Checked often while the user is granting,
    // rarely after, to notice one being turned off.
    shell.update(cx, |shell, cx| {
        let status = shell.permissions;
        shell.record_permissions_seen(status);
        log::info!(
            "permissions at launch: screen={} (preflight={:?}), ax={} (preflight={:?})",
            status.screen,
            permissions::tcc_preflight_raw(Permission::ScreenRecording),
            status.accessibility,
            permissions::tcc_preflight_raw(Permission::Accessibility),
        );
        shell.icon.set_needs_setup(!status.complete());
        // Reopened from the setup window: finish setup with the agents.
        let reopened = std::env::args().any(|a| a == "--setup");
        if !status.complete() || reopened {
            shell.open_setup(cx);
        }
        shell.refresh_phones(cx);
    });
    spawn_permission_watcher(shell.downgrade(), cx);
    spawn_housekeeping_loop(shell.downgrade(), cx);
    Ok(shell)
}

fn open_panels(
    shell: &Entity<Shell>,
    weak: &WeakEntity<Shell>,
    core: &Entity<Core>,
    streams: &Entity<Streams>,
    phone_streams: &Entity<PhoneStreams>,
    cx: &mut App,
) -> anyhow::Result<()> {
    let peek = {
        let (weak, core, streams, phone_streams) = (
            weak.clone(),
            core.clone(),
            streams.clone(),
            phone_streams.clone(),
        );
        cx.open_window(panel_options(), move |window, cx| {
            cx.new(|cx| Peek::new(weak, core, streams, phone_streams, window, cx))
        })?
    };
    let viewer = {
        let (weak, core, streams, phone_streams) = (
            weak.clone(),
            core.clone(),
            streams.clone(),
            phone_streams.clone(),
        );
        cx.open_window(panel_options(), move |window, cx| {
            cx.new(|cx| Viewer::new(weak, core, streams, phone_streams, window, cx))
        })?
    };
    let card = {
        let (weak, core, streams, phone_streams) = (
            weak.clone(),
            core.clone(),
            streams.clone(),
            phone_streams.clone(),
        );
        cx.open_window(panel_options(), move |window, cx| {
            cx.new(|cx| HelpCard::new(weak, core, streams, phone_streams, window, cx))
        })?
    };
    let card_ns = card
        .update(cx, |_, window, _| native::ns_window(window))?
        .expect("Help Card window");
    native::style_panel(&card_ns, native::LEVEL_POP_UP_MENU);
    native::own_shadow(&card_ns, crate::ui::theme::PANEL_MARGIN);
    native::set_keyable_while_typing(&card_ns);
    let report = {
        let weak = weak.clone();
        cx.open_window(panel_options(), move |_, cx| {
            cx.new(|_| ReportCard::new(weak))
        })?
    };
    let report_ns = report
        .update(cx, |_, window, _| native::ns_window(window))?
        .expect("Bug Report Card window");
    // A non-activating panel that never takes the keyboard, as the Input
    // Bar: its buttons leave the user's app in front.
    native::style_panel(&report_ns, native::LEVEL_POP_UP_MENU);
    native::own_shadow(&report_ns, crate::ui::theme::PANEL_MARGIN);
    native::set_keyable(&report_ns, false);
    let resumed = {
        let weak = weak.clone();
        cx.open_window(panel_options(), move |_, cx| {
            cx.new(|_| ResumedCard::new(weak))
        })?
    };
    let resumed_ns = resumed
        .update(cx, |_, window, _| native::ns_window(window))?
        .expect("Resumed card window");
    // Never takes the keyboard: its buttons leave the user's app in front.
    native::style_panel(&resumed_ns, native::LEVEL_POP_UP_MENU);
    native::own_shadow(&resumed_ns, crate::ui::theme::PANEL_MARGIN);
    native::set_keyable(&resumed_ns, false);
    let update_card = {
        let weak = weak.clone();
        cx.open_window(panel_options(), move |_, cx| {
            cx.new(|_| UpdateCard::new(weak))
        })?
    };
    let update_ns = update_card
        .update(cx, |_, window, _| native::ns_window(window))?
        .expect("Update card window");
    // Never takes the keyboard: its buttons leave the user's app in front.
    native::style_panel(&update_ns, native::LEVEL_POP_UP_MENU);
    native::own_shadow(&update_ns, crate::ui::theme::PANEL_MARGIN);
    native::set_keyable(&update_ns, false);
    let device_card = {
        let weak = weak.clone();
        let core = core.clone();
        cx.open_window(panel_options(), move |_, cx| {
            cx.new(|cx| DeviceCard::new(weak, core, cx))
        })?
    };
    let device_card_ns = device_card
        .update(cx, |_, window, _| native::ns_window(window))?
        .expect("Add Device card window");
    native::style_panel(&device_card_ns, native::LEVEL_POP_UP_MENU);
    native::own_shadow(&device_card_ns, crate::ui::theme::PANEL_MARGIN);
    native::set_keyable(&device_card_ns, false);
    let crash = {
        let weak = weak.clone();
        cx.open_window(panel_options(), move |_, cx| {
            cx.new(|_| CrashCard::new(weak))
        })?
    };
    let crash_ns = crash
        .update(cx, |_, window, _| native::ns_window(window))?
        .expect("crash card window");
    // Never takes the keyboard: its buttons leave the user's app in front.
    native::style_panel(&crash_ns, native::LEVEL_POP_UP_MENU);
    native::own_shadow(&crash_ns, crate::ui::theme::PANEL_MARGIN);
    native::set_keyable(&crash_ns, false);
    let picker = {
        let weak = weak.clone();
        cx.open_window(panel_options(), move |window, cx| {
            cx.new(|cx| WindowPicker::new(weak, window, cx))
        })?
    };
    let picker_ns = picker
        .update(cx, |_, window, _| native::ns_window(window))?
        .expect("Give menu window");
    // Above the Help Card, whose Give a Window opens it too. Not at a
    // menu's level: a press on the Viewer's picture meanwhile closes it
    // (`viewer_input::set_menu_open`) rather than passing to AppKit.
    native::style_panel(&picker_ns, native::LEVEL_POP_UP_MENU + 1);
    native::own_shadow(&picker_ns, crate::ui::theme::PANEL_MARGIN);
    native::set_keyable(&picker_ns, true);
    let bar = {
        let (weak, core) = (weak.clone(), core.clone());
        cx.open_window(panel_options(), move |window, cx| {
            cx.new(|cx| InputBar::new(weak, core, window, cx))
        })?
    };
    let bar_ns = bar
        .update(cx, |_, window, _| native::ns_window(window))?
        .expect("Input Bar window");
    // A non-activating panel that never takes the keyboard: a click on its
    // Stop leaves the user's app in front. Just above the Red Glow, which
    // would tint its Stop.
    native::style_panel(&bar_ns, native::BORDER_LEVEL + 1);
    native::own_shadow(&bar_ns, crate::ui::theme::PANEL_MARGIN);
    native::set_keyable(&bar_ns, false);
    let peek_ns = peek
        .update(cx, |_, window, _| native::ns_window(window))?
        .expect("Peek window");
    let viewer_ns = viewer
        .update(cx, |_, window, _| native::ns_window(window))?
        .expect("Viewer window");
    native::style_panel(&peek_ns, native::LEVEL_POP_UP_MENU);
    native::own_shadow(&peek_ns, peek::MARGIN);
    native::style_panel(&viewer_ns, native::LEVEL_FLOATING);
    native::own_shadow(&viewer_ns, crate::ui::theme::PANEL_MARGIN);
    // Peek never takes the keyboard from the user's app; neither panel
    // becomes the main window.
    native::set_keyable(&peek_ns, false);
    native::set_keyable(&viewer_ns, true);
    viewer_input::attach(&viewer_ns);
    shell.update(cx, |shell, cx| {
        shell.peek = Some((peek, peek_ns));
        shell.viewer = Some((viewer, viewer_ns));
        shell.card = Some((card, card_ns));
        shell.report_card = Some((report, report_ns));
        shell.device_card = Some((device_card, device_card_ns));
        shell.resumed_card = Some((resumed, resumed_ns));
        shell.crash_card = Some((crash, crash_ns));
        shell.update_card = Some((update_card, update_ns));
        shell.picker = Some((picker, picker_ns));
        shell.bar = Some((bar, bar_ns));
        shell.check_aerospace(cx);
        shell.check_spaces(cx);
        // Once the menu bar icon has its place, the crash card drops from it.
        if shell.crash.is_some() {
            shell.after(Duration::from_secs(1), cx, |shell, cx| shell.sync_card(cx));
        }
    });
    Ok(())
}

/// A normal quit, the menu's or a logout's, tidies up as Dismissal would,
/// without asking: each window follows its Disposition. A crash leaves the
/// windows to macOS.
fn install_quit_handlers(core: &Entity<Core>, mtm: MainThreadMarker, cx: &mut App) {
    {
        // Before the app exits, every display's windows go where Dismissal
        // sends them, as if each display were closed. It runs on its own
        // thread: the AeroSpace CLI it calls queries this app over AX.
        let (core, app) = (core.clone(), cx.to_async());
        native::intercept_terminate(mtm, move || {
            let plans: Vec<Item> = app.update(|cx| {
                core.read(cx)
                    .displays
                    .virtual_displays()
                    .flat_map(dismissal::plan)
                    .collect()
            });
            TIDIED.with(|t| t.set(true));
            // A recording in progress is finished and saved first, off the
            // main thread: writing the video takes a moment.
            let recording = crate::mac::recording::any_active();
            if plans.is_empty() {
                if !recording && !crate::mac::devtools::any_agents() {
                    if crate::mac::update::disarming() {
                        crate::mac::update::when_disarmed(native::reply_terminate);
                        return true;
                    }
                    return false;
                }
                // Left running, the agents' browser would take the user's
                // Dock click and links (ADR 0022). Off the main thread: it
                // may take seconds to quit.
                std::thread::spawn(|| {
                    crate::mac::recording::stop_all();
                    crate::mac::devtools::end_agents(true);
                    native::main_runloop(|| {
                        crate::mac::update::when_disarmed(native::reply_terminate);
                    });
                });
                return true;
            }
            let main = main_screen_name();
            std::thread::spawn(move || {
                crate::mac::recording::stop_all();
                dismissal::execute(&plans, main.as_deref());
                crate::mac::devtools::end_agents(true);
                native::main_runloop(|| {
                    crate::mac::update::when_disarmed(native::reply_terminate);
                });
            });
            true
        });
    }
    {
        let core = core.clone();
        // A fallback for a quit that skipped applicationShouldTerminate.
        cx.on_app_quit(move |cx| {
            // Finishes what the terminate handler hasn't, and does nothing
            // when it already has.
            crate::mac::recording::stop_all();
            // A Stop just before the quit is what the next launch reads.
            crate::autonomy::drain_saves();
            let plans: Vec<Item> = core
                .read(cx)
                .displays
                .virtual_displays()
                .flat_map(dismissal::plan)
                .collect();
            if !plans.is_empty() && !TIDIED.with(Cell::get) {
                dismissal::execute(&plans, main_screen_name().as_deref());
            }
            if !TIDIED.with(Cell::get) {
                crate::mac::devtools::end_agents(true);
            }
            crate::mac::claims::delete();
            crate::web::delete_state();
            crate::crash::clean_quit();
            // Every display goes with the process: the log says so, as
            // each is a display change all apps handle.
            for id in core.read(cx).virtual_ids() {
                crate::lifecycle::critical_note("released", id, "quit");
            }
            crate::lifecycle::critical_line(&format!("app quit pid={}", std::process::id()));
            let _ = crate::lifecycle::flush();
            async {}
        })
        .detach();
    }
}

/// `debugAutonomy tickOff`, the e2e instance only: the once-a-second tick
/// doesn't drive the mode's attempts, so a script sees its re-look alone.
pub static DEBUG_TICK_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

impl Shell {
    fn new(
        core: Entity<Core>,
        streams: Entity<Streams>,
        phone_streams: Entity<PhoneStreams>,
        icon: StatusIcon,
    ) -> Self {
        // YOLO saved from before the launch turns the icon red at once:
        // `sync` repaints it only when the mode changes.
        let icon_yolo = crate::autonomy::mode() == agent_screen_model::autonomy::Mode::Yolo;
        icon.set_yolo(icon_yolo);
        Self {
            core,
            streams,
            phone_streams,
            icon,
            peek: None,
            viewer: None,
            card: None,
            card_shown: None,
            card_phone: None,
            reply_draft: None,
            card_input: false,
            card_frame: None,
            bar: None,
            bar_shown: false,
            reminded: HashMap::new(),
            watching_updates: false,
            peek_shown: false,
            working: false,
            creating: 0,
            slide_card: None,
            peek_slides: 0,
            peek_intent: peek_intent::Intent::default(),
            peek_clock: Instant::now(),
            peek_timer: None,
            peek_native_generation: Rc::new(Cell::new(0)),
            over_icon: false,
            over_card: false,
            peek_generation: 0,
            remind_seq: 0,
            watch_generation: 0,
            settle_until: None,
            viewer_display: None,
            viewer_phone: None,
            phone_discovering: false,
            phone_ticks: 0,
            launch_here: None,
            viewer_settled_at: Instant::now(),
            ended: HashSet::new(),
            viewer_open: false,
            viewer_generation: 0,
            resting: None,
            known: HashSet::new(),
            known_all: HashSet::new(),
            icon_home: Cell::new(None),
            stage: None,
            drag: None,
            drag_from: None,
            drop_hover: false,
            conflicts: Vec::new(),
            aerospace: None,
            guard_generation: 0,
            regather_generation: 0,
            regather_running: None,
            space_moves: Default::default(),
            space_gathering: false,
            space_gather_again: false,
            space_epoch: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            asking_count: 0,
            permissions: permissions::status(),
            notifications: notify::Auth::Unknown,
            real_saved: None,
            loan_running: false,
            quiet_check: false,
            mode_opening: false,
            mode_opened: false,
            auto_lead: glow::ArmedLead::default(),
            mode_waiting: None,
            mode_relook: false,
            mode_retry: Default::default(),
            tick_driving: false,
            front_opening: false,
            confirm: None,
            glow_caption: false,
            icon_yolo,
            autonomy_seen: None,
            restoring: false,
            glow: Glow::Off,
            glow_preview: None,
            glow_previews: 0,
            glow_stop_at: None,
            glow_stop_to_off: None,
            glow_restore: None,
            colorsync: None,
            colorsync_busy: false,
            colorsync_error: None,
            setup_preview: false,
            setup: None,
            recordings: None,
            displays: None,
            park_seen: Default::default(),
            app_notes_seen: crate::app_notes::revision(),
            agent_ready: Vec::new(),
            tools_last: native::tools_last_loaded(),
            report_card: None,
            report_shown: None,
            report_expanded: false,
            resumed_card: None,
            notices: Notices::default(),
            resumed_card_shown: false,
            device_card: None,
            device_card_wanted: false,
            device_card_shown: false,
            picker: None,
            picker_at: None,
            picker_from_viewer: false,
            picker_closed: None,
            wallpaper_turn: 0,
            crash_card: None,
            crash: crate::crash::pending(),
            crash_card_shown: false,
            crash_preview: false,
            update_card: None,
            update_notice: agent_screen_model::update::Notice::new(update::load_told()),
            update_card_shown: false,
            reports: crate::reports::load(),
            report_previews: HashSet::new(),
            perm_wait: PermissionWait::default(),
            permissions_seen: crate::state::store()
                .get::<agent_screen_store::records::PermissionsSeen>()
                .unwrap_or_default(),
            preview_stuck: None,
            restart: false,
            debug_menu_at: None,
            debug_phone: None,
            setup_shown_for: None,
            agents: None,
            agents_busy: None,
            agent_errors: Vec::new(),
            connect_after_probe: false,
            agents_preview: None,
            update_preview: false,
            notifications_preview: false,
            window_counts: Default::default(),
            settings_displays: Vec::new(),
            snippet_copied: None,
            prompt_copied: false,
            prompt_shown: false,
            tools_never: native::tools_last_loaded().is_none(),
            rechecking: false,
            registered: Vec::new(),
            location: crate::mac::relocate::location(),
            location_preview: false,
            moving: setup::MoveStep::Idle,
            reset: setup::ResetStep::Idle,
            reset_preview: false,
        }
    }

    /// Quit. The tidy-up runs in the quit hook, so logout gets it too.
    pub(super) fn quit(&mut self, cx: &mut Context<Self>) {
        self.hide_peek(cx);
        self.peek_intent.stop();
        cx.quit();
    }
}
