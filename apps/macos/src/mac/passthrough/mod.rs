//! Viewer Passthrough (ADR 0029), on unless `AGENTSCREEN_NO_PASSTHROUGH=1`
//! at launch. Off, the Viewer forwards input as `viewer_input` does.
//!
//! While the user's pointer is over the Viewer's picture of a display they
//! may operate, the real pointer is on that display at the matching point.
//! `agent_screen_model::passthrough` decides; this module interprets its
//! effects:
//!
//! - a HID event tap on its own thread, inserted after the private press's
//!   so it runs first, moves `drawn` by each event's delta and stamps the
//!   event with the display point (`tap`);
//! - the warp, associate, hide and show calls (`effects`);
//! - the cursor layer, a click-through panel above the Viewer that draws
//!   the system cursor's own image at `drawn`, on the main thread
//!   (`layer`);
//! - a watch that ends Passthrough when its conditions go while no event
//!   comes (Input Grant, Keyboard Borrow, lock, the Viewer moving under a
//!   drag), retries what macOS refused at a leave, and finds the app a
//!   press reached (`watch`);
//! - what a Takeover's watch for Done Signals hears: presses, motion and
//!   keys, with the buttons held (`heard`).
//!
//! The main thread publishes where the picture is and who holds each
//! display (`publish`); the tap reads them under one lock. Every leave,
//! forced or not, goes through the model's `end`, so the pointer comes
//! back the same way. When Passthrough can't enter (a sheet, an Input
//! Grant, a Keyboard Borrow, a lock, another button held), the event goes
//! on untouched and the Viewer's synthetic path takes it.
//!
//! Locks: `real_input::pointer_turn` first, then `SHARED`, then `GUARD`.
//! Every step that may apply effects holds the turn, so an Input Loan
//! never starts between Passthrough's check and its warp, and the loan's
//! start ends Passthrough in the same turn.

mod debug;
mod effects;
mod heard;
mod layer;
mod os;
mod publish;
mod tap;
#[cfg(test)]
mod tests;
mod watch;

pub(crate) use debug::{debug, debug_resize, preview_cursor};
pub(crate) use effects::end;
pub(crate) use heard::user_activated;
pub(crate) use heard::{PendingInput, with_resolved_input};
pub(crate) use os::MOVE_TAG;
#[cfg(test)]
pub(crate) use os::OWN_TAG as PRESS_TAG;
pub(crate) use publish::{publish_displays, publish_picture, takeover_ended};

use self::effects::end_locked;
use self::os::Real;
use crate::mac::real_input::{PointerTurn, pointer_turn};
use crate::model::{DisplayId, Rect};
use agent_screen_model::passthrough::{
    Conditions, Geometry, Holder, Leave, Point, Reporter, State,
};
use parking_lot::{Condvar, Mutex, MutexGuard};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

/// How long after the user's press through Passthrough the app it
/// reached counts as the one they brought forward (`user_activated`).
const STILL_THERE: Duration = Duration::from_secs(2);

/// Whether Passthrough runs: unless `AGENTSCREEN_NO_PASSTHROUGH=1` at
/// launch, the kill switch that leaves the Viewer's synthetic path alone.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("AGENTSCREEN_NO_PASSTHROUGH").as_deref() != Ok("1"))
}

/// Where the Viewer shows a display, as the main thread last saw it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Picture {
    window: u32,
    /// The Viewer window's bounds in global top-left points.
    frame: Rect,
    /// The picture in points from the window's top-left corner.
    content: [f64; 4],
    /// In display points, measured by AppKit on the main thread.
    menu_height: f64,
    display: DisplayId,
    /// A sheet covers the picture.
    blocked: bool,
}

impl Picture {
    fn native_geometry(&self, display: Rect) -> Geometry {
        Geometry {
            picture: self.rect(),
            display,
        }
        .below_menu(self.menu_height)
    }

    fn rect(&self) -> Rect {
        Rect::new(
            self.frame.x + self.content[0],
            self.frame.y + self.content[1],
            self.content[2],
            self.content[3],
        )
    }
}

#[derive(Default)]
struct Stats {
    enters: u64,
    leaves: Vec<Value>,
    last_enter: Option<Value>,
    last_decline: Option<Value>,
    /// The hot spot the layer drew right after the last enter.
    enter_layer: Option<Point>,
    awaiting_enter_layer: bool,
    /// Sum of the deltas the tap applied, since the last reset.
    delta: (f64, f64),
    delta_events: u64,
    absolute_events: u64,
    /// Where `drawn` and the display point were at the last reset.
    since: Option<(Point, Point)>,
    latency_ms: Vec<f64>,
    seed_changes: u64,
    /// The display points the tap set, their extremes since the reset.
    display_min: Option<Point>,
    display_max: Option<Point>,
}

/// A press of the user's that reached a display, until the watch finds
/// the app under it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Press {
    at: Instant,
    display: DisplayId,
    point: Point,
}

/// The app the user's latest press through Passthrough reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Activated {
    at: Instant,
    pid: i32,
}

bitflags::bitflags! {
    /// Either surface can remain open when the other closes.
    struct Blockers: u8 {
        const GIVE_MENU = 1;
        const MODAL = 2;
    }
}

struct Shared {
    picture: Option<Picture>,
    blockers: Blockers,
    displays: HashMap<DisplayId, Holder>,
    state: State,
    /// The holder when Passthrough came on, and whether a Takeover has
    /// shown since: a live display enters before Core starts its Takeover.
    entered: Option<Holder>,
    saw_takeover: bool,
    hidden: bool,
    disassociated: bool,
    /// A leave's warp macOS refused: retried by the watch, with the mouse
    /// kept detached so the user's motion can't carry the cursor off on
    /// the display meanwhile.
    pending_warp: Option<Point>,
    /// The watch's tries at what a leave left undone.
    recovery_tries: u32,
    display_point: Option<Point>,
    /// What the Takeover's watch heard last, and the buttons held.
    reporter: Reporter,
    pressed: Option<Press>,
    activated: Option<Activated>,
    /// When the picture's window bounds were last read.
    frame_read: Option<Instant>,
    /// When a move that could enter was last declined in the log.
    declined_noted: Option<Instant>,
    /// A display's bounds, `cg::display_bounds` but in tests.
    bounds: fn(DisplayId) -> Rect,
    stats: Stats,
}

impl Shared {
    fn new() -> Self {
        Self {
            picture: None,
            blockers: Blockers::empty(),
            displays: HashMap::new(),
            state: State::Off,
            entered: None,
            saw_takeover: false,
            hidden: false,
            disassociated: false,
            pending_warp: None,
            recovery_tries: 0,
            display_point: None,
            reporter: Reporter::default(),
            pressed: None,
            activated: None,
            frame_read: None,
            declined_noted: None,
            bounds: super::cg::display_bounds,
            stats: Stats::default(),
        }
    }

    /// What a leave left undone that the watch retries.
    fn needs_recovery(&self) -> bool {
        !self.state.is_on() && (self.disassociated || self.hidden || self.pending_warp.is_some())
    }
}

static SHARED: LazyLock<Mutex<Shared>> = LazyLock::new(|| Mutex::new(Shared::new()));

/// What the cursor guard asks of Passthrough, apart from `SHARED`, which
/// the tap holds across a window list call: the guard's own tap never
/// waits for that.
#[derive(Clone, Copy)]
struct GuardView {
    on: Option<DisplayId>,
    /// When and where the last leave put the pointer back.
    last_leave: Option<(Instant, DisplayId, Point)>,
}

static GUARD: Mutex<GuardView> = Mutex::new(GuardView {
    on: None,
    last_leave: None,
});

/// The Viewer's Give menu opened or closed.
pub(crate) fn set_viewer_menu(open: bool) {
    if enabled() {
        locked(|s, os| s.set_blocker(os, Blockers::GIVE_MENU, open));
    }
}

/// AppKit ignores presses outside an application-modal dialog even when
/// it leaves the picture exposed. The outermost Modal owns this interval.
pub(crate) fn set_modal(open: bool) {
    if enabled() {
        locked(|s, os| s.set_blocker(os, Blockers::MODAL, open));
    }
}

/// Wakes the watch when Passthrough comes on.
static WAKE: Condvar = Condvar::new();

fn shared() -> MutexGuard<'static, Shared> {
    SHARED.lock()
}

/// Run `f` with pointer ownership held and `SHARED` locked, with macOS as
/// the effects' interpreter: every step that may apply effects.
fn locked<R>(f: impl FnOnce(&mut Shared, &mut Real<'_>) -> R) -> R {
    let turn = pointer_turn();
    let mut s = shared();
    f(&mut s, &mut Real::new(&turn))
}

impl Shared {
    fn geometry(&self) -> Option<Geometry> {
        let picture = self.picture?;
        Some(picture.native_geometry((self.bounds)(picture.display)))
    }

    /// The geometry an end uses: the last one known, even with no picture.
    fn last_geometry(&self) -> Geometry {
        self.geometry().unwrap_or(Geometry {
            picture: Rect::new(0.0, 0.0, 0.0, 0.0),
            display: Rect::new(0.0, 0.0, 0.0, 0.0),
        })
    }

    fn set_blocker(&mut self, os: &mut impl os::Os, blocker: Blockers, open: bool) {
        self.blockers.set(blocker, open);
        if open {
            end_locked(os, self, Leave::NotOperable);
        }
    }

    fn holder(&self) -> Holder {
        let Some(picture) = self.picture else {
            return Holder::Blocked;
        };
        if picture.blocked || !self.blockers.is_empty() {
            return Holder::Blocked;
        }
        self.displays
            .get(&picture.display)
            .copied()
            .unwrap_or(Holder::Blocked)
    }

    fn conditions(&self, seen: Seen) -> Option<Conditions> {
        let picture = self.picture?;
        Some(Conditions {
            display: picture.display,
            holder: self.holder(),
            input_grant: seen.grant,
            keyboard_borrow: seen.borrow,
            button_held: seen.held,
            screen_locked: seen.locked,
        })
    }
}

/// What the tap or the watch read outside `SHARED`, apart from the turn's
/// own `grant`, read under it.
#[derive(Clone, Copy, Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts of the moment"
)]
struct Seen {
    /// A button of the user's was down before this event.
    held: bool,
    grant: bool,
    /// A Keyboard Borrow on any display: the keyboard and the front app
    /// are the whole Mac's.
    borrow: bool,
    locked: bool,
}

/// Install the tap and the watch, once Accessibility is on, after the
/// private press's tap so this one runs first. Nothing with the kill
/// switch.
pub(crate) fn install() {
    if !enabled() {
        tracing::info!("passthrough: off (AGENTSCREEN_NO_PASSTHROUGH)");
        return;
    }
    background_cursor();
    // A warp holds back local mouse events for 0.25 s by default.
    #[expect(deprecated, reason = "the only call that sets the warp's suppression")]
    let _ = objc2_core_graphics::CGSetLocalEventsSuppressionInterval(0.0);
    heard::install_keys();
    tap::install();
    match ahead_of_private_press() {
        Some(true) => {}
        Some(false) => tracing::error!(
            "passthrough: the private press's tap registered after this one and takes presses first: {:?}",
            crate::mac::ready::order()
        ),
        None => tracing::warn!(
            "passthrough: missing or disabled HID tap: {:?}",
            crate::mac::ready::order()
        ),
    }
    if let Err(error) = std::thread::Builder::new()
        .name("passthrough-watch".into())
        .spawn(watch::run)
    {
        tracing::warn!("passthrough: no watch thread: {error}");
    }
}

/// Whether Passthrough's tap sees each event before the private press's:
/// both are enabled and Passthrough registered last.
pub(crate) fn ahead_of_private_press() -> Option<bool> {
    if !tap::tap_on() || !crate::mac::viewer_input::private_press() {
        return None;
    }
    crate::mac::ready::runs_before(
        crate::mac::ready::PASSTHROUGH,
        crate::mac::ready::PRIVATE_PRESS,
    )
}

/// Let this app hide the cursor while another app is in front:
/// `CGDisplayHideCursor` alone works only for the front app.
fn background_cursor() {
    type MainConnection = unsafe extern "C" fn() -> i32;
    type SetProperty = unsafe extern "C" fn(
        i32,
        i32,
        *const objc2_core_foundation::CFString,
        *const objc2_core_foundation::CFType,
    ) -> i32;
    let path = c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight";
    // SAFETY: `path` is a NUL-terminated C string literal.
    let lib = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY) };
    if lib.is_null() {
        return;
    }
    // SAFETY: `lib` is the live handle `dlopen` returned and is never closed; the names are NUL-terminated.
    let (main, set) = unsafe {
        (
            libc::dlsym(lib, c"SLSMainConnectionID".as_ptr()),
            libc::dlsym(lib, c"SLSSetConnectionProperty".as_ptr()),
        )
    };
    if main.is_null() || set.is_null() {
        tracing::warn!("passthrough: no SLSSetConnectionProperty; the cursor may not hide");
        return;
    }
    let key = objc2_core_foundation::CFString::from_static_str("SetsCursorInBackground");
    let yes = objc2_core_foundation::CFBoolean::new(true);
    // SAFETY: both symbols are non-null SkyLight functions with these C signatures: `SLSMainConnectionID()` returns
    // the connection id, and `SLSSetConnectionProperty` takes two connection ids, a CFString key and a CF value, which
    // `key` and `yes` keep alive for the call.
    let error = unsafe {
        let main = std::mem::transmute::<*mut libc::c_void, MainConnection>(main);
        let set = std::mem::transmute::<*mut libc::c_void, SetProperty>(set);
        let connection = main();
        set(
            connection,
            connection,
            std::ptr::from_ref(&*key),
            std::ptr::from_ref::<objc2_core_foundation::CFType>(yes),
        )
    };
    if error != 0 {
        tracing::warn!("passthrough: SetsCursorInBackground failed ({error})");
    }
}

/// An Input Grant, a loan or a YOLO detach is about to take the pointer:
/// the user's leaves the display first, by the one exit path, in the
/// turn the grant takes the pointer in.
pub(crate) fn grant_starts(turn: &PointerTurn) {
    if !enabled() {
        return;
    }
    end_locked(&mut Real::new(turn), &mut shared(), Leave::InputGrant);
}

/// A Keyboard Borrow starts, on any display: the keyboard and the front
/// app are the whole Mac's, so the user's pointer leaves the display
/// Passthrough is on, whichever display the borrow types to.
pub(crate) fn borrow_starts() {
    if !enabled() {
        return;
    }
    locked(|s, os| end_locked(os, s, Leave::KeyboardBorrow));
}

/// What the cursor guard does with the cursor at `at` on an Agent Display.
pub(crate) enum Guard {
    /// Passthrough holds the pointer there on purpose: leave it, and keep
    /// the last good place.
    Hold,
    /// A leave just put the pointer back at this point, and the guard may
    /// have read it before the warp landed: leave it, and take this as the
    /// last good place, never the place from before Passthrough came on.
    Left((f64, f64)),
}

impl Guard {
    /// The last good place the guard keeps: the leave's, if it just set
    /// one, else `last_good` as it was.
    pub(crate) fn last_good(&self, last_good: Option<(f64, f64)>) -> Option<(f64, f64)> {
        match *self {
            Self::Hold => last_good,
            Self::Left(back) => Some(back),
        }
    }
}

/// The cursor guard asks before it pulls the cursor off an Agent Display.
/// Never waits on the tap.
pub(crate) fn guard(at: (f64, f64), sampled: Instant) -> Option<Guard> {
    if !enabled() {
        return None;
    }
    let view = *GUARD.lock();
    guard_sample(view, at, sampled, super::cg::display_bounds)
}

fn guard_sample(
    view: GuardView,
    at: (f64, f64),
    sampled: Instant,
    bounds: fn(DisplayId) -> Rect,
) -> Option<Guard> {
    if let Some(display) = view.on
        && bounds(display).contains(at)
    {
        return Some(Guard::Hold);
    }
    match view.last_leave {
        Some((when, display, back)) if sampled < when && bounds(display).contains(at) => {
            Some(Guard::Left((back.x, back.y)))
        }
        _ => None,
    }
}

/// Where the user's pointer is as they see it: `drawn` while Passthrough
/// is on, where the system cursor is hidden on the display; else `read`.
/// Under the lock, so Passthrough can't enter between the two.
pub(crate) fn user_pointer(read: impl FnOnce() -> (f64, f64)) -> (f64, f64) {
    if !enabled() {
        return read();
    }
    user_point(&shared(), read)
}

fn user_point(s: &Shared, read: impl FnOnce() -> (f64, f64)) -> (f64, f64) {
    match s.state {
        State::On { drawn, .. } => (drawn.x, drawn.y),
        State::Off => s.pending_warp.map_or_else(read, |p| (p.x, p.y)),
    }
}
