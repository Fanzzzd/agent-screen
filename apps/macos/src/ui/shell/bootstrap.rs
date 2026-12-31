mod watchers;

use self::watchers::{spawn_housekeeping_loop, spawn_permission_watcher};
use super::{
    CURRENT, GlowState, PeekState, PermissionWait, Previews, Shell, cursor_guard, main_screen_name,
};
use crate::core::{Core, kept};
use crate::dismissal::{self, Item};
use crate::mac::native::{self, Native, StatusIcon};
use crate::mac::permissions::{self, Permission};
use crate::mac::{notify, update, viewer_input};
use crate::phone::stream::PhoneStreams;
use crate::ui::cards::crash::CrashCard;
use crate::ui::cards::help::HelpCard;
use crate::ui::cards::report::ReportCard;
use crate::ui::cards::resumed::ResumedCard;
use crate::ui::cards::update::UpdateCard;
use crate::ui::device_card::DeviceCard;
use crate::ui::input_bar::InputBar;
use crate::ui::kit::Panel;
use crate::ui::peek::Peek;
use crate::ui::setup;
use crate::ui::stream::Streams;
use crate::ui::viewer::Viewer;
use crate::ui::window_picker::WindowPicker;
use agent_screen_model::takeover_end::Notices;
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    App, AppContext, AsyncApp, Bounds, Context, Entity, WeakEntity, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions, point, px, size,
};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::NSWindow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// The longest a quit waits for queued saves: a slow disk has taken 4.8 s.
const QUIT_SAVES: Duration = Duration::from_secs(6);
/// Then for the displays being removed, and for a claim being published. The
/// process's end removes what is left of the displays.
const QUIT_RELEASES: Duration = Duration::from_secs(3);
const QUIT_CLAIMS: Duration = Duration::from_secs(1);
/// And before an update's restart, for the calls agents have under way.
const QUIT_REQUESTS: Duration = Duration::from_secs(1);

type LastTurn = Box<dyn FnOnce(Option<kept::Offer>)>;

thread_local! {
    /// Windows already went back before quitting.
    pub(super) static TIDIED: Cell<bool> = const { Cell::new(false) };
    /// What `keep_displays` ends the app with.
    static LAST_TURN: RefCell<Option<LastTurn>> = const { RefCell::new(None) };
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

/// Watch the user's HID input and install the Viewer Pointer Portal's tap
/// once Accessibility is on: at launch, or as soon as the user turns it
/// on. Without it, a tap that listens to keys makes macOS ask for Input
/// Monitoring ("Keystroke Receiving") at launch. The Portal tap can't be
/// made without Accessibility anyway.
pub(super) fn watch_input() {
    static WATCHING: std::sync::Once = std::sync::Once::new();
    WATCHING.call_once(|| {
        crate::mac::real_input::watch();
        // macOS runs the last tap inserted at the head first, so the
        // Viewer Pointer Portal must be installed last.
        crate::mac::cursor_guard::install_tap();
        viewer_input::install_portal_tap();
    });
}

/// Start the shell: the menu bar icon, Peek, the Viewer and the guards.
pub(crate) async fn start(
    core: &Entity<Core>,
    reopen_setup: bool,
    cx: &mut AsyncApp,
) -> anyhow::Result<Entity<Shell>> {
    let (shell, weak, streams, phone_streams, mut native_events) = cx.update(|cx| {
        let mtm = MainThreadMarker::new().expect("main thread");
        let (events, native_events) = mpsc::unbounded::<Native>();
        native::set_sender(events);
        let icon = StatusIcon::install(mtm);
        native::watch_mouse();
        if crate::mac::ax::is_trusted() {
            watch_input();
        }
        native::watch_screens();
        native::watch_activations();
        native::watch_launches();
        crate::mac::activity::watch_session();
        crate::autonomy::sync_monitor(crate::autonomy::mode());
        crate::mac::cg::watch_display_changes();
        crate::mac::hang::watch();
        crate::mac::display::preload_serials();
        native::watch_colors();
        let accent = native::accent();
        crate::ui::theme::set_accent(accent);
        viewer_input::install();
        notify::install();
        notify::check();
        native::debug_appearance();

        let streams = Streams::new(cx);
        let phone_streams = core.read(cx).phone_streams.clone();
        let shell = cx.new(|cx| {
            cx.observe(core, |shell: &mut Shell, _, cx| shell.sync(cx))
                .detach();
            Shell::new(core.clone(), streams.clone(), phone_streams.clone(), icon)
        });
        // The Dock icon goes with the setup window.
        cx.on_window_closed({
            let shell = shell.downgrade();
            move |cx, id| {
                shell
                    .update(cx, |shell, cx| shell.window_closed(id, cx))
                    .ok();
            }
        })
        .detach();
        let weak = shell.downgrade();
        CURRENT.with(|c| *c.borrow_mut() = Some(shell.clone()));
        (shell, weak, streams, phone_streams, native_events)
    });

    let viewer_ns = open_panels(&shell, &weak, core, &streams, &phone_streams, cx).await?;

    cx.update(|cx| {
        let mtm = MainThreadMarker::new().expect("main thread");
        // macOS moves visible windows to a surviving display as their screen disappears.
        cx.on_app_quit(move |_| {
            native::order_out(&viewer_ns);
            async {}
        })
        .detach();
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
        install_quit_handlers(core, mtm, cx);
        cursor_guard(core, cx);
        // Permissions: the icon shows what's missing, and the setup window
        // opens by itself at launch. Checked often while the user is granting,
        // rarely after, to notice one being turned off.
        shell.update(cx, |shell, cx| {
            let status = shell.permissions;
            shell.record_permissions_seen(status);
            tracing::info!(
                "permissions at launch: screen={} (preflight={:?}), ax={} (preflight={:?})",
                status.screen,
                permissions::tcc_preflight_raw(Permission::ScreenRecording),
                status.accessibility,
                permissions::tcc_preflight_raw(Permission::Accessibility),
            );
            shell.icon.set_needs_setup(!status.complete());
            // Reopened from the setup window (`--setup`): finish setup with the agents.
            if !status.complete() || reopen_setup {
                shell.open_setup(cx);
            }
            shell.refresh_phones(cx);
        });
        spawn_permission_watcher(shell.downgrade(), cx);
        spawn_housekeeping_loop(shell.downgrade(), cx);
    });
    Ok(shell)
}

async fn open_panel_window<V: gpui::Render + 'static>(
    cx: &mut AsyncApp,
    what: &str,
    build: impl FnOnce(&mut gpui::Window, &mut App) -> Entity<V> + 'static,
) -> anyhow::Result<(gpui::WindowHandle<V>, Retained<NSWindow>)> {
    let handle = cx.open_window(panel_options(), build).await?;
    let ns = handle
        .update(cx, |_, window, _| native::ns_window(window))?
        .expect(what);
    Ok((handle, ns))
}

async fn open_card<V: gpui::Render + 'static>(
    cx: &mut AsyncApp,
    what: &str,
    keys: fn(&NSWindow),
    build: impl FnOnce(&mut gpui::Window, &mut App) -> Entity<V> + 'static,
) -> anyhow::Result<(gpui::WindowHandle<V>, Retained<NSWindow>)> {
    let (handle, ns) = open_panel_window(cx, what, build).await?;
    native::style_panel(&ns, native::LEVEL_POP_UP_MENU);
    native::own_shadow(&ns, Panel::Floating.margin());
    keys(&ns);
    Ok((handle, ns))
}

async fn open_notice<V: gpui::Render + 'static>(
    cx: &mut AsyncApp,
    what: &str,
    shell: &WeakEntity<Shell>,
    build: fn(WeakEntity<Shell>) -> V,
) -> anyhow::Result<(gpui::WindowHandle<V>, Retained<NSWindow>)> {
    let shell = shell.clone();
    open_card(
        cx,
        what,
        |ns| native::set_keyable(ns, false),
        move |_, cx| cx.new(|_| build(shell)),
    )
    .await
}

async fn open_panels(
    shell: &Entity<Shell>,
    weak: &WeakEntity<Shell>,
    core: &Entity<Core>,
    streams: &Entity<Streams>,
    phone_streams: &Entity<PhoneStreams>,
    cx: &mut AsyncApp,
) -> anyhow::Result<Retained<NSWindow>> {
    let sources = || {
        (
            weak.clone(),
            core.clone(),
            streams.clone(),
            phone_streams.clone(),
        )
    };
    let (peek, peek_ns) = open_panel_window(cx, "Peek window", {
        let (shell, core, streams, phones) = sources();
        move |window, cx| cx.new(|cx| Peek::new(shell, core, streams, phones, window, cx))
    })
    .await?;
    let (viewer, viewer_ns) = open_panel_window(cx, "Viewer window", {
        let (shell, core, streams, phones) = sources();
        move |window, cx| cx.new(|cx| Viewer::new(shell, core, streams, phones, window, cx))
    })
    .await?;
    let (card, card_ns) = open_card(cx, "Help Card window", native::set_keyable_while_typing, {
        let (shell, core, streams, phones) = sources();
        move |window, cx| cx.new(|cx| HelpCard::new(shell, core, streams, phones, window, cx))
    })
    .await?;
    let (report, report_ns) =
        open_notice(cx, "Bug Report Card window", weak, ReportCard::new).await?;
    let (resumed, resumed_ns) =
        open_notice(cx, "Resumed card window", weak, ResumedCard::new).await?;
    let (update_card, update_ns) =
        open_notice(cx, "Update card window", weak, UpdateCard::new).await?;
    let (device_card, device_card_ns) = open_card(
        cx,
        "Add Device card window",
        native::set_keyable_while_typing,
        {
            let (weak, core) = (weak.clone(), core.clone());
            move |window, cx| cx.new(|cx| DeviceCard::new(weak, core, window, cx))
        },
    )
    .await?;
    let (crash, crash_ns) = open_notice(cx, "crash card window", weak, CrashCard::new).await?;
    let (picker, picker_ns) = open_panel_window(cx, "Give menu window", {
        let weak = weak.clone();
        move |window, cx| cx.new(|cx| WindowPicker::new(weak, window, cx))
    })
    .await?;
    // Above the Help Card, whose Give a Window opens it too. Not at a
    // menu's level: a press on the Viewer's picture meanwhile closes it
    // (`viewer_input::set_menu_open`) rather than passing to AppKit.
    native::style_panel(&picker_ns, native::LEVEL_POP_UP_MENU + 1);
    native::own_shadow(&picker_ns, Panel::Popover.margin());
    native::set_keyable(&picker_ns, true);
    let (bar, bar_ns) = open_panel_window(cx, "Input Bar window", {
        let (weak, core) = (weak.clone(), core.clone());
        move |window, cx| cx.new(|cx| InputBar::new(weak, core, window, cx))
    })
    .await?;
    // A non-activating panel that never takes the keyboard: a click on its
    // Stop leaves the user's app in front. Just above the Red Glow, which
    // would tint its Stop.
    native::style_panel(&bar_ns, native::BORDER_LEVEL + 1);
    native::own_shadow(&bar_ns, Panel::Floating.margin());
    native::set_keyable(&bar_ns, false);
    native::style_panel(&peek_ns, native::LEVEL_POP_UP_MENU);
    native::own_shadow(&peek_ns, Panel::Floating.margin());
    native::style_panel(&viewer_ns, native::LEVEL_FLOATING);
    native::own_shadow(&viewer_ns, Panel::Floating.margin());
    // Peek never takes the keyboard from the user's app; neither panel
    // becomes the main window.
    native::set_keyable(&peek_ns, false);
    native::set_keyable(&viewer_ns, true);
    viewer_input::attach(&viewer_ns);
    let closing = viewer_ns.clone();
    shell.update(cx, |shell, cx| {
        shell.peek.attach(peek, peek_ns);
        shell.viewer = Some((viewer, viewer_ns));
        shell.card = Some((card, card_ns));
        shell.report_card = Some((report, report_ns));
        shell.device_card = Some((device_card, device_card_ns));
        shell.resumed_card = Some((resumed, resumed_ns));
        shell.crash_card = Some((crash, crash_ns));
        shell.update_card = Some((update_card, update_ns));
        shell.picker = Some((picker, picker_ns));
        shell.bar = Some((bar, bar_ns));
        Shell::check_aerospace(cx);
        Shell::check_spaces(cx);
        // Once the menu bar icon has its place, the crash card drops from it.
        if shell.crash.is_some() {
            shell.after(Duration::from_secs(1), cx, Shell::sync_card);
        }
    });
    Ok(closing)
}

/// An update opens the app again: the displays, their windows and the
/// agents' browsers wait for it.
fn keep_displays(core: Entity<Core>, app: AsyncApp) {
    // One turn of the main thread notes the displays, hands them over and
    // ends the app, so no change to them comes too late for the note.
    let last_turn = move |offer: Option<kept::Offer>| {
        let kept = offer.is_some_and(|offer| {
            let note = app.update(|cx| core.read(cx).note(crate::control::server::client_of));
            kept::hand_over(offer, note)
        });
        if kept || !dismiss_displays(&core, &app) {
            native::reply_terminate_now(true);
        }
    };
    LAST_TURN.with(|l| *l.borrow_mut() = Some(Box::new(last_turn)));
    std::thread::spawn(|| {
        crate::control::server::close_intake(QUIT_REQUESTS);
        crate::mac::recording::stop_all();
        let offer = kept::offer();
        native::main_runloop(move || {
            if let Some(last_turn) = LAST_TURN.with(|l| l.borrow_mut().take()) {
                last_turn(offer);
            }
        });
    });
}

/// Every display's windows go where Dismissal sends them, as if each display
/// were closed. It runs on its own thread: the AeroSpace CLI it calls
/// queries this app over AX. True when `reply_terminate` follows.
fn dismiss_displays(core: &Entity<Core>, app: &AsyncApp) -> bool {
    let plans: Vec<Item> = app.update(|cx| {
        core.read(cx)
            .displays
            .virtual_displays()
            .flat_map(dismissal::plan)
            .collect()
    });
    if plans.is_empty()
        && !crate::mac::recording::any_active()
        && !crate::mac::devtools::any_agents()
    {
        return false;
    }
    let main = main_screen_name();
    std::thread::spawn(move || {
        // A recording in progress is finished and saved first: writing the
        // video takes a moment.
        crate::mac::recording::stop_all();
        if !plans.is_empty() {
            dismissal::execute(&plans, main.as_deref());
        }
        // Left running, the agents' browser would take the user's Dock click
        // and links (ADR 0022). It may take seconds to quit.
        crate::mac::devtools::end_agents(true);
        native::reply_terminate(true);
    });
    true
}

/// A normal quit, the menu's or a logout's, tidies up as Dismissal would,
/// without asking: each window follows its Disposition. A crash leaves the
/// windows to macOS.
fn install_quit_handlers(core: &Entity<Core>, mtm: MainThreadMarker, cx: &mut App) {
    {
        // Nothing calls the quit off any more. True when `reply_terminate`
        // follows.
        let (core, app) = (core.clone(), cx.to_async());
        let tidy = Rc::new(move || {
            viewer_input::portal::shutdown();
            TIDIED.with(|t| t.set(true));
            if update::relaunches() {
                keep_displays(core.clone(), app.clone());
                return true;
            }
            dismiss_displays(&core, &app)
        });
        native::intercept_terminate(mtm, move || {
            // An update may call the quit off, and nothing can once `tidy`
            // has begun.
            let tidy_later = tidy.clone();
            let waits = update::begin_quit(move |goes| {
                if !goes || !tidy_later() {
                    native::reply_terminate(goes);
                }
            });
            waits || tidy()
        });
    }
    {
        let core = core.clone();
        // A fallback for a quit that skipped applicationShouldTerminate.
        cx.on_app_quit(move |cx| {
            viewer_input::portal::shutdown();
            // Finishes what the terminate handler hasn't, and does nothing
            // when it already has.
            crate::mac::recording::stop_all();
            // A Stop just before the quit is what the next launch reads.
            crate::autonomy::drain_saves();
            // Display identities, serials and the ledger queued to save.
            if !crate::state::store().settle(QUIT_SAVES) {
                tracing::warn!("state: queued saves still waiting at quit");
            }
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
            if !crate::mac::display::finish_releases(QUIT_RELEASES) {
                tracing::warn!("displays: a release still runs at quit");
            }
            crate::mac::claims::close(QUIT_CLAIMS);
            crate::web::delete_state();
            crate::crash::clean_quit();
            // Every display goes with the process: the log says so, as
            // each is a display change all apps handle.
            if !crate::mac::display::holder::keeps() {
                for id in core.read(cx).virtual_ids() {
                    crate::lifecycle::critical_note("released", id, "quit");
                }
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
pub(crate) static DEBUG_TICK_OFF: std::sync::atomic::AtomicBool =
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
            peek: PeekState::new(),
            viewer: None,
            card: None,
            card_shown: None,
            card_phone: None,
            reply_draft: None,
            card_input: false,
            card_placement: None,
            bar: None,
            bar_shown: false,
            reminded: HashMap::new(),
            watching_updates: false,
            working: false,
            creating: 0,
            viewer_display: None,
            viewer_phone: None,
            phone_discovering: false,
            phone_refresh_pending: false,
            phone_ticks: 0,
            launch_here: None,
            viewer_settled_at: Instant::now(),
            ended: HashSet::new(),
            review_lifetimes: HashMap::new(),
            viewer_open: false,
            viewer_generation: 0,
            viewer_kept: super::viewer_sidebar::Kept::default(),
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
            regather: super::regather::RegatherState::default(),
            space_moves: agent_screen_model::spaces::MoveTracker::default(),
            space_gathering: false,
            space_gather_again: false,
            space_epoch: std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
            asking_count: 0,
            permissions: permissions::last(),
            notifications: notify::Auth::Unknown,
            real_saved: None,
            loan_running: false,
            loan_lock_id: None,
            grant_emergency_seq: None,
            quiet_check: false,
            mode_opening: false,
            mode_opened: false,
            mode_waiting: None,
            mode_relook: false,
            mode_retry: agent_screen_model::autonomy::Retry::default(),
            tick_driving: false,
            front_opening: false,
            confirm: None,
            autonomy_seen: None,
            restoring: false,
            glow: GlowState::new(icon_yolo),
            colorsync: None,
            colorsync_busy: false,
            colorsync_error: None,
            setup: None,
            recordings: None,
            displays: None,
            dock_opens: super::DockOpens::default(),
            park_seen: Default::default(),
            app_notes_seen: crate::state::store().app_notes_revision(),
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
            update_card: None,
            update_notice: agent_screen_model::update::Notice::new(update::load_told()),
            update_card_shown: false,
            reports: crate::reports::load(),
            perm_wait: PermissionWait::default(),
            previews: Previews::default(),
            permissions_seen: crate::state::store().get().unwrap_or_default(),
            debug_menu_at: None,
            debug_phone: None,
            setup_shown_for: None,
            agents: None,
            agents_busy: None,
            agent_errors: Vec::new(),
            connect_after_probe: false,
            window_counts: HashMap::default(),
            settings_displays: Vec::new(),
            snippet_copied: None,
            prompt_copied: false,
            prompt_shown: false,
            tools_never: native::tools_last_loaded().is_none(),
            registered: Vec::new(),
            location: crate::mac::relocate::location(),
            moving: setup::MoveStep::Idle,
            reset: setup::ResetStep::Idle,
        }
    }

    /// Quit. The tidy-up runs in the quit hook, so logout gets it too.
    pub(super) fn quit(&mut self, cx: &mut Context<Self>) {
        self.hide_peek(cx);
        self.peek.stop();
        native::quit();
    }
}
