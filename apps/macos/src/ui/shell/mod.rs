//! The shell around the Agent Displays: the menu bar icon, Peek, the
//! Viewer, Dismissal and Handover, and the guards that keep the user's
//! cursor and AeroSpace workspaces off Agent Displays.

mod aerospace;
mod autonomy;
mod bootstrap;
mod cards;
mod cards_status;
mod debug;
mod dismissal;
mod events;
mod handover;
mod input_grants;
mod input_queue;
mod menus;
mod peek;
mod phone;
mod regather;
mod requests;
mod setup;
mod setup_clients;
mod setup_permissions;
mod spaces;
mod transit;
mod viewer_ops;
mod window_menus;
#[cfg(test)]
include!("tests.rs");

use super::crash_card::CrashCard;
use super::device_card::DeviceCard;
use super::displays::Displays;
use super::help_card::HelpCard;
use super::input_bar::InputBar;
use super::peek::{self as peek_ui, Peek};
use super::recordings::Recordings;
use super::report_card::{self, ReportCard};
use super::resumed_card::ResumedCard;
use super::setup::{self as setup_ui, Setup};
use super::stream::Streams;
use super::update_card::UpdateCard;
use super::viewer::Viewer;
use super::window_picker::{self, WindowPicker};
use crate::core::Core;
use crate::i18n::t;
use crate::mac::aerospace::Ignoring;
use crate::mac::native::{self, StatusIcon};
use crate::mac::permissions::{self, Permission};
use crate::mac::{app, assist, cg, notify};
use crate::model::{DisplayId, Rect, WindowTarget};
use crate::phone::stream::PhoneStreams;
use agent_screen_model::glow::{self, Glow};
use agent_screen_model::peek as peek_intent;
use agent_screen_model::phone::{PhoneCard, PhoneId};
use agent_screen_model::report::Reports;
use agent_screen_model::request::RequestId;
use agent_screen_model::takeover_end::Notices;
use gpui::{
    AnyView, App, AppContext, Context, Entity, IntoElement, ParentElement, Render, SharedString,
    Styled, WeakEntity, Window, WindowHandle, div, px,
};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::NSWindow;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

pub use bootstrap::{DEBUG_TICK_OFF, start};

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

pub fn current() -> Option<WeakEntity<Shell>> {
    CURRENT.with(|c| c.borrow().as_ref().map(Entity::downgrade))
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
    aerospace: Option<Ignoring>,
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
    /// The App Notes revision Settings last showed (ADR 0037).
    app_notes_seen: u64,
    /// The agents whose MCP servers loaded the tools, first to last.
    agent_ready: Vec<String>,
    /// The client that last loaded the tools, in this run or an earlier
    /// one, and when.
    tools_last: Option<(String, f64)>,
    /// Active permission-grant wait state (which permission, stuck watch,
    /// deferred focus return across sheets, and throttled AX list scans).
    perm_wait: PermissionWait,
    /// Permissions previously observed granted on this instance (`crates/store`).
    permissions_seen: agent_screen_store::records::PermissionsSeen,
    /// `debugShow setup-still-off` / `setup-duplicate`: the preview shows that note.
    preview_stuck: Option<agent_screen_model::assist::StuckReason>,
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
    settings_displays: Vec<setup_ui::LiveDisplay>,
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
    moving: setup_ui::MoveStep,
    reset: setup_ui::ResetStep,
    /// `debugShow setup-reset-…`: Reset & Reopen does nothing.
    reset_preview: bool,
}

/// Pixel size a thumbnail needs: twice its width in points, for Retina.
fn thumbnail_pixels(display: (f64, f64)) -> (u32, u32) {
    let width = peek_ui::TILE_WIDTH as f64 * 2.0;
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

/// Who moves the Viewer: the user, by a click or a debug script standing
/// in for one, or the app on its own, as when a display ends or a window
/// asks to save. Only the user's move away from a Takeover is a Done
/// Signal (ADR 0027).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    User,
    App,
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

/// State for an in-progress permission grant flow: which permission we sent
/// the user to System Settings for, its stuck detector, deferred focus return
/// across System Settings' modal sheets, and throttled AX list scans.
#[derive(Default)]
struct PermissionWait {
    permission: Option<Permission>,
    since_ms: u64,
    stuck: agent_screen_model::assist::StuckWatch,
    return_focus: agent_screen_model::assist::ReturnFocus,
    last_list: Option<agent_screen_model::assist::ListSnapshot>,
    last_list_scan_ms: u64,
}

impl PermissionWait {
    fn clear(&mut self) {
        *self = Self::default();
    }

    fn watching_settings(&self, setup_open: bool) -> bool {
        setup_open || assist::is_shown() || self.return_focus.is_armed()
    }

    fn should_scan_list(&self, status: permissions::Status, now_ms: u64) -> bool {
        self.permission == Some(Permission::ScreenRecording)
            && !self.stuck.is_stuck()
            && status.accessibility
            && !status.screen
            && now_ms.saturating_sub(self.since_ms) >= 1_000
            && now_ms.saturating_sub(self.last_list_scan_ms) >= 1_200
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

impl Shell {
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
}
