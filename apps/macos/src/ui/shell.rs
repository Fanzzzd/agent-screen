//! The shell around the Agent Displays: the menu bar icon, Peek, the
//! Viewer, Dismissal and Handover, and the guards that keep the user's
//! cursor and AeroSpace workspaces off Agent Displays.

use super::crash_card::{self, CrashCard};
use super::device_card::{self, DeviceCard};
use super::displays::Displays;
use super::help_card::{self, HelpCard};
use super::input_bar::{self, InputBar};
use super::peek::{self, Peek};
use super::pointer;
use super::recordings::Recordings;
use super::report_card::{self, ReportCard};
use super::resumed_card::{self, ResumedCard};
use super::setup::{self, Setup};
use super::stream::Streams;
use super::update_card::{self, UpdateCard};
use super::viewer::{self, Sheet, Viewer, WindowMenu};
use super::window_picker::{self, WindowPicker};
use crate::core::Core;
use crate::dismissal::{self, Item};
use crate::i18n::t;
use crate::mac::aerospace::{self, AeroSpace};
use crate::mac::native::{self, MenuAction, Native, StatusIcon};
use crate::mac::notify::Note;
use crate::mac::permissions::{self, Permission};
use crate::mac::{app, assist, ax, cg, menubar, notify, update, viewer_input, windows};
use crate::model::{DEFAULT_SIZE, DisplayId, EndReason, GivenBack, Rect, WindowTarget};
use crate::phone::stream::PhoneStreams;
use crate::phone::{self, ActionKind, ActionRequest};
use agent_screen_model::access::Authority;
use agent_screen_model::card;
use agent_screen_model::glow::{self, Glow};
use agent_screen_model::peek as peek_intent;
use agent_screen_model::phone::{PhoneCard, PhoneId, PhoneKey, ViewerGesture};
use agent_screen_model::report::{Filed, Filing, Reports, Via};
use agent_screen_model::request::{
    Answer, Ask, Kind, NamedWindow, REPLY_CHARS, RequestId, Unanswered,
};
use agent_screen_model::takeover_end::{Notice, Notices};
use agent_screen_model::wallpaper::Choice;
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    AnyView, App, AppContext, AsyncApp, Bounds, Context, Entity, IntoElement, ParentElement,
    Render, SharedString, Styled, Task, TitlebarOptions, WeakEntity, Window,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions, div, point,
    px, size,
};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::NSWindow;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Run `f` on the shell once the current update is done. Views call this
/// from their listeners, since the shell in turn updates the views.
pub fn tell(
    shell: &WeakEntity<Shell>,
    cx: &mut App,
    f: impl FnOnce(&mut Shell, &mut Context<Shell>) + 'static,
) {
    let shell = shell.clone();
    cx.defer(move |cx| {
        let _ = shell.update(cx, f);
    });
}

/// The user pressed "Let the agent continue" for display `display` in
/// `window`: it becomes key, as Agent Screen takes the front with it, and
/// the actions waiting there for the user to leave an app run now.
pub fn let_continue(
    shell: &WeakEntity<Shell>,
    display: DisplayId,
    window: &gpui::Window,
    cx: &mut App,
) {
    let Some(ns) = crate::mac::native::ns_window(window) else {
        return;
    };
    crate::mac::native::make_key(&ns);
    let number = ns.windowNumber() as u32;
    tell(shell, cx, move |shell, cx| {
        crate::control::front_hold::press(shell.core.clone(), display, number, cx);
    });
}

thread_local! {
    /// Windows already went back before quitting.
    static TIDIED: Cell<bool> = const { Cell::new(false) };
}

thread_local! {
    /// The shell lives as long as the app.
    static CURRENT: std::cell::RefCell<Option<Entity<Shell>>> = const { std::cell::RefCell::new(None) };
}

/// The running shell, for debug control methods.
/// The name kept for a client that didn't say its name. It is stored and
/// logged as is; the UI shows it through `shown_client`.
pub const UNNAMED_CLIENT: &str = "An agent";

/// A client's name as the UI shows it, in the UI's language.
pub fn shown_client(name: &str) -> String {
    if name == UNNAMED_CLIENT {
        t("An agent", "Agent").to_string()
    } else {
        name.to_string()
    }
}

/// `Shell::agents_busy` for a Connect of every detected client.
const ALL_CLIENTS: &str = "all";

/// Tests: the session whose display may become the stage (`open_stage`).
const STAGE_SESSION: &str = "stage";

/// Where the Agents section reads and writes clients' configs: the home
/// AGENTSCREEN_AGENTS_HOME names in a build with test hooks, so a test
/// never touches the user's configs; otherwise this user's.
fn agents_env() -> agent_screen_mcp::install::Env {
    use agent_screen_mcp::install::Env;
    match agents_test_home() {
        Some(home) => Env::for_home(home),
        None => Env::current(),
    }
}

fn agents_test_home() -> Option<std::path::PathBuf> {
    agents_home_for(
        crate::control::debug_methods(),
        std::env::var_os("AGENTSCREEN_AGENTS_HOME"),
    )
}

/// The registry clients whose sessions loaded the tools from this app
/// process: "Live now". A time saved by an earlier run says nothing about
/// a connection now.
fn live_clients(agent_ready: &[String]) -> Vec<&'static str> {
    agent_ready
        .iter()
        .filter_map(|name| agent_screen_mcp::install::client_for_info(name).map(|c| c.id))
        .collect()
}

/// The test home: only with test hooks, and only a named, absolute one.
fn agents_home_for(hooks: bool, home: Option<std::ffi::OsString>) -> Option<std::path::PathBuf> {
    let home = std::path::PathBuf::from(home.filter(|h| !h.is_empty())?);
    (hooks && home.is_absolute()).then_some(home)
}

pub fn current() -> Option<WeakEntity<Shell>> {
    CURRENT.with(|c| c.borrow().as_ref().map(Entity::downgrade))
}

// Shell policy seams accept observed geometry/events and return render effects.
// Tests drive these same functions without constructing a panel or app.
fn peek_activation(
    intent: &mut peek_intent::Intent,
    event: &Native,
    pointer: peek_intent::Pointer,
    now: u64,
) -> peek_intent::Effect {
    intent.pointer(pointer, now, peek_intent::Timing::default());
    match event {
        Native::IconPressed { gesture } => {
            intent.press(*gesture);
            peek_intent::Effect::None
        }
        Native::IconClicked {
            right: false,
            mouse: true,
        } => intent.release(true),
        Native::IconClicked {
            right: false,
            mouse: false,
        } => intent.activate(),
        _ => peek_intent::Effect::None,
    }
}

fn peek_outside_press(
    intent: &mut peek_intent::Intent,
    pointer: peek_intent::Pointer,
    hit: peek_intent::Pointer,
    now: u64,
) -> peek_intent::Effect {
    intent.pointer(pointer, now, peek_intent::Timing::default());
    intent.outside_press(hit)
}

fn peek_timer_effect(
    intent: &mut peek_intent::Intent,
    timer: peek_intent::Timer,
    pointer: peek_intent::Pointer,
    now: u64,
    allowed: bool,
) -> peek_intent::Effect {
    if !allowed {
        intent.cancel_timer();
        return peek_intent::Effect::None;
    }
    intent.pointer(pointer, now, peek_intent::Timing::default());
    intent.fire(timer, now)
}

/// A hover hint.
struct Hint(SharedString);

impl Render for Hint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // The same dark bubble in light and dark mode, like a macOS tooltip
        // over media.
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(6.))
            .max_w(px(360.))
            .bg(gpui::black().opacity(0.85))
            .text_size(px(12.))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(gpui::white())
            .child(self.0.clone())
    }
}

/// How long the pointer rests on a control before its hint shows.
pub const HINT_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

/// The repository's bug report form, which asks for the diagnostics.
const REPORT_FORM: &str =
    "https://github.com/Fanzzzd/agent-screen/issues/new?template=bug_report.yml";

/// Hints over thumbnails wait longer, so scanning the tiles shows none.
pub const TILE_HINT_DELAY: std::time::Duration = std::time::Duration::from_millis(800);

pub fn hint(text: impl Into<SharedString>, cx: &mut App) -> AnyView {
    cx.new(|_| Hint(text.into())).into()
}

/// A window being dragged by its title bar, from the user's desktop.
struct Drag {
    target: WindowTarget,
    frame: Rect,
    last_check: Instant,
}

pub struct Shell {
    core: Entity<Core>,
    /// Where the next Give or Take Back menu opens, in global top-left
    /// points, for `debugShow`: the pointer's place otherwise.
    pub debug_menu_at: Option<(f64, f64)>,
    /// The phone `debugShow phone-viewer` opens, from its `phoneId`;
    /// the first connected phone without one.
    pub debug_phone: Option<PhoneId>,
    /// The Input Queue's executor (ADR 0013): the pointer and front app at
    /// grant start, whether a loan runs, and whether cleanup after a grant
    /// is under way.
    real_saved: Option<crate::mac::real_input::Saved>,
    loan_running: bool,
    restoring: bool,
    /// The first loan of a grant waits for the user's hand to rest; a
    /// check is set for the moment it will have.
    quiet_check: bool,
    /// A look at the hands for a grant the Autonomy Mode may open is under
    /// way; when the open grant was opened by the mode; and the monitor's
    /// faster sampling while a request waits for the mode (ADR 0025).
    mode_opening: bool,
    mode_opened: bool,
    /// Tracks Auto's `LEAD_MS` warning from the moment the Armed Red Glow is
    /// confirmed visible on every user screen.
    auto_lead: glow::ArmedLead,
    mode_waiting: Option<crate::mac::activity::Waiting>,
    /// A next look for the mode is scheduled (`relook_mode`): one at a
    /// time, however often the queue is driven meanwhile.
    mode_relook: bool,
    /// When the mode may try again after a blocker: no drive starts an
    /// attempt sooner (`autonomy::Retry`).
    mode_retry: agent_screen_model::autonomy::Retry,
    /// The once-a-second tick is driving the queue now
    /// (`DEBUG_TICK_OFF`).
    tick_driving: bool,
    /// A look at the hands for a front hold the mode may start.
    front_opening: bool,
    /// The one inline confirmation Settings shows (YOLO, Allow agents on
    /// your screens, No restrictions, Restart to Update); the glow preview
    /// Settings asked for, with its caption; the icon's red as last drawn.
    confirm: Option<agent_screen_model::settings::Confirm>,
    glow_caption: bool,
    icon_yolo: bool,
    autonomy_seen: Option<AutonomySeen>,
    /// The Red Glow's state as last shown, and a preview `debugShow` asked
    /// for with its number, which its timer ends unless a newer one came.
    glow: Glow,
    glow_preview: Option<(Glow, u64)>,
    glow_previews: u64,
    /// When `debugShow input-bar-stop` pressed Stop, and how long the glow
    /// then took to go, for `debugGlow`.
    glow_stop_at: Option<Instant>,
    glow_stop_to_off: Option<Duration>,
    /// How long the last cleanup took to put the pointer and front back.
    glow_restore: Option<Duration>,
    streams: Entity<Streams>,
    phone_streams: Entity<PhoneStreams>,
    icon: StatusIcon,
    peek: Option<(WindowHandle<Peek>, Retained<NSWindow>)>,
    viewer: Option<(WindowHandle<Viewer>, Retained<NSWindow>)>,
    card: Option<(WindowHandle<HelpCard>, Retained<NSWindow>)>,
    /// The Give menu, a panel with a search field.
    picker: Option<(WindowHandle<WindowPicker>, Retained<NSWindow>)>,
    /// Where the open Give menu hangs from: its top-left corner, in Cocoa
    /// screen points.
    picker_at: Option<(f64, f64)>,
    /// The Viewer had the keyboard when the Give menu opened: it gets it
    /// back when the menu closes on a pick or Escape.
    picker_from_viewer: bool,
    /// When the Give menu last closed, and for which display: a click on
    /// its button that closed it doesn't open it again.
    picker_closed: Option<(DisplayId, Instant)>,
    /// The display the Help Card shows, whether for a Window or Control
    /// Request, which have no picture, and whether a Help Request's agent
    /// understands Continue, Reply and Give a Window: each sets its height.
    card_shown: Option<(DisplayId, bool, bool)>,
    /// Pending connected-phone access request currently shown on the Help Card.
    /// What the Help Card shows for a phone, when it shows one.
    card_phone: Option<PhoneCard>,
    /// A reply too long to send from a notification: the card opens its
    /// field with it once it shows that Help Request.
    reply_draft: Option<(DisplayId, RequestId, String)>,
    card_input: bool,
    /// Where the card's window goes, last time it was placed or fitted.
    card_frame: Option<NSRect>,
    /// The Bug Report Card (ADR 0024), and the report it shows.
    report_card: Option<(WindowHandle<ReportCard>, Retained<NSWindow>)>,
    report_shown: Option<report_card::Shown>,
    /// The card shows the whole report, not just its title.
    report_expanded: bool,
    /// The Resumed card (ADR 0027), the notices it shows in turn, and
    /// whether it shows.
    resumed_card: Option<(WindowHandle<ResumedCard>, Retained<NSWindow>)>,
    notices: Notices,
    resumed_card_shown: bool,
    /// The Add Device card, whether the user opened it, and whether it shows.
    device_card: Option<(WindowHandle<DeviceCard>, Retained<NSWindow>)>,
    device_card_wanted: bool,
    device_card_shown: bool,
    /// Counts wallpaper picks, so a pick made while the displays still get
    /// the last one stops that (`show_wallpaper`).
    wallpaper_turn: u64,
    /// The crash card (issue #379), the crash it offers and whether it
    /// shows. A preview's crash is not on disk: Report… and Dismiss leave
    /// the real one alone.
    crash_card: Option<(WindowHandle<CrashCard>, Retained<NSWindow>)>,
    crash: Option<agent_screen_model::crash::Record>,
    crash_card_shown: bool,
    crash_preview: bool,
    /// The Update card (ADR 0012), what it shows, and whether it shows.
    update_card: Option<(WindowHandle<UpdateCard>, Retained<NSWindow>)>,
    update_notice: agent_screen_model::update::Notice,
    update_card_shown: bool,
    /// Bug reports: the user's setting and consent, what waits for it and
    /// what was opened.
    pub reports: Reports,
    /// Reports `debugShow` queued: Open on GitHub drops them unopened.
    report_previews: HashSet<u64>,
    /// The Input Bar, and whether it shows.
    bar: Option<(WindowHandle<InputBar>, Retained<NSWindow>)>,
    bar_shown: bool,
    /// When the user was last told where an app's windows are, by pid.
    reminded: HashMap<i32, Instant>,
    /// A downloaded update waits for no Agent Display to be open.
    watching_updates: bool,

    peek_shown: bool,
    /// Some display is in use: the icon's front screen is filled.
    working: bool,
    /// Displays being made for "+", each a waiting tile in Peek.
    creating: usize,
    /// Peek's card while it slides: where it ends, and which slide.
    slide_card: Option<NSRect>,
    peek_slides: u64,
    peek_intent: peek_intent::Intent,
    peek_clock: Instant,
    peek_timer: Option<peek_intent::Timer>,
    /// Cancels a queued native show without cancelling a visible resize.
    peek_native_generation: Rc<Cell<u64>>,
    /// Hover as AppKit and GPUI report it. An exit can go unreported (Peek
    /// ordered out under the pointer, a menu tracking), so Peek decides to
    /// stay by where the pointer is; see `pointer_over`.
    over_icon: bool,
    over_card: bool,
    peek_generation: u64,
    /// Counts Peek's reminders of where an app's windows are.
    remind_seq: u64,
    watch_generation: u64,
    /// No hover Peek until then: the pointer is still on its way.
    settle_until: Option<Instant>,

    viewer_display: Option<DisplayId>,
    viewer_phone: Option<PhoneId>,
    phone_discovering: bool,
    phone_refresh_pending: bool,
    phone_ticks: u64,
    /// The display new windows go to after the user typed in a launcher
    /// while working in the Viewer, and until when.
    launch_here: Option<(DisplayId, std::time::Instant)>,
    /// When the Viewer's open animation lands.
    viewer_settled_at: Instant,
    /// Displays known to have ended, to notice one ending.
    ended: HashSet<DisplayId>,
    viewer_open: bool,
    viewer_generation: u64,
    /// Where the card rests, so it comes back where the user dragged it.
    resting: Option<NSRect>,

    /// Virtual Agent Displays known to the shell (used for Peek, Viewer,
    /// `user_screens`, AeroSpace guard, and drag-out). Physical User Displays
    /// are excluded so the user's own screen is never treated as an Agent Display.
    known: HashSet<DisplayId>,
    /// All registered displays (virtual and user), for clearing notifications
    /// and pointer state when any display leaves.
    known_all: HashSet<DisplayId>,
    /// Where the icon last stood on the user's screen, for while macOS
    /// draws it in an Agent Display's menu bar.
    icon_home: Cell<Option<NSRect>>,
    /// Tests: an Agent Display that stands in for the user's screen, so
    /// panels open where the user can't see them.
    stage: Option<DisplayId>,
    drag: Option<Drag>,
    /// Where the left button went down, until the first drag event.
    drag_from: Option<(f64, f64)>,
    drop_hover: bool,
    /// AeroSpace workspaces pinned to a monitor number an Agent Display took.
    conflicts: Vec<(String, String)>,
    /// Whether AeroSpace leaves Agent Displays alone; None without AeroSpace.
    aerospace: Option<aerospace::Ignoring>,
    guard_generation: u64,
    /// The latest display change's regather; an older one stops.
    regather_generation: u64,
    /// The regather that runs, if one does.
    regather_running: Option<u64>,
    /// Moves of stray windows to their display's Space asked so far.
    space_moves: agent_screen_model::spaces::MoveTracker,
    /// A look for windows on hidden Spaces runs, and whether another
    /// should follow it.
    space_gathering: bool,
    space_gather_again: bool,
    /// Bumped on every Space or screen change so in-flight Space moves
    /// abort instead of submitting against a stale Space snapshot.
    space_epoch: std::sync::Arc<std::sync::atomic::AtomicU64>,
    asking_count: usize,
    /// Screen Recording and Accessibility, as last checked.
    permissions: permissions::Status,
    /// Whether macOS lets Agent Screen notify.
    notifications: notify::Auth,
    /// The ColorSync helper (ADR 0009), as the last run found it; None
    /// before the first, 10 s after launch.
    colorsync: Option<crate::mac::colorsync::Helper>,
    /// Setting it up is running.
    colorsync_busy: bool,
    colorsync_error: Option<String>,
    /// Test hook: the setup window shows both permissions missing.
    setup_preview: bool,
    setup: Option<WindowHandle<Setup>>,
    recordings: Option<WindowHandle<Recordings>>,
    /// The Displays window, while it is open.
    displays: Option<WindowHandle<Displays>>,
    /// The side setting and Universal Control's side as Settings and the
    /// Displays window last showed them.
    park_seen: (
        agent_screen_model::arrangement::ParkSetting,
        Option<agent_screen_model::arrangement::Side>,
    ),
    /// The agents whose MCP servers loaded the tools, first to last.
    agent_ready: Vec<String>,
    /// The client that last loaded the tools, in this run or an earlier
    /// one, and when.
    tools_last: Option<(String, f64)>,
    /// The permission whose pane the user was sent to.
    waiting: Option<Permission>,
    /// When the user was sent there.
    waiting_since: Option<std::time::Instant>,
    /// The pane has been open a while, Agent Screen is in its list, and
    /// macOS still says no: the helper asks to add it again.
    still_off: bool,
    /// `debugShow setup-still-off`: the preview shows that note.
    preview_still_off: bool,
    /// Screen Recording came on while running and capture still fails.
    restart: bool,
    /// Every agent client found on this Mac, or with Agent Screen in its
    /// config, and its state; None until the first probe.
    agents: Option<
        Vec<(
            &'static agent_screen_mcp::install::Client,
            agent_screen_mcp::install::State,
        )>,
    >,
    /// The client a Connect or Disconnect runs for, or `ALL_CLIENTS`.
    agents_busy: Option<&'static str>,
    /// The last failure of each client's Connect or Disconnect.
    agent_errors: Vec<(&'static str, String)>,
    /// The menu's Connect Agents waits for the probe.
    connect_after_probe: bool,
    /// `debugShow setup-agents-…`: rows made up for the surface named.
    agents_preview: Option<&'static str>,
    /// `debugShow setup-update-pending`: an update as if downloaded, which
    /// Restart never installs; `setup-attention`: notifications as denied.
    update_preview: bool,
    notifications_preview: bool,
    /// The last window counts per display, for Settings' Overview, and the
    /// Agent Displays it last showed.
    window_counts: std::collections::HashMap<DisplayId, usize>,
    settings_displays: Vec<setup::LiveDisplay>,
    snippet_copied: Option<agent_screen_mcp::install::Snippet>,
    prompt_copied: bool,
    /// The test prompt showed in this run: it turns green, not away, once
    /// an agent loads the tools.
    prompt_shown: bool,
    /// No agent had loaded the tools before this run.
    tools_never: bool,
    /// A late check of Screen Recording is pending.
    rechecking: bool,
    /// The missing permissions and reopen state an agent's call last
    /// opened the setup window for.
    setup_shown_for: Option<(Vec<Permission>, bool)>,
    /// Clients whose config runs this copy of Agent Screen, read when the
    /// setup window opens and after a Connect: not on every tick.
    registered: Vec<&'static str>,
    /// Where the bundle runs from, read at launch: a temporary place shows
    /// the Move to Applications banner.
    location: agent_screen_model::location::Location,
    /// `debugShow setup-temp-location…`: the banner as from the disk
    /// image, without moving anything.
    location_preview: bool,
    moving: setup::MoveStep,
    reset: setup::ResetStep,
    /// `debugShow setup-reset-…`: Reset & Reopen does nothing.
    reset_preview: bool,
}

/// Pixel size a thumbnail needs: twice its width in points, for Retina.
fn thumbnail_pixels(display: (f64, f64)) -> (u32, u32) {
    let width = peek::TILE_WIDTH as f64 * 2.0;
    (width as u32, (width * display.1 / display.0) as u32)
}

/// Pixel size a display is captured at.
fn pixels(display: (f64, f64)) -> (u32, u32) {
    ((display.0 * 2.0) as u32, (display.1 * 2.0) as u32)
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
}

fn contains(r: NSRect, (x, y): (f64, f64)) -> bool {
    x >= r.origin.x
        && x <= r.origin.x + r.size.width
        && y >= r.origin.y
        && y <= r.origin.y + r.size.height
}

fn intersects(a: NSRect, b: NSRect) -> bool {
    a.origin.x < b.origin.x + b.size.width
        && b.origin.x < a.origin.x + a.size.width
        && a.origin.y < b.origin.y + b.size.height
        && b.origin.y < a.origin.y + a.size.height
}

/// Back to a menu bar app, out of the Dock. A regular app also takes part
/// in each display's menu bar: with six displays, display changes kept its
/// main thread busy in AppKit's menu bar code too, up to 880 ms at a time.
fn leave_dock(cx: &mut App) {
    cx.set_activation_policy(gpui::ActivationPolicy::Accessory);
}

/// `card` scaled down to fit inside `target`, centered on it: where a
/// morph starts or ends.
fn fit_into(card: NSRect, target: NSRect) -> NSRect {
    let scale = (target.size.width / card.size.width).min(target.size.height / card.size.height);
    let (w, h) = (card.size.width * scale, card.size.height * scale);
    rect(
        target.origin.x + (target.size.width - w) / 2.0,
        target.origin.y + (target.size.height - h) / 2.0,
        w,
        h,
    )
}

/// `card` moved into `screen` as far as it fits. A card taller than the
/// screen keeps its header, at the top, in view.
fn keep_inside(card: NSRect, screen: NSRect) -> NSRect {
    let (w, h) = (card.size.width, card.size.height);
    let right = screen.origin.x + screen.size.width;
    let top = screen.origin.y + screen.size.height;
    let x = card.origin.x.min(right - w).max(screen.origin.x);
    let y = card.origin.y.max(screen.origin.y).min(top - h);
    rect(x, y, w, h)
}

fn offset(r: NSRect, dy: f64) -> NSRect {
    rect(r.origin.x, r.origin.y + dy, r.size.width, r.size.height)
}

/// The Input Bar's distance from the bottom of the screen's visible area.
const BAR_MARGIN: f64 = 24.0;

/// No queue card is shorter: a bad measurement can't shrink it away.
const MIN_QUEUE_HEIGHT: f32 = 200.0;

/// The tallest the queue card gets on a screen whose visible area is
/// `visible`: it stays clear of the Input Bar at the bottom.
fn queue_max_height(visible: NSRect) -> f32 {
    let bar = f64::from(input_bar::size().1);
    (visible.size.height - 6.0 - BAR_MARGIN - bar - 16.0).clamp(240.0, 640.0) as f32
}

fn panel_options() -> WindowOptions {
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
/// Monitoring ("Keystroke Receiving") at launch, and a request for Screen
/// Recording waits behind that prompt without putting Agent Screen in its
/// list. The press tap can't be made without Accessibility anyway.
fn watch_input() {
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
    super::theme::set_accent(accent);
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
    native::own_shadow(&card_ns, super::theme::PANEL_MARGIN);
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
    native::own_shadow(&report_ns, super::theme::PANEL_MARGIN);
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
    native::own_shadow(&resumed_ns, super::theme::PANEL_MARGIN);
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
    native::own_shadow(&update_ns, super::theme::PANEL_MARGIN);
    native::set_keyable(&update_ns, false);
    let device_card = {
        let weak = weak.clone();
        let core = core.clone();
        cx.open_window(panel_options(), move |window, cx| {
            cx.new(|cx| DeviceCard::new(weak, core, window, cx))
        })?
    };
    let device_card_ns = device_card
        .update(cx, |_, window, _| native::ns_window(window))?
        .expect("Add Device card window");
    native::style_panel(&device_card_ns, native::LEVEL_POP_UP_MENU);
    native::own_shadow(&device_card_ns, super::theme::PANEL_MARGIN);
    native::set_keyable_while_typing(&device_card_ns);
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
    native::own_shadow(&crash_ns, super::theme::PANEL_MARGIN);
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
    native::own_shadow(&picker_ns, super::theme::PANEL_MARGIN);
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
    native::own_shadow(&bar_ns, super::theme::PANEL_MARGIN);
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
    native::own_shadow(&viewer_ns, super::theme::PANEL_MARGIN);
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

fn spawn_permission_watcher(checked: WeakEntity<Shell>, cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            let (fast, complete) = checked
                .update(cx, |shell, _| {
                    (
                        shell.setup.is_some() || assist::is_shown(),
                        shell.permissions.complete(),
                    )
                })
                .unwrap_or((false, false));
            let wait = if fast {
                400
            } else if complete {
                10_000
            } else {
                2_000
            };
            cx.background_executor()
                .timer(Duration::from_millis(wait))
                .await;
            // Both ask WindowServer, which can keep them waiting a second.
            let (now, settings) = cx
                .background_spawn(async move { (permissions::status(), fast.then(assist::look)) })
                .await;
            if checked
                .update(cx, |shell, cx| shell.check_permissions(now, settings, cx))
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
}

/// Windows come and go without telling us; recount once a second while Peek
/// or the Viewer shows the counts. When completely idle (no displays, no
/// visible panels, no active Input Queue work), back off to 5 s so the idle
/// app wakes rarely; Core notifications still wake sync immediately.
fn spawn_housekeeping_loop(counted: WeakEntity<Shell>, cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| {
        loop {
            let active = counted
                .update(cx, |shell, cx| {
                    let core = shell.core.read(cx);
                    !core.displays.list.is_empty()
                        || shell.peek_shown
                        || shell.viewer_open
                        || shell.loan_running
                        || shell.restoring
                        || core.input_queue.queue.grant().is_some()
                        || core.input_queue.queue.pending_end().is_some()
                        || core.input_queue.queue.waiting().next().is_some()
                        || !crate::mac::real_input::watching()
                })
                .unwrap_or(false);
            cx.background_executor()
                .timer(Duration::from_secs(if active { 1 } else { 5 }))
                .await;
            if counted
                .update(cx, |shell, cx| {
                    shell.core.update(cx, |core, cx| {
                        // Not short-circuited: both note what changed.
                        let ticked = core.input_queue.tick();
                        if core.input_queue.waiting_changed() | ticked {
                            cx.notify();
                        }
                    });
                    shell.tick_driving = true;
                    shell.drive_queue(cx);
                    shell.tick_driving = false;
                    shell.front_by_mode(cx);
                    shell.refresh_counts(cx);
                    if shell.icon_rect().is_some() {
                        shell.icon.keep_place();
                    }
                    // A Review Display closes once its last window goes,
                    // whenever that happens, and so does the Transit
                    // Display, whose windows' apps may quit or close them.
                    let displays = &shell.core.read(cx).displays;
                    if displays.transit.display.is_some()
                        || displays.list.iter().any(|d| d.is_ended())
                    {
                        shell.core.update(cx, |core, cx| core.sweep_ended(cx));
                    }
                    // The front app on the display can change any time.
                    shell.refresh_menu_bar(cx);
                    if shell.peek_shown || shell.viewer_open {
                        shell.streams.update(cx, |s, cx| s.refresh_filters(cx));
                    }
                    shell.phone_ticks = shell.phone_ticks.wrapping_add(1);
                    if shell.phone_ticks.is_multiple_of(5) {
                        shell.refresh_phones(cx);
                    }
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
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
            phone_refresh_pending: false,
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
            waiting: None,
            waiting_since: None,
            still_off: false,
            preview_still_off: false,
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
    fn native(&mut self, event: Native, cx: &mut Context<Self>) {
        if TIDIED.with(Cell::get) {
            self.peek_intent.stop();
        }
        if self.peek_intent.stopped()
            && matches!(
                &event,
                Native::IconHover(_) | Native::IconPressed { .. } | Native::IconClicked { .. }
            )
        {
            return;
        }
        match event {
            event @ Native::IconPressed { .. } => {
                let (pointer, now) = (self.peek_pointer(), self.peek_now());
                peek_activation(&mut self.peek_intent, &event, pointer, now);
                self.schedule_peek_timer(cx);
            }
            Native::IconHover(over) => {
                // Before the menu opens; AeroSpace may have changed since.
                if over && !self.over_icon {
                    self.check_aerospace(cx);
                }
                self.over_icon = over;
                self.hover_changed(cx);
            }
            Native::IconClicked { right: true, .. } => {
                self.peek_intent.release(false);
                self.hide_peek(cx);
                self.status_menu(cx);
            }
            Native::IconClicked { right: false, .. } if !self.permissions.complete() => {
                self.hide_peek(cx);
                self.open_setup(cx);
            }
            event @ Native::IconClicked { right: false, .. } => {
                let (pointer, now) = (self.peek_pointer(), self.peek_now());
                let effect = peek_activation(&mut self.peek_intent, &event, pointer, now);
                self.apply_peek_effect(effect, cx);
                // A deliberate open/pin can take keys; hover never does.
                if effect == peek_intent::Effect::Show
                    && self.peek_shown
                    && let Some((peek, window)) = self.peek.clone()
                {
                    native::make_key(&window);
                    let _ = peek.update(cx, |peek, window, cx| {
                        peek.focused = None;
                        peek.keys = true;
                        window.focus(&peek.focus, cx);
                        cx.notify();
                    });
                }
            }
            Native::MouseDown { x, y } => {
                // The status button captures its own down. A monitor must
                // never dismiss it before that same gesture's release.
                let on_icon = self.icon.frame().is_some_and(|f| contains(f, (x, y)));
                let on_card = self
                    .peek
                    .as_ref()
                    .filter(|_| self.peek_shown)
                    .is_some_and(|(_, w)| contains(native::frame(w), (x, y)));
                let (pointer, now) = (self.peek_pointer(), self.peek_now());
                let effect = peek_outside_press(
                    &mut self.peek_intent,
                    pointer,
                    peek_intent::Pointer {
                        icon: on_icon,
                        peek: on_card,
                    },
                    now,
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
            Native::LeftDown { x, y } => self.drag_began((x, y)),
            Native::LeftDragged { x, y } => self.drag_moved((x, y), cx),
            Native::LeftUp { x, y } => {
                if !self.icon.frame().is_some_and(|f| contains(f, (x, y))) {
                    self.peek_intent.release(false);
                    self.hover_changed(cx);
                }
                self.drag_ended((x, y), cx);
            }
            Native::Menu(action) => self.menu(action, cx),
            Native::UserTookInput => self.user_took_input(cx),
            Native::SessionPaused(why) => self.session_paused(why, cx),
            Native::StopChord => self.stop_autonomy(crate::autonomy::Source::Chord, cx),
            Native::GraceOver => {
                // An armed grant, even one Allow made the user's.
                if self
                    .core
                    .read(cx)
                    .input_queue
                    .queue
                    .grant()
                    .is_some_and(|g| g.armed)
                {
                    crate::mac::activity::interrupted();
                    log::info!("autonomy: YOLO's grace is over; the grant ends");
                    self.revoke_input(cx);
                }
            }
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
            Native::ScreenTouched { display } => {
                self.core
                    .update(cx, |core, cx| core.user_touched(display, cx));
            }
            Native::ViewerInput { display, held } => {
                self.core
                    .update(cx, |core, _| core.viewer_input(display, held));
            }
            Native::LauncherTyped => self.launcher_typed(cx),
            Native::Activated { pid, previous } => self.activated(pid, previous, cx),
            Native::UserClicked { x, y } => self.user_clicked((x, y), cx).detach(),
            Native::UpdateReady => self.update_ready(cx),
            Native::MenuBarClick { display, x } => self.menu_bar(display, x, cx),
            // A press in the Viewer: it takes the keyboard, as a click there
            // does.
            Native::PressOutsideMenu => {
                self.picker_from_viewer = true;
                self.close_picker(true, cx);
            }
            Native::ScreensChanged => {
                self.space_epoch
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let shown = self.sync_glow_result(cx);
                if !self.loan_running
                    && !shown.covered
                    && self.core.read(cx).input_queue.queue.mode_grant().is_some()
                {
                    log::warn!(
                        "autonomy: the Red Glow lost coverage on screen change; ending grant"
                    );
                    self.mode_blocked(agent_screen_model::autonomy::Blocker::Glow, cx);
                    self.revoke_input(cx);
                }
                self.core.update(cx, |core, cx| {
                    core.repark(cx);
                    core.hold_modes(cx);
                    core.relabel();
                    core.read_uc(cx);
                });
                self.streams.update(cx, |s, cx| s.restart_misrouted(cx));
                self.schedule_guard(cx);
                self.schedule_regather(cx);
            }
            Native::SpaceChanged => {
                self.space_epoch
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.gather_stray_spaces(cx);
            }
            Native::ColorsChanged => {
                super::theme::set_accent(native::accent());
                self.repaint(cx);
            }
        }
    }

    // MARK: Following the displays

    /// The displays changed: refresh what shows them.
    /// Redraw both panels, as after a system color change.
    fn repaint(&self, cx: &mut Context<Self>) {
        if let Some((peek, _)) = &self.peek {
            let _ = peek.update(cx, |_, _, cx| cx.notify());
        }
        if let Some((viewer, _)) = &self.viewer {
            let _ = viewer.update(cx, |_, _, cx| cx.notify());
        }
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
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
                let _ = this.update(cx, |shell, cx| shell.drive_queue(cx));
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
        if park != self.park_seen {
            self.park_seen = park;
            self.push_setup(cx);
            if let Some(handle) = self.displays {
                let _ = handle.update(cx, |d, _, cx| d.set_park(park, cx));
            }
        }
        // Sparkle's Install and Relaunch asks this count on the main thread,
        // whenever the user clicks it: keep it current, not only while an
        // update waits (ADR 0012).
        let uses = self.display_uses(cx);
        update::set_agents_using(agent_screen_model::update::agents_using(&uses));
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
            || core.phones.devices.values().any(|p| p.is_live());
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
        if yolo != self.icon_yolo {
            self.icon_yolo = yolo;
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
                    Some(Note::Input(help_card::request_text(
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
            // An agent left windows on its display: tell the user once.
            if display.owner.is_some()
                && display.is_ended()
                && !self.ended.contains(&display.id)
                && display.ended != Some(EndReason::ClosedByUser)
            {
                let id = display.id;
                let agent = display.agent_name().to_string();
                let task = task.to_string();
                let disconnected = display.ended == Some(EndReason::Disconnected);
                cx.spawn(async move |_, cx| {
                    let windows = cx
                        .background_spawn(async move { windows::on_display(id).len() })
                        .await;
                    if windows > 0 {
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
        let gone_all: Vec<DisplayId> = self.known_all.difference(&all_ids).copied().collect();
        for id in &gone_all {
            notify::update(*id, "", "", None);
            pointer::forget(*id);
        }
        self.known_all = all_ids;
        let gone: Vec<DisplayId> = self.known.difference(&ids).copied().collect();
        let new: Vec<(DisplayId, (f64, f64))> = core
            .displays
            .virtual_displays()
            .filter(|d| !self.known.contains(&d.id))
            .map(|d| (d.id, (d.width, d.height)))
            .collect();
        let added = !new.is_empty();
        let ended: HashSet<DisplayId> = core
            .displays
            .virtual_displays()
            .filter(|d| d.is_ended())
            .map(|d| d.id)
            .collect();
        // A virtual display that ends is a display change too for AeroSpace.
        let newly_ended = ended.difference(&self.ended).count() > 0;
        self.ended = ended;
        self.known = ids.clone();
        // Every virtual display keeps a 1 fps thumbnail stream, so Peek and the
        // Viewer open on a frame at most a second old.
        for (id, size) in new {
            self.streams.update(cx, |s, cx| {
                s.want(id, "warm", 1, thumbnail_pixels(size), cx)
            });
        }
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
            let next = peek::ordered(self.core.read(cx)).first().copied();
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
            if self.peek_shown {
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

    // MARK: Help Card

    /// Show the Help Card, or the Bug Report Card when no Help Card shows.
    fn sync_card(&mut self, cx: &mut Context<Self>) {
        self.sync_help_card(cx);
        self.sync_resumed_card(cx);
        self.sync_report_card(cx);
        self.sync_crash_card(cx);
        self.sync_update_card(cx);
        self.sync_device_card(cx);
    }

    // MARK: Resumed card

    /// The agent ended the Takeover of display `id` itself after a Done
    /// Signal (ADR 0027): its notice joins the queue, and the Resumed card
    /// shows each in turn, with its reason, for `RESUMED_NOTICE`.
    pub fn agent_resumed(&mut self, id: DisplayId, reason: String, cx: &mut Context<Self>) {
        let agent = self
            .core
            .read(cx)
            .displays
            .get(id)
            .map(|d| d.agent_name().to_string())
            .unwrap_or_else(|| "Agent".into());
        self.notices.push(Notice {
            display: id,
            agent,
            reason,
        });
        self.sync_card(cx);
    }

    /// OK on display `id`'s notice: it goes, and the next one shows.
    pub fn dismiss_resumed(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        self.notices.dismiss(id);
        self.sync_card(cx);
    }

    /// Take Over on display `id`'s notice: the display opens and is the
    /// user's again, as the Help Card's Take Over does.
    pub fn resumed_take_over(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        if self.notices.dismiss(id).is_none() {
            return;
        }
        log::info!("display {id}: the user took the display over again from the Resumed card");
        self.open_for_help(id, cx);
        self.sync_card(cx);
    }

    /// Show the front notice while no Help Card or Peek shows, or hide it
    /// until they go; it gets its whole time when it shows. A Takeover of
    /// a notice's display, or the display ending, ends that notice.
    fn sync_resumed_card(&mut self, cx: &mut Context<Self>) {
        let Some((card, window)) = self.resumed_card.clone() else {
            return;
        };
        let core = self.core.read(cx);
        self.notices.retain(|id| {
            core.displays
                .get(id)
                .is_some_and(|d| d.is_live() && !d.takeover)
        });
        let want = !self.notices.is_empty() && self.card_shown.is_none() && !self.peek_shown;
        let now = std::time::Instant::now();
        if !want {
            self.notices.hide();
        } else if let Some(deadline) = self.notices.show(now) {
            // A notice starts its time: the card drops again with it.
            self.resumed_card_shown = false;
            self.after(deadline.saturating_duration_since(now), cx, |shell, cx| {
                // The timer may fire a hair early.
                let now = std::time::Instant::now() + Duration::from_millis(100);
                if shell.notices.expire(now) {
                    shell.sync_card(cx);
                }
            });
        }
        let shown = self
            .notices
            .front()
            .filter(|_| want)
            .map(|n| resumed_card::Shown {
                display: n.display,
                agent: n.agent.clone(),
                reason: n.reason.clone(),
            });
        let _ = card.update(cx, |card, _, cx| {
            if card.shown != shown {
                card.shown = shown;
                cx.notify();
            }
        });
        if want == self.resumed_card_shown {
            return;
        }
        self.resumed_card_shown = want;
        if !want {
            native::order_out(&window);
            return;
        }
        let Some((screen, _)) = self.host_screen() else {
            log::debug!("resumed card: no screen to show it on");
            self.resumed_card_shown = false;
            return;
        };
        let (w, h) = (
            f64::from(help_card::WIDTH),
            f64::from(resumed_card::height()),
        );
        let anchor = self.anchor();
        let (mid, top) = (
            anchor.origin.x + anchor.size.width / 2.0,
            anchor.origin.y - 6.0,
        );
        let x = (mid - w / 2.0)
            .min(screen.origin.x + screen.size.width - w - 8.0)
            .max(screen.origin.x + 8.0);
        let frame = rect(x.round(), (top - h).round(), w, h);
        native::later(move || {
            native::set_alpha(&window, 0.0);
            native::set_frame(&window, offset(frame, 10.0));
            native::order_front(&window);
            native::animate(&window, frame, 1.0, 0.24);
        });
    }

    /// The Resumed card for `debugCard`.
    pub fn debug_resumed(&self) -> serde_json::Value {
        serde_json::json!({
            "shown": self.resumed_card_shown,
            "display": self.notices.front().map(|n| n.display),
            "agent": self.notices.front().map(|n| n.agent.clone()),
            "reason": self.notices.front().map(|n| n.reason.clone()),
            "waiting": self.notices.len(),
        })
    }

    // MARK: Spaces

    /// Record whether every display shares one Space ("Displays have
    /// separate Spaces" off), off the main thread. Only the log hears it:
    /// the Space gather moves stray windows either way.
    fn check_spaces(&mut self, cx: &mut Context<Self>) {
        cx.background_executor()
            .spawn(async {
                let shared = crate::mac::spaces::shared();
                log::info!("spaces: displays share one Space: {shared}");
            })
            .detach();
    }

    /// Open the Add Device card under the menu bar icon and scan for connected
    /// phones/simulators and EraMesh/Tailscale peers immediately.
    pub fn open_device_card(&mut self, cx: &mut Context<Self>) {
        self.hide_peek(cx);
        self.device_card_wanted = true;
        self.refresh_mesh(cx);
        self.refresh_phones(cx);
        self.sync_card(cx);
    }

    /// Close the Add Device card.
    pub fn dismiss_device_card(&mut self, cx: &mut Context<Self>) {
        if !self.device_card_wanted && !self.device_card_shown {
            return;
        }
        self.device_card_wanted = false;
        if let Some((_, window)) = &self.device_card {
            native::card_keys_for(window, false);
        }
        self.sync_card(cx);
    }

    /// Recompute Add Device card frame height (for example after inline error
    /// or mesh peer list changes).
    pub fn sync_device_card_size(&mut self, cx: &mut Context<Self>) {
        if self.device_card_shown {
            self.sync_device_card(cx);
        }
    }

    fn sync_device_card(&mut self, cx: &mut Context<Self>) {
        let Some((card, window)) = self.device_card.clone() else {
            return;
        };
        let want = self.device_card_wanted
            && self.card_shown.is_none()
            && !self.resumed_card_shown
            && self.report_shown.is_none()
            && !self.crash_card_shown
            && !self.update_card_shown
            && !self.peek_shown;
        if !want {
            if self.device_card_shown {
                self.device_card_shown = false;
                native::hide_giving_back(&window);
            } else {
                native::card_keys_for(&window, false);
            }
            return;
        }
        let Some((screen, visible)) = self.host_screen() else {
            if self.device_card_shown {
                self.device_card_shown = false;
                native::hide_giving_back(&window);
            } else {
                native::card_keys_for(&window, false);
            }
            return;
        };
        let (removed, active, has_offline) = {
            let core = self.core.read(cx);
            (
                core.phones.dismissed_shown().len(),
                core.phones.shown().len(),
                core.phones.dismissed_offline_count() > 0,
            )
        };
        let remote_suggestions = device_card::mesh_suggestion_count();
        let has_remote_error = card.read(cx).ok().is_some_and(|c| c.has_remote_error());
        let raw_h = device_card::height(
            removed,
            active,
            remote_suggestions,
            has_offline,
            has_remote_error,
        );
        let max_h = (visible.size.height - 16.0).max(f64::from(device_card::MIN_HEIGHT)) as f32;
        let (w, h) = (
            f64::from(device_card::WIDTH),
            f64::from(device_card::clamped_height(raw_h, max_h)),
        );
        let anchor = self.anchor();
        let (mid, top) = (
            anchor.origin.x + anchor.size.width / 2.0,
            anchor.origin.y - 6.0,
        );
        let x = (mid - w / 2.0)
            .min(screen.origin.x + screen.size.width - w - 8.0)
            .max(screen.origin.x + 8.0);
        let y = (top - h).max(visible.origin.y + 8.0);
        let frame = rect(x.round(), y.round(), w, h);
        if self.device_card_shown {
            let cur = native::frame(&window);
            if (cur.origin.x - frame.origin.x).abs() > 0.5
                || (cur.origin.y - frame.origin.y).abs() > 0.5
                || (cur.size.height - frame.size.height).abs() > 0.5
            {
                native::set_frame_later(&window, frame);
            }
            return;
        }
        self.device_card_shown = true;
        native::later(move || {
            native::set_alpha(&window, 0.0);
            native::set_frame(&window, offset(frame, 10.0));
            native::order_front(&window);
            native::animate(&window, frame, 1.0, 0.24);
        });
    }

    // MARK: Crash card

    /// Show the crash card while the last launch's crash waits and no Help
    /// Card, Resumed card, Bug Report Card or Peek shows. Shown once, it
    /// counts as seen: a later launch drops the crash.
    fn sync_crash_card(&mut self, _cx: &mut Context<Self>) {
        let Some((_, window)) = self.crash_card.clone() else {
            return;
        };
        let want = self.crash.is_some()
            && self.card_shown.is_none()
            && !self.resumed_card_shown
            && self.report_shown.is_none()
            && !self.update_card_shown
            && !self.peek_shown;
        if want == self.crash_card_shown {
            return;
        }
        self.crash_card_shown = want;
        if !want {
            native::order_out(&window);
            return;
        }
        let Some((screen, _)) = self.host_screen() else {
            log::debug!("crash card: no screen to show it on");
            self.crash_card_shown = false;
            return;
        };
        if !self.crash_preview {
            crate::crash::mark_shown();
        }
        let (w, h) = (f64::from(help_card::WIDTH), f64::from(crash_card::height()));
        let anchor = self.anchor();
        let (mid, top) = (
            anchor.origin.x + anchor.size.width / 2.0,
            anchor.origin.y - 6.0,
        );
        let x = (mid - w / 2.0)
            .min(screen.origin.x + screen.size.width - w - 8.0)
            .max(screen.origin.x + 8.0);
        let frame = rect(x.round(), (top - h).round(), w, h);
        native::later(move || {
            native::set_alpha(&window, 0.0);
            native::set_frame(&window, offset(frame, 10.0));
            native::order_front(&window);
            native::animate(&window, frame, 1.0, 0.24);
        });
    }

    /// Report… on the crash card: the crash goes, and its report, redacted
    /// off the main thread, waits on the Bug Report Card for the user to
    /// review. Nothing leaves the Mac before Open on GitHub there. A
    /// preview's report opens nothing.
    pub fn report_crash(&mut self, cx: &mut Context<Self>) {
        let Some(record) = self.crash.take() else {
            return;
        };
        let preview = std::mem::take(&mut self.crash_preview);
        if !preview {
            crate::crash::resolve();
        }
        let aerospace = self.aerospace_running();
        self.sync_card(cx);
        cx.spawn(async move |this, cx| {
            let filing = cx
                .background_executor()
                .spawn(async move { crate::crash::filing(&record, aerospace) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                let id = shell.reports.queue(filing);
                if preview {
                    shell.report_previews.insert(id);
                }
                log::info!("a crash report waits on the Bug Report Card");
                shell.sync_card(cx);
            });
        })
        .detach();
    }

    /// Dismiss on the crash card: the crash goes unreported.
    pub fn dismiss_crash(&mut self, cx: &mut Context<Self>) {
        if self.crash.take().is_some() && !std::mem::take(&mut self.crash_preview) {
            crate::crash::resolve();
        }
        self.sync_card(cx);
    }

    /// The crash card for `debugShow`, with a sample panic that is on no
    /// disk.
    fn preview_crash_card(&mut self, cx: &mut Context<Self>) {
        self.crash = Some(agent_screen_model::crash::Record::panic(
            &agent_screen_mcp::diagnostics::release_version(env!("CARGO_PKG_VERSION")),
            crate::reports::now_ms(),
            std::process::id(),
            "debugShow crash-card preview",
            Some(("apps/macos/src/ui/shell.rs", 1, 1)),
            "",
        ));
        self.crash_preview = true;
        self.sync_card(cx);
    }

    /// The crash card for `debugCard`.
    pub fn debug_crash(&self) -> serde_json::Value {
        serde_json::json!({
            "shown": self.crash_card_shown,
            "pending": self.crash.is_some(),
            "preview": self.crash_preview,
            "record": self.crash.as_ref().map(|r| r.to_json()),
        })
    }

    /// Show the Help Card for the first open Help Request the user hasn't
    /// put off, or hide it. It steps aside for Peek, and for the Viewer
    /// showing that display.
    fn sync_help_card(&mut self, cx: &mut Context<Self>) {
        let Some((card, window)) = self.card.clone() else {
            return;
        };
        let core = self.core.clone();
        let core = core.read(cx);
        let viewing = self.viewer_open.then_some(self.viewer_display).flatten();
        let selected = card::select(
            &core.displays,
            viewing,
            core.input_queue.card_display(&core.displays),
            self.peek_shown,
        );
        // The selected kind alone decides what the card renders.
        let input = matches!(selected, Some(card::Card::Input(_)));
        let want = selected.and_then(|selected| {
            let id = selected.display();
            let request = matches!(selected, card::Card::Request(_));
            core.displays.get(id).map(|d| {
                let answers = d.requests.help_answers();
                (id, request, answers, (d.width, d.height))
            })
        });
        // A phone's access, Control or Help Request, when no display asks.
        let viewing_phone = self
            .viewer_open
            .then(|| self.viewer_phone.clone())
            .flatten();
        let want_phone = if want.is_none() && !self.peek_shown {
            core.phones.card(viewing_phone.as_deref())
        } else {
            None
        };
        let phone_help = match &want_phone {
            Some(PhoneCard::Help(id)) => core.phones.get(id).map(|p| p.info.clone()),
            _ => None,
        };
        if want.map(|w| (w.0, w.1, w.2)) == self.card_shown
            && self.card_input == input
            && want_phone == self.card_phone
        {
            self.open_reply_draft(cx);
            return;
        }
        if let Some((old, _, _)) = self.card_shown.take() {
            self.streams
                .update(cx, |s, cx| s.want(old, "card", 0, (0, 0), cx));
        }
        if matches!(self.card_phone, Some(PhoneCard::Help(_))) {
            self.stop_phone_subscriber("card", cx);
        }
        self.card_phone = None;
        // The card hides or shows something else: a reply being typed goes,
        // and the keyboard goes back to the user's app, before the window
        // leaves the screen.
        let _ = card.update(cx, |card, window, cx| card.close_reply(window, cx));
        if want.is_none() {
            let Some(phone) = want_phone else {
                let _ = card.update(cx, |card, _, cx| {
                    card.phone = None;
                    cx.notify();
                });
                native::order_out(&window);
                return;
            };
            let Some((screen, _)) = self.host_screen() else {
                return;
            };
            let shown_phone = phone.clone();
            let _ = card.update(cx, |card, _, cx| {
                card.display = None;
                card.input_queue = false;
                card.phone = Some(shown_phone);
                cx.notify();
            });
            // A Help Request shows the phone's picture, as a display's.
            let h = match phone_help {
                Some(info) => {
                    let size = info.logical_size();
                    self.phone_streams
                        .update(cx, |s, cx| s.want(info, "card", 250, cx));
                    help_card::height(size, false)
                }
                None => help_card::REQUEST_HEIGHT,
            };
            let (w, h) = (f64::from(help_card::WIDTH), f64::from(h));
            let anchor = self.anchor();
            let (mid, top) = (
                anchor.origin.x + anchor.size.width / 2.0,
                anchor.origin.y - 6.0,
            );
            let x = (mid - w / 2.0)
                .min(screen.origin.x + screen.size.width - w - 8.0)
                .max(screen.origin.x + 8.0);
            let frame = rect(x.round(), (top - h).round(), w, h);
            let shown = window.clone();
            native::later(move || {
                native::set_alpha(&shown, 0.0);
                native::set_frame(&shown, offset(frame, 10.0));
                native::order_front(&shown);
                native::animate(&shown, frame, 1.0, 0.24);
            });
            self.card_phone = Some(phone);
            self.card_input = false;
            self.card_frame = Some(frame);
            return;
        }
        let Some((id, request, answers, size)) = want else {
            native::order_out(&window);
            return;
        };
        let Some((screen, visible)) = self.host_screen() else {
            return;
        };
        let max_height = queue_max_height(visible);
        let _ = card.update(cx, |card, _, cx| {
            card.display = Some(id);
            card.phone = None;
            card.input_queue = input;
            cx.notify();
        });
        self.streams.update(cx, |s, cx| {
            s.want(id, "card", 4, thumbnail_pixels(size), cx)
        });
        // The queue card's height is its content's, as last painted; a
        // change after the next paint refits it (`fit_card`).
        let (w, h) = if input {
            (
                f64::from(help_card::WIDTH),
                f64::from(help_card::queue_height().clamp(MIN_QUEUE_HEIGHT, max_height)),
            )
        } else {
            (
                f64::from(help_card::WIDTH),
                f64::from(if request {
                    help_card::REQUEST_HEIGHT
                } else {
                    help_card::height(size, answers)
                }),
            )
        };
        let anchor = self.anchor();
        let (mid, top) = (
            anchor.origin.x + anchor.size.width / 2.0,
            anchor.origin.y - 6.0,
        );
        let x = (mid - w / 2.0)
            .min(screen.origin.x + screen.size.width - w - 8.0)
            .max(screen.origin.x + 8.0);
        let frame = rect(x.round(), (top - h).round(), w, h);
        let shown = window.clone();
        native::later(move || {
            native::set_alpha(&shown, 0.0);
            native::set_frame(&shown, offset(frame, 10.0));
            native::order_front(&shown);
            native::animate(&shown, frame, 1.0, 0.24);
        });
        self.card_shown = Some((id, request, answers));
        self.card_input = input;
        self.card_frame = Some(frame);
        self.open_reply_draft(cx);
    }

    /// The card shows the Help Request a too long reply from a
    /// notification was for: open its field with the draft, leaving the
    /// keyboard with the user's app until they click the field. A request
    /// the agent replaced since drops the draft.
    fn open_reply_draft(&mut self, cx: &mut Context<Self>) {
        let Some((id, request, _)) = &self.reply_draft else {
            return;
        };
        let (id, request) = (*id, *request);
        let open = self
            .core
            .read(cx)
            .displays
            .get(id)
            .and_then(|d| d.open_request(Kind::Help))
            .map(|r| r.id);
        if open != Some(request) {
            self.reply_draft = None;
            return;
        }
        if self.card_input || self.card_shown.map(|s| (s.0, s.1)) != Some((id, false)) {
            return;
        }
        let Some((card, _)) = self.card.clone() else {
            return;
        };
        let draft = self.reply_draft.take().map(|d| d.2);
        let _ = card.update(cx, |card, window, cx| {
            card.open_reply(id, draft, false, window, cx)
        });
    }

    /// The queue card painted at a new height: its window follows, its top
    /// staying under the menu bar icon.
    pub fn fit_card(&mut self, _cx: &mut Context<Self>) {
        let (Some((_, window)), Some(placed)) = (&self.card, self.card_frame) else {
            return;
        };
        if !self.card_input || self.card_shown.is_none() {
            return;
        }
        let max = self
            .host_screen()
            .map_or(640.0, |(_, visible)| queue_max_height(visible));
        let h = f64::from(help_card::queue_height().clamp(MIN_QUEUE_HEIGHT, max));
        if (h - placed.size.height).abs() < 0.5 {
            return;
        }
        let top = placed.origin.y + placed.size.height;
        let frame = rect(placed.origin.x, top - h, placed.size.width, h);
        self.card_frame = Some(frame);
        let window = window.clone();
        native::later(move || {
            native::animate_frame(&window, frame, 0.18, native::Curve::Settle);
        });
    }

    /// Show the Red Glow as the Input Queue, a Keyboard Borrow, a front
    /// hold and a preview call for (`agent_screen_model::glow`). Returns
    /// whether every user screen shows it, as real input may run only then.
    pub fn sync_glow(&mut self, cx: &mut Context<Self>) -> bool {
        self.sync_glow_result(cx).covered
    }

    fn sync_glow_result(&mut self, cx: &mut Context<Self>) -> native::GlowShown {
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
            preview: self.glow_preview.map(|(glow, _)| glow),
        };
        let state = glow::state(&facts);
        if state != self.glow {
            log::info!(
                "red glow: {} -> {} ({facts:?})",
                self.glow.name(),
                state.name()
            );
            if state == Glow::Off
                && let Some(at) = self.glow_stop_at.take()
            {
                self.glow_stop_to_off = Some(at.elapsed());
            }
            self.glow = state;
        }
        let shown = native::show_glow(state);
        self.auto_lead
            .sync(state, shown.covered, shown.fresh, Instant::now());
        if self.loan_running && self.core.read(cx).input_queue.queue.grant().is_some() {
            let mode_grant = self.core.read(cx).input_queue.queue.mode_grant();
            let is_auto =
                self.mode_opened && mode_grant == Some(agent_screen_model::autonomy::Mode::Auto);
            if !shown.covered || (is_auto && shown.fresh) {
                log::warn!(
                    "red glow: sync during a loan was not ready (covered={}, fresh={}); revoking grant",
                    shown.covered,
                    shown.fresh
                );
                if !shown.covered && mode_grant.is_some() {
                    self.mode_blocked(agent_screen_model::autonomy::Blocker::Glow, cx);
                }
                self.core.update(cx, |core, cx| {
                    core.input_queue.revoke();
                    cx.notify();
                });
            }
        }
        // The bar names the agent during a Keyboard Borrow too; during a
        // grant `drive_queue` shows it.
        if facts.keyboard_borrow || input_bar::previewing() {
            self.sync_bar(true, cx);
        } else if !facts.grant_open {
            self.sync_bar(false, cx);
        }
        shown
    }

    /// Preview the Red Glow in `glow`, or end the preview with Off. It ends
    /// by itself after `glow::PREVIEW_MS`.
    fn preview_glow(&mut self, glow: Glow, cx: &mut Context<Self>) {
        self.preview_glow_for(glow, glow::PREVIEW_MS, cx);
    }

    /// As `preview_glow`, for `ms`.
    fn preview_glow_for(&mut self, glow: Glow, ms: u64, cx: &mut Context<Self>) {
        self.glow_previews += 1;
        let number = self.glow_previews;
        self.glow_preview = (glow != Glow::Off).then_some((glow, number));
        self.sync_glow(cx);
        if glow == Glow::Off {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(ms))
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.glow_preview.is_some_and(|(_, n)| n == number) {
                    shell.glow_preview = None;
                    shell.glow_caption = false;
                    shell.sync_glow(cx);
                    shell.push_setup(cx);
                }
            });
        })
        .detach();
    }

    // MARK: Autonomy Mode

    /// The user picked `mode` in Settings, the menu or a preview: Ask and
    /// Auto apply at once; YOLO opens Settings at the Autonomy row with its
    /// confirmation, the one place it is turned on (ADR 0025).
    pub fn choose_autonomy(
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
    pub fn choose_user_displays(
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
    pub fn choose_unrestricted(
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
    pub fn confirm_unrestricted(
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

    pub fn cancel_unrestricted(&mut self, cx: &mut Context<Self>) {
        self.close_confirm(cx);
    }

    /// Whether Settings shows No restrictions' confirmation, for
    /// `debugShow`.
    pub fn unrestricted_confirming(&self) -> bool {
        self.confirm == Some(agent_screen_model::settings::Confirm::Unrestricted)
    }

    /// Turn On, in Allow agents on your screens' confirmation.
    pub fn confirm_user_displays(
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
    pub fn user_displays_confirming(&self) -> bool {
        self.confirm == Some(agent_screen_model::settings::Confirm::UserDisplays)
    }

    /// Show `confirm` in Settings, at its pane, closing any other: Settings
    /// shows one question at a time. While permissions miss, the setup
    /// shows instead and nothing asks behind it.
    pub fn open_confirm(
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

    /// Permissions on and no restart pending, as Settings shows them: its
    /// panes rather than the setup.
    fn setup_ready(&self) -> bool {
        !self.setup_preview && self.permissions.complete() && !self.restart
    }

    /// Cancel on any confirmation, or leaving its pane.
    pub fn close_confirm(&mut self, cx: &mut Context<Self>) {
        self.confirm = None;
        self.push_setup(cx);
    }

    /// Open Settings at `pane`.
    pub fn show_setup_pane(
        &mut self,
        pane: agent_screen_model::settings::Pane,
        cx: &mut Context<Self>,
    ) {
        self.open_setup(cx);
        self.push_setup(cx);
        if let Some(handle) = self.setup {
            let _ = handle.update(cx, |setup, _, cx| setup.show_pane(pane, cx));
        }
    }

    /// Escape in Settings: an open question closes first, then the window.
    pub fn setup_escape(&mut self, cx: &mut Context<Self>) {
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
    pub fn settings_restart(&mut self, anyway: bool, cx: &mut Context<Self>) {
        use agent_screen_model::settings::Confirm;
        let agents = agent_screen_model::update::agents_using(&self.display_uses(cx));
        if !anyway && (agents > 0 || self.update_preview) {
            self.open_confirm(Confirm::Restart, cx);
            return;
        }
        self.confirm = None;
        if self.update_preview {
            log::info!("update: preview, nothing installed");
            self.push_setup(cx);
            return;
        }
        log::info!("update: the user chose Restart to Update in Settings");
        update::install();
    }

    /// Settings came to the front: fixes made in System Settings, Finder
    /// or a config file show without a click.
    pub fn settings_became_key(&mut self, cx: &mut Context<Self>) {
        notify::check();
        self.core.update(cx, |core, cx| core.read_uc(cx));
        self.probe_agents(cx);
        self.check_aerospace(cx);
    }

    /// Auto, Left or Right, as Settings' and the Displays window's
    /// selector sets it.
    pub fn choose_park(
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
    pub fn park_state(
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
    pub fn uc_read(
        &mut self,
        recommended: Option<agent_screen_model::arrangement::Side>,
        cx: &mut Context<Self>,
    ) {
        self.core
            .update(cx, |core, cx| core.follow_uc(recommended, cx));
    }

    /// Move the user's displays to `origins` in one display change, Agent
    /// Displays parked off the new arrangement in the same change.
    pub fn arrange(
        &mut self,
        tiles: Vec<agent_screen_model::display_drag::Tile>,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), crate::mac::display::ArrangeError>> {
        self.core.update(cx, |core, cx| core.arrange(tiles, cx))
    }

    /// The update channel, as Settings' segment sets it (ADR 0012).
    pub fn choose_update_channel(
        &mut self,
        channel: agent_screen_model::update::Channel,
        cx: &mut Context<Self>,
    ) -> bool {
        let changed = update::set_channel(channel);
        self.push_setup(cx);
        changed
    }

    /// Turn On YOLO, in the confirmation: the glow previews once for 2 s.
    pub fn confirm_yolo(&mut self, source: crate::autonomy::Source, cx: &mut Context<Self>) {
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
    pub fn session_paused(&mut self, why: &'static str, cx: &mut Context<Self>) {
        crate::mac::ime::stop_typing_revoked();
        let held = self.core.update(cx, |core, _| {
            let held = core.input_queue.hold().is_some();
            if held {
                core.input_queue.end_hold();
            }
            held
        });
        if self.core.read(cx).input_queue.queue.grant().is_some() {
            log::info!("input queue: {why}; the grant ends");
            self.revoke_input(cx);
        } else {
            log::info!("session: {why}");
            if held {
                self.drive_queue(cx);
            }
        }
    }

    pub fn cancel_yolo(&mut self, cx: &mut Context<Self>) {
        self.close_confirm(cx);
    }

    /// Settings' "Show the Red Glow": Live for 3 s, with its caption.
    pub fn show_red_glow(&mut self, cx: &mut Context<Self>) {
        self.glow_caption = true;
        self.preview_glow_for(Glow::Live, 3_000, cx);
        self.push_setup(cx);
    }

    /// Hand Over or Keep on display `id`'s waiting Window Request line.
    pub fn answer_window_wait(
        &mut self,
        id: DisplayId,
        expected_serial: Option<u64>,
        answer: crate::autonomy::WaitAnswer,
        cx: &mut Context<Self>,
    ) -> bool {
        self.core.update(cx, |core, cx| {
            core.answer_window_wait(id, expected_serial, answer, cx)
        })
    }

    /// "Let the agent continue" on the "Waiting for your mouse" line: opens a
    /// user grant ONLY for non-`each`, non-`ask_only` waiting requests (never
    /// approving an unrelated Protected App request on another display).
    pub fn allow_hands(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        let previewed = self.core.update(cx, |core, cx| {
            let had = core.input_queue.hands_preview.remove(&id);
            cx.notify();
            had
        });
        if previewed {
            log::info!("display {id}: the hands line's preview was answered");
            return;
        }
        let approval = self.core.read(cx).input_queue.queue.approval();
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async { crate::mac::real_input::save() })
                .await;
            let _ = this.update(cx, |shell, cx| {
                let granted = shell.core.update(cx, |core, cx| {
                    let granted = core.input_queue.approve_hands(id, approval);
                    cx.notify();
                    granted
                });
                if granted {
                    shell.real_saved.get_or_insert(saved);
                }
                shell.drive_queue(cx);
                shell.sync_card(cx);
            });
        })
        .detach();
    }

    /// What `debugGlow` reports of the shell: the state, the preview, how
    /// long the last Stop took to turn the glow off, and how long the last
    /// cleanup restored the pointer and front.
    pub fn glow_debug(&self) -> (Glow, Option<Glow>, Option<Duration>, Option<Duration>) {
        (
            self.glow,
            self.glow_preview.map(|(glow, _)| glow),
            self.glow_stop_to_off,
            self.glow_restore,
        )
    }

    /// Show the Input Bar while a grant or a Keyboard Borrow lasts, at the
    /// bottom centre of the screen the card drops onto, or hide it. Showing
    /// it again redraws its clock.
    fn sync_bar(&mut self, on: bool, cx: &mut Context<Self>) {
        // Keep the Stop chord (⌃⌥⌘.) registered during Ask-mode Input Grants
        // too, not only while Auto/YOLO is selected (ADR 0032).
        crate::mac::hotkey::set_grant_active(on);
        let Some((bar, window)) = self.bar.clone() else {
            return;
        };
        // A Keyboard Borrow keeps it, whatever the grant does.
        let on = on || input_bar::previewing() || crate::mac::ime::borrowing();
        if !on {
            if self.bar_shown {
                self.bar_shown = false;
                native::order_out(&window);
            }
            return;
        }
        let _ = bar.update(cx, |_, _, cx| cx.notify());
        if let Some((card, _)) = &self.card {
            let _ = card.update(cx, |_, _, cx| cx.notify());
        }
        if self.bar_shown {
            return;
        }
        let Some(frame) = self.bar_frame() else {
            return;
        };
        self.bar_shown = true;
        native::later(move || {
            native::set_alpha(&window, 0.0);
            native::set_frame(&window, offset(frame, -8.0));
            native::order_front(&window);
            native::animate(&window, frame, 1.0, 0.2);
        });
    }

    /// The bar painted at a new size: its window follows, still centred.
    /// An animation, as the one showing the bar may still run toward the
    /// size it had before, and would otherwise end there.
    pub fn fit_bar(&mut self, _cx: &mut Context<Self>) {
        if !self.bar_shown {
            return;
        }
        let (Some((_, window)), Some(frame)) = (&self.bar, self.bar_frame()) else {
            return;
        };
        let window = window.clone();
        native::later(move || {
            native::animate_frame(&window, frame, 0.12, native::Curve::Settle);
        });
    }

    fn bar_frame(&self) -> Option<NSRect> {
        let (_, visible) = self.host_screen()?;
        let (w, h) = input_bar::size();
        let (w, h) = (f64::from(w), f64::from(h));
        let x = visible.origin.x + (visible.size.width - w) / 2.0;
        Some(rect(
            x.round(),
            (visible.origin.y + BAR_MARGIN).round(),
            w,
            h,
        ))
    }

    pub fn answer_input(&mut self, approval: u64, allow: bool, cx: &mut Context<Self>) {
        if !allow {
            self.core.update(cx, |core, cx| {
                core.input_queue.decline(approval);
                cx.notify();
            });
            self.drive_queue(cx);
            return;
        }
        // Saved once, at grant start, to put back when it ends normally.
        // Off the UI thread: it asks WindowServer for the front app and
        // Accessibility for its windows, which can take seconds while that
        // app is busy (#287). A grant arms only after the user has been
        // idle a second, so waiting for it changes no order.
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async { crate::mac::real_input::save() })
                .await;
            let _ = this.update(cx, |shell, cx| {
                let granted = shell.core.update(cx, |core, cx| {
                    let granted = core.input_queue.approve(approval);
                    cx.notify();
                    granted
                });
                if granted {
                    shell.real_saved.get_or_insert(saved);
                }
                shell.drive_queue(cx);
                shell.sync_card(cx);
            });
        })
        .detach();
    }

    pub fn revoke_input(&mut self, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| {
            core.input_queue.revoke();
            cx.notify();
        });
        self.drive_queue(cx);
    }

    /// The user moved the mouse or pressed a key during a grant: the whole
    /// grant ends, and the pointer and front app stay where they are.
    fn user_took_input(&mut self, cx: &mut Context<Self>) {
        if self.core.read(cx).input_queue.queue.grant().is_some() {
            if let Some(mode) = self.core.read(cx).input_queue.queue.mode_grant() {
                // The next grant waits for longer rest (ADR 0025).
                crate::mac::activity::interrupted();
                log::info!(
                    "autonomy: the user touched the pointer or keyboard; the grant {} opened ends",
                    mode.as_str()
                );
            }
            log::info!("input queue: the user took control back");
            self.revoke_input(cx);
        }
    }

    /// Run the Input Queue (ADR 0013): show the Red Glow during a grant,
    /// hand each loan to the executor, and clean up after the grant ends.
    /// Called on approval, revocation, a loan's end and once a second.
    fn drive_queue(&mut self, cx: &mut Context<Self>) {
        use crate::mac::real_input::{self, Outcome};
        if self.loan_running || self.restoring {
            return;
        }
        let (granted, ending, retired_tokens) = self.core.update(cx, |core, _| {
            (
                core.input_queue.queue.grant().is_some(),
                core.input_queue.ending(),
                core.input_queue.drain_retired_element_tokens(),
            )
        });
        for token in retired_tokens {
            crate::loan::release_direct_element(token);
        }
        // By whether a hold was armed for the grant, not by who opened it
        // last: Allow makes a mode's grant the user's, and its hold must
        // still end.
        if let Some(end) = ending
            && end.armed
        {
            self.end_mode_grant(end, cx);
            return;
        }
        if let Some(end) = ending {
            // No hold belongs to a grant the user opened; one left armed
            // would swallow their next key.
            if crate::mac::armed_hold::armed() && !crate::mac::ime::borrowing() {
                log::warn!("armed hold: still on at a user grant's end; letting go");
                crate::mac::armed_hold::finish(None, false);
            }
            // Keep observing through restoration: a user touch during
            // cleanup must prevent restoring over their new action.
            // When an Ask grant ran only direct User Display input and the
            // user did not interrupt, keep focus where the agent acted
            // instead of snapping back (ADR 0032).
            let only_direct = self
                .core
                .update(cx, |core, _| core.input_queue.take_ended_only_direct());
            let touched = real_input::touched();
            let should_restore = agent_screen_model::autonomy::grant_close_for_grant(
                Some(0),
                end.restore && !touched,
                only_direct,
                touched,
                false,
            ) == agent_screen_model::autonomy::GrantClose::Restore;
            let saved = self.real_saved.take().filter(|_| should_restore);
            // Cleanup is over: the glow goes in the same turn.
            let cleaned = move |shell: &mut Shell, cx: &mut Context<Shell>| {
                shell.restoring = false;
                shell.sync_glow(cx);
                real_input::arm(false);
                shell.core.update(cx, |core, cx| {
                    core.input_queue.ended(end);
                    cx.notify();
                });
                shell.drive_queue(cx);
            };
            let Some(saved) = saved else {
                self.glow_restore = None;
                cleaned(self, cx);
                self.sync_bar(false, cx);
                return;
            };
            self.sync_bar(false, cx);
            self.restoring = true;
            // The grant is over; the glow stays, Armed, until the pointer
            // and front are back.
            self.sync_glow(cx);
            let started = Instant::now();
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .spawn(async move { real_input::restore(saved) })
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    shell.glow_restore = Some(started.elapsed());
                    cleaned(shell, cx);
                });
            })
            .detach();
            return;
        }
        if !granted {
            self.sync_glow(cx);
            self.sync_bar(false, cx);
            real_input::arm(false);
            // A disabled observer revoked the previous grant. Restore the
            // tap only after its loan and cleanup have both finished; the
            // waiting requests still need a fresh Allow.
            let queue = &self.core.read(cx).input_queue.queue;
            if queue.active().is_none() && queue.pending_end().is_none() {
                real_input::recover_observer();
                self.open_by_mode(cx);
            }
            return;
        }
        self.mode_waiting = None;
        // No observer or glow, no real input.
        if !real_input::watching() {
            self.revoke_input(cx);
            return;
        }
        if !self.sync_glow(cx) {
            // No glow, no real input. A grant the mode opened doesn't stay
            // open behind an armed hold with no glow: it ends, which lets
            // the hold go and puts the front back, and the next try waits.
            if self.core.read(cx).input_queue.queue.mode_grant().is_some() {
                log::warn!("autonomy: the Red Glow didn't show; the grant the mode opened ends");
                self.mode_blocked(agent_screen_model::autonomy::Blocker::Glow, cx);
                self.revoke_input(cx);
            }
            return;
        }
        self.sync_bar(true, cx);
        if real_input::touched() {
            self.user_took_input(cx);
            return;
        }
        // The user's hand may still be on the mouse that clicked Allow:
        // the first loan waits until they leave it alone for a moment, and
        // from then on their touch takes control back.
        if !real_input::armed() {
            if !self.core.read(cx).input_queue.queue.ready() {
                return;
            }
            let idle = crate::mac::ime::user_idle();
            if idle < 1.0 {
                // Look again the moment the hand has rested a second,
                // rather than at the next once-a-second tick.
                if !self.quiet_check {
                    self.quiet_check = true;
                    let wait = Duration::from_secs_f64(1.0 - idle) + Duration::from_millis(10);
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(wait).await;
                        let _ = this.update(cx, |shell, cx| {
                            shell.quiet_check = false;
                            shell.drive_queue(cx);
                        });
                    })
                    .detach();
                }
                return;
            }
            real_input::arm(true);
        }
        // In YOLO, once the user's first input is held, no further loan
        // starts: the running one has its grace, then the grant ends.
        if self.mode_opened && crate::mac::armed_hold::holding() {
            return;
        }
        // In Auto the Red Glow shows Armed for `LEAD_MS` before the first
        // event of a grant the mode opened; a touch meanwhile cancels it.
        if self.mode_opened
            && self.core.read(cx).input_queue.queue.mode_grant()
                == Some(agent_screen_model::autonomy::Mode::Auto)
        {
            let lead = Duration::from_millis(agent_screen_model::user_activity::LEAD_MS);
            if let Some(left) = self.auto_lead.remaining(Instant::now(), lead) {
                if !self.quiet_check {
                    self.quiet_check = true;
                    let wait = left + Duration::from_millis(10);
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(wait).await;
                        let _ = this.update(cx, |shell, cx| {
                            shell.quiet_check = false;
                            shell.drive_queue(cx);
                        });
                    })
                    .detach();
                }
                return;
            }
        }
        let loan = self.core.update(cx, |core, cx| {
            let loan = core.input_queue.start_loan();
            let display = loan
                .as_ref()
                .and_then(|(id, _)| core.input_queue.queue.request(*id).map(|r| r.owner.display));
            cx.notify();
            loan.zip(display)
        });
        let Some(((id, plan), display)) = loan else {
            return;
        };
        let is_auto = self.mode_opened
            && self.core.read(cx).input_queue.queue.mode_grant()
                == Some(agent_screen_model::autonomy::Mode::Auto);
        self.auto_lead.loan_started();
        self.loan_running = true;
        let shown = self.sync_glow_result(cx);
        if !shown.covered || (is_auto && shown.fresh) {
            self.loan_running = false;
            let why = if !shown.covered {
                "the Red Glow could not cover every user screen"
            } else {
                "the screens changed before the Red Glow warning finished"
            };
            self.core.update(cx, |core, cx| {
                core.input_queue.finish_loan(id, Some(why.into()), false);
                cx.notify();
            });
            self.drive_queue(cx);
            return;
        }
        self.sync_bar(true, cx);
        let ok = self.core.read(cx).input_queue.loan_ok.clone();
        let grant_ms = {
            let input = &self.core.read(cx).input_queue;
            input
                .queue
                .grant()
                .map(|g| input.now().saturating_sub(g.since_ms))
        };
        log::info!(
            "input queue: running request {id} on display {display}, {} ms into the approval",
            grant_ms.unwrap_or_default()
        );
        // In YOLO the mouse is detached from the cursor for the loan.
        let detach = self.core.read(cx).input_queue.queue.mode_grant()
            == Some(agent_screen_model::autonomy::Mode::Yolo);
        // A real click may open a pop-up its app shows only while in
        // front: the loan looks for it, and the grant is then held for the
        // agent's next action (ADR 0028).
        let clicks = match &plan {
            crate::input_queue::Plan::Click(click) => Some(click.target.pid),
            _ => None,
        };
        // The user allowed this very request on its card (ADR 0032).
        let user_allowed = self
            .core
            .read(cx)
            .input_queue
            .queue
            .request(id)
            .is_some_and(|r| r.each && r.approved);
        cx.spawn(async move |this, cx| {
            let (outcome, popup) = cx
                .background_executor()
                .spawn(async move {
                    // The App Turn comes first (ADR 0030): the user's mouse
                    // is never detached while the loan waits for one.
                    let turns = match crate::loan::take_turns(display, &plan, &ok) {
                        Ok(turns) => turns,
                        Err(outcome) => return (outcome, None),
                    };
                    if detach && !real_input::associate_mouse(false) {
                        log::warn!("autonomy: the mouse couldn't be detached for the loan");
                    }
                    let before = clicks.map(|pid| (pid, crate::mac::popups::before()));
                    let outcome = crate::loan::execute(display, plan, &ok, user_allowed);
                    drop(turns);
                    let popup = before
                        .filter(|_| matches!(outcome, Outcome::Done))
                        .and_then(|(pid, before)| {
                            crate::mac::popups::opened_by_click(display, pid, &before, &ok)
                                .map(|popup| (pid, popup))
                        });
                    if detach {
                        real_input::associate_mouse(true);
                    }
                    (outcome, popup)
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.loan_running = false;
                // What the loan sent decides a pop-up hold it ran under
                // (`Queue::finish`): refused, nothing was pressed.
                let (failure, sent) = match outcome {
                    Outcome::Done => (None, true),
                    Outcome::Stopped(why) => (Some(why.to_string()), true),
                    Outcome::Refused(why) => (Some(why.to_string()), false),
                };
                log::info!("input queue: request {id} ended: {outcome:?}");
                let held = shell.core.update(cx, |core, cx| {
                    if real_input::touched() && core.input_queue.queue.grant().is_some() {
                        core.input_queue.revoke();
                    }
                    let held = popup
                        .filter(|(pid, popup)| core.input_queue.popup_opened(id, *pid, *popup));
                    core.input_queue.finish_loan(id, failure, sent);
                    cx.notify();
                    held
                });
                if let Some((pid, popup)) = held {
                    log::info!(
                        "input queue: request {id} opened pop-up {} of app {pid}; the grant is held for it",
                        popup.window
                    );
                    shell.watch_popup_hold(id, popup.window, cx);
                }
                shell.drive_queue(cx);
            });
        })
        .detach();
    }

    /// While the pop-up of real click `request` holds the grant open, look
    /// whether it is still on screen: once it closed, the hold ends and
    /// the user's front app comes back (ADR 0028). Ends by itself when the
    /// hold is over another way.
    fn watch_popup_hold(&mut self, request: u64, window: u32, cx: &mut Context<Self>) {
        let every = Duration::from_millis(agent_screen_model::popup_hold::HELD_LOOK_MS);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(every).await;
                let held = this
                    .update(cx, |shell, cx| {
                        shell
                            .core
                            .read(cx)
                            .input_queue
                            .queue
                            .popup_hold()
                            .is_some_and(|hold| hold.request == request)
                    })
                    .unwrap_or(false);
                if !held {
                    return;
                }
                let open = cx
                    .background_executor()
                    .spawn(async move { crate::mac::popups::open(window) })
                    .await;
                if open {
                    continue;
                }
                let _ = this.update(cx, |shell, cx| {
                    let released = shell.core.update(cx, |core, cx| {
                        let released = core.input_queue.release_popup(request);
                        cx.notify();
                        released
                    });
                    if released {
                        log::info!("input queue: pop-up {window} closed; its hold ends");
                        shell.drive_queue(cx);
                    }
                });
                return;
            }
        })
        .detach();
    }

    /// In Auto or YOLO, open a grant for the requests that wait, once the
    /// mode's rule allows: in Auto when the hands are At Rest, in YOLO once
    /// no button or key is held and nothing hard stands in the way. No
    /// card and no Allow; an armed hold keeps the user's keys meanwhile
    /// (ADR 0025).
    fn open_by_mode(&mut self, cx: &mut Context<Self>) {
        use crate::mac::{activity, armed_hold, real_input};
        use agent_screen_model::autonomy::{
            self, Blocker, Blockers, Busy, Crossing, Decision, ModeWait, OpenStep, Subject,
        };
        // A script checks that the mode's own re-look opens the grant,
        // with the tick out of the way (e2e instance only).
        if self.tick_driving && DEBUG_TICK_OFF.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let mode = crate::autonomy::mode();
        let wanted = mode.acts() && self.core.read(cx).input_queue.mode_wanted();
        let now_ms = self.core.read(cx).elapsed_ms();
        let blockers = Blockers {
            looking: self.mode_opening,
            loan_running: self.loan_running,
            restoring: self.restoring,
            borrowing: crate::mac::ime::borrowing(),
            watching: real_input::watching(),
        };
        match autonomy::open_step(mode, wanted, blockers) {
            OpenStep::Idle => {
                self.mode_waiting = None;
                self.mode_retry.clear();
                self.set_mode_wait(None, cx);
                return;
            }
            OpenStep::Looking => return,
            // Not before the blocker's retry time, whichever drive comes.
            _ if self.mode_retry.wait_ms(now_ms) > 0 => {
                let wait = self.mode_retry.wait_ms(now_ms);
                self.relook_mode(wait, cx);
                return;
            }
            // Nothing else drives the queue when this clears: an observer
            // recovers on its own thread, a failed hold has no event.
            OpenStep::Blocked(blocker) => {
                self.mode_blocked(blocker, cx);
                return;
            }
            OpenStep::Look => {}
        }
        self.mode_waiting
            .get_or_insert_with(activity::Waiting::start);
        self.mode_opening = true;
        cx.spawn(async move |this, cx| {
            let hands = cx
                .background_executor()
                .spawn(async { activity::hands() })
                .await;
            let decision = autonomy::decide(mode, Crossing::RealInput, Subject::default(), &hands);
            let saved = match decision {
                Decision::Go => Some(
                    cx.background_executor()
                        .spawn(async { real_input::save() })
                        .await,
                ),
                _ => None,
            };
            let _ = this.update(cx, |shell, cx| {
                shell.mode_opening = false;
                let sample_ms = agent_screen_model::user_activity::WAITING_SAMPLE_MS;
                let Some(saved) = saved else {
                    let wait = match decision {
                        Decision::WaitHands(busy) => Some(ModeWait::Hands(busy)),
                        _ => None,
                    };
                    shell.set_mode_wait(wait, cx);
                    // Look again soon: the monitor samples faster meanwhile.
                    shell.relook_mode(sample_ms, cx);
                    return;
                };
                // The mode or the queue may have changed meanwhile.
                let still = crate::autonomy::mode() == mode && {
                    let input = &shell.core.read(cx).input_queue;
                    input.queue.grant().is_none()
                        && input.queue.pending_end().is_none()
                        && input.queue.active().is_none()
                        && input.mode_wanted()
                };
                // A Keyboard Borrow that started during those reads owns
                // the armed hold.
                if !still || shell.loan_running || shell.restoring || crate::mac::ime::borrowing() {
                    shell.drive_queue(cx);
                    return;
                }
                // In Auto the decision read the monitor's last sample: a
                // touch since, read now, with nothing awaited before the
                // observer arms, keeps the grant shut.
                if mode == agent_screen_model::autonomy::Mode::Auto
                    && activity::idle_ms_now() < hands.rest_ms()
                {
                    log::info!("autonomy: the user touched after the sample; no grant yet");
                    shell.set_mode_wait(Some(ModeWait::Hands(Busy::Active)), cx);
                    shell.relook_mode(sample_ms, cx);
                    return;
                }
                // The observer may have gone during those reads: no glow,
                // no real input.
                if !real_input::watching() {
                    shell.mode_blocked(Blocker::Observer, cx);
                    return;
                }
                // Armed hold first: without it no grant opens.
                if !armed_hold::start(mode) {
                    shell.mode_blocked(Blocker::ArmedHold, cx);
                    return;
                }
                real_input::arm(true);
                let opened = shell.core.update(cx, |core, cx| {
                    let opened = core.input_queue.open_by_mode(mode);
                    cx.notify();
                    opened
                });
                if !opened {
                    armed_hold::finish(None, true);
                    real_input::arm(false);
                    shell.relook_mode(sample_ms, cx);
                    return;
                }
                log::info!(
                    "autonomy: {} opened a grant (idle {} ms)",
                    mode.as_str(),
                    hands.idle_ms
                );
                shell.mode_waiting = None;
                shell.mode_retry.clear();
                shell.real_saved = Some(saved);
                shell.mode_opened = true;
                shell.auto_lead.reset();
                shell.drive_queue(cx);
                shell.sync_card(cx);
            });
        })
        .detach();
    }

    /// A blocker stopped the mode's attempt: report it, and try again once
    /// its retry time has passed.
    fn mode_blocked(
        &mut self,
        blocker: agent_screen_model::autonomy::Blocker,
        cx: &mut Context<Self>,
    ) {
        let now_ms = self.core.read(cx).elapsed_ms();
        let wait = self.mode_retry.blocked(blocker, now_ms);
        self.set_mode_wait(
            Some(agent_screen_model::autonomy::ModeWait::Blocked(blocker)),
            cx,
        );
        self.relook_mode(wait, cx);
    }

    /// What the requests waiting for the mode wait on, for `input_queue
    /// status`. A blocker is logged as it starts and ends, not per look.
    fn set_mode_wait(
        &mut self,
        wait: Option<agent_screen_model::autonomy::ModeWait>,
        cx: &mut Context<Self>,
    ) {
        use agent_screen_model::autonomy::ModeWait;
        let was = self.core.read(cx).input_queue.waiting_on;
        if was == wait {
            return;
        }
        match (was, wait) {
            (_, Some(ModeWait::Blocked(blocker))) => {
                log::info!("autonomy: the grant waits: {}", blocker.waiting_on());
            }
            (Some(ModeWait::Blocked(blocker)), _) => {
                log::info!("autonomy: no longer {}", blocker.waiting_on());
            }
            _ => {}
        }
        self.core
            .update(cx, |core, _| core.input_queue.waiting_on = wait);
    }

    /// Drive the queue again after `ms`, so a mode's grant opens as soon as
    /// what blocked it clears. One look is scheduled at a time; it ends
    /// with no request waiting for the mode (`open_step` is `Idle`).
    fn relook_mode(&mut self, ms: u64, cx: &mut Context<Self>) {
        if self.mode_relook {
            return;
        }
        self.mode_relook = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(ms))
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.mode_relook = false;
                shell.drive_queue(cx);
            });
        })
        .detach();
    }

    /// Stop, in Auto or YOLO, from the chord, the Input Bar or the menu: the
    /// grant and its loan end, a front hold ends, a Keyboard Borrow stops,
    /// the pointer and front come back, and the mode is Ask (ADR 0025).
    pub fn stop_autonomy(&mut self, source: crate::autonomy::Source, cx: &mut Context<Self>) {
        crate::mac::ime::stop_typing();
        let switched = self.core.update(cx, |core, cx| {
            if core.input_queue.hold().is_some() {
                core.input_queue.end_hold();
            }
            core.stop_autonomy(source, cx)
        });
        if self.core.read(cx).input_queue.queue.grant().is_some() {
            self.revoke_input(cx);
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
            let _ = this.update(cx, |shell, cx| {
                let granted = shell.core.read(cx).input_queue.queue.grant().is_some();
                shell.sync_bar(granted, cx);
            });
        })
        .detach();
        self.drive_queue(cx);
        self.push_setup(cx);
    }

    /// In Auto or YOLO, start the front hold for the oldest front request
    /// by itself: in Auto when the hands are At Rest, in YOLO once a hold
    /// may start. Not for a Protected App, nor a display in Takeover
    /// (ADR 0025).
    fn front_by_mode(&mut self, cx: &mut Context<Self>) {
        use agent_screen_model::autonomy::{self, Crossing, Decision, Subject};
        let mode = crate::autonomy::mode();
        if !mode.acts() || self.front_opening {
            return;
        }
        let first = {
            let core = self.core.read(cx);
            if core.input_queue.hold().is_some() || crate::mac::ime::borrowing() {
                return;
            }
            core.input_queue.first_front().filter(|(display, app)| {
                core.displays.get(*display).is_some_and(|d| !d.takeover)
                    && core.input_queue.may_start(*display, *app)
            })
        };
        let Some((display, app)) = first else {
            return;
        };
        // Only while the app is the user's front: otherwise the request
        // runs by itself.
        if crate::mac::input::front() != Some(app) {
            return;
        }
        self.front_opening = true;
        cx.spawn(async move |this, cx| {
            let (hands, protected) = cx
                .background_executor()
                .spawn(async move {
                    (
                        crate::mac::activity::hands(),
                        crate::autonomy::protected_pid(app),
                    )
                })
                .await;
            let subject = Subject {
                protected,
                ..Subject::default()
            };
            let decision = autonomy::decide(mode, Crossing::FrontHold, subject, &hands);
            let _ = this.update(cx, |shell, cx| {
                shell.front_opening = false;
                if decision != Decision::Go || crate::autonomy::mode() != mode {
                    return;
                }
                if shell.core.read(cx).input_queue.hold().is_some() {
                    return;
                }
                crate::control::front_hold::by_mode(shell.core.clone(), display, app, mode, cx);
            });
        })
        .detach();
    }

    /// A grant the mode opened ended: put the pointer, front app and
    /// focused window back, touched or not, then send what the armed hold
    /// kept, and let the next grant wait `HOLD_GAP_MS`.
    fn end_mode_grant(
        &mut self,
        end: agent_screen_model::input_queue::GrantEnd,
        cx: &mut Context<Self>,
    ) {
        use crate::mac::{activity, armed_hold, real_input};
        let touched = real_input::touched();
        // A pop-up the grant was held for, still open as the front app
        // changes from its app to the user's and gone right after, teaches
        // that its app shows pop-ups only in front, unless the session's
        // own input may have closed it (`popup_hold::learned_from_hold`).
        let (popup, only_direct) = self.core.update(cx, |core, _| {
            (
                core.input_queue.take_held(),
                core.input_queue.take_ended_only_direct(),
            )
        });
        // Kept even when nothing is put back: the held keys go out only to
        // the saved front (#342).
        let saved = self.real_saved.take();
        // When a mode-opened grant ran only direct User Display input and the
        // user did not interrupt, atomically disarm the armed hold if zero
        // events were captured so no key can slip into `held` after we decide
        // to skip restoring focus. If any key is already held, keep the tap
        // armed and restore the saved front so held keys replay cleanly.
        let has_held_keys = if only_direct && !touched {
            !armed_hold::disarm_if_empty()
        } else {
            armed_hold::held() > 0
        };
        let close = agent_screen_model::autonomy::grant_close_for_grant(
            saved.and_then(|s| s.front),
            end.restore,
            only_direct,
            touched,
            has_held_keys,
        );
        self.mode_opened = false;
        self.auto_lead.reset();
        self.sync_bar(false, cx);
        self.restoring = true;
        self.sync_glow(cx);
        let started = Instant::now();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .spawn(async move {
                    use agent_screen_model::autonomy::GrantClose;
                    // Read before anything is put back.
                    let popup = popup.map(|held| {
                        crate::mac::popups::Held::at_end(held.pid, held.window, held.acted)
                    });
                    let confirmed = match (close, saved) {
                        (GrantClose::Restore, Some(saved)) => real_input::restore_by_mode(saved),
                        (GrantClose::Verify, Some(saved)) => real_input::still_front(saved),
                        _ => false,
                    };
                    // Only a confirmed restore to a known app teaches: a
                    // grant whose end only checked the front, or could not
                    // put it back, closed no pop-up that way
                    // (`popup_hold::learned_from_hold`).
                    if let Some(popup) = popup {
                        let restored_to = saved
                            .filter(|_| close == GrantClose::Restore && confirmed)
                            .and_then(|saved| saved.front);
                        popup.learn_after(restored_to);
                    }
                    if !confirmed && armed_hold::held() > 0 {
                        log::info!(
                            "autonomy: the saved front isn't in front; held keys are dropped"
                        );
                    }
                    armed_hold::finish(saved.map(|s| s.pointer), confirmed);
                    activity::hold_ended();
                    if !touched {
                        activity::completed_untouched();
                    }
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                log::info!(
                    "autonomy: the grant the mode opened ended{}",
                    if touched { " at the user's touch" } else { "" }
                );
                shell.glow_restore = Some(started.elapsed());
                shell.restoring = false;
                shell.sync_glow(cx);
                real_input::arm(false);
                shell.core.update(cx, |core, cx| {
                    core.input_queue.ended(end);
                    cx.notify();
                });
                shell.drive_queue(cx);
            });
        })
        .detach();
    }

    /// The user answers a Window Request from the card: a window given
    /// goes over as a Handover. False when there was no matching request.
    pub fn answer_window(
        &mut self,
        id: DisplayId,
        lifetime: Option<u64>,
        request: Option<RequestId>,
        give: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let answer = if give { Answer::Give } else { Answer::Keep };
        self.core.update(cx, |core, cx| {
            if let Some(lt) = lifetime
                && !core.displays.get(id).is_some_and(|d| d.lifetime == lt)
            {
                return false;
            }
            core.answer(id, Kind::Window, request, answer, cx).is_ok()
        })
    }

    /// The user answers a Control Request from the card: Continue hands
    /// the display back as the Viewer's button does, Keep Control leaves
    /// the Takeover. False when there was no request.
    pub fn answer_control(&mut self, id: DisplayId, give: bool, cx: &mut Context<Self>) -> bool {
        let answer = if give { Answer::Continue } else { Answer::Keep };
        self.core
            .update(cx, |core, cx| {
                core.answer(id, Kind::Control, None, answer, cx)
            })
            .is_ok()
    }

    /// The user answers a Help Request without taking over: Continue, or
    /// Reply with their words, from the card or the notification, for the
    /// `request` they saw.
    pub fn answer_help(
        &mut self,
        id: DisplayId,
        request: Option<RequestId>,
        answer: Answer,
        cx: &mut Context<Self>,
    ) -> Result<(), Unanswered> {
        let answered = self.core.update(cx, |core, cx| {
            core.answer(id, Kind::Help, request, answer, cx)
        });
        self.sync_card(cx);
        answered
    }

    /// Give a Window, on the Help Card: the Viewer's Give menu, for the
    /// display that asked, dropping from the card's button at `button`.
    /// The window the user picks goes over as a Handover, which answers
    /// the Help Request (ADR 0015).
    pub fn card_give(
        &mut self,
        id: DisplayId,
        button: Option<gpui::Bounds<gpui::Pixels>>,
        cx: &mut Context<Self>,
    ) {
        let at = button.zip(self.card.as_ref()).map(|(b, (_, window))| {
            let frame = native::frame(window);
            (
                frame.origin.x + f64::from(f32::from(b.origin.x)),
                frame.origin.y + frame.size.height
                    - f64::from(f32::from(b.origin.y + b.size.height))
                    - 4.0,
            )
        });
        self.pop_window_menu(id, WindowMenu::Give, at, None, cx);
    }

    /// A notification's click or action. Clicking only opens the display;
    /// the user's first input there, or Take Over, starts a Takeover.
    /// Continue and Reply answer the Help Request `request` the
    /// notification was posted for, if it still stands.
    fn notification_action(
        &mut self,
        display: DisplayId,
        request: Option<RequestId>,
        action: notify::Action,
        cx: &mut Context<Self>,
    ) {
        let Some((open, allows_takeover)) = self.core.read(cx).displays.get(display).map(|d| {
            (
                d.open_request(Kind::Help).map(|r| r.id),
                d.kind.capabilities().allows_takeover,
            )
        }) else {
            return;
        };
        let helping = open.is_some();
        if helping && request.is_some() && request != open {
            // Posted for a request the agent replaced since: the new one's
            // notification and card stand, and this answer goes nowhere.
            log::info!("display {display}: notification answer for a replaced Help Request");
            return;
        }
        let (answered, draft) = match action {
            notify::Action::TakeOver if helping => {
                if allows_takeover {
                    self.open_for_help(display, cx);
                }
                return;
            }
            notify::Action::Continue if helping => (
                self.answer_help(display, request, Answer::Continue, cx),
                None,
            ),
            notify::Action::Reply(text) if helping => (
                self.answer_help(display, request, Answer::Reply(text.clone()), cx),
                Some(text),
            ),
            _ => {
                self.card_open(display, cx);
                return;
            }
        };
        let Err(why) = answered else {
            return;
        };
        log::info!(
            "display {display}: notification answer not taken: {}",
            why.message()
        );
        // Too long to send: the card opens the field with what they typed,
        // for them to shorten.
        if let (Unanswered::Unfit, Some(text), Some(open)) = (why, draft, open)
            && !text.trim().is_empty()
        {
            self.core
                .update(cx, |core, _| core.displays.recall_help(display));
            self.reply_draft = Some((display, open, text));
            self.sync_card(cx);
            return;
        }
        // A Takeover began, or an older agent's request: open the display,
        // where the card or the Viewer shows what stands.
        self.card_open(display, cx);
    }

    /// The Help Card's window, for a test hook that types into it.
    pub fn card_window(&self) -> Option<WindowHandle<HelpCard>> {
        self.card.as_ref().map(|(card, _)| *card)
    }

    /// Test hook: answer the display's Help Request as a click on the card
    /// or a notification's action would. True when it was answered.
    pub fn debug_answer_help(
        &mut self,
        id: DisplayId,
        answer: &str,
        text: String,
        via_notification: bool,
        request: Option<RequestId>,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        let open = |shell: &Self, cx: &mut Context<Self>| {
            shell
                .core
                .read(cx)
                .displays
                .get(id)
                .is_some_and(|d| d.requests.is_open(Kind::Help))
        };
        let was_open = open(self, cx);
        if via_notification {
            let action = match answer {
                "continue" => notify::Action::Continue,
                "reply" => notify::Action::Reply(text),
                "takeOver" => notify::Action::TakeOver,
                "open" => notify::Action::Open,
                other => return Err(format!("no notification action {other:?}")),
            };
            self.notification_action(id, request, action, cx);
            return Ok(was_open && !open(self, cx));
        }
        match answer {
            "continue" => Ok(self.answer_help(id, request, Answer::Continue, cx).is_ok()),
            "later" => {
                self.card_later(id, cx);
                Ok(false)
            }
            "takeOver" => {
                self.open_for_help(id, cx);
                Ok(was_open)
            }
            other => Err(format!("no Help Card answer {other:?}")),
        }
    }

    /// The user's own revoke, from the Viewer or Peek: the agent takes no
    /// more of their windows without asking. Nothing moves.
    pub fn revoke_access(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| {
            if let Some(access) = core.displays.access_mut(id)
                && access.revoke(None).unwrap_or(false)
            {
                log::info!("display {id}: the user revoked window access");
                crate::mac::recording::note(
                    id,
                    serde_json::json!({ "action": "windowAccess", "revoke": "user" }),
                );
                cx.notify();
            }
        });
    }

    /// A click on the Help Card's picture opens the display, as a
    /// notification does. Ignored for displays that have no Viewer (e.g.
    /// physical User Displays).
    pub fn card_open(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        if !self
            .core
            .read(cx)
            .displays
            .get(id)
            .is_some_and(|d| d.kind.capabilities().shows_in_peek)
        {
            return;
        }
        self.hide_peek(cx);
        self.open_viewer(id, By::User, cx);
    }

    /// Later: put this Help Request off. The orange icon and Peek still
    /// show it; a new request from the display brings the card back.
    pub fn card_later(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, _| core.displays.put_off_help(id));
        self.sync_card(cx);
    }

    /// Window counts for the status lines.
    fn refresh_counts(&mut self, cx: &mut Context<Self>) {
        if !self.peek_shown && !self.viewer_open {
            return;
        }
        let ids: Vec<DisplayId> = self.known.iter().copied().collect();
        // The window list can wait on WindowServer; count off the UI thread.
        cx.spawn(async move |shell, cx| {
            let counts = cx
                .background_spawn(async move { windows::counts(&ids) })
                .await;
            let _ = shell.update(cx, |shell, cx| shell.show_counts(counts, cx));
        })
        .detach();
    }

    fn show_counts(
        &mut self,
        counts: std::collections::HashMap<DisplayId, usize>,
        cx: &mut Context<Self>,
    ) {
        if counts != self.window_counts {
            self.window_counts = counts.clone();
            if self.setup.is_some() {
                self.push_setup(cx);
            }
        }
        let viewer_count = self
            .viewer_display
            .and_then(|id| counts.get(&id).copied())
            .unwrap_or(0);
        if let Some((peek, _)) = &self.peek {
            let counts = counts.clone();
            let _ = peek.update(cx, |peek, _, cx| {
                if peek.counts != counts {
                    peek.counts = counts;
                    cx.notify();
                }
            });
        }
        if let Some((viewer, _)) = &self.viewer {
            let _ = viewer.update(cx, |viewer, _, cx| {
                if viewer.count != viewer_count {
                    viewer.count = viewer_count;
                    cx.notify();
                }
            });
        }
    }

    /// The display the Viewer shows, open or not.
    pub fn viewer_display(&self) -> Option<DisplayId> {
        self.viewer_display
    }

    // MARK: Peek

    fn peek_now(&self) -> u64 {
        self.peek_clock.elapsed().as_millis() as u64
    }

    fn hover_changed(&mut self, cx: &mut Context<Self>) {
        if TIDIED.with(Cell::get) {
            self.peek_intent.stop();
        }
        if (!self.permissions.complete() && !self.peek_shown)
            || self.settle_until.is_some_and(|t| t > Instant::now())
        {
            self.peek_intent.cancel_timer();
        } else {
            self.peek_intent.pointer(
                self.peek_pointer(),
                self.peek_now(),
                peek_intent::Timing::default(),
            );
        }
        self.schedule_peek_timer(cx);
    }

    fn schedule_peek_timer(&mut self, cx: &mut Context<Self>) {
        let pending = self.peek_intent.pending();
        if pending == self.peek_timer {
            return;
        }
        self.peek_timer = pending;
        let Some(timer) = pending else {
            return;
        };
        self.after(
            Duration::from_millis(timer.due_ms.saturating_sub(self.peek_now())),
            cx,
            move |shell, cx| {
                if shell.peek_timer == Some(timer) {
                    shell.peek_timer = None;
                }
                if TIDIED.with(Cell::get) {
                    shell.peek_intent.stop();
                    return;
                }
                let allowed = (shell.permissions.complete() || shell.peek_shown)
                    && !shell.settle_until.is_some_and(|t| t > Instant::now())
                    && (shell.peek_shown || shell.icon_rect().is_some() || shell.stage.is_some());
                let (pointer, now) = (shell.peek_pointer(), shell.peek_now());
                let effect =
                    peek_timer_effect(&mut shell.peek_intent, timer, pointer, now, allowed);
                shell.apply_peek_effect(effect, cx);
                shell.schedule_peek_timer(cx);
            },
        );
    }

    fn apply_peek_effect(&mut self, effect: peek_intent::Effect, cx: &mut Context<Self>) {
        match effect {
            peek_intent::Effect::Show => {
                if !self.show_peek(cx) {
                    self.peek_intent.dismiss();
                    self.peek_timer = None;
                }
            }
            peek_intent::Effect::Hide => self.hide_peek(cx),
            peek_intent::Effect::None => {}
        }
    }

    /// Whether the pointer is on the icon, on Peek, or in the gap between.
    /// Tests on a stage report hover by hand, away from the real pointer.
    fn peek_pointer(&self) -> peek_intent::Pointer {
        if self.stage.is_some() {
            return peek_intent::Pointer {
                icon: self.over_icon,
                peek: self.over_card,
            };
        }
        let at = native::mouse_location();
        let on_icon = self.icon.frame().is_some_and(|f| contains(f, at));
        let on_card = self
            .peek
            .as_ref()
            .filter(|_| self.peek_shown)
            .is_some_and(|(_, w)| {
                // Up to the menu bar: Peek hangs 6 pt below the icon.
                let mut f = native::frame(w);
                f.size.height += 8.0;
                contains(f, at)
            });
        peek_intent::Pointer {
            icon: on_icon,
            peek: on_card,
        }
    }

    /// Position sampling repairs missed AppKit/GPUI exit reports. The model
    /// owns the close deadline and keeps icon/Peek/their gap as one region.
    fn watch_pointer(&mut self, cx: &mut Context<Self>) {
        self.watch_generation += 1;
        let generation = self.watch_generation;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                let go_on = this.update(cx, |shell, cx| {
                    if shell.watch_generation != generation || !shell.peek_shown {
                        return false;
                    }
                    shell.hover_changed(cx);
                    true
                });
                if !matches!(go_on, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Displays appearing or going move screens under the pointer. Ignore
    /// hover for a moment, then follow the pointer again.
    fn settle_hover(&mut self, cx: &mut Context<Self>) {
        self.settle_until = Some(Instant::now() + Duration::from_millis(1200));
        self.after(Duration::from_millis(1250), cx, |shell, cx| {
            shell.hover_changed(cx)
        });
    }

    pub fn card_hover(&mut self, over: bool, cx: &mut Context<Self>) {
        self.over_card = over;
        self.hover_changed(cx);
    }

    fn after(
        &self,
        delay: Duration,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Shell, &mut Context<Shell>) + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, f);
        })
        .detach();
    }

    /// The user's own screens: frame and visible frame. Our panels never
    /// go on an Agent Display, where the Viewer would mirror itself.
    fn user_screens(&self) -> Vec<(NSRect, NSRect)> {
        native::screens()
            .into_iter()
            .filter(|(id, _, _)| match self.stage {
                Some(stage) => *id == stage,
                None => !self.known.contains(id),
            })
            .map(|(_, frame, visible)| (frame, visible))
            .collect()
    }

    /// The icon's frame, or None when it is not visible. Menu bar managers
    /// such as Ice park hidden items far off-screen, the notch hides
    /// overflowing ones, and while an app on an Agent Display is frontmost,
    /// macOS draws the icon in that display's menu bar.
    /// Which picture the menu bar icon shows.
    pub fn icon_state(&self) -> &'static str {
        self.icon.state()
    }

    pub fn icon_tint(&self) -> Option<&'static str> {
        self.icon.tint()
    }

    /// The update the icon's tooltip names, for `debugIcon`.
    pub fn icon_update(&self) -> Option<String> {
        self.icon.update()
    }

    /// Whether Settings shows YOLO's confirmation, for `debugAutonomy`.
    pub fn yolo_confirming(&self) -> bool {
        self.confirm == Some(agent_screen_model::settings::Confirm::Yolo)
    }

    pub fn asking_count(&self) -> usize {
        self.icon.asking_count()
    }

    fn icon_rect(&self) -> Option<NSRect> {
        let icon = self.icon.frame()?;
        let shown = self
            .user_screens()
            .iter()
            .any(|(frame, _)| intersects(*frame, icon));
        if shown {
            self.icon_home.set(Some(icon));
        }
        shown.then_some(icon)
    }

    /// Where the icon stands on the user's screen while an app on an Agent
    /// Display is frontmost, and macOS draws it in that display's menu bar:
    /// where it last stood on theirs, or as far from the right edge of
    /// their main screen as it is from that display's.
    fn icon_away(&self) -> Option<NSRect> {
        let icon = self.icon.frame()?;
        let (_, there, _) = native::screens()
            .into_iter()
            .find(|(id, frame, _)| self.known.contains(id) && intersects(*frame, icon))?;
        if let Some(home) = self.icon_home.get() {
            return Some(home);
        }
        let (frame, _) = self.user_screens().first().copied()?;
        let right = there.origin.x + there.size.width - icon.origin.x;
        let top = there.origin.y + there.size.height - icon.origin.y;
        Some(rect(
            frame.origin.x + frame.size.width - right,
            frame.origin.y + frame.size.height - top,
            icon.size.width,
            icon.size.height,
        ))
    }

    /// Where the panels drop from: the icon, or the top center of the
    /// user's screen under the pointer.
    fn anchor(&self) -> NSRect {
        if let Some(icon) = self.icon_rect().or_else(|| self.icon_away()) {
            return icon;
        }
        let screens = self.user_screens();
        let pointer = native::mouse_location();
        let (frame, visible) = screens
            .iter()
            .find(|(frame, _)| contains(*frame, pointer))
            .or(screens.first())
            .copied()
            .unwrap_or((rect(0.0, 0.0, 1440.0, 900.0), rect(0.0, 0.0, 1440.0, 875.0)));
        rect(
            frame.origin.x + frame.size.width / 2.0 - 12.0,
            visible.origin.y + visible.size.height - 24.0,
            24.0,
            24.0,
        )
    }

    /// The user's screen showing the anchor: frame and visible frame.
    fn host_screen(&self) -> Option<(NSRect, NSRect)> {
        let anchor = self.anchor();
        let screens = self.user_screens();
        screens
            .iter()
            .find(|(frame, _)| intersects(*frame, anchor))
            .or(screens.first())
            .copied()
    }

    fn show_peek(&mut self, cx: &mut Context<Self>) -> bool {
        if self.peek_intent.mode() == peek_intent::Mode::Closed {
            return false;
        }
        let Some((peek, window)) = self.peek.clone() else {
            return false;
        };
        if !self.peek_shown {
            // Ended displays whose windows are all gone close before Peek
            // would show them.
            self.core.update(cx, |core, cx| core.sweep_ended(cx));
            self.refresh_phones(cx);
        }
        let ids = peek::ordered(self.core.read(cx));
        let phone_infos: Vec<agent_screen_model::phone::PhoneInfo> = self
            .core
            .read(cx)
            .phones
            .shown()
            .into_iter()
            .map(|p| p.info.clone())
            .collect();
        let Some((screen, _)) = self.host_screen() else {
            return false;
        };
        let phone_sizes: Vec<(f64, f64)> = phone_infos.iter().map(|p| p.logical_size()).collect();
        let (w, h, tile) = Peek::size(
            ids.len() + self.creating,
            &phone_sizes,
            screen.size.width - 16.0,
        );
        let anchor = self.anchor();
        let (mid, top) = (
            anchor.origin.x + anchor.size.width / 2.0,
            anchor.origin.y - 6.0,
        );
        // Centered under the anchor, inside the screen; a card wider than
        // the screen starts at its left edge.
        let x = (mid - w / 2.0)
            .min(screen.origin.x + screen.size.width - w - 8.0)
            .max(screen.origin.x + 8.0);
        let frame = rect(x.round(), (top - h).round(), w, h);

        let active = self.viewer_open.then_some(self.viewer_display).flatten();
        let active_phone = self
            .viewer_open
            .then(|| self.viewer_phone.clone())
            .flatten();
        let creating = self.creating;
        let _ = peek.update(cx, |peek, _, cx| {
            peek.shown = true;
            peek.active = active;
            peek.active_phone = active_phone;
            peek.tile = tile;
            peek.pending = creating;
            cx.notify();
        });
        for id in &ids {
            let size = self
                .core
                .read(cx)
                .displays
                .get(*id)
                .map_or(DEFAULT_SIZE, |d| (d.width, d.height));
            self.streams.update(cx, |s, cx| {
                s.want(*id, "peek", 12, thumbnail_pixels(size), cx)
            });
        }
        // A phone Peek no longer shows, as the swapped-out entry of an
        // iPhone seen two ways, stops its picture.
        let keep: Vec<PhoneId> = phone_infos.iter().map(|i| i.id.clone()).collect();
        self.phone_streams
            .update(cx, |s, _| s.keep_subscriber("peek", &keep));
        for info in phone_infos {
            self.phone_streams
                .update(cx, |s, cx| s.want(info, "peek", 1200, cx));
        }
        self.peek_generation += 1;
        if self.peek_shown {
            let now = native::frame(&window);
            if now.size.width != frame.size.width && now.size.height == frame.size.height {
                self.slide_peek(now, frame, cx);
            } else {
                // A new height jumps: the card fills the window again.
                if now.size.width != frame.size.width {
                    self.peek_slides += 1;
                    self.slide_card = None;
                    let _ = peek.update(cx, |peek, _, _| peek.slide = None);
                }
                native::set_frame_later(&window, frame);
            }
        } else {
            self.watch_pointer(cx);
            // It slides 10 pt down out of the menu bar and fades in.
            let guard = self.peek_native_generation.clone();
            guard.set(guard.get().wrapping_add(1));
            let generation = guard.get();
            native::later(move || {
                if guard.get() != generation || TIDIED.with(Cell::get) {
                    return;
                }
                native::set_alpha(&window, 0.0);
                native::set_frame(&window, offset(frame, 10.0));
                native::order_front(&window);
                native::animate(&window, frame, 1.0, 0.24);
            });
        }
        self.peek_shown = true;
        self.device_card_wanted = false;
        self.refresh_counts(cx);
        self.sync_card(cx);
        true
    }

    /// A tile grows in or shrinks out, and the card follows it from `from`
    /// to `to`: the window spans both while the card slides inside it,
    /// then takes `to`, where the card then stands.
    fn slide_peek(&mut self, from: NSRect, to: NSRect, cx: &mut Context<Self>) {
        let Some((peek, window)) = self.peek.clone() else {
            return;
        };
        // A slide still going: it starts where the card stands now.
        let from = self.slide_card.unwrap_or(from);
        let left = from.origin.x.min(to.origin.x);
        let right = (from.origin.x + from.size.width).max(to.origin.x + to.size.width);
        let span = rect(left, to.origin.y, right - left, to.size.height);
        self.peek_slides += 1;
        let generation = self.peek_slides;
        self.slide_card = Some(to);
        let slide = peek::Slide {
            from: ((from.origin.x - left) as f32, from.size.width as f32),
            to: ((to.origin.x - left) as f32, to.size.width as f32),
            started: std::time::Instant::now(),
        };
        let _ = peek.update(cx, |peek, _, cx| {
            peek.slide = Some(slide);
            cx.notify();
        });
        native::set_frame_later(&window, span);
        self.after(
            peek::RESIZE + Duration::from_millis(30),
            cx,
            move |shell, _| {
                if shell.peek_slides != generation || !shell.peek_shown {
                    return;
                }
                shell.slide_card = None;
                // Peek draws the card where the slide left it until the
                // window has this frame, then fills the window.
                if let Some((_, window)) = shell.peek.clone() {
                    native::set_frame_later(&window, to);
                }
            },
        );
    }

    pub fn hide_peek(&mut self, cx: &mut Context<Self>) {
        self.peek_intent.dismiss();
        self.peek_timer = None;
        self.peek_native_generation
            .set(self.peek_native_generation.get().wrapping_add(1));
        // A slide going stops where it is; the next show sizes afresh.
        self.peek_slides += 1;
        self.slide_card = None;
        if let Some((peek, _)) = &self.peek {
            let _ = peek.update(cx, |peek, _, _| {
                peek.keys = false;
                peek.focused = None;
                peek.slide = None;
                peek.remind = None;
            });
        }
        // Gone from under the pointer, which GPUI won't report.
        self.over_card = false;
        if !self.peek_shown {
            return;
        }
        self.peek_shown = false;
        self.sync_card(cx);
        self.peek_generation += 1;
        let generation = self.peek_generation;
        let Some((_, window)) = self.peek.clone() else {
            return;
        };
        // Leaving: a slow start, unlike the arrival's soft landing.
        native::animate_frame(
            &window,
            offset(native::frame(&window), 6.0),
            0.14,
            native::Curve::EaseIn,
        );
        native::animate_alpha(&window, 0.0, 0.14, native::Curve::EaseIn);
        self.after(Duration::from_millis(160), cx, move |shell, cx| {
            if shell.peek_generation != generation {
                return;
            }
            native::order_out(&window);
            let ids: Vec<DisplayId> = shell.known.iter().copied().collect();
            for id in ids {
                shell
                    .streams
                    .update(cx, |s, cx| s.want(id, "peek", 0, (0, 0), cx));
            }
            shell.stop_phone_subscriber("peek", cx);
            if let Some((peek, _)) = &shell.peek {
                let _ = peek.update(cx, |peek, _, _| peek.shown = false);
            }
        });
    }

    /// A tile was clicked.
    pub fn select(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        let from = self.tile_rect(id, cx);
        self.hide_peek(cx);
        self.open_viewer_from(id, from, By::User, cx);
    }

    /// The thumbnail of a display in Peek, in Cocoa coordinates.
    fn tile_rect(&self, id: DisplayId, cx: &App) -> Option<NSRect> {
        let (_, window) = self.peek.as_ref().filter(|_| self.peek_shown)?;
        let index = peek::ordered(self.core.read(cx))
            .iter()
            .position(|&d| d == id)?;
        let card = native::frame(window);
        let tile = self.peek.as_ref()?.0.read(cx).ok()?.tile;
        let thumb = peek::thumb_height(tile) as f64;
        let step = (tile + peek::SPACING) as f64;
        let top = card.origin.y + card.size.height - peek::PADDING as f64;
        Some(rect(
            card.origin.x + peek::PADDING as f64 + index as f64 * step,
            top - thumb,
            tile as f64,
            thumb,
        ))
    }

    pub fn create_display(&mut self, cx: &mut Context<Self>) {
        // A tile says so at once, whatever macOS takes.
        self.creating += 1;
        if self.peek_shown {
            self.show_peek(cx);
        }
        // A spare of the size, or a new display: macOS takes about half a
        // second for that, off the main thread, so Peek keeps drawing.
        let spare_ids = self.core.read(cx).spare_ids();
        let scope = self.core.read(cx).park_scope();
        let grown = peek::RESIZE + Duration::from_millis(40);
        cx.spawn(async move |shell, cx| {
            let snap = cx
                .background_executor()
                .spawn(async move { crate::core::Core::probe_spares(&spare_ids, &scope) })
                .await;
            let Ok(choice) = shell.update(cx, |shell, cx| {
                let spare = shell
                    .core
                    .update(cx, |core, _| core.take_spare_with(DEFAULT_SIZE, &snap));
                match spare {
                    Some((handle, name, resize)) => {
                        let others = shell.core.read(cx).virtual_ids();
                        (Ok((handle, resize, others)), name)
                    }
                    None => {
                        let size = (DEFAULT_SIZE.0 as u32, DEFAULT_SIZE.1 as u32);
                        let (serial, name) = shell.core.update(cx, |core, _| core.next_name(size));
                        let others = shell.core.read(cx).virtual_ids();
                        (Err((serial, others)), name)
                    }
                }
            }) else {
                return;
            };
            let (plan, name) = choice;
            let executor = cx.background_executor().clone();
            let made = cx
                .background_executor()
                .spawn({
                    let name = name.clone();
                    async move {
                        match plan {
                            Ok((handle, resize, others)) => {
                                if resize {
                                    executor.timer(grown).await;
                                }
                                let (w, h) = (DEFAULT_SIZE.0 as u32, DEFAULT_SIZE.1 as u32);
                                let made =
                                    crate::mac::display::reuse_parked(handle, w, h, resize, others)
                                        .await;
                                (made, false)
                            }
                            Err((serial, others)) => {
                                // A new display stops every window on the Mac
                                // from drawing for a moment: start it once the
                                // waiting tile has grown in.
                                executor.timer(grown).await;
                                match crate::mac::display::create_parked(
                                    name,
                                    DEFAULT_SIZE.0 as u32,
                                    DEFAULT_SIZE.1 as u32,
                                    serial,
                                    others,
                                )
                                .await
                                {
                                    Ok(made) => (Some(made), false),
                                    // Paused: the user hears why below.
                                    Err(refused) => (None, refused.is_some()),
                                }
                            }
                        }
                    }
                })
                .await;
            let (made, refused) = made;
            let _ = shell.update(cx, |shell, cx| {
                shell.creating = shell.creating.saturating_sub(1);
                let Some(handle) = made else {
                    if refused {
                        shell.explain_paused(cx);
                    } else {
                        beep();
                    }
                    if shell.peek_shown {
                        shell.show_peek(cx);
                    }
                    return;
                };
                let Some(id) = shell.core.update(cx, |core, cx| {
                    core.adopt(handle, name, DEFAULT_SIZE, None, cx)
                }) else {
                    beep();
                    if shell.peek_shown {
                        shell.show_peek(cx);
                    }
                    return;
                };
                // Its tile takes the waiting one's place.
                if let Some((peek, _)) = &shell.peek {
                    let creating = shell.creating;
                    let _ = peek.update(cx, |peek, _, _| {
                        peek.arrived.insert(id);
                        peek.pending = creating;
                    });
                }
                // Peek stays up and grows a tile; the Viewer opens on the
                // new display, or switches to it when already open.
                shell.after(Duration::from_millis(500), cx, move |shell, cx| {
                    shell.open_viewer(id, By::App, cx)
                });
            });
        })
        .detach();
    }

    /// Say why "+" made no display: one landed on the user's screen, with
    /// Allow New Displays, or parking failed twice. After the current event,
    /// since the alert runs its own loop.
    fn explain_paused(&mut self, cx: &mut Context<Self>) {
        cx.defer(|_| {
            if crate::mac::display::paused_by_mirror() {
                let allow = native::confirm(
                    t("New displays are paused", "已暂停新建显示器"),
                    t(
                        "macOS put the last new display on top of your screen and changed your screen's resolution. Agent Screen couldn't keep that mirror off, so it released the display. A display made now would likely do the same. New displays are allowed again within 30 minutes. If you allow them now, your screen may briefly change resolution again.",
                        "macOS 把上一块新显示器叠在了你的屏幕上，并改变了屏幕分辨率。Agent Screen 未能关闭该镜像，已释放这块显示器。现在新建很可能再次如此。30 分钟内将自动恢复新建。如果现在允许，屏幕分辨率可能再次短暂变化。",
                    ),
                    t("Allow New Displays", "允许新建显示器"),
                );
                if allow {
                    crate::mac::display::allow_new_displays();
                }
            } else {
                native::alert(
                    t("New displays are paused", "已暂停新建显示器"),
                    t(
                        "macOS failed twice in a row to place a new display out of your pointer's way. New displays are paused for up to 10 minutes, or until a display ends.",
                        "macOS 连续两次未能把新显示器放到不挡鼠标的位置。新建显示器已暂停，最长 10 分钟，结束一块显示器后会提前恢复。",
                    ),
                );
            }
        });
    }

    // MARK: Viewer

    pub fn open_viewer(&mut self, id: DisplayId, by: By, cx: &mut Context<Self>) {
        self.open_viewer_from(id, None, by, cx);
    }

    /// Open the Viewer on a display. It grows out of `from`, or out of the
    /// menu bar icon. Only the user's switch away from a Takeover is a
    /// Done Signal there; the Viewer coming back withdraws one, whoever
    /// opens it, since the user may be watching again (ADR 0027).
    pub fn open_viewer_from(
        &mut self,
        id: DisplayId,
        from: Option<NSRect>,
        by: By,
        cx: &mut Context<Self>,
    ) {
        let Some((viewer, window)) = self.viewer.clone() else {
            return;
        };
        let Some(size) = self
            .core
            .read(cx)
            .displays
            .get(id)
            .map(|d| (d.width, d.height))
        else {
            return;
        };
        if self.viewer_open && self.viewer_display == Some(id) {
            native::order_front(&window);
            return;
        }
        if let Some(old) = self.viewer_display
            && old != id
        {
            // The Give menu was for the display the Viewer leaves.
            if self.picker_display(cx).is_some_and(|d| d != id) {
                self.close_picker(false, cx);
            }
            self.streams
                .update(cx, |s, cx| s.want(old, "viewer", 0, (0, 0), cx));
            if self.viewer_open {
                self.viewer_left(old, by, true, cx);
            }
        }
        self.core.update(cx, |core, cx| {
            if core
                .displays
                .note_viewer_back(id, std::time::Instant::now())
            {
                log::info!("display {id}: the user is back; the Control Request goes");
                cx.notify();
            }
        });
        let forwarder = self.core.update(cx, |core, _| core.forwarder(id));
        let lift = viewer
            .update(cx, |viewer, _, _| viewer.take_phone_touch_lift())
            .ok()
            .flatten();
        if let Some((phone_id, input)) = lift {
            self.phone_direct_input(phone_id, input, cx);
        }
        if self.viewer_phone.take().is_some() {
            self.stop_phone_subscriber("viewer", cx);
        }
        self.viewer_display = Some(id);
        let count = self
            .peek
            .as_ref()
            .and_then(|(peek, _)| peek.read_with(cx, |p, _| p.counts.get(&id).copied()).ok())
            .flatten()
            .unwrap_or(0);
        let _ = viewer.update(cx, |viewer, _, cx| {
            if viewer.sheet.as_ref().is_some_and(|s| s.display != id) {
                viewer.sheet = None;
            }
            if viewer.display != Some(id) {
                viewer.switches += 1;
                viewer.menu_bar = None;
            }
            viewer.phone = None;
            viewer.display = Some(id);
            viewer.count = count;
            viewer.drop_target = false;
            cx.notify();
        });
        viewer_input::show(Some((id, forwarder)));

        let Some((_, visible)) = self.host_screen() else {
            return;
        };
        let (w, h) = Viewer::card_size(size, (visible.size.width, visible.size.height));
        if self.viewer_open {
            // Switching displays: the card stays where the user dragged it.
            self.remember_resting(&window);
        }
        // Keep the top edge and center where the user left the card, as
        // long as a screen of theirs is still there.
        let resting = self.resting.and_then(|r| {
            let card = rect(
                r.origin.x + r.size.width / 2.0 - w / 2.0,
                r.origin.y + r.size.height - h,
                w,
                h,
            );
            let center = (
                r.origin.x + r.size.width / 2.0,
                r.origin.y + r.size.height / 2.0,
            );
            self.user_screens()
                .into_iter()
                .find(|(frame, _)| contains(*frame, center))
                .map(|(_, visible)| keep_inside(card, visible))
        });
        let frame = match resting {
            Some(frame) => frame,
            None => rect(
                (visible.origin.x + (visible.size.width - w) / 2.0).round(),
                (visible.origin.y + (visible.size.height - h) / 2.0).round(),
                w,
                h,
            ),
        };
        self.viewer_generation += 1;
        if self.viewer_open {
            native::set_frame_later(&window, frame);
            // A switch can cut an open morph short, whose timer then bails.
            self.set_morphing(false, cx);
        } else {
            // Watching only: the keyboard stays with the user's app until
            // they click into the display.
            let from = from.unwrap_or_else(|| self.anchor());
            log::debug!(
                "viewer opens at {frame:?} from {from:?}, resting {:?}",
                self.resting
            );
            let shown = window.clone();
            native::later(move || {
                native::set_alpha(&shown, 0.0);
                native::set_frame(&shown, fit_into(frame, from));
                native::order_front(&shown);
                native::animate_frame(&shown, frame, 0.45, native::Curve::Spring);
                native::animate_alpha(&shown, 1.0, 0.16, native::Curve::Settle);
            });
            self.set_morphing(true, cx);
            let generation = self.viewer_generation;
            self.after(Duration::from_millis(450), cx, move |shell, cx| {
                if shell.viewer_generation == generation {
                    shell.set_morphing(false, cx);
                }
            });
        }
        self.viewer_open = true;
        self.refresh_counts(cx);
        self.sync_card(cx);
        // Until the open animation lands, the window's frame is in flight.
        self.resting = Some(frame);
        self.viewer_settled_at = Instant::now() + Duration::from_millis(460);
        self.streams
            .update(cx, |s, cx| s.want(id, "viewer", 60, pixels(size), cx));
        self.refresh_menu_bar(cx);
        if let Some((peek, _)) = &self.peek {
            let _ = peek.update(cx, |peek, _, cx| {
                peek.active = Some(id);
                peek.active_phone = None;
                cx.notify();
            });
        }
    }

    /// The open Viewer stops showing display `id`: collapsed, or
    /// `switched` to another display. Every way it goes ends a press the
    /// user held there, since no release reaches the display any more;
    /// only the user's own collapse or switch is a Done Signal, and asks
    /// them at once with the Control Request card (ADR 0027).
    fn viewer_left(&mut self, id: DisplayId, by: By, switched: bool, cx: &mut Context<Self>) {
        let how = agent_screen_model::takeover_end::Departure::of(by == By::User, switched);
        self.core.update(cx, |core, cx| {
            if core
                .displays
                .note_viewer_left(id, std::time::Instant::now(), how)
            {
                log::info!("display {id}: the user left the Viewer in a Takeover; asking them");
                cx.notify();
            }
        });
    }

    /// For `debugPhones`: the phone the Viewer shows, Peek's display tile
    /// width and each phone tile's width as Peek lays them out.
    /// Tests: each floating panel, by name, with its whole window and its
    /// card in global top-left points, whether it shows, and whether
    /// WindowServer draws its shadow and outline.
    pub fn debug_panels(&self) -> serde_json::Value {
        let top_left = |f: NSRect| {
            let top = native::primary_height() - f.origin.y - f.size.height;
            serde_json::json!([f.origin.x, top, f.size.width, f.size.height])
        };
        let panels: [(&str, Option<&Retained<NSWindow>>); 10] = [
            ("peek", self.peek.as_ref().map(|(_, w)| w)),
            ("viewer", self.viewer.as_ref().map(|(_, w)| w)),
            ("help", self.card.as_ref().map(|(_, w)| w)),
            ("report", self.report_card.as_ref().map(|(_, w)| w)),
            ("resumed", self.resumed_card.as_ref().map(|(_, w)| w)),
            ("update", self.update_card.as_ref().map(|(_, w)| w)),
            ("device", self.device_card.as_ref().map(|(_, w)| w)),
            ("crash", self.crash_card.as_ref().map(|(_, w)| w)),
            ("picker", self.picker.as_ref().map(|(_, w)| w)),
            ("bar", self.bar.as_ref().map(|(_, w)| w)),
        ];
        panels
            .into_iter()
            .filter_map(|(name, window)| {
                let window = window?;
                Some((
                    name.to_string(),
                    serde_json::json!({
                        "window": top_left(native::window_frame(window)),
                        "card": top_left(native::frame(window)),
                        "visible": native::is_visible(window),
                        "shadow": native::has_shadow(window),
                    }),
                ))
            })
            .collect::<serde_json::Map<_, _>>()
            .into()
    }

    pub fn debug_phones(&self, cx: &App) -> serde_json::Value {
        let tile = self
            .peek
            .as_ref()
            .and_then(|(peek, _)| peek.read(cx).ok())
            .map_or(peek::TILE_WIDTH, |peek| peek.tile);
        let phone_tiles: serde_json::Map<String, serde_json::Value> = self
            .core
            .read(cx)
            .phones
            .shown()
            .iter()
            .map(|p| {
                let width = peek::ROW.phone_tile(tile, p.info.logical_size());
                (p.info.id.clone(), serde_json::json!(width))
            })
            .collect();
        let viewer_phone = self
            .viewer_open
            .then(|| self.viewer_phone.clone())
            .flatten();
        // The phone Viewer's window, in global top-left points, whether
        // WindowServer draws its shadow, and its card and controls as last
        // painted, in points from the window's top-left corner.
        let (frame, shadow) = match (&self.viewer, &viewer_phone) {
            (Some((_, window)), Some(_)) => {
                let f = native::window_frame(window);
                let top = native::primary_height() - f.origin.y - f.size.height;
                (
                    Some([f.origin.x, top, f.size.width, f.size.height]),
                    Some(native::has_shadow(window)),
                )
            }
            _ => (None, None),
        };
        let controls: serde_json::Map<String, serde_json::Value> = viewer_phone
            .is_some()
            .then(viewer::phone_controls)
            .unwrap_or_default()
            .into_iter()
            .map(|(id, rect)| (id.to_string(), serde_json::json!(rect)))
            .collect();
        let notice = self.viewer.as_ref().and_then(|(viewer, _)| {
            viewer
                .read(cx)
                .ok()
                .and_then(|v| v.phone_notice().map(str::to_string))
        });
        let stream_notice = self.viewer.as_ref().and_then(|(viewer, _)| {
            viewer
                .read(cx)
                .ok()
                .and_then(|v| v.active_phone_stream_notice(cx))
                .map(|n| viewer::phone_stream_notice_text(&n))
        });
        let setup_code = viewer_phone.as_ref().and_then(|_| {
            self.viewer
                .as_ref()
                .and_then(|(viewer, _)| viewer.read(cx).ok().and_then(|v| v.setup_code()))
        });
        let shown_infos: Vec<agent_screen_model::phone::PhoneInfo> = self
            .core
            .read(cx)
            .phones
            .shown()
            .iter()
            .map(|p| p.info.clone())
            .collect();
        let phone_debug =
            crate::phone::debug_state(&shown_infos, self.phone_streams.read(cx).debug());
        let mut out = serde_json::json!({
            "viewerPhone": viewer_phone,
            "viewerFrame": frame,
            "viewerShadow": shadow,
            "viewerControls": controls,
            "viewerNotice": notice,
            "viewerStreamNotice": stream_notice,
            "viewerSetupCode": setup_code,
            "peekShown": self.peek_shown,
            "peekTile": tile,
            "peekPhoneTiles": phone_tiles,
            "deviceCardShown": self.device_card_shown,
            "dismissedPhones": self
                .core
                .read(cx)
                .phones
                .dismissed
                .iter()
                .cloned()
                .collect::<Vec<_>>(),
        });
        if let (Some(dst), Some(src)) = (out.as_object_mut(), phone_debug.as_object()) {
            for (k, v) in src {
                dst.insert(k.clone(), v.clone());
            }
        }
        out
    }

    /// Tests: a click on the phone Viewer's control `id`, at its middle,
    /// queued on AppKit's event loop as the user's click arrives.
    pub fn debug_phone_viewer_click(&self, id: &str) -> Result<(), String> {
        let (Some(phone_id), Some((_, window))) = (&self.viewer_phone, &self.viewer) else {
            return Err("the Viewer shows no phone".into());
        };
        if !crate::phone::is_test_phone(phone_id) {
            return Err("debugPhoneViewerClick only targets synthetic test phones".into());
        }
        let [x, y, w, h] = viewer::phone_controls()
            .into_iter()
            .find(|(control, _)| *control == id)
            .map(|(_, rect)| rect)
            .ok_or_else(|| format!("the phone Viewer has no {id}"))?;
        native::post_click(window, (x + w / 2.0, y + h / 2.0))
    }

    /// Post one synthetic pointer event into the phone Viewer's window for
    /// `debugPhoneViewerPointer`, on a real or synthetic phone alike. Points
    /// are fractions (`0.0..=1.0`) of the measured `phone-screen` rect. Events
    /// only enter AppKit's queue, so the user's pointer never moves. Returns
    /// the `phone-screen` rect `[x, y, w, h]` in window points.
    pub fn debug_phone_viewer_pointer(
        &self,
        event: &DebugPointerEvent,
    ) -> Result<[f64; 4], String> {
        use objc2_app_kit::NSEventType;
        let (Some(_), Some((_, window))) = (&self.viewer_phone, &self.viewer) else {
            return Err("the Viewer shows no phone".into());
        };
        let controls = viewer::phone_controls();
        let rect = |id: &str| {
            controls
                .iter()
                .find(|(control, _)| *control == id)
                .map(|(_, rect)| *rect)
                .ok_or_else(|| format!("the phone Viewer has no {id}"))
        };
        let screen = rect("phone-screen")?;
        let [sx, sy, sw, sh] = screen;
        let at = |x: f64, y: f64| (sx + x.clamp(0.0, 1.0) * sw, sy + y.clamp(0.0, 1.0) * sh);
        match event {
            DebugPointerEvent::Down(x, y) => {
                native::post_mouse_event(window, NSEventType::LeftMouseDown, at(*x, *y), 1.0)?
            }
            DebugPointerEvent::Drag(x, y) => {
                native::post_mouse_event(window, NSEventType::LeftMouseDragged, at(*x, *y), 1.0)?
            }
            DebugPointerEvent::Up(x, y) => {
                native::post_mouse_event(window, NSEventType::LeftMouseUp, at(*x, *y), 0.0)?
            }
            DebugPointerEvent::Scroll {
                x,
                y,
                dx,
                dy,
                phase,
            } => native::post_scroll_wheel(window, at(*x, *y), (*dx, *dy), *phase)?,
            DebugPointerEvent::Click(id) => {
                let [x, y, w, h] = rect(id)?;
                native::post_click(window, (x + w / 2.0, y + h / 2.0))?
            }
        }
        Ok(screen)
    }

    /// Connected phone tile was clicked in Peek.
    pub fn select_phone(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.hide_peek(cx);
        self.open_phone_viewer(id, None, cx);
    }

    /// Open the Viewer on a connected phone screen.
    pub fn open_phone_viewer(&mut self, id: PhoneId, from: Option<NSRect>, cx: &mut Context<Self>) {
        let Some((viewer, window)) = self.viewer.clone() else {
            return;
        };
        let info = {
            let core = self.core.read(cx);
            (!core.phones.is_dismissed(&id))
                .then(|| core.phones.get(&id).map(|p| p.info.clone()))
                .flatten()
        };
        let Some(info) = info else {
            return;
        };
        if self.viewer_open && self.viewer_phone.as_deref() == Some(id.as_str()) {
            native::order_front(&window);
            return;
        }
        if let Some(old_display) = self.viewer_display.take() {
            // As a switch to another display does: the Give menu was for the
            // display the Viewer leaves, and leaving it during a Takeover is
            // the user's Done Signal, which asks them with the Control
            // Request card (ADR 0027).
            if self.picker_display(cx).is_some() {
                self.close_picker(false, cx);
            }
            self.streams
                .update(cx, |s, cx| s.want(old_display, "viewer", 0, (0, 0), cx));
            if self.viewer_open {
                self.viewer_left(old_display, By::User, true, cx);
            }
        }
        let lift = viewer
            .update(cx, |viewer, _, _| {
                if viewer.phone.as_ref() != Some(&id) {
                    viewer.take_phone_touch_lift()
                } else {
                    None
                }
            })
            .ok()
            .flatten();
        if let Some((phone_id, input)) = lift {
            self.phone_direct_input(phone_id, input, cx);
        }
        self.stop_phone_subscriber("viewer", cx);
        viewer_input::show(None);
        self.viewer_phone = Some(id.clone());

        let _ = viewer.update(cx, |viewer, _, cx| {
            viewer.sheet = None;
            viewer.display = None;
            viewer.menu_bar = None;
            if viewer.phone.as_ref() != Some(&id) {
                viewer.clear_phone_notice();
                viewer.clear_phone_stream_notice_state();
            }
            viewer.phone = Some(id.clone());
            viewer.switches += 1;
            cx.notify();
        });

        let Some((_, visible)) = self.host_screen() else {
            return;
        };
        let portrait = info.logical_size().1 >= info.logical_size().0;
        let keys = portrait
            && !agent_screen_model::phone_caps::side_keys(phone::caps(&info).keys).is_empty();
        let (w, h) = Viewer::phone_card_size(
            info.logical_size(),
            (visible.size.width, visible.size.height),
            keys,
        );
        if self.viewer_open {
            self.remember_resting(&window);
        }
        let frame = rect(
            (visible.origin.x + (visible.size.width - w) / 2.0).round(),
            (visible.origin.y + (visible.size.height - h) / 2.0).round(),
            w,
            h,
        );
        self.viewer_generation += 1;
        if self.viewer_open {
            native::set_frame_later(&window, frame);
            self.set_morphing(false, cx);
        } else {
            let from = from.unwrap_or_else(|| self.anchor());
            let shown = window.clone();
            native::later(move || {
                native::set_alpha(&shown, 0.0);
                native::set_frame(&shown, fit_into(frame, from));
                native::order_front(&shown);
                native::animate_frame(&shown, frame, 0.45, native::Curve::Spring);
                native::animate_alpha(&shown, 1.0, 0.16, native::Curve::Settle);
            });
            self.set_morphing(true, cx);
            let generation = self.viewer_generation;
            self.after(Duration::from_millis(450), cx, move |shell, cx| {
                if shell.viewer_generation == generation {
                    shell.set_morphing(false, cx);
                }
            });
        }
        self.viewer_open = true;
        self.sync_card(cx);
        self.resting = Some(frame);
        self.viewer_settled_at = Instant::now() + Duration::from_millis(460);
        if !info.available {
            let changed = self.make_phone_changed_cb(cx);
            phone::on_surface_opened(&info, changed);
        }
        self.phone_streams
            .update(cx, |s, cx| s.want(info, "viewer", 90, cx));
        if let Some((peek, _)) = &self.peek {
            let _ = peek.update(cx, |peek, _, cx| {
                peek.active = None;
                peek.active_phone = Some(id);
                cx.notify();
            });
        }
    }

    // MARK: Connected phones

    pub fn refresh_phones(&mut self, cx: &mut Context<Self>) {
        if self.phone_discovering {
            self.phone_refresh_pending = true;
            return;
        }
        self.phone_discovering = true;
        cx.spawn(async move |this, cx| {
            let discovered = cx
                .background_executor()
                .spawn(async { phone::discover_all() })
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.phone_discovering = false;
                // Peek's phone tiles: which phones, and their sizes. One
                // phone seen two ways swaps tiles with no change in count.
                let tiles = |shell: &Shell, cx: &Context<Shell>| -> Vec<(PhoneId, (u32, u32))> {
                    shell
                        .core
                        .read(cx)
                        .phones
                        .shown()
                        .iter()
                        .map(|p| (p.info.id.clone(), p.info.screen_size))
                        .collect()
                };
                let before = tiles(shell, cx);
                let gone = shell.core.update(cx, |core, cx| {
                    core.sync_phones_with_grace(discovered, 3, cx)
                });
                let infos: Vec<agent_screen_model::phone::PhoneInfo> = shell
                    .core
                    .read(cx)
                    .phones
                    .devices
                    .values()
                    .map(|p| p.info.clone())
                    .collect();
                if shell.viewer_open
                    && let Some(vid) = shell.viewer_phone.clone()
                    && let Some(info) = infos.iter().find(|i| i.id == vid && !i.available).cloned()
                {
                    let changed = shell.make_phone_changed_cb(cx);
                    phone::on_surface_opened(&info, changed);
                }
                shell.phone_streams.update(cx, |s, cx| {
                    for id in &gone {
                        s.drop_phone(id);
                    }
                    // A phone set up while Peek or the Viewer shows it
                    // starts its picture.
                    for info in &infos {
                        s.update_info(info, cx);
                    }
                });
                if shell.peek_shown && tiles(shell, cx) != before {
                    shell.show_peek(cx);
                }
                if shell.device_card_shown {
                    shell.sync_device_card(cx);
                }
                if std::mem::take(&mut shell.phone_refresh_pending) {
                    shell.refresh_phones(cx);
                } else if let Some((viewer, _)) = &shell.viewer {
                    let _ = viewer.update(cx, |v, _, cx| {
                        if v.phone_retrying {
                            v.phone_retrying = false;
                            cx.notify();
                        }
                    });
                }
            });
        })
        .detach();
    }

    /// Open macOS System Settings -> Privacy & Security -> Camera so the user
    /// can grant Camera access for 60 FPS CoreMediaIO USB iPhone capture.
    pub fn open_camera_settings(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = std::process::Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_Camera")
            .spawn()
        {
            log::warn!("phone: failed to open System Settings Camera pane: {err}");
            if let Some(id) = self.viewer_phone.clone() {
                self.phone_refused(&id, "open Camera settings", err.to_string(), cx);
            }
        }
    }

    /// Launch macOS iPhone Mirroring when the user clicks Open iPhone Mirroring
    /// in the Viewer setup view or Add Device card, then re-scan phones.
    pub fn open_iphone_mirroring(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async { phone::open_iphone_mirroring() })
                .await;
            if let Err(err) = res {
                log::warn!("phone: open iPhone Mirroring failed: {err}");
                let _ = this.update(cx, |shell, cx| {
                    if let Some(id) = shell.viewer_phone.clone() {
                        shell.phone_refused(&id, "open iPhone Mirroring", err, cx);
                    }
                });
                return;
            }
            for delay_ms in [1200u64, 2500] {
                cx.background_executor()
                    .timer(Duration::from_millis(delay_ms))
                    .await;
                let _ = this.update(cx, |shell, cx| shell.refresh_phones(cx));
            }
        })
        .detach();
    }

    /// Run a data-driven [`phone::setup::SetupAction`] triggered from the phone
    /// Viewer's setup screen (ADR 0037).
    /// A callback for phone setup work that runs off the main thread: each
    /// call repaints the Viewer and rescans phones, so progress (a CoreDevice
    /// download, an unlocked iPhone) shows as it happens.
    pub(crate) fn make_phone_changed_cb(&self, cx: &mut Context<Self>) -> phone::driver::Changed {
        use futures::StreamExt;
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
        cx.spawn(async move |this, cx| {
            while rx.next().await.is_some() {
                let _ = this.update(cx, |shell, cx| {
                    if let Some((viewer, _)) = &shell.viewer {
                        let _ = viewer.update(cx, |_, _, cx| cx.notify());
                    }
                    shell.refresh_phones(cx);
                });
            }
        })
        .detach();
        std::sync::Arc::new(move || {
            let _ = tx.unbounded_send(());
        })
    }

    pub(crate) fn run_phone_setup_action(
        &mut self,
        id: PhoneId,
        action: phone::setup::SetupAction,
        cx: &mut Context<Self>,
    ) {
        use phone::setup::SetupAction;

        match action {
            SetupAction::Retry => self.reconnect_phone(id, cx),
            SetupAction::RetryEndpoint => self.retry_remote_phone(id, cx),
            SetupAction::RemoveEndpoint => self.remove_phone(id, cx),
            SetupAction::OpenCameraSettings => self.open_camera_settings(cx),
            SetupAction::OpenMirroring => self.open_iphone_mirroring(cx),
            SetupAction::RestartAdb => self.restart_adb(cx),
            SetupAction::StartWda | SetupAction::AskTrust | SetupAction::RevealDeveloperMode => {
                let Some(info) = self.core.read(cx).phones.get(&id).map(|p| p.info.clone()) else {
                    return;
                };
                let changed = self.make_phone_changed_cb(cx);
                if let Err(err) = phone::run_setup(&info, action, changed) {
                    self.phone_refused(&id, "setup", err.message, cx);
                }
            }
        }
    }

    /// Refresh EraMesh and Tailscale peer/forward status off the main thread
    /// and resize/redraw the Add Device card when new peers appear.
    pub fn refresh_mesh(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let _ = cx
                .background_executor()
                .spawn(async { phone::endpoints::refresh_mesh(true) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if let Some((card, _)) = &shell.device_card {
                    let _ = card.update(cx, |_, _, cx| cx.notify());
                }
                if shell.device_card_shown {
                    shell.sync_device_card(cx);
                }
            });
        })
        .detach();
    }

    /// Persist a remote Android/iOS endpoint (EraMesh / Tailscale / direct TCP)
    /// and scan phones immediately so it connects right away.
    pub fn add_remote_phone(
        &mut self,
        endpoint: agent_screen_model::remote_phone::RemoteEndpoint,
        cx: &mut Context<Self>,
    ) {
        let added = phone::endpoints::add_endpoint(endpoint);
        let pid = added.phone_id();
        self.core.update(cx, |core, cx| {
            core.restore_phone(&pid, cx);
        });
        if let Some((card, _)) = &self.device_card {
            let _ = card.update(cx, |_, _, cx| cx.notify());
        }
        if self.device_card_shown {
            self.sync_device_card(cx);
        }
        self.refresh_phones(cx);
    }

    /// Clear cached probe/backoff state for `id`, restart its stream while
    /// preserving subscribers (`viewer`/`peek`/`card`), and trigger a fresh
    /// device scan immediately (Reconnect button).
    pub fn reconnect_phone(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        if let Some(info) = self.core.read(cx).phones.get(&id).map(|p| p.info.clone()) {
            // Try Again streams the driver's progress into the Viewer.
            let changed = self.make_phone_changed_cb(cx);
            if let Err(err) = phone::run_setup(&info, phone::setup::SetupAction::Retry, changed) {
                self.phone_refused(&id, "retry", err.message, cx);
            }
        } else {
            phone::endpoints::retry_endpoint(&id);
        }
        self.phone_streams.update(cx, |s, cx| {
            s.retry(&id, cx);
        });
        if self.viewer_open
            && self.viewer_phone.as_ref() == Some(&id)
            && !self.phone_streams.read(cx).wanted(&id)
        {
            let info = self.core.read(cx).phones.get(&id).map(|p| p.info.clone());
            if let Some(info) = info {
                self.phone_streams
                    .update(cx, |s, cx| s.want(info, "viewer", 90, cx));
            }
        }
        if let Some((viewer, _)) = &self.viewer {
            let _ = viewer.update(cx, |v, _, cx| {
                v.phone_retrying = true;
                cx.notify();
            });
        }
        self.refresh_phones(cx);
    }

    /// Clear retry backoff for a configured remote phone, restart any active
    /// stream without dropping subscribers, and scan immediately.
    pub fn retry_remote_phone(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        phone::endpoints::retry_endpoint(&id);
        self.phone_streams.update(cx, |s, cx| {
            s.retry(&id, cx);
        });
        if let Some((viewer, _)) = &self.viewer {
            let _ = viewer.update(cx, |v, _, cx| {
                v.phone_retrying = true;
                cx.notify();
            });
        }
        self.refresh_phones(cx);
    }

    /// Restart the local ADB server (`adb kill-server && adb start-server`)
    /// from the Viewer's Android setup card and refresh phones immediately.
    pub fn restart_adb(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async { phone::restart_adb() })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if let Err(err) = res {
                    if let Some(id) = shell.viewer_phone.clone() {
                        shell.phone_refused(&id, "restart adb", err, cx);
                    }
                } else {
                    shell.refresh_phones(cx);
                }
            });
        })
        .detach();
    }

    pub fn answer_phone_access(&mut self, req_id: u64, allow: bool, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.answer_phone_access(req_id, allow, cx));
        self.sync_card(cx);
    }

    pub fn phone_take_over(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.take_over_phone(&id, cx));
    }

    pub fn phone_hand_back(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.hand_back_phone(&id, cx));
    }

    /// `who` (Peek, the Viewer or the Help Card) stops showing phones. A
    /// USB iPhone nothing shows and no Agent Session uses lets its video
    /// tunnel go a moment later; showing it again starts one.
    fn stop_phone_subscriber(&mut self, who: &'static str, cx: &mut Context<Self>) {
        self.phone_streams.update(cx, |s, _| s.stop_subscriber(who));
        self.after(Duration::from_secs(2), cx, |shell, cx| {
            let unused: Vec<PhoneId> = shell
                .core
                .read(cx)
                .phones
                .devices
                .values()
                .filter(|p| !p.is_live())
                .map(|p| p.info.id.clone())
                .filter(|id| !phone::shown(id, cx))
                .collect();
            for id in unused {
                phone::released(&id);
            }
        });
    }

    /// Keep Control on a phone's Control Request card: the Takeover stays.
    pub fn phone_keep_control(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| {
            if core.phones.keep_control(&id) {
                cx.notify();
            }
        });
        self.sync_card(cx);
    }

    /// Take Over on a phone's Help Card: the Viewer opens on the phone in
    /// a Takeover, as for a display.
    pub fn phone_open_for_help(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.hide_peek(cx);
        self.open_phone_viewer(id.clone(), None, cx);
        self.core
            .update(cx, |core, cx| core.take_over_phone(&id, cx));
        self.sync_card(cx);
    }

    /// Continue on a phone's Help Card: the agent goes on without a
    /// Takeover.
    pub fn phone_continue(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.continue_phone(&id, cx));
        self.sync_card(cx);
    }

    /// Later on a phone's Help Card: the card steps aside until the agent
    /// asks again; the orange icon and Peek still show it.
    pub fn phone_help_later(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| {
            if core.phones.put_off_help(&id) {
                cx.notify();
            }
        });
        self.sync_card(cx);
    }

    pub fn phone_disconnect(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.disconnect_phone(&id, true, cx));
    }

    /// Remove a phone/device from Peek and Agent Screen until the user adds it
    /// back from Add Device. Closes its Viewer if open, detaches any live
    /// agent, stops streaming, and persists the removal.
    pub fn remove_phone(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        if let Some(ep) = phone::endpoints::remove_endpoint_returning(&id) {
            if self.viewer_open && self.viewer_phone.as_ref() == Some(&id) {
                self.close_viewer(By::User, cx);
            }
            self.phone_streams.update(cx, |s, _| {
                s.drop_phone(&id);
            });
            // Detach any live agent session, cancel pending access waiters,
            // wake control waiters, and evict from `core.phones` immediately
            // without persisting to `dismissed-phones`.
            self.core.update(cx, |core, cx| {
                let pending_reqs: Vec<u64> = core
                    .phones
                    .requests
                    .iter()
                    .filter(|r| r.phone_id == id)
                    .map(|r| r.id)
                    .collect();
                for req_id in pending_reqs {
                    core.cancel_phone_access(req_id, cx);
                }
                core.disconnect_phone(&id, true, cx);
                core.wake_phone_control(&id, serde_json::json!({ "event": "disconnectedByUser" }));
                core.phones.devices.remove(&id);
                core.phones.kept.remove(&id);
                core.phone_trees.remove(&id);
                phone::disconnected(&id);
                cx.notify();
            });
            if let Some((card, _)) = &self.device_card {
                let _ = card.update(cx, |_, _, cx| cx.notify());
            }
            if self.peek_shown {
                self.show_peek(cx);
            }
            self.sync_card(cx);
            // Tear down the remote transport (`adb disconnect` / WDA tunnels)
            // off the main thread BEFORE scanning phones so `adb devices -l`
            // cannot resurrect a just-removed wireless Android.
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .spawn(async move {
                        phone::endpoints::disconnect_remote(&ep);
                    })
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    shell.refresh_phones(cx);
                });
            })
            .detach();
            return;
        }
        let affected = self.core.update(cx, |core, cx| core.dismiss_phone(&id, cx));
        if self.viewer_open
            && self
                .viewer_phone
                .as_ref()
                .is_some_and(|vp| affected.contains(vp))
        {
            self.close_viewer(By::User, cx);
        }
        self.phone_streams.update(cx, |s, _| {
            for pid in &affected {
                s.drop_phone(pid);
            }
        });
        if self.peek_shown {
            self.show_peek(cx);
        }
        self.sync_card(cx);
    }

    /// Re-add a previously removed phone/device and refresh Peek/DeviceCard.
    pub fn restore_phone(&mut self, id: PhoneId, cx: &mut Context<Self>) {
        let restored = self.core.update(cx, |core, cx| core.restore_phone(&id, cx));
        if restored {
            if self.peek_shown {
                self.show_peek(cx);
            }
            self.sync_card(cx);
            self.refresh_phones(cx);
        }
    }

    /// Re-add currently offline removed phones/devices without touching
    /// connected devices the user chose to keep removed.
    pub fn restore_offline_phones(&mut self, cx: &mut Context<Self>) {
        let count = self
            .core
            .update(cx, |core, cx| core.restore_offline_phones(cx));
        if count > 0 {
            if self.peek_shown {
                self.show_peek(cx);
            }
            self.sync_card(cx);
            self.refresh_phones(cx);
        }
    }

    pub fn phone_direct_input(
        &mut self,
        id: PhoneId,
        input: phone::DirectInput,
        cx: &mut Context<Self>,
    ) {
        let is_up = matches!(input, phone::DirectInput::PointerUp { .. });
        let Some(info) = self.core.update(cx, |core, cx| {
            if core.phones.is_dismissed(&id) {
                return None;
            }
            let info = core.phones.get(&id).map(|p| p.info.clone());
            if info.as_ref().is_some_and(|i| i.available) {
                core.take_over_phone(&id, cx);
            }
            info
        }) else {
            if let phone::DirectInput::PointerUp { x, y, click_count } = input {
                let id_bg = id.clone();
                phone::enqueue_viewer_job(&id, move || {
                    phone::release_direct_press(&id_bg, x, y, click_count);
                });
            }
            return;
        };
        if !info.available {
            if is_up {
                // Best-effort lift when the phone just went unavailable, without
                // starting a new Takeover or flashing an error notice.
                phone::enqueue_viewer_job(&id, move || {
                    if let Err(err) = phone::dispatch_direct(&info, input) {
                        log::debug!(
                            "phone {}: best-effort lift after unavailable failed: {err}",
                            info.id
                        );
                    }
                });
                return;
            }
            // Once per press, not for each move of a drag.
            if matches!(input, phone::DirectInput::PointerDown { .. }) {
                self.phone_unavailable(&info, cx);
            }
            return;
        }
        if matches!(input, phone::DirectInput::Scroll { .. }) {
            let (tx, rx) = futures::channel::oneshot::channel();
            phone::enqueue_viewer_scroll(info, input, move |res| {
                let _ = tx.send(res);
            });
            cx.spawn(async move |this, cx| {
                if let Ok(Err(why)) = rx.await {
                    let _ = this.update(cx, |shell, cx| {
                        shell.phone_refused(&id, "pointer input", why, cx)
                    });
                }
            })
            .detach();
            return;
        }
        if let phone::DirectInput::PointerDrag { x, y } = input {
            let (tx, rx) = futures::channel::oneshot::channel();
            phone::enqueue_viewer_drag(info, x, y, move |res| {
                let _ = tx.send(res);
            });
            cx.spawn(async move |this, cx| {
                if let Ok(Err(why)) = rx.await {
                    let _ = this.update(cx, |shell, cx| {
                        shell.phone_refused(&id, "pointer input", why, cx)
                    });
                }
            })
            .detach();
            return;
        }
        self.phone_viewer_job(id, "pointer input", cx, move || {
            phone::dispatch_direct(&info, input)
        });
    }

    /// Run the user's input from the phone's Viewer on the phone's input
    /// queue. When the phone refuses it, the log and the Viewer say why.
    fn phone_viewer_job(
        &mut self,
        id: PhoneId,
        what: &'static str,
        cx: &mut Context<Self>,
        job: impl FnOnce() -> Result<(), String> + Send + 'static,
    ) {
        let (tx, rx) = futures::channel::oneshot::channel();
        phone::enqueue_viewer_job(&id, move || {
            let _ = tx.send(job());
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Err(why)) = rx.await {
                let _ = this.update(cx, |shell, cx| shell.phone_refused(&id, what, why, cx));
            }
        })
        .detach();
    }

    /// The phone refused the user's input from its Viewer: logged, and the
    /// Viewer says why while it shows the phone.
    fn phone_refused(&mut self, id: &str, what: &str, why: String, cx: &mut Context<Self>) {
        log::warn!("phone {id}: the Viewer's {what} failed: {why}");
        let notice: SharedString = tf!(
            "The phone didn't take that: {why}",
            "手机未执行此操作：{why}"
        )
        .into();
        self.phone_notice(id, notice, cx);
    }

    /// The user's input from the Viewer, for a phone that isn't available.
    fn phone_unavailable(
        &mut self,
        info: &agent_screen_model::phone::PhoneInfo,
        cx: &mut Context<Self>,
    ) {
        log::info!(
            "phone {}: the Viewer's input skipped, the phone is not available",
            info.id
        );
        let notice: SharedString = match info.status_note.as_deref().filter(|n| !n.is_empty()) {
            Some(note) => note.to_string().into(),
            None => t("The phone isn't available right now.", "手机当前不可用。").into(),
        };
        self.phone_notice(&info.id, notice, cx);
    }

    fn phone_notice(&mut self, id: &str, notice: SharedString, cx: &mut Context<Self>) {
        if self.viewer_phone.as_deref() != Some(id) {
            return;
        }
        if let Some((viewer, _)) = &self.viewer {
            let _ = viewer.update(cx, |viewer, _, cx| viewer.show_phone_notice(notice, cx));
        }
    }

    pub fn phone_gesture(&mut self, id: PhoneId, gesture: ViewerGesture, cx: &mut Context<Self>) {
        let req = match gesture {
            ViewerGesture::Tap { x, y } => ActionRequest {
                kind: ActionKind::Tap,
                coordinate: Some((x, y)),
                start_coordinate: None,
                duration_ms: None,
                scroll_direction: None,
                scroll_amount: None,
                text: None,
                key: None,
                app: None,
                url: None,
                screenshot: false,
            },
            ViewerGesture::LongPress { x, y, duration_ms } => ActionRequest {
                kind: ActionKind::LongPress,
                coordinate: Some((x, y)),
                start_coordinate: None,
                duration_ms: Some(duration_ms),
                scroll_direction: None,
                scroll_amount: None,
                text: None,
                key: None,
                app: None,
                url: None,
                screenshot: false,
            },
            ViewerGesture::Swipe {
                x1,
                y1,
                x2,
                y2,
                duration_ms,
            } => ActionRequest {
                kind: ActionKind::Swipe,
                coordinate: Some((x2, y2)),
                start_coordinate: Some((x1, y1)),
                duration_ms: Some(duration_ms),
                scroll_direction: None,
                scroll_amount: None,
                text: None,
                key: None,
                app: None,
                url: None,
                screenshot: false,
            },
        };
        self.run_phone_viewer_action(id, req, cx);
    }

    pub fn phone_key(&mut self, id: PhoneId, key: PhoneKey, cx: &mut Context<Self>) {
        self.run_phone_viewer_action(
            id,
            ActionRequest {
                kind: ActionKind::Key,
                coordinate: None,
                start_coordinate: None,
                duration_ms: None,
                scroll_direction: None,
                scroll_amount: None,
                text: None,
                key: Some(key.as_str().to_string()),
                app: None,
                url: None,
                screenshot: false,
            },
            cx,
        );
    }

    pub fn phone_type(&mut self, id: PhoneId, text: String, cx: &mut Context<Self>) {
        self.run_phone_viewer_action(
            id,
            ActionRequest {
                kind: ActionKind::Type,
                coordinate: None,
                start_coordinate: None,
                duration_ms: None,
                scroll_direction: None,
                scroll_amount: None,
                text: Some(text),
                key: None,
                app: None,
                url: None,
                screenshot: false,
            },
            cx,
        );
    }

    fn run_phone_viewer_action(
        &mut self,
        id: PhoneId,
        mut req: ActionRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(info) = self.core.update(cx, |core, cx| {
            if core.phones.is_dismissed(&id) {
                return None;
            }
            // Interacting with an agent-controlled phone in the Viewer starts Takeover.
            core.take_over_phone(&id, cx);
            core.phones.get(&id).map(|p| p.info.clone())
        }) else {
            return;
        };
        if !info.available {
            self.phone_unavailable(&info, cx);
            return;
        }
        // Never attach an inline synchronous PNG screenshot while the Viewer
        // is showing this phone (`stream.rs` already drives CoreMediaIO /
        // MJPEG / scrcpy / SCStream, and inline WDA `/screenshot` serializes
        // `testmanagerd` and stalls `FBMjpegServer` into 2–10s backoff).
        let viewer_showing = self.viewer_open && self.viewer_phone.as_deref() == Some(id.as_str());
        let has_live = self.phone_streams.read(cx).has_live_stream(&id);
        let caps = phone::caps(&info);
        let needs_shot = !viewer_showing
            && !has_live
            && caps.unlock_hint
            && caps.pointer != agent_screen_model::phone_caps::PointerMode::Live;
        req.screenshot = needs_shot;
        let what = match req.kind {
            ActionKind::Key => "key",
            ActionKind::Type => "typing",
            ActionKind::Scroll => "scroll",
            _ => "gesture",
        };
        if !needs_shot {
            if req.kind == ActionKind::Type
                && let Some(text) = req.text.take()
            {
                let (tx, rx) = futures::channel::oneshot::channel();
                phone::enqueue_viewer_type(info, text, false, move |res| {
                    let _ = tx.send(res.map(|_| ()));
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(Err(why)) = rx.await {
                        let _ =
                            this.update(cx, |shell, cx| shell.phone_refused(&id, what, why, cx));
                    }
                })
                .detach();
                return;
            }
            self.phone_viewer_job(id, what, cx, move || {
                phone::perform(&info, &req).map(|_| ())
            });
            return;
        }
        let (tx, rx) = futures::channel::oneshot::channel();
        phone::enqueue_viewer_job(&id, move || {
            let _ = tx.send(phone::perform(&info, &req).map(|out| out.shot));
        });
        cx.spawn(async move |this, cx| {
            let shot = match rx.await {
                Ok(Ok(shot)) => shot,
                Ok(Err(why)) => {
                    let _ = this.update(cx, |shell, cx| shell.phone_refused(&id, what, why, cx));
                    return;
                }
                Err(_) => return,
            };
            if let Some(shot) = shot {
                let _ = this.update(cx, |shell, cx| {
                    shell.core.update(cx, |core, cx| {
                        core.phones
                            .update_screen_size(&id, (shot.width, shot.height));
                        cx.notify();
                    });
                    shell
                        .phone_streams
                        .update(cx, |s, cx| s.push_png(id, shot.png, cx));
                });
            }
        })
        .detach();
    }

    /// Collapse the Viewer. A Takeover stays: only 让 … 继续 hands the
    /// display back. The user's collapse is a Done Signal there.
    pub fn close_viewer(&mut self, by: By, cx: &mut Context<Self>) {
        self.close_picker(false, cx);
        let Some((viewer, window)) = self.viewer.clone() else {
            return;
        };
        let _ = viewer.update(cx, |viewer, _, cx| {
            viewer.sheet = None;
            cx.notify();
        });
        if let Some((peek, _)) = &self.peek {
            let _ = peek.update(cx, |peek, _, cx| {
                peek.active = None;
                peek.active_phone = None;
                cx.notify();
            });
        }
        if !self.viewer_open {
            return;
        }
        self.remember_resting(&window);
        self.viewer_open = false;
        if let Some(id) = self.viewer_display {
            self.viewer_left(id, by, false, cx);
        }
        self.sync_card(cx);
        viewer_input::show(None);
        if let Some(id) = self.viewer_display {
            self.streams
                .update(cx, |s, cx| s.want(id, "viewer", 0, (0, 0), cx));
        }
        if self.viewer_phone.take().is_some() {
            let lift = viewer
                .update(cx, |viewer, _, cx| {
                    let lift = viewer.take_phone_touch_lift();
                    viewer.phone = None;
                    viewer.clear_phone_stream_notice_state();
                    cx.notify();
                    lift
                })
                .ok()
                .flatten();
            if let Some((phone_id, input)) = lift {
                self.phone_direct_input(phone_id, input, cx);
            }
            self.stop_phone_subscriber("viewer", cx);
        }
        self.viewer_generation += 1;
        let generation = self.viewer_generation;
        // It shrinks back into the menu bar icon, fading on the way.
        // The fade waits 140 ms, so the card is seen shrinking first.
        let into = fit_into(native::frame(&window), self.anchor());
        self.set_morphing(true, cx);
        native::animate_frame(&window, into, 0.34, native::Curve::Settle);
        let fading = window.clone();
        self.after(Duration::from_millis(140), cx, move |shell, _| {
            if shell.viewer_generation == generation {
                native::animate_alpha(&fading, 0.0, 0.16, native::Curve::EaseIn);
            }
        });
        self.after(Duration::from_millis(320), cx, move |shell, _| {
            if shell.viewer_generation == generation {
                native::order_out(&window);
            }
        });
    }

    fn set_morphing(&self, morphing: bool, cx: &mut Context<Self>) {
        if let Some((viewer, _)) = &self.viewer {
            let _ = viewer.update(cx, |viewer, _, cx| {
                if viewer.morphing != morphing {
                    viewer.morphing = morphing;
                    if !morphing {
                        viewer.landed += 1;
                    }
                    cx.notify();
                }
            });
        }
    }

    /// Where the card rests: the live frame once the open animation has
    /// landed, which follows the user's drags. Mid-animation the frame is
    /// in flight, so the target stays.
    fn remember_resting(&mut self, window: &NSWindow) {
        if self.viewer_open && Instant::now() >= self.viewer_settled_at {
            self.resting = Some(native::frame(window));
        }
    }

    /// Give the Viewer the keyboard, as a click on the display would.
    fn take_keyboard(&self) {
        if let Some((_, window)) = &self.viewer {
            native::make_key(window);
        }
    }

    /// The user's first input takes the display over from its agent.
    pub fn user_input(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| core.take_over(id, cx));
    }

    /// The header's main button: step in, hand back, or review.
    pub fn primary(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        let Some((ended, takeover)) = self
            .core
            .read(cx)
            .displays
            .get(id)
            .map(|d| (d.is_ended(), d.takeover))
        else {
            return;
        };
        if ended {
            self.dismiss(id, cx);
        } else if takeover {
            self.core.update(cx, |core, cx| core.hand_back(id, cx));
        } else {
            self.user_input(id, cx);
            self.take_keyboard();
        }
    }

    /// Open the display that asked for help, ready to operate. No-op for
    /// displays that do not support Takeover (e.g. physical User Displays).
    pub fn open_for_help(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        if !self
            .core
            .read(cx)
            .displays
            .get(id)
            .is_some_and(|d| d.kind.capabilities().allows_takeover)
        {
            return;
        }
        self.hide_peek(cx);
        self.open_viewer(id, By::User, cx);
        self.user_input(id, cx);
    }

    /// Drive the UI from the control socket in debug builds, the way a
    /// click would.
    pub fn debug_show(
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
        match surface {
            "pretend-screen-off" | "pretend-ax-off" | "pretend-clear" => {
                use std::sync::atomic::Ordering;
                let bits = match surface {
                    "pretend-screen-off" => 1,
                    "pretend-ax-off" => 2,
                    _ => 0,
                };
                permissions::PRETEND_OFF.store(bits, Ordering::Relaxed);
                if surface == "pretend-clear"
                    && let Some((viewer, _)) = self.viewer.clone()
                {
                    let _ = viewer.update(cx, |v, _, cx| {
                        v.set_phone_stream_notice_preview(None, cx);
                    });
                }
                let now = permissions::status();
                self.check_permissions(now, None, cx);
            }
            // Held open, as a click holds it, so scripts can look at it.
            "peek" => {
                let effect = self.peek_intent.pin();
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
                help_card::preview_running();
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
            // The Input Bar's Stop, as a click presses it.
            "input-bar-stop" => {
                self.glow_stop_at = Some(Instant::now());
                self.glow_stop_to_off = None;
                self.glow_restore = None;
                if self.core.read(cx).input_queue.queue.grant().is_some() {
                    self.revoke_input(cx);
                } else {
                    input_bar::stop_keyboard();
                    self.sync_glow(cx);
                }
            }
            // The Input Bar as during a Keyboard Borrow, with no keys going
            // and no glow; its Stop or `input-bar-stop` ends it.
            "input-bar-keyboard" => {
                input_bar::preview_keyboard(Some(id));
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
                if let Some(handle) = self.recordings.take() {
                    cx.defer(move |cx| {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    });
                }
                if !self.dock_windows_open() {
                    leave_dock(cx);
                }
            }
            // The Displays window, with the real displays or made-up data,
            // without activating the app. `displays-fix` opens How to Fix.
            "displays" => self.open_displays(None, false, cx),
            surface if super::displays::PREVIEWS.contains(&surface) => {
                let preview = super::displays::PREVIEWS
                    .into_iter()
                    .find(|p| *p == surface);
                self.open_displays(preview, false, cx);
            }
            "displays-close" => {
                if let Some(handle) = self.displays.take() {
                    cx.defer(move |cx| {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    });
                }
                if !self.dock_windows_open() {
                    leave_dock(cx);
                }
            }
            "setup" | "settings" => self.open_setup(cx),
            "setup-close" => self.close_setup(cx),
            // The window closed as its red button closes it: only
            // `window_closed` hears of it.
            "setup-window-close" => {
                if let Some(handle) = self.setup {
                    cx.defer(move |cx| {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    });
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
                self.open_setup(cx);
                self.push_setup(cx);
                if let Some(handle) = self.setup {
                    let _ = handle.update(cx, |setup, _, cx| {
                        setup.panes_forced = true;
                        setup.wizard = None;
                        setup.go(pane, cx);
                    });
                }
            }
            // The first-launch wizard at a step: 1 as with both permissions
            // missing, 2 with made-up clients, 3 with the test prompt.
            "setup-wizard-1" | "setup-wizard-2" | "setup-wizard-3" => {
                let step = surface.as_bytes()[13] - b'0';
                self.setup_preview = step == 1;
                self.preview_still_off = false;
                self.agents_preview = match step {
                    1 => None,
                    2 => Some("setup-agents-mixed"),
                    _ => Some("setup-agents-prompt"),
                };
                self.open_setup(cx);
                self.push_setup(cx);
                if let Some(handle) = self.setup {
                    let _ = handle.update(cx, |setup, _, cx| setup.show_wizard(step, cx));
                }
            }
            // A confirmation in place, as its switch or button asks; Turn On
            // or Cancel go through the autonomy-* surfaces. Restart's comes
            // with an update as if downloaded, which never installs.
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
                        self.update_preview = true;
                        Confirm::Restart
                    }
                };
                self.open_confirm(confirm, cx);
            }
            // Updates with an update as if downloaded: Restart to Update…
            // asks first and never installs.
            "setup-update-pending" => {
                self.update_preview = true;
                self.show_setup_pane(agent_screen_model::settings::Pane::Updates, cx);
            }
            // Overview's Needs You with made-up faults: broken clients,
            // notifications denied. Nothing is fixed.
            "setup-attention" => {
                self.agents_preview = Some("setup-agents-mixed");
                self.notifications_preview = true;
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
                self.open_setup(cx);
                if let Some(handle) = self.setup {
                    let _ = handle.update(cx, |setup, _, cx| {
                        setup.panes_forced = true;
                        setup.wizard = None;
                        setup.jump(pane, row, cx);
                    });
                }
            }
            // Escape in Settings: closes an open question first.
            "setup-escape" => self.setup_escape(cx),
            // Settings scrolled to its end, as the user's scroll does: the
            // rows under the fold, such as the wallpapers, in a capture.
            "setup-scroll-end" => {
                if let Some(handle) = self.setup {
                    let _ = handle.update(cx, |setup, _, cx| {
                        setup.scroll.scroll_to_bottom();
                        cx.notify();
                    });
                }
            }
            // Tab in Settings, as the user's key moves the keyboard to the
            // next button and shows its ring.
            "setup-tab" => {
                if let Some(handle) = self.setup {
                    let _ = handle.update(cx, |_, window, cx| window.focus_next(cx));
                }
            }
            // The open setup window as with both permissions missing, the
            // first row explaining what to do in System Settings: the
            // tallest it gets.
            // The Move to Applications banner as from the disk image, at
            // each of its steps. Its buttons never copy in a preview.
            "setup-temp-location"
            | "setup-temp-location-replace"
            | "setup-temp-location-copying"
            | "setup-temp-location-failed" => {
                self.location_preview = true;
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
                self.reset_preview = true;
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
                self.agents_preview = Some(match surface {
                    "setup-agents-mixed" => "setup-agents-mixed",
                    "setup-agents-prompt" => "setup-agents-prompt",
                    _ => "setup-agents-prompt-done",
                });
                self.show_setup_pane(agent_screen_model::settings::Pane::Agents, cx);
            }
            // Connect All Detected, as a click presses it.
            "setup-agents-connect-all" => self.connect_client(None, cx),
            "setup-waiting" | "setup-still-off" => {
                self.setup_preview = true;
                self.preview_still_off = surface == "setup-still-off";
                self.push_setup(cx);
            }
            // The pane and its helper, without the system prompt.
            "assist-screen" | "assist-ax" => {
                let p = if surface == "assist-screen" {
                    Permission::ScreenRecording
                } else {
                    Permission::Accessibility
                };
                permissions::open_pane(p);
                assist::show(p, permissions::listed(p).unwrap_or(true));
                self.wait_for(p);
                self.push_setup(cx);
            }
            // The setup window's Turn On for a permission, as a click
            // presses it: asking macOS, the pane and its helper.
            "grant-screen" => self.grant(Permission::ScreenRecording, cx),
            "grant-ax" => self.grant(Permission::Accessibility, cx),
            // The helper alone at the top-left corner of the main screen.
            "assist-preview" | "assist-preview-unlisted" | "assist-preview-still-off" => {
                assist::preview(
                    Permission::Accessibility,
                    match surface {
                        "assist-preview" => assist::Step::Listed,
                        "assist-preview-unlisted" => assist::Step::Unlisted,
                        _ => assist::Step::StillOff,
                    },
                    40.0,
                    60.0,
                )
            }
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
                let _ = self.answer_help(id, None, Answer::Continue, cx);
            }
            // `card-reply-long` opens it with a draft past the limit, which
            // shows its length.
            "card-reply" | "card-reply-long" => {
                let draft = (surface == "card-reply-long").then(|| {
                    let words = t("Use the work account. ", "用工作账号。");
                    words.repeat(REPLY_CHARS / words.chars().count() + 2)
                });
                if let Some((card, _)) = self.card.clone() {
                    let _ = card.update(cx, |card, window, cx| {
                        card.open_reply(id, draft, false, window, cx)
                    });
                }
            }
            "card-reply-cancel" => {
                if let Some((card, _)) = self.card.clone() {
                    let _ = card.update(cx, |card, window, cx| card.close_reply(window, cx));
                }
            }
            "card-give-window" => {
                let button = help_card::painted_button("help-give");
                self.card_give(id, button, cx);
            }
            // The Viewer's and Peek's Revoke, as a click presses it.
            "access-revoke" => self.revoke_access(id, cx),
            // The Viewer on a display, showing its Window Access line.
            "access" => self.open_viewer(id, By::User, cx),
            "connect" => self.menu(MenuAction::ConnectAgents, cx),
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
                self.resumed_take_over(front, cx)
            }
            "resumed-ok" => {
                let front = self.notices.front().map_or(id, |n| n.display);
                self.dismiss_resumed(front, cx)
            }
            // The Update card for a made-up update that never restarts
            // the app, and its buttons as a click presses them.
            "update-card" => self.preview_update("0.2.0".into(), cx),
            "update-card-restart" => self.update_restart(cx),
            "update-card-later" => self.update_later(cx),
            // Restart to Update in the menu, as a click picks it.
            "update-menu-restart" => self.install_update(cx),
            "add-device" => self.open_device_card(cx),
            "add-device-close" => self.dismiss_device_card(cx),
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
            "allow-displays" => self.menu(MenuAction::AllowNewDisplays, cx),
            "dismiss" => self.dismiss(id, cx),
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
                let _ = viewer.update(cx, |viewer, _, cx| viewer.answer(id != 0, cx));
            }
            "focus" => self.take_keyboard(),
            "viewer" => self.open_viewer(id, By::User, cx),
            "phone-peek" => {
                let effect = self.peek_intent.pin();
                self.apply_peek_effect(effect, cx);
                self.refresh_phones(cx);
            }
            surface
                if matches!(
                    surface,
                    "phone-viewer" | "phone-viewer-camera-denied" | "phone-viewer-cmio-fallback"
                ) || surface.starts_with("phone-setup-") =>
            {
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
                let preview = match surface {
                    "phone-viewer-camera-denied" => {
                        Some(phone::stream::PhoneStreamNotice::CameraPermissionDenied)
                    }
                    "phone-viewer-cmio-fallback" => {
                        Some(phone::stream::PhoneStreamNotice::CmioInUseByOtherApp)
                    }
                    _ => None,
                };
                if let Some((viewer, _)) = self.viewer.clone() {
                    let _ = viewer.update(cx, |v, _, cx| {
                        v.set_phone_stream_notice_preview(preview, cx);
                        v.set_phone_setup_preview(setup_preview, cx);
                    });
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
                    "phone-help-take-over" => self.phone_open_for_help(phone_id, cx),
                    "phone-help-continue" => self.phone_continue(phone_id, cx),
                    "phone-help-later" => self.phone_help_later(phone_id, cx),
                    "phone-control-continue" => self.phone_hand_back(phone_id, cx),
                    _ => self.phone_keep_control(phone_id, cx),
                }
            }
            // The input method's marked text over the display image, as
            // while the user composes; `debugViewerInput` mark and commit
            // drive the real input method calls.
            "marked" => {
                self.open_viewer(id, By::User, cx);
                if let Some((viewer, _)) = self.viewer.clone() {
                    let _ = viewer.update(cx, |viewer, _, cx| viewer.show_marked("nǐ hǎo", cx));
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
                update::set_agents_using(agent_screen_model::update::agents_using(&uses));
            }
            "select" => self.select(id, cx),
            "quit" => self.quit(cx),
            other => return Err(format!("unknown surface {other}")),
        }
        Ok(())
    }

    // MARK: Menus

    fn build_display_menu(core: &Core, id: DisplayId) -> Option<native::Menu> {
        core.displays.get(id)?;
        let menu = native::Menu::new(&peek::label(core, id));
        menu.action(
            t("Open Viewer", "打开 Viewer"),
            MenuAction::OpenDisplay { display: id },
        );
        if crate::web::preview_url(id).is_some() {
            menu.action(
                t("Copy Web Link", "复制网页链接"),
                MenuAction::CopyWebLink { display: id },
            );
        } else {
            menu.disabled(t("Copy Web Link", "复制网页链接"));
        }
        menu.separator();
        menu.action(
            t("Close Display…", "关闭显示器…"),
            MenuAction::DismissDisplay { display: id },
        );
        Some(menu)
    }

    pub fn display_menu(&mut self, id: DisplayId, at: Option<(f64, f64)>, cx: &App) {
        let Some(menu) = Self::build_display_menu(self.core.read(cx), id) else {
            return;
        };
        let debug_at = self
            .debug_menu_at
            .take()
            .map(|(x, y)| (x, native::primary_height() - y));
        let (x, y) = at.or(debug_at).unwrap_or_else(|| {
            let (x, y) = native::mouse_location();
            (x - 12.0, y - 14.0)
        });
        menu.pop_up_at(x, y);
    }

    fn status_menu(&self, cx: &App) {
        let menu = native::Menu::new("Agent Screen");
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
        } else if self.restart {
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
        native::set_key_equivalent(&create, "n", true, false, false, false);
        menu.action(t("Add Device…", "添加设备…"), MenuAction::AddDevice);
        menu.action(t("Recordings…", "录制列表…"), MenuAction::OpenRecordings);
        menu.action(t("Displays…", "显示器…"), MenuAction::OpenDisplays);
        menu.separator();
        // Agents, wallpaper, AeroSpace and the optional helpers.
        let settings = menu.action(t("Settings…", "设置…"), MenuAction::OpenSettings);
        native::set_key_equivalent(&settings, ",", true, false, false, false);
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
            menu.action(
                t("Check for Updates…", "检查更新…"),
                MenuAction::CheckForUpdates,
            );
        }
        menu.separator();
        let quit = menu.action(
            t("Quit Agent Screen", "退出 Agent Screen"),
            MenuAction::Quit,
        );
        native::set_key_equivalent(&quit, "q", true, false, false, false);
        self.icon.pop_up(menu.into_native());
    }

    /// One of the Viewer header's menus: the user's windows to give the
    /// agent, the display's windows to take back, or closing the display.
    /// `button` is where its button is in the Viewer; the menu drops from
    /// its bottom-left corner, or from the pointer without one.
    pub fn window_menu(
        &mut self,
        id: DisplayId,
        which: WindowMenu,
        button: Option<gpui::Bounds<gpui::Pixels>>,
        cx: &mut Context<Self>,
    ) {
        let at = button.zip(self.viewer.as_ref()).map(|(b, (_, window))| {
            let frame = native::window_frame(window);
            (
                frame.origin.x + f64::from(f32::from(b.origin.x)),
                frame.origin.y + frame.size.height
                    - f64::from(f32::from(b.origin.y + b.size.height))
                    - 4.0,
            )
        });
        // The click on the button made the Viewer key: whether it was
        // before.
        let viewer_key = button.and_then(|_| viewer_input::key_before_press());
        self.pop_window_menu(id, which, at, viewer_key, cx);
    }

    /// Open a Give or Take Back menu for display `id` at `at`, in Cocoa
    /// screen points: under a button, or at the pointer without one.
    /// `viewer_key`: whether the Viewer was key before the click that
    /// opened it, when a click on the Viewer did.
    fn pop_window_menu(
        &mut self,
        id: DisplayId,
        which: WindowMenu,
        at: Option<(f64, f64)>,
        viewer_key: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let core = self.core.read(cx);
        if core.displays.get(id).is_none() {
            return;
        }
        let debug_at = self
            .debug_menu_at
            .take()
            .map(|(x, y)| (x, native::primary_height() - y));
        let (x, y) = at.or(debug_at).unwrap_or_else(|| {
            let (x, y) = native::mouse_location();
            (x - 12.0, y - 14.0)
        });
        let menu = native::Menu::new("");
        match which {
            WindowMenu::Give => {
                return self.open_picker(id, (x, y), viewer_key, cx);
            }
            WindowMenu::TakeBack => {
                for window in windows::on_display(id) {
                    let item = menu.action(
                        &name(&window.app, &window.title),
                        MenuAction::TakeBack {
                            display: id,
                            pid: window.target.pid,
                            window: window.target.window_id,
                        },
                    );
                    native::set_app_icon(&item, window.target.pid);
                }
                if menu.is_empty() {
                    menu.disabled(t("No Windows on This Display", "这块显示器上没有窗口"));
                }
            }
        }
        menu.pop_up_at(x, y);
    }

    /// Open the Give menu for display `id`, its top-left corner at `at`
    /// in Cocoa screen points, with the keyboard: the windows on the
    /// user's screens at once, then the minimized ones once read.
    /// `viewer_key`: whether the Viewer had the keyboard before the click
    /// on it that opens the menu.
    fn open_picker(
        &mut self,
        id: DisplayId,
        at: (f64, f64),
        viewer_key: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let Some((picker, window)) = self.picker.clone() else {
            return;
        };
        // The click on the Give button that closed it.
        if self
            .picker_closed
            .take()
            .is_some_and(|(d, when)| d == id && when.elapsed() < Duration::from_millis(400))
        {
            return;
        }
        let agent_screens: Vec<Rect> = self
            .core
            .read(cx)
            .displays
            .virtual_displays()
            .map(|d| cg::display_bounds(d.id))
            .collect();
        let shown: Vec<window_picker::Row> = windows::all()
            .into_iter()
            .filter(|w| !agent_screens.iter().any(|s| s.intersects(&w.bounds)))
            .map(|w| window_picker::Row {
                target: w.target,
                app: w.app,
                title: w.title,
                listing: agent_screen_model::give_list::Listing::Shown,
            })
            .collect();
        self.picker_from_viewer = viewer_key.unwrap_or_else(|| {
            self.viewer
                .as_ref()
                .is_some_and(|(_, viewer)| native::is_key(viewer))
        });
        self.picker_at = Some(at);
        let height = picker
            .update(cx, |picker, window, cx| {
                picker.open(id, shown, true, cx);
                window.focus(&picker.field.read(cx).focus.clone(), cx);
                picker.height()
            })
            .unwrap_or(120.0);
        viewer_input::set_menu_open(true);
        native::set_frame(&window, picker_frame(at, height, &self.user_screens()));
        native::order_front(&window);
        native::make_key(&window);
        cx.spawn(async move |this, cx| {
            let rows = cx
                .background_executor()
                .spawn(async move {
                    windows::give_list(&agent_screens)
                        .into_iter()
                        .map(|(w, listing)| window_picker::Row {
                            target: w.target,
                            app: w.app,
                            title: w.title,
                            listing,
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if let Some((picker, _)) = &shell.picker {
                    let _ = picker.update(cx, |picker, _, cx| {
                        if picker.display == Some(id) {
                            picker.set_rows(rows, cx);
                        }
                    });
                }
            });
        })
        .detach();
    }

    /// What the Give menu shows, and its frame in global top-left points,
    /// for tests.
    pub fn picker_debug(&self, cx: &App) -> serde_json::Value {
        let Some((picker, window)) = &self.picker else {
            return serde_json::Value::Null;
        };
        let mut out = picker
            .read(cx)
            .map(|p| p.debug())
            .unwrap_or(serde_json::Value::Null);
        let f = native::frame(window);
        let top = native::primary_height() - (f.origin.y + f.size.height);
        out["frame"] = serde_json::json!([f.origin.x, top, f.size.width, f.size.height]);
        out["key"] = serde_json::json!(native::is_key(window));
        out
    }

    /// The display the open Give menu is for.
    fn picker_display(&self, cx: &App) -> Option<DisplayId> {
        self.picker_at?;
        let (picker, _) = self.picker.as_ref()?;
        picker.read(cx).ok()?.display
    }

    /// The Give menu's height changed: it grows down from where it hangs.
    pub fn fit_picker(&mut self, height: f32) {
        let (Some((_, window)), Some(at)) = (&self.picker, self.picker_at) else {
            return;
        };
        native::set_frame_later(window, picker_frame(at, height, &self.user_screens()));
    }

    /// The Give menu closes. `keys_back`: on a pick or Escape, the Viewer
    /// gets the keyboard back if it had it; else the user's app keeps it.
    /// A click elsewhere already took it.
    pub fn close_picker(&mut self, keys_back: bool, cx: &mut Context<Self>) {
        let Some((picker, window)) = self.picker.clone() else {
            return;
        };
        if self.picker_at.take().is_none() {
            return;
        }
        viewer_input::set_menu_open(false);
        let display = picker
            .update(cx, |picker, _, cx| {
                let display = picker.display;
                picker.close_now(cx);
                display
            })
            .ok()
            .flatten();
        // Only a click elsewhere, such as on its button, closes it
        // without keys_back.
        self.picker_closed = display
            .filter(|_| !keys_back)
            .map(|display| (display, Instant::now()));
        if keys_back && self.picker_from_viewer {
            native::order_out(&window);
            self.take_keyboard();
        } else {
            native::hide_giving_back(&window);
        }
    }

    /// A window picked in the Give menu goes over to display `id`, as a
    /// Handover; a minimized one comes out of the Dock unseen.
    pub fn pick_window(&mut self, id: DisplayId, target: WindowTarget, cx: &mut Context<Self>) {
        self.close_picker(true, cx);
        self.hand_over(target, None, id, true, cx);
    }

    /// A click on the Viewer's menu bar: open the menu under that title,
    /// right below it, as the real menu bar would.
    pub fn menu_bar(&mut self, id: DisplayId, x: f64, cx: &mut Context<Self>) {
        let Some((viewer, window)) = self.viewer.clone() else {
            return;
        };
        let hit = viewer
            .read(cx)
            .ok()
            .and_then(|v| Some((v.menu_bar.clone()?, viewer::title_at(x)?)))
            .filter(|_| self.viewer_display == Some(id));
        // A click beside the titles opens nothing; the strip flashes red so
        // it doesn't look broken.
        let Some((bar, (index, bounds))) = hit else {
            if self.viewer_display == Some(id) {
                let _ = viewer.update(cx, |viewer, _, cx| {
                    viewer.refused += 1;
                    cx.notify();
                });
            }
            return;
        };
        let frame = native::window_frame(&window);
        let at = (
            frame.origin.x + bounds[0],
            frame.origin.y + frame.size.height - (bounds[1] + bounds[3]),
        );
        // Choosing from the agent app's menu is the user operating it.
        self.core.update(cx, |core, cx| core.user_touched(id, cx));
        let title = bar.titles.get(index).cloned().unwrap_or_default();
        let pid = bar.pid;
        cx.spawn(async move |_, cx| {
            let items = cx
                .background_executor()
                .spawn(async move { menubar::items(pid, index) })
                .await;
            if let Some(items) = items {
                menubar::build_items(&title, items).pop_up_at(at.0, at.1);
            }
        })
        .detach();
    }

    /// Read the menu bar of the front app on the Viewer's display, so the
    /// Viewer can show it in place of the user's own.
    fn refresh_menu_bar(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.viewer_display.filter(|_| self.viewer_open) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let bar = cx
                .background_executor()
                .spawn(async move { menubar::bar(id) })
                .await;
            let _ = this.update(cx, |shell, cx| {
                if shell.viewer_display != Some(id) {
                    return;
                }
                if let Some((viewer, _)) = &shell.viewer {
                    let _ = viewer.update(cx, |viewer, _, cx| {
                        if viewer.menu_bar != bar {
                            viewer.menu_bar = bar;
                            cx.notify();
                        }
                    });
                }
            });
        })
        .detach();
    }

    fn menu(&mut self, action: MenuAction, cx: &mut Context<Self>) {
        match action {
            MenuAction::CreateDisplay => self.create_display(cx),
            MenuAction::AddDevice => self.open_device_card(cx),
            MenuAction::AllowNewDisplays => crate::mac::display::allow_new_displays(),
            MenuAction::OpenSettings => self.open_setup(cx),
            MenuAction::OpenRecordings => self.open_recordings(cx),
            MenuAction::OpenDisplays => self.open_displays(None, true, cx),
            MenuAction::ReportProblem => self.report_problem(cx),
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
                self.choose_autonomy(mode, crate::autonomy::Source::Menu, cx)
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
            MenuAction::CheckForUpdates => update::check(),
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
                    let _ = std::process::Command::new("/usr/bin/open")
                        .arg(config)
                        .spawn();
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
                        log::info!("menu strip: no window of the app on the display, not pressed");
                    }
                })
                .detach();
            }
        }
    }

    // MARK: Dismissal

    /// Close a display: ask on the Viewer what happens to its windows,
    /// unless there is nothing to ask.
    pub fn dismiss(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        // Asked again while the question is up: keep the user's choices.
        let asking = self.viewer.as_ref().is_some_and(|(viewer, _)| {
            viewer
                .read(cx)
                .is_ok_and(|v| v.sheet.as_ref().is_some_and(|s| s.display == id))
        });
        if asking {
            self.open_viewer(id, By::User, cx);
            self.take_keyboard();
            return;
        }
        let core = self.core.read(cx);
        let Some(display) = core.displays.get(id) else {
            return;
        };
        let items = without_turns(dismissal::plan(display), &core.displays.turn_leaving(id));
        if !dismissal::needs_confirmation(&items, display) {
            return self.dismiss_now(id, items, cx);
        }
        let sheet = Sheet {
            display: id,
            label: peek::label(core, id),
            agent: display.agent_name().to_string(),
            items,
            live: display.is_live(),
        };
        // The question appears on the Viewer; Peek stays up.
        self.open_viewer(id, By::User, cx);
        let Some((viewer, window)) = self.viewer.clone() else {
            return;
        };
        native::make_key(&window);
        let _ = viewer.update(cx, |viewer, window, cx| {
            viewer.sheet = Some(sheet);
            window.focus(&viewer.focus, cx);
            cx.notify();
        });
    }

    /// The sheet's answer: the adjusted plan, or None for cancel.
    pub fn answer_dismiss(&mut self, items: Option<Vec<Item>>, cx: &mut Context<Self>) {
        let Some((viewer, _)) = self.viewer.clone() else {
            return;
        };
        let sheet = viewer.update(cx, |viewer, _, cx| {
            cx.notify();
            let sheet = viewer.sheet.take();
            viewer.leaving = sheet.clone();
            sheet
        });
        self.after(super::viewer::SHEET_OUT, cx, move |_, cx| {
            let _ = viewer.update(cx, |viewer, _, cx| {
                viewer.leaving = None;
                cx.notify();
            });
        });
        if let (Ok(Some(sheet)), Some(items)) = (sheet, items) {
            self.dismiss_now(sheet.display, items, cx);
        }
    }

    fn dismiss_now(&mut self, id: DisplayId, items: Vec<Item>, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, cx| core.end(id, EndReason::ClosedByUser, cx));
        // The agent may have opened windows while the sheet was up: plan
        // again now it has stopped, keeping the user's choice for each
        // window they saw.
        let leaving = self.core.read(cx).displays.turn_leaving(id);
        let items = match self.core.read(cx).displays.get(id) {
            Some(display) => without_turns(dismissal::plan(display), &leaving)
                .into_iter()
                .map(|mut fresh| {
                    if let Some(seen) = items.iter().find(|i| i.target == fresh.target) {
                        fresh.fate = seen.fate;
                    }
                    fresh
                })
                .collect(),
            None => without_turns(items, &leaving),
        };
        // Closed or sent home, each leaves the agents: no session takes a
        // turn at it or gets it back (ADR 0030).
        self.core.update(cx, |core, _| {
            for item in &items {
                core.displays.turns.forget_held(id, item.target.window_id);
            }
        });
        let main_name = main_screen_name();
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { dismissal::execute(&items, main_name.as_deref()) })
                .await;
            let asking = outcome.asking;
            let stayed = outcome.stayed;
            // A window asking whether to save keeps the display: the
            // question stays on it, in the Viewer, instead of landing on the
            // user's screen once the display goes. The display goes once
            // those windows have closed. One left open without a sheet, as
            // after Cancel, stays on the display, which waits for review.
            if !asking.is_empty() {
                let _ = this.update(cx, |shell, cx| shell.open_viewer(id, By::App, cx));
                let mut calm = 0;
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(500))
                        .await;
                    let left = asking.clone();
                    let (open, sheets) = cx
                        .background_executor()
                        .spawn(async move {
                            let open: Vec<WindowTarget> = left
                                .into_iter()
                                .filter(|t| windows::find(t.window_id).is_some())
                                .collect();
                            let sheets = open.iter().any(|&t| crate::mac::ax::has_sheet(t));
                            (open, sheets)
                        })
                        .await;
                    if open.is_empty() {
                        break;
                    }
                    calm = if sheets { 0 } else { calm + 1 };
                    if calm >= 6 {
                        log::info!(
                            "display {id}: a window stayed open without asking; keeping the display"
                        );
                        return;
                    }
                }
            }
            if !stayed.is_empty() {
                log::warn!(
                    "display {id}: {} window(s) couldn't leave; keeping the display",
                    stayed.len()
                );
                let _ = this.update(cx, |shell, cx| shell.open_viewer(id, By::App, cx));
                return;
            }
            let Ok((mut probe_ids, scope)) = this.update(cx, |shell, cx| {
                let mut ids = shell.core.read(cx).spare_ids();
                if !ids.contains(&id) {
                    ids.push(id);
                }
                (ids, shell.core.read(cx).park_scope())
            }) else {
                return;
            };
            let snap = cx
                .background_executor()
                .spawn(async move {
                    let snap = crate::core::Core::probe_spares(&probe_ids, &scope);
                    probe_ids.clear();
                    snap
                })
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.core.update(cx, |core, cx| {
                    // A window going on by turn is still on it: the display
                    // stays until the mover has taken it off, and the sweep
                    // removes it once empty (ADR 0030).
                    if core.displays.turn_waits_on(id) {
                        log::info!("display {id}: stays until its windows have moved on by turn");
                        return;
                    }
                    core.remove_with(id, &snap, cx)
                })
            });
        })
        .detach();
    }

    /// Return one window to the user: its old place for a Handover, the
    /// main display otherwise. No Window Access covers it again until the
    /// user says so for it. False when the window couldn't leave the
    /// display: it shows there again, for another try.
    pub fn take_back(
        &mut self,
        target: WindowTarget,
        id: DisplayId,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let given = self.core.update(cx, |core, cx| {
            crate::control::agent::forget_reopened(target.window_id);
            let out = core.displays.give_back(id, target);
            // Taken back: no Autonomy Mode takes it again (ADR 0025).
            core.autonomy.keep(target.window_id);
            cx.notify();
            out
        });
        self.send_home(target, id, given, cx)
    }

    /// Take Back from the user's own click, of one window or several. Once
    /// every one has gone or failed, one alert names those still on the
    /// display.
    fn take_back_for_user(
        &mut self,
        targets: Vec<WindowTarget>,
        id: DisplayId,
        cx: &mut Context<Self>,
    ) {
        // Named now: once it fails, a window may be off the on-screen list.
        let tasks: Vec<_> = targets
            .into_iter()
            .map(|target| {
                let named = windows::find(target.window_id).map(|w| name(&w.app, &w.title));
                (named, target, self.take_back(target, id, cx))
            })
            .collect();
        cx.spawn(async move |_, cx| {
            let mut stuck = Vec::new();
            let mut stuck_ids = Vec::new();
            for (named, window, task) in tasks {
                if !task.await {
                    stuck.push(named);
                    stuck_ids.push(window);
                }
            }
            if stuck.is_empty() {
                return;
            }
            // A window on a Space the display isn't showing can't move
            // until that Space shows; Agent Screen doesn't switch it.
            let spaced = cx
                .background_executor()
                .spawn(async move {
                    stuck_ids.into_iter().any(|target| {
                        windows::presence(id, target)
                            == agent_screen_model::presence::Presence::OtherSpace
                    })
                })
                .await;
            let listed: Vec<String> = stuck.iter().flatten().cloned().collect();
            let names = if listed.is_empty() {
                t("The window", "这个窗口").to_string()
            } else {
                listed.join(", ")
            };
            let (title, text) = if stuck.len() == 1 {
                (
                    tf!(
                        "{names} didn't come back to your screen",
                        "{names} 未能回到你的屏幕"
                    ),
                    t(
                        "It is still on the agent's display. Take Back can try again.",
                        "它仍在 agent 的显示器上，可再点“取回”重试。",
                    ),
                )
            } else {
                (
                    tf!(
                        "{} windows didn't come back to your screen",
                        "{} 个窗口未能回到你的屏幕",
                        stuck.len()
                    ),
                    t(
                        "They are still on the agent's display. Take Back can try again.",
                        "它们仍在 agent 的显示器上，可再点“取回”重试。",
                    ),
                )
            };
            let text = if spaced {
                t(
                    "It is on a desktop the agent's display isn't showing now. Show that desktop in Mission Control, then Take Back again.",
                    "它在 agent 显示器当前未显示的桌面上。请在调度中心切换到那个桌面，再点“取回”。",
                )
            } else {
                text
            };
            let text = if stuck.len() == 1 || listed.is_empty() {
                text.to_string()
            } else {
                format!("{names}\n\n{text}")
            };
            native::alert(&title, &text);
        })
        .detach();
    }

    /// Move a window the model already gave back to its home. Input the
    /// agent queued before goes first, and a move for the agent decided
    /// before can't follow it. Done when the window is home, or when it
    /// couldn't leave the display: then false, and `given`, what the
    /// give-back changed, is put back so the window shows there again.
    pub fn send_home(
        &mut self,
        target: WindowTarget,
        id: DisplayId,
        given: Option<GivenBack>,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        self.send_home_from(target, id, given, false, cx)
    }

    /// As `send_home`, but a window no longer on display `id` stays where it
    /// is: the agent ending its display must not move a window the user
    /// already works in elsewhere (#161).
    pub fn send_home_if_there(
        &mut self,
        target: WindowTarget,
        id: DisplayId,
        given: Option<GivenBack>,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        self.send_home_from(target, id, given, true, cx)
    }

    fn send_home_from(
        &mut self,
        target: WindowTarget,
        id: DisplayId,
        given: Option<GivenBack>,
        only_from_display: bool,
        cx: &mut Context<Self>,
    ) -> Task<bool> {
        let home = given.as_ref().and_then(GivenBack::home);
        let (ticket, return_lt) = self.core.update(cx, |core, _| {
            // Taking a window back says the app is the user's now: its
            // later windows stay on the user's screen, even one it opens
            // beside a window of its own still on the display.
            core.kept_catches.retain(|(_, k)| k.pid() != target.pid);
            let lt = core.displays.get(id).map(|d| d.lifetime);
            if let Some(lt) = lt {
                core.begin_returning_handover(id, lt, target.window_id);
            }
            (core.pending_returns.take_back(id, target.pid), lt)
        });
        // Nor does the agent's cold start of it count any more.
        crate::mac::catch::end_cold_start(id, target.pid);
        // Nor is it the display's to describe once out of sight.
        windows::forget_seen(target.window_id);
        // Keys typed in the Viewer must not follow the window home.
        let forwarder = self.core.update(cx, |core, _| core.forwarder(id));
        let main_name = main_screen_name();
        // The app's new windows go to the screen this window came from.
        let screen = home
            .as_ref()
            .and_then(|h| {
                crate::mac::cg::active_displays()
                    .into_iter()
                    .map(crate::mac::cg::display_bounds)
                    .find(|b| b.contains(h.frame.mid()))
            })
            .unwrap_or_else(|| crate::mac::cg::display_bounds(crate::mac::cg::main_display()));
        cx.spawn(async move |this, cx| {
            // After the agent's input already queued for the display.
            forwarder.forget_target(target).await;
            let left = cx
                .background_executor()
                .spawn(async move {
                    // Only on evidence it left: on screen, off the display.
                    // A minimized window, or one of a hidden app, is off the
                    // on-screen list and still moves home.
                    if only_from_display
                        && windows::find(target.window_id).is_some()
                        && !windows::physically_on_display(id, target)
                    {
                        log::info!(
                            "display {id}: window {} already left the display; it stays where it is",
                            target.window_id
                        );
                        return true;
                    }
                    let left = windows::return_home(target.window_id, || {
                        dismissal::give_back(target, home.as_ref(), main_name.as_deref())
                    });
                    // A window that closed meanwhile has left too: nothing
                    // to show again. Minimized and hidden windows are off
                    // the on-screen list, so ask for this one by id.
                    left || crate::mac::cg::window_bounds(target.window_id).is_none()
                })
                .await;
            if !left {
                log::warn!(
                    "display {id}: window {} didn't leave the display; it shows there again",
                    target.window_id
                );
                let _ = this.update(cx, |shell, cx| {
                    shell.core.update(cx, |core, cx| {
                        if let Some(given) = given {
                            core.displays.give_back_failed_on(id, given);
                        }
                        if let Some(lt) = return_lt {
                            core.end_returning_handover(id, lt, target.window_id);
                        }
                        cx.notify();
                    })
                });
            } else if let Some(lt) = return_lt {
                let _ = this.update(cx, |shell, cx| {
                    shell.core.update(cx, |core, _| {
                        core.end_returning_handover(id, lt, target.window_id);
                    })
                });
            }
            // The app is the user's either way. Armed once the window is
            // back, on the catch thread: registering asks the app, which
            // may be slow. A failed registration still completes its ticket.
            let catch = crate::mac::catch::Catch::returning(target.pid, id, screen).await;
            let _ = this.update(cx, |shell, cx| {
                shell.core.update(cx, |core, cx| {
                    // Still wanted: no Handover or later Take Back of the
                    // app, and the display still there. Otherwise the catch
                    // drops here, and a slow one can't stand in for the
                    // latest Take Back's. The latest replaces the app's
                    // earlier catch, so its screen wins whatever the
                    // order; if it failed to register, the earlier stays.
                    let latest = core.pending_returns.complete(ticket);
                    if let Some(catch) = catch.filter(|_| latest) {
                        core.returning
                            .retain(|(d, k)| !(*d == id && k.pid() == target.pid));
                        core.returning.push((id, catch));
                    }
                    // The Transit Display closes once its last window left
                    // (ADR 0031).
                    if core.displays.transit.display == Some(id) {
                        core.sweep_ended(cx);
                    }
                });
                shell.refresh_counts(cx)
            });
            left
        })
    }

    /// Quit. The tidy-up runs in the quit hook, so logout gets it too.
    fn quit(&mut self, cx: &mut Context<Self>) {
        self.hide_peek(cx);
        self.peek_intent.stop();
        cx.quit();
    }

    // MARK: Bug reports

    /// An agent filed a bug report with `report_issue` (ADR 0024). It waits
    /// on the Bug Report Card: nothing opens until the user clicks.
    pub fn file_report(&mut self, filing: Filing, via: Via, cx: &mut Context<Self>) -> Filed {
        let filed = self.reports.file(filing, via, crate::reports::now_ms());
        match &filed {
            Filed::Waiting(_) => log::info!("a bug report waits on the card"),
            Filed::Send => log::info!("the relay may file a bug report"),
            _ => {}
        }
        crate::reports::save(&self.reports);
        self.sync_card(cx);
        filed
    }

    /// Open on GitHub on the card: the user's click opens this report's
    /// form, and only this one. A preview's report opens nothing and gives
    /// no consent.
    pub fn allow_report(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.report_previews.remove(&id) {
            self.reports.decline(id);
        } else {
            let relay = agent_screen_mcp::report::relay_on();
            if let Some(url) = self.reports.open(id, relay, crate::reports::now_ms())
                && !url.is_empty()
            {
                crate::reports::open(&url);
            }
            crate::reports::save(&self.reports);
        }
        self.sync_card(cx);
    }

    /// Not Now on the card: the report goes unsent.
    pub fn decline_report(&mut self, id: u64, cx: &mut Context<Self>) {
        self.report_previews.remove(&id);
        self.reports.decline(id);
        self.sync_card(cx);
    }

    /// Show Report or Hide Report on the card.
    pub fn toggle_report_details(&mut self, cx: &mut Context<Self>) {
        self.report_expanded = !self.report_expanded;
        self.sync_card(cx);
    }

    /// The setting: off drops what waits and sends nothing more.
    pub fn set_reports_automatic(&mut self, on: bool, cx: &mut Context<Self>) {
        self.reports.set_automatic(on);
        if !on {
            self.report_previews.clear();
        }
        crate::reports::save(&self.reports);
        self.sync_card(cx);
        self.push_setup(cx);
    }

    /// A report for `debugShow` on the card, from no agent: Open on GitHub
    /// drops it unopened.
    fn preview_report(&mut self, cx: &mut Context<Self>) {
        let id = self.reports.queue(Filing {
            agent: "Codex".into(),
            title: t(
                "computer left_click on a button in [window title] did nothing",
                "computer left_click 点击 [window title] 里的按钮无反应",
            )
            .into(),
            fingerprint: format!("agentscreen-preview-{}", self.report_previews.len()),
            url: String::new(),
            body: PREVIEW_BODY.into(),
        });
        self.report_previews.insert(id);
        self.sync_card(cx);
    }

    /// The Bug Report Card for the first report waiting, or hide it. It
    /// waits while the Help Card or Peek shows.
    fn sync_report_card(&mut self, cx: &mut Context<Self>) {
        let Some((card, window)) = self.report_card.clone() else {
            return;
        };
        let free = self.card_shown.is_none() && !self.resumed_card_shown && !self.peek_shown;
        // Another report starts with its details folded.
        let front = self.reports.pending().map(|p| p.id);
        if front != self.report_shown.as_ref().map(|s| s.id) {
            self.report_expanded = false;
        }
        let want = self
            .reports
            .pending()
            .filter(|_| free)
            .map(|p| report_card::Shown {
                id: p.id,
                agent: p.filing.agent.clone(),
                title: p.filing.title.clone(),
                body: p.filing.body.clone(),
                more: self.reports.pending_count().saturating_sub(1),
                expanded: self.report_expanded,
                relay: agent_screen_mcp::report::relay_on(),
            });
        if want == self.report_shown {
            return;
        }
        let was = self.report_shown.clone();
        self.report_shown = want.clone();
        let _ = card.update(cx, |card, _, cx| {
            card.shown = want.clone();
            cx.notify();
        });
        let Some(want) = want else {
            native::order_out(&window);
            return;
        };
        let Some((screen, _)) = self.host_screen() else {
            log::debug!("bug report card: no screen to show it on");
            return;
        };
        let (w, h) = (
            f64::from(help_card::WIDTH),
            f64::from(report_card::height(want.expanded)),
        );
        let anchor = self.anchor();
        let (mid, top) = (
            anchor.origin.x + anchor.size.width / 2.0,
            anchor.origin.y - 6.0,
        );
        let x = (mid - w / 2.0)
            .min(screen.origin.x + screen.size.width - w - 8.0)
            .max(screen.origin.x + 8.0);
        let frame = rect(x.round(), (top - h).round(), w, h);
        match was {
            // The same card grew or shrank: it stays where it is, with its
            // top edge in place.
            Some(was) if was.expanded != want.expanded => {
                native::later(move || {
                    let now = native::frame(&window);
                    let top = now.origin.y + now.size.height;
                    native::set_frame(&window, rect(now.origin.x, top - h, w, h));
                });
            }
            // Another report in the same card: its content changed, not its place.
            Some(_) => {}
            None => native::later(move || {
                native::set_alpha(&window, 0.0);
                native::set_frame(&window, offset(frame, 10.0));
                native::order_front(&window);
                native::animate(&window, frame, 1.0, 0.24);
            }),
        }
    }

    /// The Bug Report Card for `debugCard`: the report it shows, how many
    /// wait, the setting and the consent.
    pub fn debug_reports(&self) -> serde_json::Value {
        serde_json::json!({
            "shown": self.report_shown.as_ref().map(|s| s.id),
            "agent": self.report_shown.as_ref().map(|s| s.agent.clone()),
            "title": self.report_shown.as_ref().map(|s| s.title.clone()),
            "body": self.report_shown.as_ref().map(|s| s.body.clone()),
            "expanded": self.report_shown.as_ref().is_some_and(|s| s.expanded),
            "relayConsent": self.reports.relay_consent,
            "pending": self.reports.pending_count(),
            "automatic": self.reports.automatic,
            "consent": self.reports.consent,
            "reported": self.reports.reported().count(),
            "free": self.card_shown.is_none() && !self.peek_shown,
        })
    }

    /// Whether AeroSpace runs, for a bug report.
    pub fn aerospace_running(&self) -> bool {
        self.aerospace.is_some()
    }

    /// Above New Display: Stop and Switch to Ask while the mode is Auto or
    /// YOLO, then the Autonomy submenu (ADR 0025).
    fn autonomy_menu(&self, menu: &native::Menu, cx: &App) {
        let items = self.autonomy_items(cx);
        if let Some(stop) = &items.stop {
            let stop = menu.action(stop, MenuAction::StopAutonomy);
            native::set_key_equivalent(&stop, ".", true, false, true, true);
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

    /// What the menu's Autonomy items say now, for the menu and
    /// `debugAutonomy`.
    /// The front app saved at the open grant's start, put back as it ends:
    /// for `debugAutonomy`.
    pub fn saved_front(&self) -> Option<i32> {
        self.real_saved.and_then(|s| s.front)
    }

    pub fn autonomy_items(&self, cx: &App) -> AutonomyItems {
        use agent_screen_model::autonomy::Mode;
        let autonomy = &self.core.read(cx).autonomy;
        let current = autonomy.mode();
        let mode = super::setup::mode_name(current);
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

    // MARK: Permissions

    // MARK: Updates

    /// Each Agent Display and Phone Display, as the update's install gate
    /// sees it (ADR 0012). Spares aren't in the list: they block nothing.
    fn display_uses(&self, cx: &App) -> Vec<agent_screen_model::update::DisplayUse> {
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
                agent: d.is_live(),
                user_made: d.owner.is_none() && !d.is_ended(),
                viewed: viewing == Some(d.id),
                review: d.is_ended(),
            });
        let phones =
            core.phones
                .devices
                .iter()
                .map(|(id, p)| agent_screen_model::update::DisplayUse {
                    agent: p.is_live(),
                    viewed: viewing_phone == Some(id),
                    ..Default::default()
                });
        displays.chain(phones).collect()
    }

    /// Sparkle downloaded an update: the Update card tells the user, once
    /// per version, and the watch installs it once no display is in use.
    fn update_ready(&mut self, cx: &mut Context<Self>) {
        if let Some(version) = update::pending()
            && self.update_notice.ready(&version)
        {
            update::save_told(&version);
        }
        self.sync_card(cx);
        self.watch_updates(cx);
        self.push_setup(cx);
    }

    /// Restart to Update in the menu, or Install and Relaunch in Sparkle's
    /// window: installs at once, or, while agents use displays, the Update
    /// card says what restarting ends and asks again.
    fn install_update(&mut self, cx: &mut Context<Self>) {
        let Some(version) = update::pending() else {
            return;
        };
        let agents = agent_screen_model::update::agents_using(&self.display_uses(cx));
        if self.update_notice.restart_from_menu(&version, agents) {
            update::install();
        } else {
            // Later on the warning leaves the install to the watch.
            self.watch_updates(cx);
        }
        self.sync_card(cx);
    }

    /// Restart to Update, or Restart Anyway, on the Update card.
    pub fn update_restart(&mut self, cx: &mut Context<Self>) {
        let agents = agent_screen_model::update::agents_using(&self.display_uses(cx));
        if self.update_notice.restart(agents) {
            log::info!("update: the user chose Restart to Update on the card");
            update::install();
        }
        self.sync_card(cx);
    }

    /// Later on the Update card: the menu keeps offering the update.
    pub fn update_later(&mut self, cx: &mut Context<Self>) {
        self.update_notice.dismiss();
        self.sync_card(cx);
    }

    /// Show the Update card while an update waits and the user hasn't put
    /// it off, and no other card or Peek shows; or hide it.
    fn sync_update_card(&mut self, cx: &mut Context<Self>) {
        let Some((card, window)) = self.update_card.clone() else {
            return;
        };
        let pending = update::pending();
        if pending.is_none() {
            self.update_notice.clear();
        }
        // The icon's tooltip names the update until it installs.
        self.icon.set_update(pending);
        let agents = agent_screen_model::update::agents_using(&self.display_uses(cx));
        let free = self.card_shown.is_none()
            && !self.resumed_card_shown
            && self.report_shown.is_none()
            && !self.crash_card_shown
            && !self.peek_shown;
        let shown = self
            .update_notice
            .showing()
            .filter(|_| free)
            .map(|version| update_card::Shown {
                version: version.to_string(),
                warn: (self.update_notice.warned() && agents > 0).then_some(agents),
            });
        let want = shown.is_some();
        let _ = card.update(cx, |card, _, cx| {
            if card.shown != shown {
                card.shown = shown;
                cx.notify();
            }
        });
        if want == self.update_card_shown {
            return;
        }
        self.update_card_shown = want;
        if !want {
            native::order_out(&window);
            return;
        }
        let Some((screen, _)) = self.host_screen() else {
            log::debug!("update card: no screen to show it on");
            self.update_card_shown = false;
            return;
        };
        let (w, h) = (
            f64::from(help_card::WIDTH),
            f64::from(update_card::height()),
        );
        let anchor = self.anchor();
        let (mid, top) = (
            anchor.origin.x + anchor.size.width / 2.0,
            anchor.origin.y - 6.0,
        );
        let x = (mid - w / 2.0)
            .min(screen.origin.x + screen.size.width - w - 8.0)
            .max(screen.origin.x + 8.0);
        let frame = rect(x.round(), (top - h).round(), w, h);
        native::later(move || {
            native::set_alpha(&window, 0.0);
            native::set_frame(&window, offset(frame, 10.0));
            native::order_front(&window);
            native::animate(&window, frame, 1.0, 0.24);
        });
    }

    /// The Update card and its update for `debugCard` and
    /// `debugUpdateState`.
    pub fn debug_update(&self) -> serde_json::Value {
        serde_json::json!({
            "shown": self.update_card_shown,
            "showing": self.update_notice.showing(),
            "told": self.update_notice.told(),
            "warned": self.update_notice.warned(),
        })
    }

    /// A preview of the Update card for `debugShow`: a made-up update of
    /// `version` that never restarts the app.
    pub fn preview_update(&mut self, version: String, cx: &mut Context<Self>) {
        update::debug_ready(version.clone());
        self.update_notice.show(&version);
        self.sync_card(cx);
    }

    /// A downloaded update installs once no display has been in use for
    /// two checks in a row: the restart ends nothing anyone uses, and
    /// agents' MCP servers reconnect. A Review Display holds it, so no
    /// window closes or lands on the user's screen unasked.
    fn watch_updates(&mut self, cx: &mut Context<Self>) {
        if self.watching_updates {
            return;
        }
        self.watching_updates = true;
        let every = Duration::from_secs(
            std::env::var("AGENTSCREEN_UPDATE_IDLE_SECS")
                .ok()
                .and_then(|s| s.parse().ok())
                .filter(|_| {
                    cfg!(debug_assertions) || std::env::var_os("AGENTSCREEN_DEBUG").is_some()
                })
                .unwrap_or(30),
        );
        cx.spawn(async move |this, cx| {
            let mut gate = agent_screen_model::update::Gate::default();
            loop {
                cx.background_executor().timer(every).await;
                // A display being made counts: it is someone's in a moment.
                let Ok(in_use) = this.update(cx, |shell, cx| {
                    agent_screen_model::update::in_use(&shell.display_uses(cx)) + shell.creating
                }) else {
                    return;
                };
                if update::pending().is_none() {
                    let _ = this.update(cx, |shell, cx| {
                        shell.watching_updates = false;
                        shell.sync_card(cx);
                    });
                    return;
                }
                if gate.check(in_use) {
                    log::info!("update: no display is in use, so it installs");
                    update::install();
                    let _ = this.update(cx, |shell, cx| {
                        shell.watching_updates = false;
                        shell.sync_card(cx);
                    });
                    return;
                }
            }
        })
        .detach();
    }

    /// The official bug report: with the user's consent, put this app's
    /// read-only diagnostics on the clipboard and open the issue form. It
    /// reads only build and connection metadata, starts nothing and uploads
    /// nothing; the user pastes and submits it.
    fn report_problem(&mut self, cx: &mut Context<Self>) {
        let go = native::confirm(
            t("Report a Problem", "报告问题"),
            t(
                "Agent Screen copies its diagnostics to the clipboard and opens the bug report form on GitHub. They name this build and whether the app answered, with no screens, recordings, window titles or account details. Paste them into the form. For a problem in an agent session, also ask that agent to run get_diagnostics.",
                "Agent Screen 会把诊断信息复制到剪贴板，并在 GitHub 打开问题报告表单。诊断只包含当前构建和 app 是否响应，不含画面、录制、窗口标题或账号信息。请粘贴到表单里。如果问题出在某个 agent 会话里，也请让那个 agent 运行 get_diagnostics。",
            ),
            t("Copy Diagnostics and Open Form", "复制诊断并打开表单"),
        );
        if !go {
            return;
        }
        cx.spawn(async move |_, cx| {
            // A separate read-only connection to this app's own socket,
            // off the main thread that answers it.
            let report = cx
                .background_executor()
                .spawn(async move {
                    agent_screen_mcp::diagnostics::cli(
                        &["--json".into()],
                        env!("CARGO_PKG_VERSION"),
                    )
                })
                .await;
            let text = match report {
                Ok(report) => report,
                Err(error) => format!("diagnostics unavailable: {error}"),
            };
            native::copy(&text);
            let _ = std::process::Command::new("/usr/bin/open")
                .arg(REPORT_FORM)
                .spawn();
        })
        .detach();
    }

    /// Whether a window that puts Agent Screen in the Dock is open:
    /// Settings, Recordings or Displays.
    fn dock_windows_open(&self) -> bool {
        self.setup.is_some() || self.recordings.is_some() || self.displays.is_some()
    }

    /// Open the Displays window, or show `preview` in it. From the menu
    /// and Settings it comes forward like Settings; from `debugShow` it
    /// opens without activating the app.
    pub fn open_displays(
        &mut self,
        preview: Option<&'static str>,
        activate: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(handle) = self.displays
            && handle
                .update(cx, |displays, window, cx| {
                    displays.show(preview, cx);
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
        if activate {
            cx.set_activation_policy(gpui::ActivationPolicy::Regular);
        }
        let (display_id, bounds) = self.window_home(
            size(px(super::displays::WIDTH), px(super::displays::HEIGHT)),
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
            focus: activate,
            show: true,
            kind: WindowKind::Normal,
            is_resizable: false,
            is_minimizable: false,
            ..Default::default()
        };
        let weak = cx.entity().downgrade();
        let park = self.park_state(cx);
        match cx.open_window(options, |window, cx| {
            cx.new(|cx| {
                let mut displays = Displays::new(weak, preview, window, cx);
                displays.set_park(park, cx);
                displays
            })
        }) {
            Ok(handle) => {
                self.displays = Some(handle);
                if activate {
                    cx.activate(true);
                }
            }
            Err(error) => log::warn!("displays window: {error}"),
        }
    }

    /// A script's action in the Displays window's arrangement editor
    /// (`Displays::debug_arrange`). Err while the window is closed.
    pub fn displays_arrange(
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
    pub fn displays_state(&self, cx: &mut Context<Self>) -> Option<serde_json::Value> {
        let handle = self.displays?;
        handle
            .read_with(cx, |displays, _| displays.debug_state())
            .ok()
    }

    /// Where Settings, Recordings or the Displays window opens: centered
    /// on the stage while a test set one, out of the user's sight, or on
    /// the main screen. `wanted` shrinks to leave `room` free on that screen.
    fn window_home(
        &self,
        wanted: gpui::Size<gpui::Pixels>,
        room: gpui::Size<gpui::Pixels>,
        cx: &App,
    ) -> (Option<gpui::DisplayId>, Bounds<gpui::Pixels>) {
        let display = self
            .stage
            .map(|id| gpui::DisplayId::new(id as u64))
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
    pub fn close_all_for_snapshot(&mut self, cx: &mut Context<Self>) {
        self.hide_peek(cx);
        if self.viewer_open {
            self.close_viewer(By::User, cx);
        }
        self.close_picker(true, cx);
        self.close_setup(cx);
        for handle in [
            self.recordings.take().map(gpui::AnyWindowHandle::from),
            self.displays.take().map(gpui::AnyWindowHandle::from),
        ]
        .into_iter()
        .flatten()
        {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        }
        self.dismiss_device_card(cx);
        if self.crash_preview {
            self.dismiss_crash(cx);
        }
        for id in self.report_previews.clone() {
            self.decline_report(id, cx);
        }
        while let Some(display) = self.notices.front().map(|n| n.display) {
            self.notices.dismiss(display);
        }
        self.update_later(cx);
        if !self.dock_windows_open() {
            leave_dock(cx);
        }
        self.reset_help_card(cx);
        self.sync_card(cx);
    }

    #[cfg(debug_assertions)]
    /// Hide the Help Card and forget what it showed, so the next sync
    /// draws it anew for a request still open, in the new language.
    fn reset_help_card(&mut self, cx: &mut Context<Self>) {
        let Some((card, window)) = self.card.clone() else {
            return;
        };
        if let Some((old, _, _)) = self.card_shown.take() {
            self.streams
                .update(cx, |s, cx| s.want(old, "card", 0, (0, 0), cx));
        }
        if matches!(self.card_phone, Some(PhoneCard::Help(_))) {
            self.stop_phone_subscriber("card", cx);
        }
        self.card_phone = None;
        self.card_input = false;
        let _ = card.update(cx, |card, window, cx| card.close_reply(window, cx));
        native::order_out(&window);
    }

    fn open_recordings(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.recordings
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            cx.activate(true);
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
            focus: true,
            show: true,
            kind: WindowKind::Normal,
            ..Default::default()
        };
        match cx.open_window(options, |_, cx| cx.new(Recordings::new)) {
            Ok(handle) => {
                self.recordings = Some(handle);
                cx.activate(true);
            }
            Err(error) => log::warn!("recordings window: {error}"),
        }
    }

    pub fn open_setup(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.setup
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            cx.activate(true);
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
            focus: true,
            show: true,
            kind: WindowKind::Normal,
            is_resizable: false,
            is_minimizable: false,
            ..Default::default()
        };
        match cx.open_window(options, |window, cx| {
            cx.new(|cx| Setup::new(weak, status, window, cx))
        }) {
            Ok(handle) => {
                self.setup = Some(handle);
                self.push_setup(cx);
                self.probe_agents(cx);
                self.check_aerospace(cx);
                cx.activate(true);
            }
            Err(error) => log::info!("setup window: {error}"),
        }
    }

    /// An agent's call failed for want of `state`'s permissions or a
    /// reopen: show the setup window, once per state, so closing it sticks.
    pub fn setup_for_agent(&mut self, state: (Vec<Permission>, bool), cx: &mut Context<Self>) {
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

    /// Every agent client's state, off the main thread: Claude Code's
    /// config holds every project's history and can be large. Runs when
    /// Settings opens and after each Connect or Disconnect.
    fn probe_agents(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |shell, cx| {
            let probed = cx
                .background_spawn(async {
                    let exe = std::env::current_exe().unwrap_or_default();
                    agent_screen_mcp::install::status(&exe, &agents_env())
                        .into_iter()
                        .map(|s| (s.client, s.detected, s.state))
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = shell.update(cx, |shell, cx| {
                use agent_screen_mcp::install::State;
                shell.registered = probed
                    .iter()
                    .filter(|(_, _, state)| *state == State::Connected)
                    .map(|(client, _, _)| client.name)
                    .collect();
                shell.agents = Some(
                    probed
                        .into_iter()
                        .filter(|(_, detected, state)| *detected || *state != State::NotConnected)
                        .map(|(client, _, state)| (client, state))
                        .collect(),
                );
                shell.push_setup(cx);
                if std::mem::take(&mut shell.connect_after_probe) {
                    shell.connect_client(None, cx);
                }
            });
        })
        .detach();
    }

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
            let _ = shell.update(cx, |shell, cx| {
                shell.rechecking = false;
                if works && shell.restart {
                    permissions::NEEDS_REOPEN.store(false, std::sync::atomic::Ordering::Relaxed);
                    shell.capture_works(cx);
                }
            });
        })
        .detach();
    }

    /// Capture works after all: no reopen needed.
    pub fn capture_works(&mut self, cx: &mut Context<Self>) {
        self.restart = false;
        self.push_setup(cx);
    }

    pub fn close_setup(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.setup.take() {
            // After this update: closing it tells `window_closed`, which
            // needs the shell.
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        }
        self.forget_setup(cx);
    }

    /// What an open Settings window kept, cleared however it closed:
    /// previews, an open confirmation or reset, a copied snippet.
    fn forget_setup(&mut self, cx: &mut Context<Self>) {
        self.waiting = None;
        self.setup_preview = false;
        if self.location_preview {
            self.location_preview = false;
            self.moving = setup::MoveStep::Idle;
        }
        self.reset_preview = false;
        self.reset = setup::ResetStep::Idle;
        self.agents_preview = None;
        self.update_preview = false;
        self.notifications_preview = false;
        self.confirm = None;
        self.snippet_copied = None;
        assist::hide();
        if !self.dock_windows_open() {
            leave_dock(cx);
        }
    }

    /// The setup window closed with its close button.
    fn window_closed(&mut self, id: gpui::WindowId, cx: &mut Context<Self>) {
        if self.peek.as_ref().is_some_and(|(h, _)| h.window_id() == id) {
            self.peek_intent.dismiss();
            self.peek_timer = None;
            self.peek_native_generation
                .set(self.peek_native_generation.get().wrapping_add(1));
            self.peek_generation += 1;
            self.watch_generation += 1;
            self.peek_shown = false;
            self.over_card = false;
            self.peek = None;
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

    /// macOS said whether Agent Screen may notify. People who finished setup
    /// before notifications existed get macOS's prompt once, at launch.
    fn notification_auth(&mut self, auth: notify::Auth, cx: &mut Context<Self>) {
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
    pub fn choose_wallpaper(&mut self, cx: &mut Context<Self>) {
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
            log::warn!("wallpaper: {error}");
            return;
        }
        log::info!("Agent Display wallpaper: {}", picture.display());
        self.show_wallpaper(cx);
    }

    /// Settings' wallpaper pictures: keep `choice` for Agent Displays and
    /// show it on the displays there are.
    pub fn pick_wallpaper(&mut self, choice: Choice, cx: &mut Context<Self>) {
        if let Err(error) = crate::mac::app::choose_wallpaper(choice) {
            log::warn!("wallpaper: {error}");
            return;
        }
        log::info!("Agent Display wallpaper: {}", choice.as_str());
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
                        log::debug!("display {id}: desktop picture {shown}");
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
    pub fn set_up_colorsync(&mut self, cx: &mut Context<Self>) {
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
            let _ = shell.update(cx, |shell, cx| {
                shell.colorsync_busy = false;
                shell.colorsync = Some(helper);
                match result {
                    Ok(()) => {
                        crate::lifecycle::line("colorsync helper set up");
                        shell.core.update(cx, |core, cx| core.reclaim_soon(cx));
                    }
                    Err(error) if error == "cancelled" => {}
                    Err(error) => {
                        log::warn!("setting up the ColorSync helper: {error}");
                        shell.colorsync_error = Some(error);
                    }
                }
                shell.push_setup(cx);
            });
        })
        .detach();
    }

    /// The setup window's button for notifications: macOS's prompt, or its
    /// Notifications pane once the user has answered.
    pub fn allow_notifications(&mut self) {
        match self.notifications {
            notify::Auth::Denied => {
                let _ = std::process::Command::new("/usr/bin/open")
                    .arg("x-apple.systempreferences:com.apple.Notifications-Settings.extension")
                    .spawn();
            }
            _ => notify::request(),
        }
    }

    /// The user clicked 开启… for `p`: Agent Screen asks, which puts it in
    /// the list, and the pane opens with the helper pinned to it.
    pub fn grant(&mut self, p: Permission, cx: &mut Context<Self>) {
        permissions::request(p);
        // Asking puts Agent Screen in the list, switched off. Still not
        // there, the helper says to drag the icon in.
        let listed = permissions::listed(p).unwrap_or(true);
        assist::show(p, listed);
        self.wait_for(p);
        self.push_setup(cx);
    }

    /// The user goes to `p`'s pane now.
    fn wait_for(&mut self, p: Permission) {
        self.waiting = Some(p);
        self.waiting_since = Some(std::time::Instant::now());
        self.still_off = false;
    }

    /// Thirty seconds after the pane opened, with Agent Screen in its list and
    /// the permission still off, the switch may be on for an entry macOS
    /// no longer matches to this copy of the app (#280). The helper and the
    /// row then ask to remove the entry and add it again.
    fn check_still_off(&mut self, now: permissions::Status) {
        let Some(p) = self.waiting else { return };
        if self.still_off || now.has(p) || !assist::is_shown() {
            return;
        }
        let long = self
            .waiting_since
            .is_some_and(|since| since.elapsed() >= std::time::Duration::from_secs(30));
        if long && permissions::listed(p) == Some(true) {
            log::info!("{p:?} still off 30 s after its pane opened");
            self.still_off = true;
            assist::show_step(p, assist::Step::StillOff);
        }
    }

    pub fn relaunch(&mut self, cx: &mut Context<Self>) {
        permissions::relaunch();
        self.quit(cx);
    }

    /// Move to Applications: copy the bundle there off the main thread,
    /// then open the copy at Settings and quit. With an Agent Screen there
    /// already, the banner asks first; `replace` is its answer.
    pub fn move_to_applications(&mut self, replace: bool, cx: &mut Context<Self>) {
        use crate::mac::relocate::{self, MoveError};
        if self.moving == setup::MoveStep::Copying {
            return;
        }
        // A preview never copies: the test app is a development build.
        if self.location_preview || self.location.temporary().is_none() {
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
            let _ = shell.update(cx, |shell, cx| match moved {
                Ok(dest) => {
                    permissions::relaunch_bundle(&dest);
                    shell.quit(cx);
                }
                Err(MoveError::Exists(_)) => {
                    shell.moving = setup::MoveStep::AskReplace;
                    shell.push_setup(cx);
                }
                Err(MoveError::Failed(error)) => {
                    log::warn!("move to Applications: {error}");
                    shell.moving = setup::MoveStep::Failed(error);
                    shell.push_setup(cx);
                }
            });
        })
        .detach();
    }

    /// Reset Permissions… or the stuck row's button: ask first, in the
    /// Permissions section.
    pub fn ask_reset(&mut self, cx: &mut Context<Self>) {
        self.reset = setup::ResetStep::Confirm;
        self.confirm = None;
        if self.setup.is_some() {
            self.show_setup_pane(agent_screen_model::settings::Pane::Permissions, cx);
        }
        self.push_setup(cx);
    }

    /// `AgentScreen permissions reset` from Terminal: Settings in front,
    /// asking, as its own Reset Permissions… does.
    pub fn ask_reset_in_settings(&mut self, cx: &mut Context<Self>) {
        self.open_setup(cx);
        self.ask_reset(cx);
    }

    pub fn cancel_reset(&mut self, cx: &mut Context<Self>) {
        self.reset = setup::ResetStep::Idle;
        self.push_setup(cx);
    }

    /// Reset & Reopen: start the helper that clears this bundle's privacy
    /// entries once the app has quit and opens it at Settings, then quit,
    /// which ends every Agent Display. A preview never resets.
    pub fn reset_permissions(&mut self, cx: &mut Context<Self>) {
        if self.reset_preview || self.setup_preview || self.location_preview {
            log::info!("reset permissions: preview, nothing reset");
            return;
        }
        match permissions::reset_and_relaunch() {
            Ok(()) => self.quit(cx),
            Err(error) => {
                log::warn!("reset permissions: {error}");
                self.reset = setup::ResetStep::Failed(error);
                self.push_setup(cx);
            }
        }
    }

    pub fn cancel_move(&mut self, cx: &mut Context<Self>) {
        self.moving = setup::MoveStep::Idle;
        self.push_setup(cx);
    }

    /// Connect: register the MCP server with `id`'s client, or with
    /// every detected client not connected yet, then read the states
    /// again. A failure shows under its row; nothing asks in a modal.
    pub fn connect_client(&mut self, id: Option<&'static str>, cx: &mut Context<Self>) {
        use agent_screen_mcp::install::{self, Options, State};
        if self.agents_busy.is_some() || self.agents_preview.is_some() {
            return;
        }
        let clients: Vec<&'static install::Client> = match id {
            Some(id) => install::client(id).into_iter().collect(),
            None => self
                .agents
                .iter()
                .flatten()
                .filter(|(_, state)| matches!(state, State::NotConnected | State::StalePath(_)))
                .map(|(client, _)| *client)
                .collect(),
        };
        if clients.is_empty() {
            return;
        }
        self.agents_busy = Some(id.unwrap_or(ALL_CLIENTS));
        for c in &clients {
            self.agent_errors.retain(|(id, _)| *id != c.id);
        }
        self.push_setup(cx);
        cx.spawn(async move |shell, cx| {
            let failed: Vec<(&'static str, String)> = cx
                .background_spawn(async move {
                    let exe = std::env::current_exe().unwrap_or_default();
                    let options = Options {
                        clients: Some(clients),
                        ..Options::default()
                    };
                    let report = install::install(&exe, &agents_env(), &options);
                    for o in &report.outcomes {
                        match &o.result {
                            Ok(done) => log::info!("{}: {done}", o.client.name),
                            Err(error) => log::warn!("{}: {error}", o.client.name),
                        }
                    }
                    report
                        .outcomes
                        .into_iter()
                        .filter_map(|o| o.result.err().map(|e| (o.client.id, e)))
                        .collect()
                })
                .await;
            let _ = shell.update(cx, |shell, cx| {
                shell.agents_busy = None;
                shell.agent_errors.extend(failed);
                shell.probe_agents(cx);
            });
        })
        .detach();
    }

    /// Disconnect: take Agent Screen's entry out of `id`'s config.
    pub fn disconnect_client(&mut self, id: &'static str, cx: &mut Context<Self>) {
        use agent_screen_mcp::install;
        if self.agents_busy.is_some() || self.agents_preview.is_some() {
            return;
        }
        let Some(client) = install::client(id) else {
            return;
        };
        self.agents_busy = Some(id);
        self.agent_errors.retain(|(c, _)| *c != id);
        self.push_setup(cx);
        cx.spawn(async move |shell, cx| {
            let failed: Vec<(&'static str, String)> = cx
                .background_spawn(async move {
                    let exe = std::env::current_exe().unwrap_or_default();
                    install::uninstall(&exe, &agents_env(), Some(&[client]), false)
                        .into_iter()
                        .filter_map(|r| r.result.err().map(|e| (r.client.id, e)))
                        .collect()
                })
                .await;
            let _ = shell.update(cx, |shell, cx| {
                shell.agents_busy = None;
                shell.agent_errors.extend(failed);
                shell.probe_agents(cx);
            });
        })
        .detach();
    }

    /// Show the config file of a client whose config can't be read.
    pub fn reveal_config(&self, id: &'static str) {
        if let Some(client) = agent_screen_mcp::install::client(id) {
            let _ = std::process::Command::new("/usr/bin/open")
                .arg("-R")
                .arg(client.config(&agents_env()))
                .spawn();
        }
    }

    pub fn copy_snippet(
        &mut self,
        kind: agent_screen_mcp::install::Snippet,
        cx: &mut Context<Self>,
    ) {
        let exe = std::env::current_exe().unwrap_or_default();
        native::copy(&agent_screen_mcp::install::snippet(kind, &exe));
        self.snippet_copied = Some(kind);
        self.push_setup(cx);
    }

    pub fn copy_test_prompt(&mut self, cx: &mut Context<Self>) {
        native::copy(setup::TEST_PROMPT());
        self.prompt_copied = true;
        self.push_setup(cx);
    }

    /// The Agents section's rows, as the probe last read them, live or
    /// configured by whether one of the client's sessions loaded the tools
    /// from this app process.
    fn agent_rows(&self) -> Option<Vec<setup::AgentRow>> {
        let live = live_clients(&self.agent_ready);
        let rows = self
            .agents
            .as_ref()?
            .iter()
            .map(|(client, state)| setup::AgentRow {
                id: client.id,
                name: client.name,
                restart: client.restart,
                pill: setup::pill_of(state, live.contains(&client.id)),
                error: setup::row_error(
                    state,
                    self.agent_errors
                        .iter()
                        .rev()
                        .find(|(id, _)| *id == client.id)
                        .map(|(_, e)| e.clone()),
                ),
            });
        Some(rows.collect())
    }

    /// The test prompt: once permissions are ready and a client runs this
    /// copy, until an agent loads the tools, then green for the rest of the
    /// run.
    fn test_prompt(&mut self, ready: bool, configured: bool) -> setup::Prompt {
        if let Some(agent) = self.agents_ready()
            && self.prompt_shown
        {
            return setup::Prompt::Done(agent);
        }
        if ready && configured && self.agent_ready.is_empty() && self.tools_never {
            self.prompt_shown = true;
            return setup::Prompt::Waiting {
                copied: self.prompt_copied,
            };
        }
        setup::Prompt::Hidden
    }

    pub fn last_agent_ready(&self) -> Option<String> {
        self.agents_ready()
    }

    /// The agents that loaded the tools since Agent Screen started, by name.
    fn agents_ready(&self) -> Option<String> {
        let names: Vec<String> = self.agent_ready.iter().map(|c| shown_client(c)).collect();
        match names.as_slice() {
            [] => None,
            [one] => Some(one.clone()),
            [rest @ .., last] => Some(format!("{} {} {last}", rest.join(", "), t("and", "和"))),
        }
    }

    /// An agent's MCP server listed the tools: setup worked on its side.
    pub fn agent_ready(&mut self, client: String, cx: &mut Context<Self>) {
        log::info!("{client} loaded the tools");
        native::remember_tools_loaded(&client);
        self.tools_last = native::tools_last_loaded();
        if !self.agent_ready.contains(&client) {
            self.agent_ready.push(client);
        }
        self.push_setup(cx);
    }

    /// The Agent Displays Settings' Overview lists, in Peek's order and
    /// words.
    fn settings_displays(&self, cx: &App) -> Vec<setup::LiveDisplay> {
        self.settings_displays_of(self.core.read(cx))
    }

    fn settings_displays_of(&self, core: &crate::core::Core) -> Vec<setup::LiveDisplay> {
        use super::status::{Kind, Status};
        // Status picks colors from a palette; Settings picks its own by
        // the window's appearance, so only which color matters here.
        let palette = super::theme::palette(true);
        super::peek::ordered(core)
            .into_iter()
            .filter(|id| core.displays.transit.display != Some(*id))
            .filter_map(|id| {
                let display = core.displays.get(id)?;
                let count = self.window_counts.get(&id).copied().unwrap_or(0);
                let status = Status::of(display, count, &palette);
                let tone = match status.kind {
                    Kind::Agent if status.color == palette.orange => setup::Tone::Orange,
                    Kind::Agent => setup::Tone::Green,
                    Kind::Help | Kind::Review => setup::Tone::Orange,
                    Kind::Takeover => setup::Tone::Accent,
                    Kind::Manual | Kind::Disconnected => setup::Tone::Secondary,
                };
                Some(setup::LiveDisplay {
                    label: super::peek::label(core, id),
                    status: status.short,
                    tone,
                })
            })
            .collect()
    }

    fn push_setup(&mut self, cx: &mut Context<Self>) {
        let (status, waiting, restart) = if self.setup_preview {
            let none = permissions::Status {
                screen: false,
                accessibility: false,
            };
            (none, Some(Permission::ScreenRecording), false)
        } else {
            (self.permissions, self.waiting, self.restart)
        };
        let still_off = if self.setup_preview {
            self.preview_still_off
        } else {
            self.still_off
        };
        let agent = self.agents_ready();
        let earlier = self
            .tools_last
            .as_ref()
            .map(|(client, at)| (shown_client(client), crate::i18n::day(*at)));
        let Some(handle) = self.setup else { return };
        let ready = status.complete() && !restart;
        let rows = match self.agents_preview {
            Some(surface) => Some(setup::preview_rows(surface)),
            None => self.agent_rows(),
        };
        let configured = rows
            .iter()
            .flatten()
            .any(|r| matches!(r.pill, setup::Pill::Live | setup::Pill::Configured));
        let prompt = match self.agents_preview {
            Some("setup-agents-prompt") => setup::Prompt::Waiting {
                copied: self.prompt_copied,
            },
            Some("setup-agents-prompt-done") => setup::Prompt::Done("Claude Code".into()),
            Some(_) => setup::Prompt::Hidden,
            None => self.test_prompt(ready, configured),
        };
        let agents = setup::Agents {
            rows,
            busy: self.agents_busy,
            copied: self.snippet_copied,
            prompt,
            prompt_copied: self.prompt_copied,
        };
        let registered = self.registered.clone();
        let notifications = if self.notifications_preview {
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
        let temporary = if self.location_preview {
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
        let update_state = setup::UpdateState {
            available: update::available() || self.update_preview,
            pending: if self.update_preview {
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
        let confirm = self.confirm;
        self.settings_displays = self.settings_displays(cx);
        let displays = self.settings_displays.clone();
        let glow_caption = self.glow_caption && self.glow_preview.is_some();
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
                setup.temporary = temporary;
                setup.moving = moving;
                setup.reset = reset;
                setup.status = status;
                setup.notifications = notifications;
                (setup.colorsync, setup.colorsync_busy, setup.colorsync_error) = colorsync;
                setup.waiting = waiting;
                setup.still_off = still_off;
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
            self.waiting = None;
            assist::hide();
        }
    }

    fn check_permissions(
        &mut self,
        now: permissions::Status,
        settings: Option<assist::Settings>,
        cx: &mut Context<Self>,
    ) {
        if let Some(settings) = settings
            && assist::is_shown()
            && !assist::tick(settings)
        {
            // System Settings quit.
            assist::hide();
        }
        let before = self.permissions;
        if self.setup.is_some() {
            // The user may answer in System Settings.
            notify::check();
        }
        self.check_still_off(now);
        if now == before {
            self.recheck_capture(cx);
            self.push_setup(cx);
            return;
        }
        self.permissions = now;
        if now.accessibility {
            watch_input();
        }
        self.icon.set_needs_setup(!now.complete());
        // The Viewer covers its picture while Screen Recording is off.
        self.repaint(cx);
        if self.waiting.is_some_and(|p| now.has(p)) {
            // Granted: back to the setup window, which shows the next step.
            self.waiting = None;
            assist::hide();
            if let Some(handle) = self.setup {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
                cx.activate(true);
            }
        }
        if now.screen && !before.screen && !permissions::screen_recording_at_launch() {
            // macOS may apply Screen Recording only to a new process.
            cx.spawn(async move |shell, cx| {
                let works = cx
                    .background_executor()
                    .spawn(async { crate::mac::screenshot::can_capture() })
                    .await;
                let _ = shell.update(cx, |shell, cx| {
                    shell.restart = !works;
                    permissions::NEEDS_REOPEN.store(!works, std::sync::atomic::Ordering::Relaxed);
                    shell.push_setup(cx);
                });
            })
            .detach();
        }
        if !now.complete() && before.complete() {
            log::info!("permission turned off: {:?}", now.missing());
        }
        self.push_setup(cx);
    }

    // MARK: Launcher

    /// The user typed in a launcher such as Raycast while working in the
    /// Viewer: its panel takes keys without coming to the front, so Agent
    /// Screen still is. The first new window in the next 10 s, and the
    /// windows its app makes in the 2 s after it, go to the Viewer's
    /// display as a Handover (ADR 0007). Typed in after a click on their
    /// own screen, the launcher's apps open there.
    /// An app the agent started made itself the front app, as Electron does
    /// to show a new window: unless the user just acted on it, their app
    /// goes back to the front (issue #67, ADR 0001). A press in the Viewer
    /// makes Agent Screen the front app first, so the Viewer is left alone.
    /// The user brought `pid` to the front, and every window it has is on
    /// Agent Displays, where they can't see it: a notification names those
    /// displays, and a click on it opens the first in the Viewer (#51). At
    /// most once a minute for automatic activation. The displays named.
    ///
    /// `docked`: the user clicked the app's Dock icon, which says they want
    /// it even when it was already the front app and nothing activated
    /// (#51): each explicit click reminds again, without a cooldown.
    pub fn remind_where(
        &mut self,
        pid: i32,
        docked: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Task<Vec<DisplayId>> {
        let core = self.core.read(cx);
        let places: Vec<(DisplayId, Rect, String)> = core
            .displays
            .virtual_displays()
            .map(|d| (d.id, cg::display_bounds(d.id), d.label()))
            .collect();
        // An app the agent started brings itself to the front, as Electron
        // does: no one to tell, unless the user just used it.
        let agents = crate::mac::devtools::is_agents(pid)
            || core
                .displays
                .virtual_displays()
                .any(|d| d.started.contains(&pid));
        let recent = !peek_intent::reminder_due(
            self.reminded
                .get(&pid)
                .map(|at| at.elapsed().as_millis().min(u64::MAX as u128) as u64),
            docked,
        );
        if places.is_empty() || recent || pid == std::process::id() as i32 {
            return gpui::Task::ready(Vec::new());
        }
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    if agents && !docked && !crate::mac::catch::user_acted_recently(pid) {
                        return None;
                    }
                    // Windows on screen: an app keeps windows it never
                    // shows, which count for nothing here.
                    let windows: Vec<_> = cg::on_screen_windows()
                        .into_iter()
                        .filter(|w| {
                            w.target.pid == pid
                                && w.layer == 0
                                && w.bounds.width > 40.0
                                && w.bounds.height > 40.0
                        })
                        .collect();
                    let app = windows.first()?.owner_name.clone();
                    let on: Vec<Option<DisplayId>> = windows
                        .iter()
                        .map(|w| {
                            places
                                .iter()
                                .find(|(_, area, _)| area.contains(w.bounds.mid()))
                                .map(|(id, _, _)| *id)
                        })
                        .collect();
                    let ids = agent_screen_model::model::only_on_agent_displays(&on);
                    let labels: Vec<String> = ids
                        .iter()
                        .filter_map(|id| places.iter().find(|p| p.0 == *id))
                        .map(|p| p.2.clone())
                        .collect();
                    // The windows on the first of them, in its points.
                    let first = ids.first().and_then(|id| places.iter().find(|p| p.0 == *id));
                    let frames: Vec<(WindowTarget, Rect)> = first
                        .map(|(_, area, _)| {
                            windows
                                .iter()
                                .filter(|w| area.contains(w.bounds.mid()))
                                .map(|w| {
                                    let b = w.bounds;
                                    (
                                        w.target,
                                        Rect::new(b.x - area.x, b.y - area.y, b.width, b.height),
                                    )
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Some((app, ids, labels, frames))
                })
                .await;
            let Some((app, ids, places, frames)) =
                found.filter(|(_, ids, _, _)| !ids.is_empty())
            else {
                return Vec::new();
            };
            let shown = this
                .update(cx, |shell, cx| {
                    shell.reminded.insert(pid, Instant::now());
                    shell.remind_in_peek(ids[0], app.clone(), frames, cx)
                })
                .unwrap_or(false);
            log::info!("{app} came to the front with its windows only on displays {ids:?}; telling the user");
            if shown {
                return ids;
            }
            // Peek can't come down, as before setup is done: a notification.
            let first = ids[0];
            notify::withdraw_where(first);
            notify::update(first, "", "", Some(Note::Elsewhere { app, places }));
            ids
        })
    }

    /// Peek comes down to show where `app`'s windows are: display `id`'s
    /// tile glows, its windows outlined, and goes after a few seconds
    /// unless the pointer comes onto it. False when Peek can't show.
    fn remind_in_peek(
        &mut self,
        id: DisplayId,
        app: String,
        windows: Vec<(WindowTarget, Rect)>,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.permissions.complete() || self.peek_intent.stopped() {
            return false;
        }
        let Some((peek, _)) = self.peek.clone() else {
            return false;
        };
        self.remind_seq += 1;
        let remind = peek::Remind {
            display: id,
            app,
            windows,
            seq: self.remind_seq,
        };
        let _ = peek.update(cx, |peek, _, cx| {
            peek.remind = Some(remind);
            cx.notify();
        });
        let effect = self
            .peek_intent
            .remind(self.peek_now(), peek_intent::REMIND_MS);
        self.apply_peek_effect(effect, cx);
        self.schedule_peek_timer(cx);
        if !self.peek_shown {
            let _ = peek.update(cx, |peek, _, _| peek.remind = None);
        }
        self.peek_shown
    }

    /// What Peek shows of a reminder now, for scripts: the display, the
    /// app and how many of its windows are outlined.
    pub fn reminder(&self, cx: &App) -> Option<serde_json::Value> {
        if !self.peek_shown {
            return None;
        }
        let (peek, _) = self.peek.as_ref()?;
        let peek = peek.read(cx).ok()?;
        let remind = peek.remind.as_ref()?;
        Some(serde_json::json!({
            "displayId": remind.display,
            "app": remind.app,
            "windows": remind.windows.len(),
        }))
    }

    /// Take Back on a reminder: the app's windows come to the user's
    /// screen, and Peek goes.
    pub fn take_back_reminded(
        &mut self,
        id: DisplayId,
        targets: Vec<WindowTarget>,
        cx: &mut Context<Self>,
    ) {
        self.take_back_for_user(targets, id, cx);
        self.hide_peek(cx);
    }

    /// A left click of the user's outside Agent Screen: on an app's Dock
    /// icon, where its windows are. The app may already be the front app,
    /// so no activation says so.
    pub fn user_clicked(
        &mut self,
        at: (f64, f64),
        cx: &mut Context<Self>,
    ) -> gpui::Task<Vec<DisplayId>> {
        if self
            .core
            .read(cx)
            .displays
            .virtual_displays()
            .next()
            .is_none()
        {
            return gpui::Task::ready(Vec::new());
        }
        cx.spawn(async move |this, cx| {
            let pids = cx
                .background_executor()
                .spawn(async move {
                    let dock = crate::mac::app::dock_pid()?;
                    let name = crate::mac::ax::dock_app_at(dock, at)?;
                    Some(crate::mac::app::pids_named(&name))
                })
                .await
                .unwrap_or_default();
            let mut told = Vec::new();
            for pid in pids {
                let Ok(task) = this.update(cx, |shell, cx| shell.remind_where(pid, true, cx))
                else {
                    break;
                };
                told.extend(task.await);
            }
            told
        })
    }

    fn activated(&mut self, pid: i32, previous: Option<i32>, cx: &mut Context<Self>) {
        // The Input Queue's drag brought the app forward, not the user.
        if crate::mac::real_input::holding(pid) {
            return;
        }
        let in_transit = self
            .core
            .read(cx)
            .displays
            .transit
            .windows()
            .any(|w| w.target.pid == pid);
        if in_transit {
            // On the user's gesture its windows on the Transit Display come
            // home, and no reminder points at where they were (ADR 0031).
            cx.spawn(async move |this, cx| {
                let front = cx
                    .background_executor()
                    .spawn(async move { crate::mac::catch::activation_front(pid) })
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    if shell.transit_activated(pid, front, cx).is_empty() {
                        shell.remind_where(pid, false, cx).detach();
                    }
                });
            })
            .detach();
        } else {
            self.remind_where(pid, false, cx).detach();
        }
        let own = std::process::id() as i32;
        let instance = crate::mac::devtools::is_agents(pid);
        // Over Agent Screen, as after a Viewer click (#41), only the agents'
        // browser instance gives the front back: the user's next keys would
        // go to the agents' profile.
        let Some(previous) =
            agent_screen_model::agent_browser::front_to_return(previous, own, pid, instance)
        else {
            return;
        };
        let agents = instance
            || self
                .core
                .read(cx)
                .displays
                .virtual_displays()
                .any(|d| d.started.contains(&pid));
        if !agents || crate::mac::ime::holding(pid) {
            return;
        }
        cx.background_executor()
            .spawn(async move {
                // The agents' browser instance (ADR 0022): the user's launch
                // from the Dock or a launcher that macOS handed it starts
                // the user's own browser; anything else only gives the
                // front back.
                if crate::mac::devtools::is_agents(pid) {
                    use agent_screen_model::agent_browser::AgentsActivated;
                    let decided = crate::mac::devtools::on_agents_activated(pid);
                    log::info!(
                        "pid {pid}, the agents' browser instance, came to the front: {decided:?}"
                    );
                    if decided != AgentsActivated::Leave {
                        crate::mac::ime::return_front(previous);
                    }
                    if decided == AgentsActivated::GiveBackAndStartUsers {
                        // It waits for the instance's pages to be decided.
                        std::thread::spawn(move || crate::mac::devtools::start_users_browser(pid));
                    }
                    return;
                }
                let used = crate::mac::catch::user_acted_recently(pid);
                if used {
                    return;
                }
                log::info!(
                    "pid {pid}, an app on an Agent Display, made itself the front app; giving the front back to pid {previous}"
                );
                crate::mac::ime::return_front(previous);
            })
            .detach();
    }

    /// `pid` came to the front by `front` (rule 7 of ADR 0031): on the
    /// user's gesture, its windows waiting on the Transit Display go home,
    /// each with one Accessibility move, as Take Back sends it. Agent Screen
    /// activates and raises nothing. Returns the windows sent.
    pub fn transit_activated(
        &mut self,
        pid: i32,
        front: agent_screen_model::transit::Front,
        cx: &mut Context<Self>,
    ) -> Vec<u32> {
        let transit = &self.core.read(cx).displays.transit;
        let Some(t) = transit.display else {
            return Vec::new();
        };
        let windows = transit.on_activated(pid, front);
        if !windows.is_empty() {
            log::info!(
                "transit: pid {pid} came to the front by {front:?}; windows {windows:?} go home"
            );
        }
        for &window_id in &windows {
            let target = WindowTarget { pid, window_id };
            let given = self.core.update(cx, |core, cx| {
                cx.notify();
                core.displays.give_back(t, target)
            });
            let task = self.send_home(target, t, given, cx);
            let core = self.core.clone();
            cx.spawn(async move |_, cx| {
                let home = task.await;
                log::info!(
                    "transit: window {window_id} went home on the user's activation: {home}"
                );
                core.update(cx, |core, cx| core.sweep_ended(cx));
            })
            .detach();
        }
        windows
    }

    /// The Transit Display's setting, as Settings' row turns it (ADR
    /// 0031). Off sends every window waiting there home first.
    pub fn set_transit(&mut self, on: bool, cx: &mut Context<Self>) {
        crate::transit::save(on);
        let t = self.core.read(cx).displays.transit.display;
        let waiting: Vec<WindowTarget> = self
            .core
            .read(cx)
            .displays
            .transit
            .windows()
            .map(|w| w.target)
            .collect();
        log::info!("transit: setting {}", if on { "on" } else { "off" });
        if let (false, Some(t)) = (on, t) {
            for target in waiting {
                let given = self
                    .core
                    .update(cx, |core, _| core.displays.give_back(t, target));
                let task = self.send_home(target, t, given, cx);
                let core = self.core.clone();
                cx.spawn(async move |_, cx| {
                    let home = task.await;
                    log::info!(
                        "transit: window {} went home as the setting went off: {home}",
                        target.window_id
                    );
                    core.update(cx, |core, cx| core.sweep_ended(cx));
                })
                .detach();
            }
        }
        self.core.update(cx, |core, cx| {
            core.displays.transit.set_enabled(on);
            cx.notify();
        });
        self.push_setup(cx);
    }

    fn launcher_typed(&mut self, cx: &mut Context<Self>) {
        const SPAN: Duration = Duration::from_secs(10);
        let Some(display) = self.viewer.as_ref().and(self.viewer_display) else {
            return;
        };
        if crate::mac::input::front() != Some(std::process::id() as i32) {
            return;
        }
        let now = std::time::Instant::now();
        let watching = self
            .launch_here
            .is_some_and(|(d, until)| d == display && until > now);
        self.launch_here = Some((display, now + SPAN));
        if watching {
            return;
        }
        log::info!(
            "launcher typed in from the Viewer of display {display}: its new windows go there"
        );
        let ids = || -> std::collections::HashSet<u32> {
            windows::all()
                .into_iter()
                .map(|w| w.target.window_id)
                .collect()
        };
        cx.spawn(async move |this, cx| {
            let mut known = cx.background_executor().spawn(async move { ids() }).await;
            // The app the launcher opened, once its first window came.
            let mut opened: Option<i32> = None;
            loop {
                // Every frame: the new window shows on the user's screen
                // until it moves, and AeroSpace tiles their windows around
                // it meanwhile. A list of windows takes a few ms, for at
                // most 10 s after a key typed into a launcher.
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(16))
                    .await;
                let Ok(Some((d, until))) = this.read_with(cx, |shell, _| shell.launch_here) else {
                    return;
                };
                if d != display || std::time::Instant::now() > until {
                    return;
                }
                let seen = known.clone();
                let fresh: Vec<windows::Window> = cx
                    .background_executor()
                    .spawn(async move {
                        windows::all()
                            .into_iter()
                            .filter(|w| {
                                w.layer == 0
                                    && !seen.contains(&w.target.window_id)
                                    && !windows::on_virtual_display(w.target.window_id)
                                    && !app::is_launcher(w.target.pid)
                            })
                            .collect()
                    })
                    .await;
                for window in fresh {
                    known.insert(window.target.window_id);
                    if opened.is_some_and(|pid| pid != window.target.pid) {
                        continue;
                    }
                    if opened.is_none() {
                        opened = Some(window.target.pid);
                        let _ = this.update(cx, |shell, _| {
                            shell.launch_here =
                                Some((display, std::time::Instant::now() + Duration::from_secs(2)));
                        });
                    }
                    log::info!(
                        "window {} of {} opened from the launcher: to display {display}",
                        window.target.window_id,
                        window.app
                    );
                    // Off the user's screen first: the Handover below asks
                    // AeroSpace where the window was before it moves it,
                    // and each question to AeroSpace takes a while.
                    let target = window.target;
                    cx.background_executor()
                        .spawn(async move {
                            let _ = ax::move_into(target, cg::display_bounds(display));
                        })
                        .await;
                    let _ = this.update(cx, |shell, cx| {
                        shell.hand_over(window.target, Some(window.bounds), display, false, cx)
                    });
                }
            }
        })
        .detach();
    }

    // MARK: Handover

    /// Tests: the stage, while it is still the display a script made for
    /// it as session `stage` on an isolated instance, and the agent hasn't
    /// ended it. None for anything else.
    #[cfg(debug_assertions)]
    pub fn stage_display(&self, cx: &App) -> Option<DisplayId> {
        let id = self.test_stage(cx)?;
        let core = self.core.read(cx);
        core.displays
            .get(id)
            .is_some_and(|d| d.is_live() && self.known.contains(&id))
            .then_some(id)
    }

    /// Tests: the stage, while `debugShow stage` named a virtual display
    /// that session `stage` made. Ended or not: a script may end it.
    fn test_stage(&self, cx: &App) -> Option<DisplayId> {
        let id = self.stage?;
        let core = self.core.read(cx);
        let d = core.displays.get(id)?;
        let made_for_stage = d
            .owner
            .as_ref()
            .is_some_and(|o| o.session_key == STAGE_SESSION);
        (d.kind == crate::model::DisplayKind::Virtual && made_for_stage).then_some(id)
    }

    /// Tests: Err unless display `id` may become the stage: a live virtual
    /// Agent Display of this isolated instance that session `stage` made
    /// (`open_stage`). Never one of the user's screens or an agent's
    /// display, which the update gate and panels must keep seeing as such.
    fn check_stage(&self, id: DisplayId, cx: &App) -> Result<(), String> {
        if agent_screen_mcp::endpoint::instance().is_none() {
            return Err("a stage needs an isolated instance (AGENTSCREEN_INSTANCE)".into());
        }
        let core = self.core.read(cx);
        let d = core
            .displays
            .get(id)
            .ok_or_else(|| format!("no display {id}"))?;
        if d.kind != crate::model::DisplayKind::Virtual || !self.known.contains(&id) {
            return Err(format!("display {id} is not an Agent Display"));
        }
        if !d.is_live() {
            return Err(format!("display {id} has ended"));
        }
        if d.owner.as_ref().map(|o| o.session_key.as_str()) != Some(STAGE_SESSION) {
            return Err(format!(
                "display {id} wasn't made by session {STAGE_SESSION}"
            ));
        }
        Ok(())
    }

    /// Place one of the user's windows onto a display, remembering where
    /// it was so Dismissal can put it back. `gave`: the user picked it with
    /// Give, in the Viewer or on the Help Card, which also answers the
    /// display's Help Request (ADR 0015). A Window Request's Hand Over, a
    /// drag and the launcher rule don't.
    pub fn hand_over(
        &mut self,
        target: WindowTarget,
        frame: Option<Rect>,
        id: DisplayId,
        gave: bool,
        cx: &mut Context<Self>,
    ) {
        self.hand_over_with_seq(target, frame, id, gave, None, cx);
    }

    pub fn hand_over_with_seq(
        &mut self,
        target: WindowTarget,
        frame: Option<Rect>,
        id: DisplayId,
        gave: bool,
        request_seq: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let mtm = MainThreadMarker::new().expect("main thread");
        let screen = app::screen_name(id, mtm);
        cx.spawn(async move |this, cx| {
            // Its names, for the agent whose Help Request it answers.
            let (home, named) = cx
                .background_executor()
                .spawn(async move {
                    let named = gave.then(|| {
                        let found = windows::find_any(target.window_id);
                        NamedWindow {
                            target,
                            app: found.as_ref().map(|w| w.app.clone()).unwrap_or_default(),
                            title: found.map(|w| w.title).unwrap_or_default(),
                        }
                    });
                    (dismissal::home_of(target, frame), named)
                })
                .await;
            let claimed = this
                .update(cx, |shell, cx| {
                    shell.core.update(cx, |core, cx| {
                        if request_seq.is_some_and(|s| !core.is_current_window_request(id, s)) {
                            return None;
                        }
                        // A deferred Window Request card asked for a user window;
                        // if another display took it while `home_of` ran, refuse
                        // to steal it with `Authority::User` without a card naming
                        // the new holder (#414).
                        if request_seq.is_some()
                            && (core.displays.list.iter().any(|d| {
                                d.id != id
                                    && core.displays.transit.display != Some(d.id)
                                    && d.holds(target)
                            }) || core
                                .displays
                                .turns
                                .slot(target.window_id)
                                .is_some_and(|s| s.holder != id))
                        {
                            return None;
                        }
                        let lt = core.displays.get(id)?.lifetime;
                        let live_flag = core.live_flag(id, lt)?;
                        let seq_guard = request_seq.map(|s| (core.window_request_atomic(id), s));
                        let ticket = core
                            .displays
                            .hand_over(id, target, &Authority::User, home)
                            .ok()?;
                        // Block any in-flight reopen rollback from moving this
                        // window while this explicit Hand Over is running (#413).
                        let handover_guard =
                            crate::control::agent::begin_reopen_handover(target.window_id);
                        cx.notify();
                        // A Take Back after this wins over the move.
                        Some((
                            ticket,
                            windows::times_returned(target.window_id),
                            lt,
                            live_flag,
                            seq_guard,
                            handover_guard,
                        ))
                    })
                })
                .ok()
                .flatten();
            let Some((ticket, seen, lt, live_flag, seq_guard, _handover_guard)) = claimed else {
                return;
            };
            let placed = cx
                .background_executor()
                .spawn(async move {
                    windows::place_handed_over_if(
                        target,
                        id,
                        screen.as_deref(),
                        seen,
                        false,
                        || {
                            live_flag.load(std::sync::atomic::Ordering::Acquire)
                                && seq_guard.as_ref().is_none_or(|(a, s)| {
                                    a.load(std::sync::atomic::Ordering::Acquire) == *s
                                })
                        },
                    )
                })
                .await;
            let physically_on_id = if placed.is_err() {
                cx.background_executor()
                    .spawn(async move { windows::physically_on_display(id, target) })
                    .await
            } else {
                false
            };
            let recovered = placed.as_ref().ok().copied().unwrap_or_default();
            let _ = this.update(cx, |shell, cx| {
                let landed = shell.core.update(cx, |core, cx| {
                    cx.notify();
                    let same_lt = core.displays.get(id).is_some_and(|d| d.lifetime == lt);
                    if placed.is_err() && !(physically_on_id && same_lt) {
                        // Put back what the claim changed, unless a Take
                        // Back came since.
                        core.displays.abandon_hand_over(id, &ticket);
                        return false;
                    }
                    if let Some(frame) = recovered.docked {
                        core.displays.note_docked(id, &ticket, frame);
                    }
                    if let Some(space) = recovered.space {
                        core.displays.note_space(id, &ticket, space);
                    }
                    let landed = core.displays.commit_hand_over(id, &ticket, named);
                    if landed {
                        // The user's own Handover: no longer a Kept Window or
                        // an unconsented reopened window (#413).
                        core.autonomy.release(target.window_id);
                        crate::control::agent::forget_reopened(target.window_id);
                        // Handed over again: the app's late windows are the
                        // agent's to have, not to send back.
                        core.returning
                            .retain(|(d, k)| !(*d == id && k.pid() == target.pid));
                        core.pending_returns.hand_over(id, target.pid);
                        // Taken from the Transit Display: it closes once
                        // empty (ADR 0031).
                        core.close_transit_if_empty(cx);
                    }
                    landed
                });
                match placed {
                    Ok(_) if landed => shell.flash(cx),
                    Ok(_) => {}
                    Err(_) if landed => shell.flash(cx),
                    Err(error) => {
                        log::warn!("handover of window {} failed: {error}", target.window_id);
                        beep();
                    }
                }
            });
        })
        .detach();
    }

    /// A brief accent ring once a Handover landed.
    fn flash(&mut self, cx: &mut Context<Self>) {
        let Some((viewer, _)) = self.viewer.clone() else {
            return;
        };
        let _ = viewer.update(cx, |viewer, _, cx| {
            viewer.flash_until = Some(Instant::now() + Duration::from_millis(450));
            cx.notify();
        });
        self.after(Duration::from_millis(470), cx, move |shell, cx| {
            if let Some((viewer, _)) = &shell.viewer {
                let _ = viewer.update(cx, |_, _, cx| cx.notify());
            }
            shell.refresh_counts(cx);
        });
    }

    /// Where a dragged window can be dropped: the open card of a display
    /// that is not over. Cocoa coordinates.
    fn drop_rect(&self, cx: &App) -> Option<NSRect> {
        let id = self.viewer_display.filter(|_| self.viewer_open)?;
        let display = self.core.read(cx).displays.get(id)?;
        if display.is_ended() {
            return None;
        }
        self.viewer.as_ref().map(|(_, w)| native::frame(w))
    }

    // Title-bar drags belong to WindowServer and the dragged app, so the
    // watcher only observes: the window under the mouse-down point is the
    // candidate, and it counts as dragged once its frame has moved. The
    // window list is read at the first drag event, not on every click.

    fn drag_began(&mut self, at: (f64, f64)) {
        self.drag = None;
        self.drag_from = self.viewer_open.then_some(at);
    }

    /// Find the window the drag started on.
    /// The user's window under a drag that began at `at`, found off the UI
    /// thread: the window list can wait on WindowServer.
    fn drag_candidate(&mut self, at: (f64, f64), cx: &mut Context<Self>) {
        let point = (at.0, native::primary_height() - at.1);
        let agent: Vec<Rect> = self
            .known
            .iter()
            .map(|&id| cg::display_bounds(id))
            .collect();
        if agent.iter().any(|r| r.contains(point)) {
            return;
        }
        let own = std::process::id() as i32;
        cx.spawn(async move |shell, cx| {
            let hit = cx
                .background_spawn(async move {
                    windows::all()
                        .into_iter()
                        .find(|w| w.bounds.contains(point) && w.target.pid != own)
                })
                .await;
            let _ = shell.update(cx, |shell, _| {
                shell.drag = hit.map(|hit| Drag {
                    target: hit.target,
                    frame: hit.bounds,
                    last_check: Instant::now(),
                });
            });
        })
        .detach();
    }

    /// Whether the dragged window has moved from where the drag began.
    /// Moved, not resized: a resize from the left or top edge keeps the
    /// opposite edge still. A tiled window that grows back to its old size
    /// as it's dragged away still moves both. Blocking.
    fn dragged(target: WindowTarget, frame: Rect) -> bool {
        windows::find(target.window_id).is_some_and(|w| {
            let (b, f) = (&w.bounds, &frame);
            let moved_x = (b.x - f.x).abs() > 4.0 && (b.max_x() - f.max_x()).abs() > 4.0;
            let moved_y = (b.y - f.y).abs() > 4.0 && (b.max_y() - f.max_y()).abs() > 4.0;
            moved_x || moved_y
        })
    }

    fn drag_moved(&mut self, at: (f64, f64), cx: &mut Context<Self>) {
        if let Some(from) = self.drag_from.take() {
            self.drag_candidate(from, cx);
        }
        let Some(drag) = &mut self.drag else { return };
        if drag.last_check.elapsed() < Duration::from_millis(50) {
            return;
        }
        drag.last_check = Instant::now();
        let (target, frame) = (drag.target, drag.frame);
        if !self.drop_rect(cx).is_some_and(|r| contains(r, at)) {
            self.set_drop_hover(false, cx);
            return;
        }
        cx.spawn(async move |shell, cx| {
            let moved = cx
                .background_spawn(async move { Self::dragged(target, frame) })
                .await;
            let _ = shell.update(cx, |shell, cx| {
                // Unless the drag ended meanwhile.
                if shell.drag.as_ref().is_some_and(|d| d.target == target) {
                    shell.set_drop_hover(moved, cx);
                }
            });
        })
        .detach();
    }

    fn drag_ended(&mut self, at: (f64, f64), cx: &mut Context<Self>) {
        self.drag_from = None;
        let over = self.drop_rect(cx).is_some_and(|r| contains(r, at));
        let drag = self.drag.take();
        self.set_drop_hover(false, cx);
        let (Some(drag), Some(id), true) = (drag, self.viewer_display, over) else {
            return;
        };
        cx.spawn(async move |shell, cx| {
            let (target, frame) = (drag.target, drag.frame);
            let dropped = cx
                .background_spawn(async move { Self::dragged(target, frame) })
                .await;
            if !dropped {
                return;
            }
            // Let the window manager finish its own drop handling first, or
            // it re-tiles the window after we move it.
            cx.background_executor()
                .timer(Duration::from_millis(150))
                .await;
            let _ = shell.update(cx, |shell, cx| {
                shell.hand_over(drag.target, Some(drag.frame), id, false, cx)
            });
        })
        .detach();
    }

    fn set_drop_hover(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.drop_hover == on {
            return;
        }
        self.drop_hover = on;
        if let Some((viewer, _)) = &self.viewer {
            let _ = viewer.update(cx, |viewer, _, cx| {
                viewer.drop_target = on;
                cx.notify();
            });
        }
    }

    // MARK: AeroSpace

    fn check_aerospace(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let ignoring = cx
                .background_executor()
                .spawn(async { aerospace::ignoring() })
                .await;
            let _ = this.update(cx, |shell, cx| {
                shell.aerospace = ignoring;
                shell.push_setup(cx);
            });
        })
        .detach();
    }

    /// Set AeroSpace to leave Agent Displays alone, or say how to get an
    /// AeroSpace that can (docs/adr/0006).
    fn ignore_in_aerospace(&mut self, cx: &mut Context<Self>) {
        let why = t(
            "AeroSpace manages every display, Agent Screen's too. It shows one of your workspaces on each new display, which takes those windows off your screen and into the agent's screenshots, and it files the agents' new windows in your workspace, so they pass over your screen first.",
            "AeroSpace 会管理所有显示器，包括 Agent Screen 的显示器。每新建一块显示器，它会把你的一个工作区放上去，其中的窗口会离开你的屏幕，出现在 agent 的截图中。它还会把 agent 新开的窗口归入你的工作区，使其先在你的屏幕上闪过。",
        );
        if self.aerospace == Some(aerospace::Ignoring::Unsupported) {
            let commands = "brew tap fanzzzd/agent-screen
brew trust fanzzzd/agent-screen
brew uninstall --cask aerospace
brew install --cask aerospace-agent-screen
tccutil reset Accessibility bobko.aerospace
open -a AeroSpace";
            let go = native::confirm(
                t(
                    "This AeroSpace can't leave displays alone",
                    "此版本的 AeroSpace 无法忽略显示器",
                ),
                &format!(
                    "{why}\n\n{}",
                    t(
                        "Agent Screen's build of AeroSpace adds the option it needs and keeps your config. The guide shows the five Terminal commands; they're on your clipboard.",
                        "Agent Screen 版 AeroSpace 已加入所需选项，并保留你的配置。说明页列出了 5 条终端命令，已复制到剪贴板。",
                    ),
                ),
                t("Copy Commands and Open Guide", "复制命令并打开说明"),
            );
            if go {
                native::copy(commands);
                let _ = std::process::Command::new("/usr/bin/open")
                    .arg("https://github.com/Fanzzzd/agent-screen/blob/main/docs/aerospace.md")
                    .spawn();
            }
            return;
        }
        let path = aerospace::config_path()
            .map(|p| {
                p.display()
                    .to_string()
                    .replacen(&std::env::var("HOME").unwrap_or_default(), "~", 1)
            })
            .unwrap_or_else(|| "~/.config/aerospace/aerospace.toml".into());
        let go = native::confirm(
            t(
                "Let AeroSpace leave Agent Screen's displays alone?",
                "让 AeroSpace 忽略 Agent Screen 的显示器？",
            ),
            &format!(
                "{why}

{}",
                tf!(
                    "Agent Screen adds ignored-monitors = ['^Agent Screen'] to {}, keeps the old file beside it as .before-agent-screen, and reloads AeroSpace's config.",
                    "Agent Screen 会在 {} 里加上 ignored-monitors = ['^Agent Screen']，旧文件另存为 .before-agent-screen，然后让 AeroSpace 重新加载配置。",
                    path
                )
            ),
            t("Add and Reload", "添加并重新加载"),
        );
        if !go {
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { aerospace::ignore_agent_displays() })
                .await;
            let short = |p: &std::path::Path| {
                p.display()
                    .to_string()
                    .replacen(&std::env::var("HOME").unwrap_or_default(), "~", 1)
            };
            match result {
                Ok(done) => {
                    log::info!("AeroSpace now ignores Agent Displays");
                    let old = match &done.backup {
                        Some(backup) => tf!(
                            "Your old config is at {}.",
                            "旧配置在 {}。",
                            short(backup)
                        ),
                        None => t(
                            "You had no config; this one is AeroSpace's default plus that line.",
                            "你原先没有配置文件；新文件为 AeroSpace 默认配置加上这一行。",
                        )
                        .to_string(),
                    };
                    native::alert(
                        t(
                            "AeroSpace now leaves Agent Screen's displays alone",
                            "AeroSpace 已忽略 Agent Screen 的显示器",
                        ),
                        &format!(
                            "{}\n\n{old}",
                            tf!(
                                "Added ignored-monitors = ['^Agent Screen'] to {}.",
                                "已在 {} 里加上 ignored-monitors = ['^Agent Screen']。",
                                short(&done.config)
                            )
                        ),
                    );
                }
                Err(failed) => {
                    log::warn!("AeroSpace refused ignored-monitors: {}", failed.reason);
                    let state = if failed.unchanged {
                        t("Your config is as it was.", "配置未改动。")
                    } else {
                        t(
                            "Agent Screen couldn't put your old config back; it's in the .before-agent-screen file beside it.",
                            "Agent Screen 未能恢复旧配置；旧配置保存在同目录的 .before-agent-screen 文件中。",
                        )
                    };
                    native::alert(
                        t("AeroSpace didn't take the change", "AeroSpace 未接受此改动"),
                        &format!("{state}\n\n{}", failed.reason),
                    );
                }
            }
            let _ = this.update(cx, |shell, cx| {
                shell.check_aerospace(cx);
                shell.schedule_guard(cx);
            });
        })
        .detach();
    }

    // MARK: AeroSpace guard

    /// Stock AeroSpace manages every display, virtual ones included, and may
    /// show one of the user's workspaces on a new Agent Display. After a
    /// display change, move such a workspace back to the monitor it was on,
    /// then show and focus what the user had before. Workspaces
    /// force-assigned to a monitor number cannot move; those become
    /// conflicts the menu explains. While nothing needs fixing, note where
    /// the user's workspaces are, for the next time.
    /// The displays changed. When one comes or goes, macOS moves the others
    /// and may drop their windows on the user's screen, where AeroSpace
    /// tiles them in the user's workspace, or on a spare, a unit twin or
    /// another session's display. Put each window of a live Agent Display
    /// back on the display it is recorded on (#291).
    ///
    /// `agent_screen_model::regather` decides each pass. Before each move,
    /// return and record dropped, the window must still be recorded there
    /// and this regather still the latest: a Take Back or a newer display
    /// change meanwhile wins. A window that doesn't leave on its return
    /// keeps its record.
    ///
    /// A window its app or the user moves to the user's screen meanwhile is
    /// left there and its record marked. Each look reads the mark from the
    /// record, so this regather and the next leave the window there, and a
    /// placement that drops the mark meanwhile is heeded at the next look.
    fn schedule_regather(&mut self, cx: &mut Context<Self>) {
        use agent_screen_model::regather::{self, Regather, Step};
        self.regather_generation += 1;
        let generation = self.regather_generation;
        self.regather_running = Some(generation);
        self.gather_stray_spaces(cx);
        cx.spawn(async move |this, cx| {
            let mut state = Regather::new();
            let mut pass = 0;
            while state.runs(pass) {
                cx.background_executor()
                    .timer(Duration::from_millis(regather::wait_before(pass)))
                    .await;
                pass += 1;
                let Ok(Some(windows)) = this.update(cx, |shell, cx| {
                    let latest = shell.regather_generation == generation;
                    if latest {
                        // A window on a Space its display doesn't show is in
                        // no list of what shows: move it back first.
                        shell.gather_stray_spaces(cx);
                    }
                    latest.then(|| shell.recorded_live(cx))
                }) else {
                    return;
                };
                let keys: Vec<regather::Key> =
                    windows.iter().map(|&(id, t)| (t.window_id, id)).collect();
                state.retain(&keys);
                for (id, target) in windows {
                    let window = target.window_id;
                    let owns = |this: &WeakEntity<Shell>, cx: &mut AsyncApp| {
                        this.update(cx, |shell, cx| shell.regather_owns(generation, id, target, cx))
                            .ok()
                            .flatten()
                    };
                    match owns(&this, cx) {
                        None => return,
                        Some(false) => continue,
                        Some(true) => {}
                    }
                    let (own, users, frame, on_hidden_space) = cx
                        .background_executor()
                        .spawn(async move {
                            // By owner too: a remote panel may miss a
                            // targeted lookup while the full list has it.
                            let own = cg::display_bounds(id);
                            let users = user_screens();
                            let frame = cg::routing_window_bounds(target);
                            // A window on a hidden Space can be absent from
                            // the frame lookup while still alive in SkyLight;
                            // never let regather count it as vanished.
                            let on_hidden_space = frame.is_none() && {
                                let (held, unshown) = cg::spaces(target.window_id);
                                held > 0 && unshown > 0
                            };
                            (own, users, frame, on_hidden_space)
                        })
                        .await;
                    if on_hidden_space {
                        let (reopen_tok, expected_serial) = this
                            .update(cx, |shell, cx| {
                                let serial = shell
                                    .core
                                    .read(cx)
                                    .displays
                                    .get(id)
                                    .and_then(|d| d.record_serial(window));
                                (crate::control::agent::reopened_token(target), serial)
                            })
                            .unwrap_or((None, None));
                        if let Some(tok) = reopen_tok
                            && cx
                                .background_executor()
                                .spawn(async move {
                                    crate::control::agent::reopened_user_took_for(target, Some(tok))
                                })
                                .await
                        {
                            // Verify live hidden-Space status and commit
                            // `keep_reopened_with_user` atomically while
                            // holding both `Core` and the per-window lane lock
                            // so a returning window is never dropped (#413).
                            let kept = this
                                .update(cx, |shell, cx| {
                                    windows::try_in_window_lane(window, || {
                                        let owns = shell.regather_owns(generation, id, target, cx)
                                            == Some(true)
                                            && crate::control::agent::reopened_can_return(
                                                target, tok,
                                            )
                                            && shell.core.read(cx).displays.get(id).is_some_and(
                                                |d| {
                                                    !d.is_handing_over(window)
                                                        && d.record_serial(window)
                                                            == expected_serial
                                                },
                                            );
                                        if !owns {
                                            return false;
                                        }
                                        let frame = cg::routing_window_bounds(target);
                                        let (held, unshown) = cg::spaces(window);
                                        let still_hidden = frame.is_none()
                                            && held > 0
                                            && unshown > 0
                                            && windows::physical_display_of(target).is_none();
                                        if still_hidden
                                            && crate::control::agent::reopened_can_return(
                                                target, tok,
                                            )
                                        {
                                            shell.core.update(cx, |core, cx| {
                                                crate::control::agent::keep_reopened_with_user(
                                                    core, id, target,
                                                );
                                                cx.notify();
                                            });
                                            true
                                        } else {
                                            false
                                        }
                                    })
                                    .unwrap_or(false)
                                })
                                .unwrap_or(false);
                            if kept {
                                log::info!(
                                    "regather: window {window} is on a hidden Space; the user used its app since the reopen, so it stays with them"
                                );
                                continue;
                            }
                        }
                        log::debug!(
                            "regather: window {window} of display {id} is still on a hidden Space; keeping record"
                        );
                        let _ = this.update(cx, |shell, cx| shell.gather_stray_spaces(cx));
                        continue;
                    }
                    // The mark as the step is decided, with no wait between
                    // this and marking: a placement may have dropped it
                    // during the look.
                    let marked = this
                        .update(cx, |shell, cx| shell.regather_record(generation, id, target, cx))
                        .ok()
                        .flatten();
                    let Some(marked) = marked else {
                        return;
                    };
                    let Some(marked) = marked else {
                        continue;
                    };
                    let place = regather::place(frame, own, &users);
                    match state.step(window, id, place, marked) {
                        Step::Stay => {}
                        Step::Back => log::info!(
                            "window {window} is back on display {id} after the displays changed"
                        ),
                        Step::PutBack => {
                            let (reopen_tok, expected_serial, display_lifetime) = this
                                .update(cx, |shell, cx| {
                                    let d = shell.core.read(cx).displays.get(id);
                                    let serial = d.and_then(|d| d.record_serial(window));
                                    let lifetime = d.map(|d| d.lifetime);
                                    (crate::control::agent::reopened_token(target), serial, lifetime)
                                })
                                .unwrap_or((None, None, None));
                            #[derive(Clone, Copy, PartialEq, Eq)]
                            enum UsersReopenCheck {
                                Proceed,
                                KeepWithUser,
                                Abort,
                            }
                            if place == regather::Place::Users
                                && let Some(tok) = reopen_tok
                                && cx
                                    .background_executor()
                                    .spawn(async move {
                                        crate::control::agent::reopened_user_took_for(
                                            target,
                                            Some(tok),
                                        )
                                    })
                                    .await
                            {
                                // Check live user-display location and commit
                                // `keep_reopened_with_user` atomically while
                                // holding both `Core` and the per-window lane
                                // lock (#413).
                                let decision = this
                                    .update(cx, |shell, cx| {
                                        windows::try_in_window_lane(window, || {
                                            let owns = shell.regather_owns(
                                                generation, id, target, cx,
                                            ) == Some(true)
                                                && crate::control::agent::reopened_can_return(
                                                    target, tok,
                                                )
                                                && shell.core.read(cx).displays.get(id).is_some_and(
                                                    |d| {
                                                        !d.is_handing_over(window)
                                                            && d.record_serial(window)
                                                                == expected_serial
                                                    },
                                                );
                                            if !owns {
                                                return UsersReopenCheck::Abort;
                                            }
                                            if windows::confirmed_on_user_display(target)
                                                && crate::control::agent::reopened_can_return(
                                                    target, tok,
                                                )
                                            {
                                                shell.core.update(cx, |core, cx| {
                                                    crate::control::agent::keep_reopened_with_user(
                                                        core, id, target,
                                                    );
                                                    cx.notify();
                                                });
                                                return UsersReopenCheck::KeepWithUser;
                                            }
                                            if windows::physical_display_of(target).is_some() {
                                                UsersReopenCheck::Abort
                                            } else {
                                                UsersReopenCheck::Proceed
                                            }
                                        })
                                        .unwrap_or(UsersReopenCheck::Abort)
                                    })
                                    .unwrap_or(UsersReopenCheck::Abort);
                                match decision {
                                    UsersReopenCheck::KeepWithUser => {
                                        log::info!(
                                            "regather: window {window} fell onto the user's screen; the user has used its app since the reopen, so it stays with them"
                                        );
                                        continue;
                                    }
                                    UsersReopenCheck::Abort => continue,
                                    UsersReopenCheck::Proceed => {}
                                }
                            }
                            // Decided with the times it went home so far: a
                            // Take Back in its lane meanwhile cancels the
                            // move, and one after it sends the window home.
                            let seen = this
                                .update(cx, |shell, cx| {
                                    shell
                                        .regather_owns(generation, id, target, cx)
                                        .map(|owns| owns.then(|| windows::times_returned(window)))
                                })
                                .ok()
                                .flatten();
                            let Some(seen) = seen else {
                                return;
                            };
                            let Some(seen) = seen else {
                                continue;
                            };
                            // Where the move left it, read at once: home
                            // now and on the user's screen at a later pass,
                            // its app moved it away.
                            let users_for_lane = users.clone();
                            let (moved, after) = cx
                                .background_executor()
                                .spawn(async move {
                                    let moved = windows::put_back_unless_returned_if(
                                        target,
                                        own,
                                        seen,
                                        move || {
                                            let (Some(ser), Some(lt)) =
                                                (expected_serial, display_lifetime)
                                            else {
                                                return false;
                                            };
                                            if !windows::has_record_serial(id, lt, window, ser, None)
                                            {
                                                return false;
                                            }
                                            let Some(tok) = reopen_tok else {
                                                return true;
                                            };
                                            if !crate::control::agent::reopened_can_return(
                                                target, tok,
                                            ) {
                                                return false;
                                            }
                                            let user_took =
                                                crate::control::agent::reopened_user_took_for(
                                                    target,
                                                    Some(tok),
                                                );
                                            if !crate::control::agent::reopened_can_return(
                                                target, tok,
                                            ) || !windows::has_record_serial(
                                                id, lt, window, ser, None,
                                            ) {
                                                return false;
                                            }
                                            if !user_took {
                                                return true;
                                            }
                                            // Live location check inside the
                                            // move lane so a window that moved
                                            // onto the user's screen while
                                            // waiting is never pulled away (#413).
                                            let live_place = regather::place(
                                                cg::routing_window_bounds(target),
                                                cg::display_bounds(id),
                                                &users_for_lane,
                                            );
                                            live_place != regather::Place::Users
                                                && crate::control::agent::reopened_can_return(
                                                    target, tok,
                                                )
                                                && windows::has_record_serial(
                                                    id, lt, window, ser, None,
                                                )
                                        },
                                    );
                                    let after = regather::place(
                                        cg::routing_window_bounds(target),
                                        cg::display_bounds(id),
                                        &users,
                                    );
                                    (moved, after)
                                })
                                .await;
                            if moved.is_err()
                                && let (Some(tok), Some(ser), Some(lt)) =
                                    (reopen_tok, expected_serial, display_lifetime)
                                && cx
                                    .background_executor()
                                    .spawn(async move {
                                        crate::control::agent::reopened_user_took_for(
                                            target,
                                            Some(tok),
                                        )
                                    })
                                    .await
                            {
                                let off_id = cx
                                    .background_executor()
                                    .spawn(async move {
                                        windows::return_reopened_if(target, id, || {
                                            crate::control::agent::reopened_can_return(target, tok)
                                                && windows::has_record_serial(
                                                    id, lt, window, ser, None,
                                                )
                                        })
                                    })
                                    .await;
                                if off_id {
                                    let committed = this
                                        .update(cx, |shell, cx| {
                                            windows::try_in_window_lane(window, || {
                                                if shell.regather_owns(generation, id, target, cx)
                                                    == Some(true)
                                                    && crate::control::agent::reopened_can_return(
                                                        target, tok,
                                                    )
                                                    && shell
                                                        .core
                                                        .read(cx)
                                                        .displays
                                                        .get(id)
                                                        .is_some_and(|d| {
                                                            !d.is_handing_over(window)
                                                                && d.record_serial(window)
                                                                    == expected_serial
                                                        })
                                                    && windows::confirmed_on_user_display(target)
                                                    && crate::control::agent::reopened_can_return(
                                                        target, tok,
                                                    )
                                                {
                                                    shell.core.update(cx, |core, cx| {
                                                        crate::control::agent::keep_reopened_with_user(
                                                            core, id, target,
                                                        );
                                                        cx.notify();
                                                    });
                                                    true
                                                } else {
                                                    false
                                                }
                                            })
                                            .unwrap_or(false)
                                        })
                                        .unwrap_or(false);
                                    if committed {
                                        log::info!(
                                            "regather: window {window} stayed with the user; the user used its app since the reopen"
                                        );
                                        continue;
                                    }
                                }
                            }
                            state.after_put_back(window, id, after);
                            log::info!(
                                "window {window} fell off display {id} as the displays changed, now at {frame:?}; put back (try {}): {moved:?}",
                                state.tries(window, id)
                            );
                        }
                        Step::Vanished => {
                            log::warn!(
                                "window {window} of display {id} is gone after the displays changed, in no window list twice: its app closed it"
                            );
                            crate::control::agent::forget_reopened_for_pid(target);
                            if owns(&this, cx) == Some(true) {
                                let _ = this.update(cx, |shell, cx| shell.regather_forget(id, window, cx));
                            }
                        }
                        // Marked only while this regather is the latest:
                        // a newer display change may have moved it.
                        Step::Left => {
                            if owns(&this, cx) == Some(true) {
                                log::info!(
                                    "window {window} left display {id} on its own after the displays changed, now at {frame:?}: its app or the user moved it, and it stays there as a stray"
                                );
                                let _ = this
                                    .update(cx, |shell, cx| shell.regather_mark(id, window, true, cx));
                            }
                        }
                        Step::Returned => {
                            log::info!(
                                "window {window}, which had left display {id} on its own, is home again"
                            );
                            if owns(&this, cx) == Some(true) {
                                let _ = this
                                    .update(cx, |shell, cx| shell.regather_mark(id, window, false, cx));
                            }
                        }
                        Step::HandToUser => {
                            // None once superseded; Some(None) once the
                            // record went meanwhile.
                            let found = this
                                .update(cx, |shell, cx| {
                                    shell.regather_owns(generation, id, target, cx).map(|owns| {
                                        owns.then(|| {
                                            (shell.record_home(id, window, cx), main_screen_name())
                                        })
                                    })
                                })
                                .ok()
                                .flatten();
                            let Some(found) = found else {
                                return;
                            };
                            let Some((home, main_name)) = found else {
                                continue;
                            };
                            let returned = cx
                                .background_executor()
                                .spawn(async move {
                                    dismissal::give_back(target, home.as_ref(), main_name.as_deref())
                                })
                                .await;
                            let forget = state.handed(window, id, returned);
                            log::warn!(
                                "window {window} stayed off display {id} after {} tries to put it back; returned to the user's screen: {returned}{}",
                                regather::MAX_TRIES,
                                if forget { "" } else { "; it keeps its record" }
                            );
                            if forget && owns(&this, cx) == Some(true) {
                                let _ = this.update(cx, |shell, cx| shell.regather_forget(id, window, cx));
                            }
                        }
                    }
                }
            }
            let _ = this.update(cx, |shell, _| {
                if shell.regather_running == Some(generation) {
                    shell.regather_running = None;
                }
            });
        })
        .detach();
    }

    /// The user handed display `id` back (#319). The agents' Chrome window
    /// was seen to leave its display during a Takeover for a spot above the
    /// user's screen, on no display, where neither the user nor the agent
    /// sees it. Each window still recorded there that shows too little on
    /// the online displays to use goes back (`regather::stranded`); one the
    /// user dragged onto any display, or parked at an edge with a good part
    /// showing, stays where they put it. A few looks, since the move may
    /// come late.
    pub fn put_back_stranded(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        use agent_screen_model::regather::{HAND_BACK_PASSES_MS, stranded};
        cx.spawn(async move |this, cx| {
            for wait in HAND_BACK_PASSES_MS {
                cx.background_executor()
                    .timer(Duration::from_millis(wait))
                    .await;
                // Live and handed back still; with the times each window
                // went home so far, read here as the move is decided: a
                // Take Back meanwhile cancels the move.
                let Ok(Some(windows)) = this.update(cx, |shell, cx| {
                    let display = shell
                        .core
                        .read(cx)
                        .displays
                        .get(id)
                        .filter(|d| !d.is_ended() && !d.takeover)?;
                    Some(
                        display
                            .records
                            .values()
                            .map(|r| (r.target, windows::times_returned(r.target.window_id)))
                            .collect::<Vec<_>>(),
                    )
                }) else {
                    return;
                };
                for (target, seen) in windows {
                    let moved = cx
                        .background_executor()
                        .spawn(async move {
                            let screens: Vec<Rect> = cg::active_displays()
                                .into_iter()
                                .map(cg::display_bounds)
                                .collect();
                            let frame = cg::routing_window_bounds(target)
                                .filter(|f| stranded(*f, &screens))?;
                            let moved = windows::put_back_unless_returned(
                                target,
                                cg::display_bounds(id),
                                seen,
                            );
                            Some((frame, moved))
                        })
                        .await;
                    if let Some((frame, moved)) = moved {
                        log::info!(
                            "window {} of display {id} showed too little on any display after the hand-back, at {frame:?}; put back: {moved:?}",
                            target.window_id
                        );
                    }
                }
            }
        })
        .detach();
    }

    /// Move each window of a live Agent Display that sits on a Space its
    /// display doesn't show to the Space it shows, as a Space switch
    /// leaves them while the displays share one Space, or a display change
    /// when macOS moves a gone display's Spaces (`spaces::stray_moves`).
    /// Never a window on a Space any display shows, nor one that left on
    /// its own, nor onto a fullscreen Space; no Space switches and nothing
    /// is focused or raised (ADR 0001). Each move is asked once per target
    /// Space, after the window is seen still recorded there: a Take Back
    /// or the display ending meanwhile wins. One look at a time; a request
    /// meanwhile runs one more after it.
    pub fn gather_stray_spaces(&mut self, cx: &mut Context<Self>) {
        use agent_screen_model::spaces::{self, Candidate};
        use std::sync::atomic::Ordering;
        if self.space_gathering {
            self.space_gather_again = true;
            return;
        }
        self.space_gathering = true;
        let space_epoch = self.space_epoch.clone();
        cx.spawn(async move |this, cx| {
            loop {
                let Ok((epoch, windows)) = this.update(cx, |shell, cx| {
                    shell.space_gather_again = false;
                    (
                        shell.space_epoch.load(Ordering::SeqCst),
                        shell.recorded_on_spaces(cx),
                    )
                }) else {
                    return;
                };
                let (uuids, moves) = if windows.is_empty() {
                    (HashMap::new(), Some(Vec::new()))
                } else {
                    cx.background_executor()
                        .spawn(async move {
                            let Some(displays) = cg::display_spaces() else {
                                return (HashMap::new(), None);
                            };
                            let mut uuids: HashMap<DisplayId, Option<String>> = HashMap::new();
                            let candidates: Vec<Candidate> = windows
                                .iter()
                                .filter_map(|(&window, &(id, _pid))| {
                                    let uuid = uuids
                                        .entry(id)
                                        .or_insert_with(|| cg::display_uuid(id))
                                        .clone()?;
                                    Some(Candidate {
                                        window,
                                        display_uuid: uuid,
                                        window_spaces: cg::window_spaces(window)?,
                                    })
                                })
                                .collect();
                            let moves = spaces::stray_moves(&displays, &candidates);
                            let resolved: HashMap<DisplayId, String> = uuids
                                .into_iter()
                                .filter_map(|(id, u)| u.map(|u| (id, u)))
                                .collect();
                            (resolved, Some(moves))
                        })
                        .await
                };
                if let Some(moves) = moves {
                    let Ok(wanted) = this.update(cx, |shell, _| shell.space_moves.wanted(&moves))
                    else {
                        return;
                    };
                    for (idx, &(window, space)) in wanted.iter().enumerate() {
                        let check = this
                            .update(cx, |shell, cx| {
                                if shell.space_gather_again
                                    || shell.space_epoch.load(Ordering::SeqCst) != epoch
                                {
                                    for &(w, s) in &wanted[idx..] {
                                        shell.space_moves.forget(w, s);
                                    }
                                    return None;
                                }
                                let owner = shell
                                    .core
                                    .read(cx)
                                    .displays
                                    .space_eligible()
                                    .get(&window)
                                    .copied();
                                let Some((id, pid)) = owner else {
                                    shell.space_moves.forget(window, space);
                                    return Some(None);
                                };
                                let Some(uuid) = uuids.get(&id).cloned() else {
                                    shell.space_moves.forget(window, space);
                                    return Some(None);
                                };
                                Some(Some((id, pid, uuid, windows::times_returned(window))))
                            })
                            .ok();
                        let Some(step) = check else {
                            return;
                        };
                        let Some(entry) = step else {
                            // A newer Space/screen change arrived: abandon stale moves and rescan.
                            break;
                        };
                        let Some((id, pid, uuid, seen)) = entry else {
                            continue;
                        };
                        let target = WindowTarget {
                            pid,
                            window_id: window,
                        };
                        let (reopen_tok, expected_serial, display_lifetime) = this
                            .update(cx, |shell, cx| {
                                let d = shell.core.read(cx).displays.get(id);
                                let serial = d.and_then(|d| d.record_serial(window));
                                let lifetime = d.map(|d| d.lifetime);
                                (crate::control::agent::reopened_token(target), serial, lifetime)
                            })
                            .unwrap_or((None, None, None));
                        if let Some(tok) = reopen_tok
                            && cx
                                .background_executor()
                                .spawn(async move {
                                    crate::control::agent::reopened_user_took_for(
                                        target,
                                        Some(tok),
                                    )
                                })
                                .await
                        {
                            let uuid_check = uuid.clone();
                            let kept = this
                                .update(cx, |shell, cx| {
                                    windows::try_in_window_lane(window, || {
                                        let owns = crate::control::agent::reopened_can_return(
                                            target, tok,
                                        ) && shell
                                            .core
                                            .read(cx)
                                            .displays
                                            .space_eligible()
                                            .get(&window)
                                            == Some(&(id, pid))
                                            && shell.core.read(cx).displays.get(id).is_some_and(
                                                |d| {
                                                    !d.is_handing_over(window)
                                                        && d.record_serial(window)
                                                            == expected_serial
                                                },
                                            );
                                        if !owns {
                                            return false;
                                        }
                                        let still_stray = windows::physical_display_of(target)
                                            .is_none()
                                            && windows::still_stray_on_space(
                                                window,
                                                pid,
                                                &uuid_check,
                                                space,
                                            );
                                        if still_stray
                                            && crate::control::agent::reopened_can_return(
                                                target, tok,
                                            )
                                        {
                                            shell.space_moves.forget(window, space);
                                            shell.core.update(cx, |core, cx| {
                                                crate::control::agent::keep_reopened_with_user(
                                                    core, id, target,
                                                );
                                                cx.notify();
                                            });
                                            true
                                        } else {
                                            false
                                        }
                                    })
                                    .unwrap_or(false)
                                })
                                .unwrap_or(false);
                            if kept {
                                log::info!(
                                    "spaces: window {window} stays on its Space; the user used its app since the reopen"
                                );
                                continue;
                            }
                        }
                        let epoch_ref = space_epoch.clone();
                        let uuid_move = uuid.clone();
                        let outcome = cx
                            .background_executor()
                            .spawn(async move {
                                windows::move_to_space_unless_returned_if(
                                    window,
                                    id,
                                    pid,
                                    &uuid_move,
                                    space,
                                    seen,
                                    &epoch_ref,
                                    epoch,
                                    move || {
                                        let (Some(ser), Some(lt)) =
                                            (expected_serial, display_lifetime)
                                        else {
                                            return false;
                                        };
                                        if !windows::has_record_serial(id, lt, window, ser, None) {
                                            return false;
                                        }
                                        let Some(tok) = reopen_tok else {
                                            return true;
                                        };
                                        if !crate::control::agent::reopened_can_return(target, tok)
                                        {
                                            return false;
                                        }
                                        let user_took =
                                            crate::control::agent::reopened_user_took_for(
                                                target,
                                                Some(tok),
                                            );
                                        !user_took
                                            && crate::control::agent::reopened_can_return(
                                                target, tok,
                                            )
                                            && windows::has_record_serial(id, lt, window, ser, None)
                                    },
                                )
                            })
                            .await;
                        match outcome {
                            windows::SpaceMove::Moved => {
                                log::info!(
                                    "spaces: moved window {window} of display {id} to Space {space}"
                                );
                            }
                            windows::SpaceMove::Skipped => {
                                let user_took = if let Some(tok) = reopen_tok {
                                    cx.background_executor()
                                        .spawn(async move {
                                            crate::control::agent::reopened_user_took_for(
                                                target,
                                                Some(tok),
                                            )
                                        })
                                        .await
                                } else {
                                    false
                                };
                                let uuid_skip = uuid.clone();
                                let _ = this.update(cx, |shell, cx| {
                                    shell.space_moves.forget(window, space);
                                    if user_took && let Some(tok) = reopen_tok {
                                        windows::try_in_window_lane(window, || {
                                            let owns = crate::control::agent::reopened_can_return(
                                                target, tok,
                                            ) && shell
                                                .core
                                                .read(cx)
                                                .displays
                                                .space_eligible()
                                                .get(&window)
                                                == Some(&(id, pid))
                                                && shell
                                                    .core
                                                    .read(cx)
                                                    .displays
                                                    .get(id)
                                                    .is_some_and(|d| {
                                                        !d.is_handing_over(window)
                                                            && d.record_serial(window)
                                                                == expected_serial
                                                    });
                                            if owns
                                                && windows::physical_display_of(target).is_none()
                                                && windows::still_stray_on_space(
                                                    window, pid, &uuid_skip, space,
                                                )
                                                && crate::control::agent::reopened_can_return(
                                                    target, tok,
                                                )
                                            {
                                                shell.core.update(cx, |core, cx| {
                                                    crate::control::agent::keep_reopened_with_user(
                                                        core, id, target,
                                                    );
                                                    cx.notify();
                                                });
                                            }
                                        });
                                    }
                                });
                            }
                            windows::SpaceMove::Unavailable => {
                                static SAID: std::sync::Once = std::sync::Once::new();
                                SAID.call_once(|| {
                                    log::warn!(
                                        "spaces: this macOS can't move window {window} of display {id} to Space {space}: SkyLight lacks the bridged Space move"
                                    )
                                });
                            }
                        }
                    }
                }
                let again = this
                    .update(cx, |shell, _| {
                        let again = shell.space_gather_again
                            || shell.space_epoch.load(Ordering::SeqCst) != epoch;
                        if !again {
                            shell.space_gathering = false;
                        }
                        again
                    })
                    .unwrap_or(false);
                if !again {
                    return;
                }
            }
        })
        .detach();
    }

    /// Canonical owners of windows on live, session-owned Agent Displays not
    /// in Takeover and not marked as having left on their own.
    fn recorded_on_spaces(
        &self,
        cx: &App,
    ) -> std::collections::BTreeMap<agent_screen_model::model::WindowId, (DisplayId, i32)> {
        self.core.read(cx).displays.space_eligible()
    }

    /// The windows recorded on live Agent Displays.
    fn recorded_live(&self, cx: &App) -> Vec<(DisplayId, WindowTarget)> {
        self.core
            .read(cx)
            .displays
            .virtual_displays()
            .filter(|d| !d.is_ended())
            .flat_map(|d| d.records.values().map(move |r| (d.id, r.target)))
            .collect()
    }

    /// None once a newer regather started; else whether `target` is still
    /// recorded on live display `id`.
    fn regather_owns(
        &self,
        generation: u64,
        id: DisplayId,
        target: WindowTarget,
        cx: &App,
    ) -> Option<bool> {
        self.regather_record(generation, id, target, cx)
            .map(|record| record.is_some())
    }

    /// None once a newer regather started; else `target`'s record on live
    /// display `id`, if it is still there: whether it is marked as having
    /// left on its own.
    fn regather_record(
        &self,
        generation: u64,
        id: DisplayId,
        target: WindowTarget,
        cx: &App,
    ) -> Option<Option<bool>> {
        if self.regather_generation != generation {
            return None;
        }
        Some(
            self.core
                .read(cx)
                .displays
                .get(id)
                .filter(|d| !d.is_ended())
                .and_then(|d| d.records.get(&target.window_id))
                .filter(|r| r.target == target)
                .map(|r| r.left),
        )
    }

    /// Where `window`, recorded on `id`, came from.
    fn record_home(&self, id: DisplayId, window: u32, cx: &App) -> Option<crate::model::Home> {
        self.core
            .read(cx)
            .displays
            .get(id)
            .and_then(|d| d.records.get(&window))
            .and_then(|r| r.home.clone())
    }

    fn regather_forget(&mut self, id: DisplayId, window: u32, cx: &mut Context<Self>) {
        self.core.update(cx, |core, cx| {
            core.displays.forget_on(id, window);
            cx.notify();
        });
    }

    /// A regather saw `window` leave display `id` on its own (`left`), or
    /// come home again.
    fn regather_mark(&mut self, id: DisplayId, window: u32, left: bool, cx: &mut Context<Self>) {
        self.core
            .update(cx, |core, _| core.displays.mark_left_on(id, window, left));
    }

    /// For `debugRegather`: the latest display change's regather and
    /// whether it still runs.
    pub fn regather_status(&self) -> (u64, bool) {
        (self.regather_generation, self.regather_running.is_some())
    }

    fn schedule_guard(&mut self, cx: &mut Context<Self>) {
        self.guard_generation += 1;
        let generation = self.guard_generation;
        cx.spawn(async move |this, cx| {
            // AeroSpace reacts to display changes on its own schedule. Look
            // soon, since a user's workspace on an Agent Display vanishes
            // from their screen and shows to the agent, and look again.
            // Most users run no AeroSpace, and with ignored-monitors it
            // takes nothing: then there is nothing to guard.
            let needed = cx
                .background_executor()
                .spawn(async {
                    aerospace::ignoring().is_some_and(|i| i != aerospace::Ignoring::Yes)
                })
                .await;
            if !needed {
                return;
            }
            let waits = [100, 150, 250, 650, 1100];
            for (pass, wait) in waits.into_iter().enumerate() {
                let last = pass + 1 == waits.len();
                cx.background_executor()
                    .timer(Duration::from_millis(wait))
                    .await;
                let Ok(Some(checks)) = this.update(cx, |shell, cx| {
                    (shell.guard_generation == generation).then(|| {
                        let mtm = MainThreadMarker::new().expect("main thread");
                        shell
                            .core
                            .read(cx)
                            .displays
                            .virtual_displays()
                            .filter_map(|d| {
                                let name = app::screen_name(d.id, mtm)?;
                                Some((name, d.records.keys().copied().collect::<HashSet<u32>>()))
                            })
                            .collect::<Vec<_>>()
                    })
                }) else {
                    return;
                };
                if checks.is_empty() {
                    return;
                }
                let conflicts = cx
                    .background_executor()
                    .spawn(async move {
                        // With ignored-monitors, AeroSpace takes nothing.
                        if aerospace::ignores_now() {
                            return Vec::new();
                        }
                        let Some(aerospace) = AeroSpace::current() else {
                            return Vec::new();
                        };
                        let results: Vec<Guarded> = checks
                            .iter()
                            .map(|(name, ours)| guard(&aerospace, name, ours))
                            .collect();
                        if results.contains(&Guarded::Moved) {
                            aerospace.restore();
                        } else if last && results.iter().all(|r| *r == Guarded::Clean) {
                            aerospace.remember();
                        }
                        results
                            .into_iter()
                            .filter_map(|r| match r {
                                Guarded::Pinned(workspace, display) => Some((workspace, display)),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                    })
                    .await;
                let _ = this.update(cx, |shell, cx| {
                    for (workspace, display) in &conflicts {
                        log::warn!("AeroSpace pins workspace {workspace} to {display}");
                    }
                    if shell.conflicts != conflicts {
                        shell.conflicts = conflicts;
                        shell.push_setup(cx);
                    }
                });
            }
        })
        .detach();
    }
}

/// One queued pointer event for `debugPhoneViewerPointer`. Positions are
/// fractions of the phone screen; `Click` names a control in `viewerControls`.
#[derive(Clone, Debug, PartialEq)]
pub enum DebugPointerEvent {
    Down(f64, f64),
    Drag(f64, f64),
    Up(f64, f64),
    Scroll {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        phase: u32,
    },
    Click(String),
}

/// Who moves the Viewer: the user, by a click or a debug script standing
/// in for one, or the app on its own, as when a display ends or a window
/// asks to save. Only the user's move away from a Takeover is a Done
/// Signal (ADR 0027).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    User,
    App,
}

#[derive(Debug, PartialEq)]
enum Guarded {
    /// The display shows only the agent's windows.
    Clean,
    /// A workspace of the user's moved back where it was.
    Moved,
    /// The workspace, pinned to the display, cannot move.
    Pinned(String, String),
}

/// Check one Agent Display, and move a workspace of the user's on it back.
fn guard(aerospace: &AeroSpace, name: &str, ours: &HashSet<u32>) -> Guarded {
    // One call when nothing is wrong, the usual case: AeroSpace answers
    // slowly right after a display change, and every call waits in line.
    if aerospace
        .visible_windows_on(name)
        .is_ok_and(|windows| windows.iter().all(|w| ours.contains(w)))
    {
        return Guarded::Clean;
    }
    let Some(monitor) = aerospace.monitor_id(name).ok().flatten() else {
        return Guarded::Clean;
    };
    let mut result = Guarded::Clean;
    // Each eviction makes AeroSpace pick another workspace; stop after a few.
    for _ in 0..3 {
        let Some(workspace) = aerospace.visible_workspace(&monitor).ok().flatten() else {
            break;
        };
        let Ok(windows) = aerospace.window_ids(&workspace) else {
            break;
        };
        if windows.iter().all(|w| ours.contains(w)) {
            break;
        }
        let home = aerospace.home_of(&workspace);
        log::info!("aerospace: workspace {workspace} took {name}; back to monitor {home}");
        if let Err(error) = aerospace.move_workspace(&workspace, &home) {
            // A slow AeroSpace isn't a pin; the next pass tries again.
            if error.contains("timed out") {
                break;
            }
            return Guarded::Pinned(workspace, name.to_string());
        }
        result = Guarded::Moved;
    }
    result
}

/// "Safari — Flights", or just the app when the title adds nothing.
fn name(app: &str, title: &str) -> String {
    if title.is_empty() || title == app {
        app.to_string()
    } else {
        format!("{app} — {title}")
    }
}

/// The dismissal plan without the windows that go on by Window Turn as the
/// display ends: back to the session they were taken from, or to one
/// waiting (`Displays::turn_leaving`, ADR 0030). Dismissing neither closes
/// them nor sends them home.
fn without_turns(mut items: Vec<dismissal::Item>, leaving: &[u32]) -> Vec<dismissal::Item> {
    items.retain(|i| !leaving.contains(&i.target.window_id));
    items
}

fn main_screen_name() -> Option<String> {
    app::screen_name(cg::main_display(), MainThreadMarker::new()?)
}

/// The frames of the user's screens: the online displays that are neither
/// Agent Screen's nor AeroSpace's closet. Blocking.
fn user_screens() -> Vec<Rect> {
    cg::active_displays()
        .into_iter()
        .filter(|&id| cg::window_display_role(id) == crate::model::DisplayRole::User)
        .map(cg::display_bounds)
        .collect()
}

/// The Give menu's frame, hanging from `at`, its top-left corner in Cocoa
/// screen points, moved into the visible part of the screen `at` is on,
/// or the nearest of `screens` (frame, visible frame).
fn picker_frame(at: (f64, f64), height: f32, screens: &[(NSRect, NSRect)]) -> NSRect {
    let height = f64::from(height);
    let menu = NSRect::new(
        NSPoint::new(at.0, at.1 - height),
        NSSize::new(f64::from(window_picker::WIDTH), height),
    );
    let away = |r: NSRect| {
        let dx = (r.origin.x - at.0)
            .max(at.0 - (r.origin.x + r.size.width))
            .max(0.0);
        let dy = (r.origin.y - at.1)
            .max(at.1 - (r.origin.y + r.size.height))
            .max(0.0);
        dx.hypot(dy)
    };
    screens
        .iter()
        .min_by(|a, b| away(a.0).total_cmp(&away(b.0)))
        .map_or(menu, |&(_, visible)| keep_inside(menu, visible))
}

pub fn beep() {
    objc2_app_kit::NSBeep();
}

/// Keep the user's cursor off Agent Screen Hidden Displays (active Agent
/// Displays, Spares, retiring displays, fillers, and other instances' virtual
/// displays). The guard runs on its own thread plus an active HID motion/drag
/// tap once Accessibility is granted, so main-thread stalls never trap the
/// pointer.
fn cursor_guard(core: Entity<Core>, cx: &mut App) {
    crate::mac::cursor_guard::set_owned_virtual_ids(core.read(cx).virtual_ids());
    crate::mac::cursor_guard::start();
    cx.observe(&core, |core, cx| {
        crate::mac::cursor_guard::set_owned_virtual_ids(core.read(cx).virtual_ids());
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same(a: NSRect, b: NSRect) -> bool {
        (a.origin.x, a.origin.y, a.size.width, a.size.height)
            == (b.origin.x, b.origin.y, b.size.width, b.size.height)
    }

    #[test]
    fn a_card_inside_the_screen_stays_put() {
        let screen = rect(0.0, 0.0, 1440.0, 875.0);
        let card = rect(100.0, 100.0, 800.0, 500.0);
        assert!(same(keep_inside(card, screen), card));
    }

    #[test]
    fn a_card_past_an_edge_moves_back_in() {
        let screen = rect(0.0, 0.0, 1440.0, 875.0);
        let card = rect(1000.0, 600.0, 800.0, 500.0);
        assert!(same(
            keep_inside(card, screen),
            rect(640.0, 375.0, 800.0, 500.0)
        ));
    }

    #[test]
    fn the_give_menu_stays_on_the_screen_it_opens_on() {
        let left = (rect(0.0, 0.0, 1440.0, 900.0), rect(0.0, 0.0, 1440.0, 875.0));
        let right = (
            rect(1440.0, 0.0, 1920.0, 1080.0),
            rect(1440.0, 0.0, 1920.0, 1055.0),
        );
        let screens = [left, right];
        // Room below and to the right: it hangs from the point.
        assert!(same(
            picker_frame((100.0, 800.0), 300.0, &screens),
            rect(100.0, 500.0, 380.0, 300.0)
        ));
        // Near the left screen's right edge: it moves left, not onto the
        // other screen.
        assert!(same(
            picker_frame((1300.0, 800.0), 300.0, &screens),
            rect(1060.0, 500.0, 380.0, 300.0)
        ));
        // Near the bottom: it moves up.
        assert!(same(
            picker_frame((3200.0, 200.0), 300.0, &screens),
            rect(2980.0, 0.0, 380.0, 300.0)
        ));
        // A point just off every screen: the nearest one.
        assert!(same(
            picker_frame((-10.0, 800.0), 300.0, &screens),
            rect(0.0, 500.0, 380.0, 300.0)
        ));
        assert!(same(
            picker_frame((50.0, 800.0), 300.0, &[]),
            rect(50.0, 500.0, 380.0, 300.0)
        ));
    }

    #[test]
    fn a_card_taller_than_the_screen_keeps_its_header_in_view() {
        let screen = rect(0.0, 0.0, 1440.0, 875.0);
        let card = rect(100.0, -300.0, 800.0, 1000.0);
        assert!(same(
            keep_inside(card, screen),
            rect(100.0, -125.0, 800.0, 1000.0)
        ));
    }
}

#[cfg(test)]
mod peek_input_tests {
    use super::{peek_activation, peek_outside_press, peek_timer_effect};
    use crate::mac::native::status_icon_event;
    use agent_screen_model::peek::{Effect, Intent, Mode, OPEN_DELAY_MS, Pointer, Timing};
    use objc2_app_kit::NSEventType;

    const ICON: Pointer = Pointer {
        icon: true,
        peek: false,
    };
    const OUT: Pointer = Pointer {
        icon: false,
        peek: false,
    };
    fn hover() -> Intent {
        let mut intent = Intent::default();
        intent.pointer(ICON, 0, Timing::default());
        let timer = intent.pending().unwrap();
        assert_eq!(
            peek_timer_effect(&mut intent, timer, ICON, OPEN_DELAY_MS, true),
            Effect::Show
        );
        intent
    }

    #[test]
    fn peek_shell_right_down_without_valid_up_does_not_freeze_hover() {
        let mut intent = hover();
        // A right press dragged out may never yield the button's valid-up
        // action. It must not arm the left-click transaction at all.
        if let Some(down) = status_icon_event(Some(NSEventType::RightMouseDown), 9) {
            peek_activation(&mut intent, &down, ICON, 301);
        }
        intent.pointer(OUT, 302, Timing::default());
        let close = intent
            .pending()
            .expect("right down must not freeze hover departure");
        assert_eq!(
            peek_timer_effect(&mut intent, close, OUT, close.due_ms, true),
            Effect::Hide
        );
        assert_eq!(intent.mode(), Mode::Closed);
        assert!(matches!(
            status_icon_event(Some(NSEventType::RightMouseUp), 10),
            Some(crate::mac::native::Native::IconClicked {
                right: true,
                mouse: true
            })
        ));
    }

    #[test]
    fn peek_shell_native_hover_click_pins_without_a_hide_effect() {
        let mut intent = hover();
        let down = status_icon_event(Some(NSEventType::LeftMouseDown), 1).unwrap();
        let up = status_icon_event(Some(NSEventType::LeftMouseUp), 2).unwrap();
        assert_eq!(peek_activation(&mut intent, &down, ICON, 301), Effect::None);
        assert_eq!(
            peek_outside_press(&mut intent, ICON, ICON, 301),
            Effect::None
        );
        assert_eq!(peek_activation(&mut intent, &up, ICON, 302), Effect::Show);
        assert_eq!(intent.mode(), Mode::Pinned);
        assert_eq!(peek_activation(&mut intent, &up, ICON, 303), Effect::None);
        let next_down = status_icon_event(Some(NSEventType::LeftMouseDown), 3).unwrap();
        peek_activation(&mut intent, &next_down, ICON, 1000);
        assert_eq!(peek_activation(&mut intent, &up, ICON, 1001), Effect::Hide);
        assert_eq!(intent.mode(), Mode::Closed);
    }

    #[test]
    fn peek_shell_press_crosses_hover_deadline_without_timer_activation() {
        let mut intent = Intent::default();
        intent.pointer(ICON, 0, Timing::default());
        let timer = intent.pending().unwrap();
        let down = status_icon_event(Some(NSEventType::LeftMouseDown), 1).unwrap();
        let up = status_icon_event(Some(NSEventType::LeftMouseUp), 2).unwrap();
        assert_eq!(
            peek_activation(&mut intent, &down, ICON, OPEN_DELAY_MS - 1),
            Effect::None
        );
        assert_eq!(
            peek_timer_effect(&mut intent, timer, ICON, OPEN_DELAY_MS + 1, true),
            Effect::None
        );
        assert_eq!(intent.mode(), Mode::Closed);
        assert_eq!(
            peek_activation(&mut intent, &up, ICON, OPEN_DELAY_MS + 20),
            Effect::Show
        );
        assert_eq!(intent.mode(), Mode::Pinned);
    }

    #[test]
    fn peek_shell_dismiss_between_down_and_up_cannot_reopen() {
        let mut intent = hover();
        let keyboard = status_icon_event(None, 0).unwrap();
        peek_activation(&mut intent, &keyboard, ICON, 301);
        let down = status_icon_event(Some(NSEventType::LeftMouseDown), 1).unwrap();
        let up = status_icon_event(Some(NSEventType::LeftMouseUp), 2).unwrap();
        peek_activation(&mut intent, &down, ICON, 400);
        assert_eq!(peek_outside_press(&mut intent, OUT, OUT, 401), Effect::Hide);
        assert_eq!(peek_activation(&mut intent, &up, ICON, 402), Effect::None);
        assert_eq!(intent.mode(), Mode::Closed);
    }

    #[test]
    fn peek_shell_timer_rechecks_permission_and_stale_close_after_pin() {
        let mut intent = Intent::default();
        intent.pointer(ICON, 0, Timing::default());
        let open = intent.pending().unwrap();
        assert_eq!(
            peek_timer_effect(&mut intent, open, ICON, 300, false),
            Effect::None
        );
        assert_eq!(
            peek_timer_effect(&mut intent, open, ICON, 301, true),
            Effect::None
        );
        let mut intent = hover();
        intent.pointer(OUT, 400, Timing::default());
        let close = intent.pending().unwrap();
        let activate = status_icon_event(None, 0).unwrap();
        assert_eq!(
            peek_activation(&mut intent, &activate, ICON, 450),
            Effect::Show
        );
        assert_eq!(
            peek_timer_effect(&mut intent, close, OUT, 1000, true),
            Effect::None
        );
        assert_eq!(intent.mode(), Mode::Pinned);
    }
}

/// The report `debugShow report-card` shows, as a real one reads on the
/// card: redacted, the agent's fields first. Reports are written in English.
const PREVIEW_BODY: &str = "### Title

computer left_click on a button in [window title] did nothing

### Steps to reproduce

1. Opened [file] in [window title]
2. `computer` {\"action\":\"left_click\",\"coordinate\":[412,288],\"display_id\":5} → ok

### Expected

The button at 412, 288 is pressed.

### Actual

Nothing happened; the window at [host] kept its state.

### Anything else

Filed by the agent with report_issue. Reproducible: always. AeroSpace: no.
Report fingerprint: agentscreen-0f3a9c21b7d4

### App and MCP diagnostics, versions and builds

Agent Screen 0.1.41 (e3ac2970127c)

{ \"report_schema_version\": 1, \"collector\": \"mcp\" }

### macOS version

26.1

### MCP client and agent

codex-mcp-client 0.50.0";

#[cfg(test)]
mod onboarding_tests {
    use super::*;

    #[test]
    fn live_comes_only_from_this_runs_sessions() {
        assert!(live_clients(&[]).is_empty());
        assert_eq!(
            live_clients(&["Claude Code".into(), "Agent".into(), "cursor-vscode".into()]),
            vec!["claude-code", "cursor"]
        );
    }

    #[test]
    fn client_hooks_write_only_under_a_test_home() {
        let home = || Some(std::ffi::OsString::from("/tmp/agents-home"));
        assert_eq!(
            agents_home_for(true, home()),
            Some(std::path::PathBuf::from("/tmp/agents-home"))
        );
        // No hooks, no variable, empty or relative: the user's home, and
        // the hooks refuse.
        assert_eq!(agents_home_for(false, home()), None);
        assert_eq!(agents_home_for(true, None), None);
        assert_eq!(agents_home_for(true, Some("".into())), None);
        assert_eq!(agents_home_for(true, Some("rel/home".into())), None);
    }
}

/// What Settings shows of the Autonomy section, as last pushed: the mode
/// and the two User Display switches.
type AutonomySeen = (agent_screen_model::autonomy::Mode, bool, bool);

/// The menu's Autonomy items (ADR 0025).
pub struct AutonomyItems {
    /// Stop and Switch to Ask, while the mode is Auto or YOLO.
    pub stop: Option<String>,
    /// The submenu's title, which names the mode.
    pub title: String,
    /// Each mode's item, and whether it is checked.
    pub modes: Vec<(agent_screen_model::autonomy::Mode, String, bool)>,
    /// Whether agents may use physical displays (ADR 0032).
    pub user_displays: bool,
    /// Whether Agent Screen's app/prompt blocks are off (ADR 0032).
    pub unrestricted: bool,
}
