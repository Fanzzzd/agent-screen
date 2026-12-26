//! The shell around the Agent Displays: the menu bar icon, Peek, the
//! Viewer, Dismissal and Handover, and the guards that keep the user's
//! cursor and AeroSpace workspaces off Agent Displays.

mod aerospace;
mod autonomy;
mod bootstrap;
mod card_placement;
mod cards;
mod cards_status;
mod debug;
mod dismissal;
mod events;
mod glow;
mod handover;
mod input_grants;
mod input_queue;
mod menus;
mod peek;
mod peek_state;
mod phone;
mod regather;
mod requests;
mod setup;
mod setup_clients;
mod setup_permissions;
mod spaces;
mod transit;
mod update_card;
mod viewer_ops;
mod window_menus;
#[cfg(test)]
include!("tests.rs");

use super::cards::crash::CrashCard;
use super::cards::help::HelpCard;
use super::cards::report::{self, ReportCard};
use super::cards::resumed::ResumedCard;
use super::cards::update::UpdateCard;
use super::device_card::DeviceCard;
use super::displays::Displays;
use super::input_bar::InputBar;
use super::peek as peek_ui;
use super::recordings::Recordings;
use super::setup::{self as setup_ui, Setup};
use super::stream::Streams;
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
use agent_screen_model::phone::{PhoneCard, PhoneId};
use agent_screen_model::report::Reports;
use agent_screen_model::request::RequestId;
use agent_screen_model::takeover_end::Notices;
use gpui::{App, Context, Entity, WeakEntity, WindowHandle};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::NSWindow;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

pub(crate) use bootstrap::{DEBUG_TICK_OFF, start};
use glow::GlowState;
use peek_state::PeekState;

/// Runs `/usr/bin/open` with `args`. A failure to start it is logged, since
/// the user can open the page or file by hand.
pub(crate) fn open_with(args: &[&std::ffi::OsStr]) {
    if let Err(error) = std::process::Command::new("/usr/bin/open")
        .args(args)
        .spawn()
    {
        tracing::warn!("could not run open: {error}");
    }
}

/// Run `f` on the shell once the current update is done. Views call this
/// from their listeners, since the shell in turn updates the views.
pub(crate) fn tell(
    shell: &WeakEntity<Shell>,
    cx: &mut App,
    f: impl FnOnce(&mut Shell, &mut Context<Shell>) + 'static,
) {
    let shell = shell.clone();
    cx.defer(move |cx| {
        shell.update(cx, f).ok();
    });
}

/// The user pressed "Let the agent continue" for display `display` in
/// `window`: it becomes key, as Agent Screen takes the front with it, and
/// the actions waiting there for the user to leave an app run now.
pub(crate) fn let_continue(
    shell: &WeakEntity<Shell>,
    display: DisplayId,
    window: &gpui::Window,
    cx: &mut App,
) {
    let Some(ns) = native::ns_window(window) else {
        return;
    };
    native::make_key(&ns);
    let number = u32::try_from(ns.windowNumber()).unwrap_or_default();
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
pub(crate) const UNNAMED_CLIENT: &str = crate::control::ui_bridge::UNNAMED_CLIENT;

/// A client's name as the UI shows it, in the UI's language.
pub(crate) fn shown_client(name: &str) -> String {
    if name == UNNAMED_CLIENT {
        t("An agent", "Agent").to_string()
    } else {
        name.to_string()
    }
}

pub(crate) fn current() -> Option<WeakEntity<Shell>> {
    CURRENT.with(|c| c.borrow().as_ref().map(Entity::downgrade))
}

// `ui/viewer` and `ui/device_card` still reach the hint through here.
pub(crate) use crate::ui::kit::{HINT_DELAY, hint};

/// Hints over thumbnails wait longer, so scanning the tiles shows none.
pub(crate) const TILE_HINT_DELAY: std::time::Duration = std::time::Duration::from_millis(800);

/// A window being dragged by its title bar, from the user's desktop.
struct Drag {
    target: WindowTarget,
    start: agent_screen_model::stranding::HomePosition,
    last_check: Instant,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent flags of separate machines (queue, mode, picker), each read on its own"
)]
pub(crate) struct Shell {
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
    loan_lock_id: Option<crate::mac::armed_hold::LockId>,
    /// `armed_hold::emergency_seq()` captured when the current grant opened;
    /// any advance blocks fresh lock acquisition or queued loan dispatch before
    /// the async `StopChord` / `LockTimedOut` notification reaches the main thread.
    grant_emergency_seq: Option<u64>,
    restoring: bool,
    /// The first loan of a grant waits for the user's hand to rest; a
    /// check is set for the moment it will have.
    quiet_check: bool,
    /// A look at the hands for a grant the Autonomy Mode may open is under
    /// way; when the open grant was opened by the mode; and the monitor's
    /// faster sampling while a request waits for the mode (ADR 0025).
    mode_opening: bool,
    mode_opened: bool,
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
    /// your screens, No restrictions, Restart to Update).
    confirm: Option<agent_screen_model::settings::Confirm>,
    autonomy_seen: Option<AutonomySeen>,
    glow: GlowState,
    streams: Entity<Streams>,
    phone_streams: Entity<PhoneStreams>,
    icon: StatusIcon,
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
    card_placement: Option<card_placement::CardPlacement>,
    /// The Bug Report Card (ADR 0024), and the report it shows.
    report_card: Option<(WindowHandle<ReportCard>, Retained<NSWindow>)>,
    report_shown: Option<report::Shown>,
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
    /// The Update card (ADR 0012), what it shows, and whether it shows.
    update_card: Option<(WindowHandle<UpdateCard>, Retained<NSWindow>)>,
    update_notice: agent_screen_model::update::Notice,
    update_card_shown: bool,
    /// Bug reports: the user's setting and consent, what waits for it and
    /// what was opened.
    pub reports: Reports,
    /// The Input Bar, and whether it shows.
    bar: Option<(WindowHandle<InputBar>, Retained<NSWindow>)>,
    bar_shown: bool,
    /// When the user was last told where an app's windows are, by pid.
    reminded: HashMap<i32, Instant>,
    /// A downloaded update waits for no Agent Display to be open.
    watching_updates: bool,

    peek: PeekState,
    /// Some display is in use: the icon's front screen is filled.
    working: bool,
    /// Displays being made for "+", each a waiting tile in Peek.
    creating: usize,

    viewer_display: Option<DisplayId>,
    viewer_phone: Option<PhoneId>,
    phone_discovering: bool,
    phone_refresh_pending: bool,
    phone_ticks: u64,
    /// The display new windows go to after the user typed in a launcher
    /// while working in the Viewer, and until when.
    launch_here: Option<(DisplayId, Instant)>,
    /// When the Viewer's open animation lands.
    viewer_settled_at: Instant,
    /// Displays known to have ended, to notice one ending.
    ended: HashSet<DisplayId>,
    review_lifetimes: HashMap<DisplayId, u64>,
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
    regather: regather::RegatherState,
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
    setup: Option<WindowHandle<Setup>>,
    recordings: Option<WindowHandle<Recordings>>,
    /// The Displays window, while it is open.
    displays: Option<WindowHandle<Displays>>,
    /// In-flight async `open_window` state for Settings, Recordings and Displays.
    dock_opens: DockOpens,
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
    /// `debugShow` previews of the setup window and its panes.
    previews: Previews,
    /// Permissions previously observed granted on this instance (`crates/store`).
    permissions_seen: agent_screen_store::records::PermissionsSeen,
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
    /// The last window counts per display, for Settings' Overview, and the
    /// Agent Displays it last showed.
    window_counts: HashMap<DisplayId, usize>,
    settings_displays: Vec<setup_ui::LiveDisplay>,
    snippet_copied: Option<agent_screen_mcp::install::Snippet>,
    prompt_copied: bool,
    /// The test prompt showed in this run: it turns green, not away, once
    /// an agent loads the tools.
    prompt_shown: bool,
    /// No agent had loaded the tools before this run.
    tools_never: bool,
    setup_shown_for: Option<permissions::Status>,
    /// Clients whose config runs this copy of Agent Screen, read when the
    /// setup window opens and after a Connect: not on every tick.
    registered: Vec<&'static str>,
    /// Where the bundle runs from, read at launch: a temporary place shows
    /// the Move to Applications banner.
    location: agent_screen_model::location::Location,
    moving: setup_ui::MoveStep,
    reset: setup_ui::ResetStep,
}

/// True when two screen measures differ at all.
#[expect(
    clippy::float_cmp,
    reason = "exact comparison is the rule: an epsilon misses real changes of small values"
)]
pub(crate) fn differs(a: f64, b: f64) -> bool {
    a != b
}

/// Pixel size a thumbnail needs: twice its width in points, for Retina.
pub(super) fn thumbnail_pixels(display: (f64, f64)) -> (u32, u32) {
    let width = f64::from(peek_ui::TILE_WIDTH) * 2.0;
    (
        crate::num::trunc_u32(width),
        crate::num::trunc_u32(width * display.1 / display.0),
    )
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

/// One queued pointer event for `debugPhoneViewerPointer`. Positions are
/// fractions of the phone screen; `Click` names a control in `viewerControls`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum DebugPointerEvent {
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
pub(crate) enum By {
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

pub(crate) fn beep() {
    objc2_app_kit::NSBeep();
}

/// Keep the user's cursor off Agent Screen Hidden Displays (active Agent
/// Displays, Spares, retiring displays, fillers, and other instances' virtual
/// displays). The guard runs on its own thread plus an active HID motion/drag
/// tap once Accessibility is granted, so main-thread stalls never trap the
/// pointer.
fn cursor_guard(core: &Entity<Core>, cx: &mut App) {
    crate::mac::cursor_guard::set_owned_virtual_ids(core.read(cx).virtual_ids());
    crate::mac::cursor_guard::start();
    cx.observe(core, |core, cx| {
        crate::mac::cursor_guard::set_owned_virtual_ids(core.read(cx).virtual_ids());
    })
    .detach();
}

/// `debugShow` previews: of the setup window and its panes, of the crash
/// card and of Bug Report cards.
#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent test hooks, each set by its own surface"
)]
struct Previews {
    /// A crash card that is not on disk: Report… and Dismiss leave the real
    /// one alone.
    crash: bool,
    /// Reports `debugShow` queued, by id: Open on GitHub drops them unopened.
    reports: HashSet<u64>,
    /// The setup window shows both permissions missing.
    setup: bool,
    /// `setup-still-off` / `setup-duplicate`: the preview shows that note.
    stuck: Option<agent_screen_model::assist::StuckReason>,
    /// `setup-agents-…`: rows made up for the surface named.
    agents: Option<&'static str>,
    /// `setup-update-pending`: an update as if downloaded, which Restart
    /// never installs.
    update: bool,
    /// `setup-attention`: notifications as denied.
    notifications: bool,
    /// `setup-temp-location…`: the banner as from the disk image, without
    /// moving anything.
    location: bool,
    /// `setup-reset-…`: Reset & Reopen does nothing.
    reset: bool,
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
pub(crate) struct AutonomyItems {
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

/// Shows a Dock window created with `show: false, focus: false` synchronously
/// once its generation check passes, avoiding both cancelled-open flicker and
/// the one-turn async delay of GPUI's `activate_window()`.
pub(super) fn show_dock_window(window: &mut gpui::Window, activate: bool) {
    if let Some(ns) = native::ns_window(window) {
        if let Some(view) = ns.contentView() {
            view.setNeedsDisplay(true);
        }
        if activate {
            ns.makeKeyAndOrderFront(None);
        } else {
            ns.orderFront(None);
        }
        window.refresh();
    }
}

/// Shared completion handle for an in-flight async `open_window` call.
pub(crate) type WindowOpen = futures::future::Shared<futures::channel::oneshot::Receiver<()>>;

/// Deferred update queued for Settings while its window is opening.
pub(super) type SetupAction = Box<dyn FnOnce(&mut Setup, &mut Context<Setup>)>;

/// Tracks one in-flight async Dock-window open with a monotonic generation so
/// closing or resetting while `open_window` is pending invalidates the stale
/// completion instead of installing or activating a closed window.
#[derive(Default)]
pub(super) struct DockSlot {
    generation: u64,
    open: Option<WindowOpen>,
}

impl DockSlot {
    pub(super) fn is_opening(&self) -> bool {
        self.open.is_some()
    }

    pub(super) fn pending(&self) -> Option<WindowOpen> {
        self.open.clone()
    }

    pub(super) fn begin(&mut self) -> (u64, futures::channel::oneshot::Sender<()>) {
        use futures::FutureExt;
        self.generation = self.generation.wrapping_add(1);
        let (tx, rx) = futures::channel::oneshot::channel();
        self.open = Some(rx.shared());
        (self.generation, tx)
    }

    /// Clears the pending handle and returns `true` only when `generation` still
    /// matches the active open.
    pub(super) fn finish(&mut self, generation: u64) -> bool {
        if self.generation == generation && self.open.is_some() {
            self.open = None;
            true
        } else {
            false
        }
    }

    /// Invalidates any in-flight open so its completion removes the late window.
    pub(super) fn cancel(&mut self) {
        if self.open.take().is_some() {
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

/// Tracks in-flight async Dock-window opens so rapid requests coalesce and
/// `debugShow` waits for the window before replying.
#[derive(Default)]
pub(super) struct DockOpens {
    pub setup: DockSlot,
    pub setup_action: Option<SetupAction>,
    pub recordings: DockSlot,
    pub displays: DockSlot,
    /// Latest `(preview, activate)` intent received while Displays is opening.
    pub displays_pending: Option<(Option<&'static str>, bool)>,
}

impl DockOpens {
    pub(super) fn any(&self) -> bool {
        self.setup.is_opening() || self.recordings.is_opening() || self.displays.is_opening()
    }
}

impl Shell {
    /// Spawn an async Dock-window open tracked by `slot` so cancelled opens
    /// silently remove their late window and errors restore Dock policy.
    pub(super) fn spawn_dock_open<V: 'static>(
        &mut self,
        slot: fn(&mut DockOpens) -> &mut DockSlot,
        open: gpui::Task<anyhow::Result<WindowHandle<V>>>,
        on_open: impl FnOnce(&mut Self, WindowHandle<V>, &mut Context<Self>) + 'static,
        on_err: impl FnOnce(&mut Self, anyhow::Error) + 'static,
        cx: &mut Context<Self>,
    ) {
        let (generation, tx) = slot(&mut self.dock_opens).begin();
        cx.spawn(async move |this, cx| {
            let opened = open.await;
            this.update(cx, |shell, cx| {
                if !slot(&mut shell.dock_opens).finish(generation) {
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
                    Ok(handle) => on_open(shell, handle, cx),
                    Err(error) => {
                        on_err(shell, error);
                        if !shell.dock_windows_open() {
                            bootstrap::leave_dock(cx);
                        }
                    }
                }
            })
            .ok();
            tx.send(()).ok();
        })
        .detach();
    }

    /// In-flight Dock-window opens, so `debugShow` waits for them before replying.
    pub(crate) fn pending_window_opens(&self) -> Vec<WindowOpen> {
        [
            self.dock_opens.setup.pending(),
            self.dock_opens.recordings.pending(),
            self.dock_opens.displays.pending(),
        ]
        .into_iter()
        .flatten()
        .collect()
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
}
