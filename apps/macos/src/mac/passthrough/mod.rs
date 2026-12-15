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
//!   comes (Input Grant, lock, the Viewer moving under a drag).
//!
//! The main thread publishes where the picture is and who holds each
//! display (`publish`); the tap reads them under one lock. Every leave,
//! forced or not, goes through the model's `end`, so the pointer comes
//! back the same way. When Passthrough can't enter (a sheet, an Input
//! Grant, a Keyboard Borrow, a lock, another button held), the event goes
//! on untouched and the Viewer's synthetic path takes it.

mod debug;
mod effects;
mod layer;
mod publish;
mod tap;

pub(crate) use debug::{debug, debug_resize, preview_cursor};
pub(crate) use effects::end;
pub(crate) use publish::{Shown, publish_displays, publish_picture, takeover_ended};

use self::effects::end_locked;
use crate::model::{DisplayId, Rect};
use agent_screen_model::passthrough::{Conditions, Geometry, Holder, Leave, Point, State};
use parking_lot::{Condvar, Mutex, MutexGuard};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

/// Marks the presses, scrolls and moves this module posts, so its own tap
/// and the private press let them through: "ASPT".
const OWN_TAG: i64 = 0x4153_5054;

/// How often the watch checks the conditions while Passthrough is on.
const WATCH_EVERY: Duration = Duration::from_millis(50);

/// How long after a leave the cursor guard leaves the pointer alone: it
/// may read the cursor on the display just before the leave's warp lands.
const LEAVE_SETTLES: Duration = Duration::from_millis(500);

/// How long after a leave the user counts as still at the display.
const STILL_THERE: Duration = Duration::from_secs(2);

/// Whether Passthrough runs: unless `AGENTSCREEN_NO_PASSTHROUGH=1` at
/// launch, the kill switch that leaves the Viewer's synthetic path alone.
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("AGENTSCREEN_NO_PASSTHROUGH").as_deref() != Ok("1"))
}

/// Where the Viewer shows a display, as the main thread last saw it.
#[derive(Clone, Copy, Debug)]
struct Picture {
    window: u32,
    /// The Viewer window's bounds in global top-left points.
    frame: Rect,
    /// The picture in points from the window's top-left corner.
    content: [f64; 4],
    display: DisplayId,
    /// A sheet covers the picture.
    blocked: bool,
}

impl Picture {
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

struct Shared {
    picture: Option<Picture>,
    displays: HashMap<DisplayId, Shown>,
    state: State,
    /// The holder when Passthrough came on, and whether a Takeover has
    /// shown since: a live display enters before Core starts its Takeover.
    entered: Option<Holder>,
    saw_takeover: bool,
    hidden: bool,
    disassociated: bool,
    display_point: Option<Point>,
    reported: Option<Instant>,
    /// When the picture's window bounds were last read.
    frame_read: Option<Instant>,
    /// When a move that could enter was last declined in the log.
    declined_noted: Option<Instant>,
    stats: Stats,
}

static SHARED: LazyLock<Mutex<Shared>> = LazyLock::new(|| {
    Mutex::new(Shared {
        picture: None,
        displays: HashMap::new(),
        state: State::Off,
        entered: None,
        saw_takeover: false,
        hidden: false,
        disassociated: false,
        display_point: None,
        reported: None,
        frame_read: None,
        declined_noted: None,
        stats: Stats::default(),
    })
});

/// What the cursor guard asks of Passthrough, apart from `SHARED`, which
/// the tap holds across a window list call: the guard's own tap never
/// waits for that.
#[derive(Clone, Copy)]
struct GuardView {
    on: Option<DisplayId>,
    /// When and where the last leave put the pointer back.
    last_leave: Option<(Instant, Point)>,
}

static GUARD: Mutex<GuardView> = Mutex::new(GuardView {
    on: None,
    last_leave: None,
});

/// The Viewer's Give menu is open: a press on the picture closes it and
/// goes nowhere, so nothing enters meanwhile.
static VIEWER_MENU: AtomicBool = AtomicBool::new(false);

/// The Viewer's Give menu opened or closed.
pub(crate) fn set_viewer_menu(open: bool) {
    VIEWER_MENU.store(open, Ordering::SeqCst);
}

/// Wakes the watch when Passthrough comes on.
static WAKE: Condvar = Condvar::new();

fn shared() -> MutexGuard<'static, Shared> {
    SHARED.lock()
}

impl Shared {
    fn geometry(&self) -> Option<Geometry> {
        let picture = self.picture?;
        Some(Geometry {
            picture: picture.rect(),
            display: super::cg::display_bounds(picture.display),
        })
    }

    /// The geometry an end uses: the last one known, even with no picture.
    fn last_geometry(&self) -> Geometry {
        self.geometry().unwrap_or(Geometry {
            picture: Rect::new(0.0, 0.0, 0.0, 0.0),
            display: Rect::new(0.0, 0.0, 0.0, 0.0),
        })
    }

    fn holder(&self) -> Holder {
        let Some(picture) = self.picture else {
            return Holder::Blocked;
        };
        if picture.blocked {
            return Holder::Blocked;
        }
        self.displays
            .get(&picture.display)
            .map_or(Holder::Blocked, |d| d.holder)
    }

    fn conditions(&self, button_held: bool, input_grant: bool) -> Option<Conditions> {
        let picture = self.picture?;
        Some(Conditions {
            display: picture.display,
            holder: self.holder(),
            input_grant,
            keyboard_borrow: self
                .displays
                .get(&picture.display)
                .is_some_and(|d| d.keyboard_borrow),
            button_held,
            screen_locked: false,
        })
    }
}

/// Install the tap and the watch, once Accessibility is on, after the
/// private press's tap so this one runs first. Nothing with the kill
/// switch.
pub(crate) fn install() {
    if !enabled() {
        log::info!("passthrough: off (AGENTSCREEN_NO_PASSTHROUGH)");
        return;
    }
    background_cursor();
    // A warp holds back local mouse events for 0.25 s by default.
    #[expect(deprecated, reason = "the only call that sets the warp's suppression")]
    let _ = objc2_core_graphics::CGSetLocalEventsSuppressionInterval(0.0);
    tap::install();
    if let Err(error) = std::thread::Builder::new()
        .name("passthrough-watch".into())
        .spawn(watch)
    {
        log::warn!("passthrough: no watch thread: {error}");
    }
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
        log::warn!("passthrough: no SLSSetConnectionProperty; the cursor may not hide");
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
        log::warn!("passthrough: SetsCursorInBackground failed ({error})");
    }
}

/// An Input Grant, a loan or a YOLO detach is about to take the pointer:
/// the user's leaves the display first, by the one exit path. Called
/// before `real_input` takes its pointer lock.
pub(crate) fn grant_starts() {
    if !enabled() {
        return;
    }
    end_locked(&mut shared(), Leave::InputGrant);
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
pub(crate) fn guard(at: (f64, f64)) -> Option<Guard> {
    if !enabled() {
        return None;
    }
    let view = *GUARD.lock();
    if let Some(display) = view.on
        && super::cg::display_bounds(display).contains(at)
    {
        return Some(Guard::Hold);
    }
    match view.last_leave {
        Some((when, back)) if when.elapsed() < LEAVE_SETTLES => Some(Guard::Left((back.x, back.y))),
        _ => None,
    }
}

/// The user is working on a display through the Viewer: Passthrough is
/// on, or went off moments ago. An app they clicked there comes to the
/// front by their own click, and needs no reminder of where it is.
pub(crate) fn user_is_there() -> bool {
    if !enabled() {
        return false;
    }
    let view = *GUARD.lock();
    view.on.is_some()
        || view
            .last_leave
            .is_some_and(|(when, _)| when.elapsed() < STILL_THERE)
}

/// Ends Passthrough when a condition goes while no event comes, and keeps
/// the picture's place current when the Viewer moves without a repaint.
/// Sleeps while Off.
fn watch() {
    loop {
        let window = {
            let mut s = shared();
            while !s.state.is_on() {
                WAKE.wait(&mut s);
            }
            s.picture.map(|p| p.window)
        };
        std::thread::sleep(WATCH_EVERY);
        let bounds = window.and_then(super::cg::window_bounds);
        let locked = super::cg::screen_locked();
        let grant = super::real_input::in_use();
        let held = super::real_input::user_button_down();
        let mut s = shared();
        if !s.state.is_on() {
            continue;
        }
        if grant {
            end_locked(&mut s, Leave::InputGrant);
            continue;
        }
        if locked {
            end_locked(&mut s, Leave::ScreenLocked);
            continue;
        }
        if let (Some(bounds), Some(picture)) = (bounds, s.picture.as_mut()) {
            let moved = (bounds.x, bounds.y) != (picture.frame.x, picture.frame.y);
            picture.frame = Rect::new(
                bounds.x,
                bounds.y,
                picture.frame.width,
                picture.frame.height,
            );
            if moved && held {
                end_locked(&mut s, Leave::ViewerCollapsed);
            }
        }
    }
}
