//! The Input Queue's coordinator: admission, scheduling and presentation of
//! Input Requests under the Autonomy Mode its `Gate` reads. No input is sent
//! here: the shell runs each Input Loan this hands out through the executor,
//! and reports back how it ended.

#[cfg(not(test))]
use crate::prelude::*;
mod grants;
mod operations;
mod sent;
mod status;

#[cfg(test)]
mod tests;

use crate::autonomy::Mode;
use crate::direct_input::EndpointPids;
use crate::front_hold;
use crate::host::Mutex;
use crate::input_queue::{Owner, Queue, RequestId};
use crate::menu_press::MenuPath;
use crate::model::{DisplayId, Rect, WindowTarget};
use crate::popup_hold::Transient;
use crate::sync::LockExt as _;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::sync::Arc;
use core::any::Any;
use core::sync::atomic::AtomicBool;
use serde_json::Value;

pub(super) const EXECUTOR_AVAILABLE: bool = true;
/// How long a front request waits before the display's card says so, with
/// "Let the agent continue". It runs only while a call waits for it, so the
/// line shows halfway through a click's, key's or type's 30 s wait, as
/// `HANDS_LINE_MS` is half of a real click's 60 s.
pub const WAITING_LINE_MS: u64 = 15_000;
const REASON_CHARS: usize = 300;
const OPERATION_CHARS: usize = 2048;

/// A request's times on the wall clock, in milliseconds since 1970.
#[derive(Clone, Copy, Debug, Default)]
struct Walls {
    asked: Option<u64>,
    allowed: Option<u64>,
    started: Option<u64>,
    ended: Option<u64>,
}

/// What the platform decides for the queue: the Autonomy Mode now, whether
/// a process runs a Protected App, and the monotonic / wall clocks in ms.
/// A queue is built with one, so it never falls back to a mode or clock nobody chose.
#[derive(Clone, Copy)]
pub struct Gate {
    pub mode: fn() -> Mode,
    pub protected: fn(i32) -> bool,
    pub mono_ms: fn() -> u64,
    pub wall_ms: fn() -> u64,
}

impl Gate {
    /// Ask, with no Protected App and a frozen zero clock (for pure tests).
    pub const ASK: Self = Self {
        mode: || Mode::Ask,
        protected: |_| false,
        mono_ms: || 0,
        wall_ms: || 0,
    };
}

#[derive(Default)]
struct GeometryState {
    held: bool,
    changes: usize,
}

#[derive(Clone, Default)]
pub struct DisplayGeometry(Arc<Mutex<GeometryState>>);

pub struct GeometryChange(Arc<Mutex<GeometryState>>);

impl DisplayGeometry {
    /// Reserve a display or window-layout change; returns `None` while real
    /// input holds geometry. Loans wait until every reservation drops.
    pub fn begin_change(&self) -> Option<GeometryChange> {
        let mut state = self.0.locked();
        if state.held {
            return None;
        }
        state.changes += 1;
        Some(GeometryChange(self.0.clone()))
    }

    fn changing(&self) -> bool {
        self.0.locked().changes != 0
    }

    fn set_held(&self, held: bool) {
        self.0.locked().held = held;
    }
}

impl Drop for GeometryChange {
    fn drop(&mut self) {
        self.0.locked().changes -= 1;
    }
}

pub struct InputQueue {
    gate: Gate,
    geometry: DisplayGeometry,
    pub queue: Queue,
    epoch_ms: u64,
    /// When each request was asked, allowed, started and ended, read from
    /// the wall clock as it happened, in milliseconds since 1970. `clock`
    /// stops while the Mac sleeps, so it gives only the durations.
    walls: BTreeMap<RequestId, Walls>,
    /// Requests the user already allowed whose grant ended with nothing
    /// executed. Presentation only: they stay queued for the agent, and
    /// only a new request or a revocation asks again.
    pub approved: BTreeSet<RequestId>,
    /// What each runnable request does. A request without one, made with
    /// `input_queue`'s request action, only asks for approval.
    plans: BTreeMap<RequestId, Plan>,
    /// What each front request does (`Queue::enqueue_front`).
    fronts: BTreeMap<RequestId, Front>,
    /// Why the executor could not carry a loan out.
    failures: BTreeMap<RequestId, String>,
    /// The pop-up each real click opened, and whether it holds the grant
    /// open (ADR 0028), for the click's reply.
    opened: BTreeMap<RequestId, (Transient, bool)>,
    /// The pop-up the open grant was last held for, until the grant's end
    /// has read it (`take_held`).
    held: Option<HeldPopup>,
    /// Per session's display, the last click refused because what was
    /// under its point changed, and how many times in a row.
    changed: BTreeMap<Owner, (String, u32)>,
    /// Whether the active loan may send its next event. The executor's
    /// thread reads it before every event.
    pub loan_ok: Arc<AtomicBool>,
    /// The loans the current grant started, in order, with their display
    /// and what each did, so the card can number the steps and draw the
    /// finished ones after their requests are gone.
    ran: Vec<(RequestId, DisplayId, Plan)>,
    /// The grant `ran` belongs to.
    ran_grant: Option<u64>,
    /// Whether the most recently ended grant ran only `Plan::Direct` loans
    /// (User Display input, ADR 0032). Read once by `take_ended_only_direct`.
    ended_only_direct: bool,
    /// How many displays' cards said a front request waits, when last
    /// asked (`waiting_changed`).
    waiting_shown: usize,
    /// Front requests `preview_waiting` made, shown as waiting at once.
    previews: BTreeSet<RequestId>,
    /// What each ended front request came to, kept until every call that
    /// waits for it has read it (`read_front`).
    outcomes: BTreeMap<RequestId, Outcome>,
    /// Whether each running front request must send no more
    /// (`claim_front`). The input thread reads it before every event.
    front_stops: BTreeMap<RequestId, Arc<AtomicBool>>,
    /// The front hold going on, if any (`crate::front_hold`).
    hold: Option<front_hold::Hold>,
    /// How long a front request waits before its display's card says so:
    /// `WAITING_LINE_MS`, shorter in scripts (`debugFrontWait`).
    line_ms: u64,
    /// In Auto or YOLO, what the last look found for the requests that
    /// wait for the mode (`autonomy::mode_waiting_on`); none before the
    /// first look.
    pub waiting_on: Option<crate::autonomy::ModeWait>,
    /// Displays `debugShow hands-wait` shows the hands line on.
    pub hands_preview: BTreeSet<DisplayId>,
}

/// What a front request's run came to: the reply's result, or
/// its error's code and message.
pub(super) type Outcome = Result<serde_json::Map<String, Value>, (&'static str, String)>;

/// The three front-queueable background actions (`click`, `type`, `key`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrontMethod {
    Click,
    Type,
    Key,
}

/// An action refused only because the user's window of the target app has
/// focus, to run through the background route once that app is no longer
/// in front: the typed front action and its parameters, as the agent sent
/// them.
#[derive(Clone, Debug, PartialEq)]
pub struct Front {
    pub method: FrontMethod,
    pub params: Value,
    /// The app whose front state holds it, and its name.
    pub pid: i32,
    pub app: String,
    /// For a click, what was under its point as it was queued.
    pub look: Option<Look>,
    /// For an element's click: the element, which is checked again as the
    /// click goes out.
    pub element: Option<HeldElement>,
}

/// What was under a queued click's point: the window there, and the
/// pixels of the region around the point, display-local, to compare
/// before the click runs.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub display: DisplayId,
    /// The point, global.
    pub at: (f64, f64),
    pub window: WindowTarget,
    /// `window` is the window that hosts what is at the point, as an
    /// element's press click is bound by (`bound_click_reaches`), so a
    /// panel another process draws in it counts as it.
    pub by_host: bool,
    pub region: Rect,
    pub samples: Vec<u8>,
}

/// What one loan does.
#[derive(Clone, Debug, PartialEq)]
pub enum Plan {
    Drag(Drag),
    MenuItem(MenuItem),
    Click(Click),
    Direct(Direct),
}

/// Direct input on a physical User Display (ADR 0032), run through the Input
/// Queue under Autonomy Mode.
#[derive(Clone, Debug, PartialEq)]
pub struct Direct {
    pub area: Rect,
    pub display_name: String,
    pub target_pids: Option<EndpointPids>,
    /// For `DirectAction::Drag`, the destination host + hosted process IDs
    /// observed when the drag was submitted so explicit `Allow` covers only
    /// that exact endpoint pair, never a replacement host or hosted Protected
    /// App appearing at `to`.
    pub to_pids: Option<EndpointPids>,
    pub action: DirectAction,
    /// Its target is a Protected App (for a drag, at either end) or a
    /// macOS prompt is on screen: only the user's Allow on its card runs
    /// it (`Queue::enqueue_each`, `direct_input::needs_user_allow`).
    pub needs_allow: bool,
}

/// The platform's own reference to an element, which this crate only holds:
/// it goes once the request that names it ends.
#[derive(Clone, Default)]
pub struct HeldElement(Option<Arc<dyn Any + Send + Sync>>);

impl HeldElement {
    pub fn new(element: impl Any + Send + Sync) -> Self {
        Self(Some(Arc::new(element)))
    }

    pub fn get<T: Any>(&self) -> Option<&T> {
        self.0.as_ref()?.downcast_ref()
    }
}

impl PartialEq for HeldElement {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        }
    }
}

impl core::fmt::Debug for HeldElement {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("HeldElement")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum DirectAction {
    Click {
        at: (f64, f64),
        click: crate::real_click::Click,
        flags: u64,
    },
    Move {
        at: (f64, f64),
        flags: u64,
    },
    Drag {
        from: (f64, f64),
        to: (f64, f64),
        button: crate::real_click::Button,
        flags: u64,
    },
    Scroll {
        at: (f64, f64),
        delta: (f64, f64),
        flags: u64,
    },
    Type {
        text: String,
    },
    Key {
        chords: Vec<crate::keychord::KeyChord>,
        label: String,
    },
    HoldKey {
        chord: crate::keychord::KeyChord,
        duration_ms: u64,
        label: String,
    },
    Element {
        held: HeldElement,
        window: WindowTarget,
        element: u64,
        action: String,
        value: Option<String>,
    },
}

/// One complete drag, in global points.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drag {
    /// The window under `from` when the agent asked, and its frame.
    pub target: WindowTarget,
    pub frame: Rect,
    /// The window under `to` then, and its frame: `target` and `frame` for
    /// a drag within one window (ADR 0013, "Drags between windows").
    pub drop: WindowTarget,
    pub drop_frame: Rect,
    /// Receiving process at `from` and `to` (differs from `target.pid`/`drop.pid`
    /// when a remote view / `.appex` is hosted inside an unprotected window).
    pub from_pid: i32,
    pub to_pid: i32,
    pub area: Rect,
    pub from: (f64, f64),
    pub to: (f64, f64),
    /// `CGEventFlags` bits.
    pub flags: u64,
    /// The pop-up the agent's screenshot showed at `from`, when the drag
    /// is aimed at one: the loan presses only while it is still there
    /// (`open_menu::press_reaches`, #348).
    pub aim: Option<u32>,
}

/// An item of an Electron app's menu bar, chosen with a real click on the
/// Agent Display's menu bar (ADR 0013, "Menu items of Electron apps").
#[derive(Clone, Debug, PartialEq)]
pub struct MenuItem {
    /// The agent's window, which comes forward so its app's menus show.
    pub target: WindowTarget,
    pub area: Rect,
    /// The app's name, for the card.
    pub app: String,
    pub path: MenuPath,
}

/// One complete click with the user's pointer, in global points (ADR 0013,
/// "Clicks").
#[derive(Clone, Debug, PartialEq)]
pub struct Click {
    pub target: WindowTarget,
    pub frame: Rect,
    /// When clicking an open pop-up menu (level 101) owned by an app on the
    /// display, the menu window and its frame (#205).
    pub menu: Option<(WindowTarget, Rect)>,
    /// Process Accessibility hit-tests at `at` (differs from `target.pid` for
    /// hosted `.xpc`/`.appex` views and menus).
    pub ax_pid: i32,
    pub area: Rect,
    pub at: (f64, f64),
    pub click: crate::real_click::Click,
    /// `CGEventFlags` bits.
    pub flags: u64,
    /// The app's name and the window's title, for the card.
    pub app: String,
    pub title: Option<String>,
    /// The display-local region `real_click::look_region` chose, its
    /// samples when the agent asked, and what accessibility named at the
    /// point. The loan clicks only if both still look the same.
    pub region: Rect,
    pub look: Vec<u8>,
    pub element: Option<Box<crate::real_click::Identity>>,
    /// For a click on a numbered element: the element, which the loan
    /// checks again.
    pub named: Option<HeldElement>,
    /// When the agent first asked, by the queue's clock.
    pub asked_ms: u64,
    /// The pop-up the agent's screenshot showed at `at`, when the click is
    /// aimed at one: the loan presses only while it is still there
    /// (`open_menu::press_reaches`, #348).
    pub aim: Option<u32>,
}

impl Plan {
    fn held(&mut self) -> Option<&mut HeldElement> {
        match self {
            Self::Click(click) => click.named.as_mut(),
            Self::Direct(Direct {
                action: DirectAction::Element { held, .. },
                ..
            }) => Some(held),
            _ => None,
        }
    }

    /// For a record of what ran, which keeps no element.
    fn without_element(mut self) -> Self {
        if let Some(held) = self.held() {
            *held = HeldElement::default();
        }
        self
    }

    /// Whether it acts on an element the agent named.
    pub fn on_element(&self) -> bool {
        match self {
            Self::Click(click) => click.named.is_some(),
            Self::Direct(direct) => matches!(direct.action, DirectAction::Element { .. }),
            Self::Drag(_) | Self::MenuItem(_) => false,
        }
    }

    /// Only Agent Display right clicks need a second loan to choose a
    /// context menu item. User Display input follows ADR 0032.
    fn needs_popup_hold(&self) -> bool {
        matches!(self, Self::Click(c) if c.click.button == crate::real_click::Button::Right)
    }

    /// Whether `f` holds for any process the loan touches: a drag's start
    /// and drop, a menu item's app, a click's window, its pop-up menu and
    /// the process hosting the clicked element (`ax_pid`).
    pub fn involves_pid(&self, mut f: impl FnMut(i32) -> bool) -> bool {
        match self {
            Self::Drag(d) => {
                f(d.target.pid)
                    || f(d.drop.pid)
                    || (d.from_pid > 0 && f(d.from_pid))
                    || (d.to_pid > 0 && f(d.to_pid))
            }
            Self::MenuItem(m) => f(m.target.pid),
            Self::Click(c) => {
                f(c.target.pid)
                    || c.menu.is_some_and(|(m, _)| f(m.pid))
                    || (c.ax_pid > 0 && f(c.ax_pid))
            }
            Self::Direct(d) => {
                d.target_pids.is_some_and(|p| p.involves(&mut f))
                    || d.to_pids.is_some_and(|p| p.involves(&mut f))
            }
        }
    }

    /// Whether the loan acts on window `window`: a drag's start or drop,
    /// a menu item's window, a click's window.
    pub fn touches(&self, window: u32) -> bool {
        match self {
            Self::Drag(d) => d.target.window_id == window || d.drop.window_id == window,
            Self::MenuItem(m) => m.target.window_id == window,
            Self::Click(c) => {
                c.target.window_id == window || c.menu.is_some_and(|(m, _)| m.window_id == window)
            }
            Self::Direct(d) => matches!(
                &d.action,
                DirectAction::Element { window: w, .. } if w.window_id == window
            ),
        }
    }
}

/// A pop-up a grant was held for (ADR 0028), for what the grant's end
/// teaches about its app (`popup_hold::learned_from_hold`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeldPopup {
    /// The real click that opened it.
    pub request: RequestId,
    /// Its app.
    pub pid: i32,
    pub window: u32,
    /// The session acted on the display since: that input may have closed
    /// the pop-up, as a choice in a menu does.
    pub acted: bool,
}

impl InputQueue {
    pub fn display_geometry(&self) -> DisplayGeometry {
        self.geometry.clone()
    }

    pub fn holds_geometry(&self) -> bool {
        self.queue.grant().is_some()
            || self.queue.active().is_some()
            || self.queue.pending_end().is_some()
            || self
                .queue
                .waiting()
                .any(|r| r.attached() && self.plans.contains_key(&r.id))
    }

    pub fn new(gate: Gate) -> Self {
        Self {
            gate,
            geometry: DisplayGeometry::default(),
            queue: Queue::default(),
            epoch_ms: (gate.mono_ms)(),
            walls: BTreeMap::new(),
            approved: BTreeSet::new(),
            plans: BTreeMap::new(),
            fronts: BTreeMap::new(),
            failures: BTreeMap::new(),
            opened: BTreeMap::new(),
            held: None,
            changed: BTreeMap::new(),
            loan_ok: Arc::default(),
            ran: Vec::new(),
            ran_grant: None,
            ended_only_direct: false,
            waiting_shown: 0,
            previews: BTreeSet::new(),
            outcomes: BTreeMap::new(),
            front_stops: BTreeMap::new(),
            hold: None,
            line_ms: WAITING_LINE_MS,
            waiting_on: None,
            hands_preview: BTreeSet::new(),
        }
    }
}

/// Bound a front-queue operation key to `OPERATION_CHARS` without losing
/// trailing content: operations longer than `OPERATION_CHARS` keep a prefix
/// plus a SHA-256 digest of the full payload so distinct long `type` calls
/// sharing a >2,048-char prefix can never rejoin each other.
fn compact_front_operation_owned(operation: String) -> String {
    if operation.chars().count() <= OPERATION_CHARS {
        operation
    } else {
        compact_front_operation(&operation)
    }
}

fn compact_front_operation(operation: &str) -> String {
    if operation.chars().count() <= OPERATION_CHARS {
        return operation.to_string();
    }
    let digest = sha256_hex(operation.as_bytes());
    let header = format!("sha256:{digest}:");
    let prefix_len = OPERATION_CHARS.saturating_sub(header.len());
    let prefix: String = operation.chars().take(prefix_len).collect();
    format!("{header}{prefix}")
}

const K: [u32; 64] = [
    0x428a_2f98,
    0x7137_4491,
    0xb5c0_fbcf,
    0xe9b5_dba5,
    0x3956_c25b,
    0x59f1_11f1,
    0x923f_82a4,
    0xab1c_5ed5,
    0xd807_aa98,
    0x1283_5b01,
    0x2431_85be,
    0x550c_7dc3,
    0x72be_5d74,
    0x80de_b1fe,
    0x9bdc_06a7,
    0xc19b_f174,
    0xe49b_69c1,
    0xefbe_4786,
    0x0fc1_9dc6,
    0x240c_a1cc,
    0x2de9_2c6f,
    0x4a74_84aa,
    0x5cb0_a9dc,
    0x76f9_88da,
    0x983e_5152,
    0xa831_c66d,
    0xb003_27c8,
    0xbf59_7fc7,
    0xc6e0_0bf3,
    0xd5a7_9147,
    0x06ca_6351,
    0x1429_2967,
    0x27b7_0a85,
    0x2e1b_2138,
    0x4d2c_6dfc,
    0x5338_0d13,
    0x650a_7354,
    0x766a_0abb,
    0x81c2_c92e,
    0x9272_2c85,
    0xa2bf_e8a1,
    0xa81a_664b,
    0xc24b_8b70,
    0xc76c_51a3,
    0xd192_e819,
    0xd699_0624,
    0xf40e_3585,
    0x106a_a070,
    0x19a4_c116,
    0x1e37_6c08,
    0x2748_774c,
    0x34b0_bcb5,
    0x391c_0cb3,
    0x4ed8_aa4a,
    0x5b9c_ca4f,
    0x682e_6ff3,
    0x748f_82ee,
    0x78a5_636f,
    0x84c8_7814,
    0x8cc7_0208,
    0x90be_fffa,
    0xa450_6ceb,
    0xbef9_a3f7,
    0xc671_78f2,
];

#[expect(
    clippy::many_single_char_names,
    reason = "the working variables carry the names FIPS 180-4 gives them"
)]
fn sha256_hex(data: &[u8]) -> String {
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (word, bytes) in w.iter_mut().zip(chunk.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        for (dst, add) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *dst = dst.wrapping_add(add);
        }
    }
    h.map(|word| format!("{word:08x}")).concat()
}
