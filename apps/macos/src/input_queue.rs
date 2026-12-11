//! App-wide admission, scheduling and presentation for Input Requests. No
//! input is sent here: the shell runs each loan this hands out through the
//! executor, and reports back how it ended.

use crate::model::{DisplayId, Displays, Owner as DisplayOwner, Rect, WindowTarget};
use agent_screen_model::direct_input::EndpointPids;
use agent_screen_model::front_hold;
use agent_screen_model::input_queue::{EnqueueError, GrantEnd, Owner, Queue, RequestId, Status};
use agent_screen_model::popup_hold::{self, Transient};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub const EXECUTOR_AVAILABLE: bool = true;
/// How long a front request waits before the display's card says so.
pub const WAITING_LINE_MS: u64 = 30_000;
const REASON_CHARS: usize = 300;
const OPERATION_CHARS: usize = 2048;
const LAPSED_NEXT: &str = "The user allowed this request, but the approval ended before it ran and they will not be asked about it again. Waiting or retrying the same operation returns at once. Make a new request to ask again, use a background alternative or request_help, then withdraw this one.";

/// A request's times on the wall clock, in milliseconds since 1970.
#[derive(Clone, Copy, Debug, Default)]
struct Walls {
    asked: Option<u64>,
    allowed: Option<u64>,
    started: Option<u64>,
    ended: Option<u64>,
}

fn wall_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

pub struct InputQueue {
    pub queue: Queue,
    clock: Instant,
    /// When each request was asked, allowed, started and ended, read from
    /// the wall clock as it happened, in milliseconds since 1970. `clock`
    /// stops while the Mac sleeps, so it gives only the durations.
    walls: BTreeMap<RequestId, Walls>,
    /// Requests the user already allowed whose grant ended with nothing
    /// executed. Presentation only: they stay queued for the agent, and
    /// only a new request or a revocation asks again.
    pub(crate) approved: BTreeSet<RequestId>,
    /// What each runnable request does. A request without one, made with
    /// input_queue's request action, only asks for approval.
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
    /// Stashed `DirectAction::Element` tokens whose plans were dropped
    /// (deduplicated, withdrawn, declined, disconnected, or ended), drained
    /// by the macOS shell/core to release their `AXUIElement` handles.
    retired_element_tokens: Vec<u64>,
    /// How many displays' cards said a front request waits, when last
    /// asked (`waiting_changed`).
    waiting_shown: usize,
    /// Front requests `preview_waiting` made, shown as waiting at once.
    previews: BTreeSet<RequestId>,
    /// Front requests a background run drives once their call returned
    /// `input_pending`, and what each run came to, kept until a call
    /// reads it.
    driven: BTreeSet<RequestId>,
    outcomes: BTreeMap<RequestId, Outcome>,
    /// The front hold going on, if any (`agent_screen_model::front_hold`).
    hold: Option<front_hold::Hold>,
    /// How long a front request waits before its display's card says so:
    /// `WAITING_LINE_MS`, shorter in scripts (`debugFrontWait`).
    line_ms: u64,
    /// In Auto or YOLO, what the last look found for the requests that
    /// wait for the mode (`autonomy::mode_waiting_on`); none before the
    /// first look.
    pub waiting_on: Option<agent_screen_model::autonomy::ModeWait>,
    /// Displays `debugShow hands-wait` shows the hands line on.
    pub hands_preview: BTreeSet<DisplayId>,
}

/// What a front request's background run came to: the reply's result, or
/// its error's code and message.
pub type Outcome = Result<serde_json::Map<String, Value>, (&'static str, String)>;

/// An action refused only because the user's window of the target app has
/// focus, to run through the background route once that app is no longer
/// in front: the control method and its parameters, as the agent sent
/// them.
#[derive(Clone, Debug, PartialEq)]
pub struct Front {
    pub method: String,
    pub params: Value,
    /// The app whose front state holds it, and its name.
    pub pid: i32,
    pub app: String,
    /// For a click, what was under its point as it was queued.
    pub look: Option<Look>,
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

#[derive(Clone, Debug, PartialEq)]
pub enum DirectAction {
    Click {
        at: (f64, f64),
        click: agent_screen_model::real_click::Click,
        flags: u64,
    },
    Move {
        at: (f64, f64),
        flags: u64,
    },
    Drag {
        from: (f64, f64),
        to: (f64, f64),
        button: agent_screen_model::real_click::Button,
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
        chords: Vec<agent_screen_model::keychord::KeyChord>,
        label: String,
    },
    HoldKey {
        chord: agent_screen_model::keychord::KeyChord,
        duration_ms: u64,
        label: String,
    },
    Element {
        /// Token referencing the stashed AX element in `loan.rs` (OS-free here).
        token: u64,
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
    /// CGEventFlags bits.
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
    /// Index among its siblings and title of each element from the menu
    /// bar title down to the item.
    pub path: Vec<(usize, String)>,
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
    pub click: agent_screen_model::real_click::Click,
    /// CGEventFlags bits.
    pub flags: u64,
    /// The app's name and the window's title, for the card.
    pub app: String,
    pub title: Option<String>,
    /// The display-local region `real_click::look_region` chose, its
    /// samples when the agent asked, and what accessibility named at the
    /// point. The loan clicks only if both still look the same.
    pub region: Rect,
    pub look: Vec<u8>,
    pub element: Option<Box<agent_screen_model::real_click::Identity>>,
    /// When the agent first asked, by the queue's clock.
    pub asked_ms: u64,
    /// The pop-up the agent's screenshot showed at `at`, when the click is
    /// aimed at one: the loan presses only while it is still there
    /// (`open_menu::press_reaches`, #348).
    pub aim: Option<u32>,
}

impl Plan {
    /// Whether `f` holds for any process the loan touches: a drag's start
    /// and drop, a menu item's app, a click's window, its pop-up menu and
    /// the process hosting the clicked element (`ax_pid`).
    pub fn involves_pid(&self, mut f: impl FnMut(i32) -> bool) -> bool {
        match self {
            Plan::Drag(d) => {
                f(d.target.pid)
                    || f(d.drop.pid)
                    || (d.from_pid > 0 && f(d.from_pid))
                    || (d.to_pid > 0 && f(d.to_pid))
            }
            Plan::MenuItem(m) => f(m.target.pid),
            Plan::Click(c) => {
                f(c.target.pid)
                    || c.menu.is_some_and(|(m, _)| f(m.pid))
                    || (c.ax_pid > 0 && f(c.ax_pid))
            }
            Plan::Direct(d) => {
                d.target_pids.is_some_and(|p| p.involves(&mut f))
                    || d.to_pids.is_some_and(|p| p.involves(&mut f))
            }
        }
    }

    /// Whether the loan acts on window `window`: a drag's start or drop,
    /// a menu item's window, a click's window.
    pub fn touches(&self, window: u32) -> bool {
        match self {
            Plan::Drag(d) => d.target.window_id == window || d.drop.window_id == window,
            Plan::MenuItem(m) => m.target.window_id == window,
            Plan::Click(c) => {
                c.target.window_id == window || c.menu.is_some_and(|(m, _)| m.window_id == window)
            }
            Plan::Direct(d) => matches!(
                &d.action,
                DirectAction::Element { window: w, .. } if w.window_id == window
            ),
        }
    }
}

impl MenuItem {
    pub fn titles(&self) -> Vec<String> {
        self.path.iter().map(|(_, title)| title.clone()).collect()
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

impl Default for InputQueue {
    fn default() -> Self {
        Self {
            queue: Queue::default(),
            clock: Instant::now(),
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
            retired_element_tokens: Vec::new(),
            waiting_shown: 0,
            previews: BTreeSet::new(),
            driven: BTreeSet::new(),
            outcomes: BTreeMap::new(),
            hold: None,
            line_ms: WAITING_LINE_MS,
            waiting_on: None,
            hands_preview: BTreeSet::new(),
        }
    }
}

impl InputQueue {
    pub fn now(&self) -> u64 {
        self.clock.elapsed().as_millis().min(u64::MAX as u128) as u64
    }

    /// Called by display adoption, not by a tool that happens to name a
    /// display. A physical display reused as a spare gets a new owner token.
    pub fn register(&mut self, display: DisplayId, owner: &DisplayOwner) {
        let _ = self
            .queue
            .register(owner.session_key.clone(), owner.connection, display);
    }

    /// Rebind a live display's queue owner when the same session re-attaches
    /// from another connection (e.g. a second MCP connection calling
    /// `use_display` on its already-attached User Display).
    pub fn rebind_owner(&mut self, display: DisplayId, owner: &DisplayOwner) -> bool {
        let now = self.now();
        let ok = self
            .queue
            .rebind_owner(&owner.session_key, owner.connection, display, now)
            .is_some();
        if ok {
            self.forget_terminal(|o| o.display == display && o.connection != owner.connection);
        }
        self.tick();
        ok
    }

    /// Drain `DirectAction::Element` stash tokens whose plans were retired
    /// so the macOS loan module can drop their `AXUIElement` references.
    pub fn drain_retired_element_tokens(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.retired_element_tokens)
    }

    /// The front request a retry of `operation` by `owner` joins
    /// (`Queue::retry_of`), using the same collision-free key as `submit_front`.
    pub fn retry_front(&self, owner: &Owner, operation: &str) -> Option<RequestId> {
        let operation = compact_front_operation(operation);
        self.queue.retry_of(owner, &operation, true)
    }

    pub fn owner(&self, display: DisplayId, connection: u64) -> Result<Owner, String> {
        self.queue
            .owner(display)
            .filter(|owner| owner.connection == connection)
            .cloned()
            .ok_or_else(|| "this connection does not own the queue's display lifetime".into())
    }

    pub fn submit(
        &mut self,
        owner: Owner,
        operation: String,
        reason: String,
        plan: Option<Plan>,
    ) -> Result<RequestId, String> {
        let reason = reason.trim();
        if reason.is_empty() || reason.chars().count() > REASON_CHARS {
            return Err(format!(
                "reason must contain 1 to {REASON_CHARS} characters"
            ));
        }
        if operation.trim().is_empty() || operation.chars().count() > OPERATION_CHARS {
            return Err(format!(
                "operation must contain 1 to {OPERATION_CHARS} characters"
            ));
        }
        let now = self.now();
        // Real input targeting a Protected App or a Direct User Display action
        // needing explicit Allow runs only on the user's own Allow for that
        // specific request (`each = true`, `ask_only = true`): never under a
        // mode grant and never piggybacking on an earlier user grant
        // (ADR 0025, ADR 0032).
        let protected = plan
            .as_ref()
            .is_some_and(|p| p.involves_pid(crate::autonomy::protected_pid));
        let each = protected || matches!(&plan, Some(Plan::Direct(d)) if d.needs_allow);
        let upgraded_to_each = each
            && self
                .queue
                .retry_of(&owner, &operation, false)
                .and_then(|rid| self.queue.request(rid))
                .is_some_and(|r| !r.each);
        let enqueued = if each {
            self.queue
                .enqueue_each(owner, operation, reason.into(), now)
        } else {
            self.queue
                .enqueue_for(owner, operation, reason.into(), false, now)
        };
        let id = enqueued.map_err(|why| {
            match why {
                EnqueueError::Full => "the input queue is full; use input_queue done when your session no longer needs its requests, or wait for other sessions to clear theirs",
                EnqueueError::SessionFull => "this connection holds 64 input requests across its displays, including finished ones it has not cleared; use input_queue done on each display once it has read their results, then request again",
                EnqueueError::Invalid => "operation and reason are required",
                EnqueueError::Closed => "the queue's display lifetime has ended",
            }.to_string()
        })?;
        // The caller waits for a request it can run. One without a plan
        // only asks, and must not hold a grant.
        match plan {
            Some(plan) => match self.plans.entry(id) {
                std::collections::btree_map::Entry::Vacant(e) => {
                    e.insert(plan);
                }
                std::collections::btree_map::Entry::Occupied(_) => {
                    if let Plan::Direct(Direct {
                        action: DirectAction::Element { token, .. },
                        ..
                    }) = plan
                    {
                        self.retired_element_tokens.push(token);
                    }
                }
            },
            None if !self.plans.contains_key(&id) => self.queue.detach(id, now),
            None => {}
        }
        if upgraded_to_each {
            self.approved.remove(&id);
        }
        self.tick();
        Ok(id)
    }

    /// Queue `front`, an action only the user's front app blocks. The
    /// caller runs it with `start_front` and `finish_front`.
    pub fn submit_front(
        &mut self,
        owner: Owner,
        operation: String,
        reason: String,
        front: Front,
    ) -> Result<RequestId, String> {
        let reason: String = reason.trim().chars().take(REASON_CHARS).collect();
        let operation = compact_front_operation(&operation);
        let now = self.now();
        let id = self
            .queue
            .enqueue_front(owner, operation, reason, now)
            .map_err(|why| {
                match why {
                    EnqueueError::Full => "the input queue is full; use input_queue done when your session no longer needs its requests",
                    EnqueueError::SessionFull => "this connection holds 64 input requests across its displays, including finished ones it has not cleared; use input_queue done on each display once it has read their results",
                    EnqueueError::Invalid => "operation and reason are required",
                    EnqueueError::Closed => "the queue's display lifetime has ended",
                }
                .to_string()
            })?;
        self.fronts.entry(id).or_insert(front);
        self.tick();
        Ok(id)
    }

    /// The app display `display`'s front requests wait on: the app a front
    /// hold takes the front from. None when none waits there.
    pub fn waits_on(&self, display: DisplayId) -> Option<i32> {
        front_hold::waits_on(
            display,
            self.queue
                .fronts()
                .filter_map(|r| Some((r.owner.display, self.fronts.get(&r.id)?.pid))),
        )
    }

    /// The oldest waiting front request's display and the app it waits
    /// on, for a front hold the mode starts: oldest first, one at a time.
    pub fn first_front(&self) -> Option<(DisplayId, i32)> {
        self.queue
            .fronts()
            .filter(|r| r.status == Status::Queued)
            .find_map(|r| {
                let pid = self.fronts.get(&r.id)?.pid;
                (pid > 0).then_some((r.owner.display, pid))
            })
    }

    /// Display `display`'s front requests on app `app` still waiting or
    /// running.
    pub fn pending_on(&self, display: DisplayId, app: i32) -> usize {
        self.held_requests(display, app, |s| {
            matches!(s, Status::Queued | Status::Running)
        })
    }

    /// Display `display`'s front requests on app `app` running now.
    pub fn running_on(&self, display: DisplayId, app: i32) -> usize {
        self.held_requests(display, app, |s| s == Status::Running)
    }

    fn held_requests(
        &self,
        display: DisplayId,
        app: i32,
        status: impl Fn(Status) -> bool,
    ) -> usize {
        self.queue
            .requests()
            .filter(|r| r.front && r.owner.display == display && status(r.status))
            .filter(|r| self.fronts.get(&r.id).is_some_and(|f| f.pid == app))
            .count()
    }

    /// A front hold of display `display`'s actions on app `app` starts;
    /// false while another goes on.
    pub fn start_hold(&mut self, display: DisplayId, app: i32) -> bool {
        let now = self.now();
        if !front_hold::can_start(self.hold.as_ref(), now) {
            return false;
        }
        self.hold = Some(front_hold::Hold::new(display, app, now));
        true
    }

    /// The hold ends: its actions not yet started wait again.
    pub fn end_hold(&mut self) {
        if let Some(hold) = &mut self.hold {
            hold.ending = true;
        }
    }

    pub fn clear_hold(&mut self) {
        self.hold = None;
    }

    pub fn hold(&self) -> Option<front_hold::Hold> {
        self.hold
    }

    /// Whether a front request of display `display` on app `app` may start
    /// now (`front_hold::may_start`).
    pub fn may_start(&self, display: DisplayId, app: i32) -> bool {
        front_hold::may_start(self.hold.as_ref(), display, app)
    }

    /// What front request `id` does.
    pub fn front(&self, id: RequestId) -> Option<&Front> {
        self.fronts.get(&id)
    }

    /// Front request `id` runs now.
    pub fn start_front(&mut self, id: RequestId) -> bool {
        let now = self.now();
        let started = self.queue.start_front(id, now);
        self.tick();
        started
    }

    /// Front request `id` started, but its app came back to the front
    /// first: it waits again.
    pub fn requeue_front(&mut self, id: RequestId) {
        self.queue.requeue_front(id);
        self.tick();
    }

    /// A finished request whose call read its result.
    pub fn forget(&mut self, id: RequestId) {
        self.queue.forget(id);
        self.tick();
    }

    /// Whether a background run should start for front request `id`:
    /// once per request.
    pub fn drive(&mut self, id: RequestId) -> bool {
        self.driven.insert(id)
    }

    /// What front request `id`'s background run came to, for the call
    /// that reads it.
    pub fn keep_outcome(&mut self, id: RequestId, outcome: Outcome) {
        self.outcomes.insert(id, outcome);
    }

    pub fn take_outcome(&mut self, id: RequestId) -> Option<Outcome> {
        self.outcomes.remove(&id)
    }

    /// How long ago front request `id` was asked, in ms.
    pub fn age(&self, id: RequestId) -> Option<u64> {
        let asked = self.queue.request(id)?.times.asked;
        Some(self.now().saturating_sub(asked))
    }

    /// Front request `id` ran, or `failure` says why it could not.
    pub fn finish_front(&mut self, id: RequestId, failure: Option<String>) {
        let now = self.now();
        let sent = failure.is_none();
        if let Some(why) = failure {
            self.failures.insert(id, why);
        }
        self.queue.finish_front(id, sent, now);
        self.tick();
    }

    /// Test hook (`debugFrontWait`): show the waiting line after `ms`, 0
    /// for `WAITING_LINE_MS`.
    pub fn set_line_ms_for_tests(&mut self, ms: u64) {
        self.line_ms = if ms == 0 { WAITING_LINE_MS } else { ms };
    }

    /// The app a front request of `display` has waited on for at least
    /// `WAITING_LINE_MS`, for the display's card: a quiet line, with no
    /// notification. The agent's next action replaces the request, and the
    /// line goes with it.
    pub fn waiting_line(&self, display: DisplayId) -> Option<String> {
        let now = self.now();
        self.queue
            .fronts()
            .filter(|r| {
                r.owner.display == display
                    && (self.previews.contains(&r.id)
                        || now.saturating_sub(r.times.asked) >= self.line_ms)
            })
            .find_map(|r| Some(self.fronts.get(&r.id)?.app.clone()))
    }

    /// `debugShow waiting-line`: a front request of `owner` that has
    /// waited `WAITING_LINE_MS` on `app`, with no call waiting for it, so
    /// it never runs.
    pub fn preview_waiting(&mut self, owner: Owner, app: String) -> Result<RequestId, String> {
        let now = self.now();
        let id = self
            .queue
            .enqueue_front_beside(
                owner,
                "preview-waiting".into(),
                "Preview the waiting line".into(),
                now,
            )
            .map_err(|why| format!("{why:?}"))?;
        self.previews.insert(id);
        self.fronts.insert(
            id,
            Front {
                method: "click".into(),
                params: json!({}),
                pid: 0,
                app,
                look: None,
            },
        );
        let now = self.now();
        self.queue.detach(id, now);
        self.tick();
        Ok(id)
    }

    /// How many displays show a waiting line now.
    pub fn waiting_count(&self) -> usize {
        let displays: BTreeSet<DisplayId> = self.queue.fronts().map(|r| r.owner.display).collect();
        displays
            .into_iter()
            .filter(|d| self.waiting_line(*d).is_some())
            .count()
    }

    /// Whether the waiting lines changed since the last call: the cards
    /// redraw then.
    pub fn waiting_changed(&mut self) -> bool {
        let now = self.waiting_count();
        let changed = now != self.waiting_shown;
        self.waiting_shown = now;
        changed
    }

    /// `owner`'s action went in another way: its waiting front requests no
    /// longer apply.
    pub fn replace_fronts(&mut self, owner: &Owner) {
        if self.queue.requests().any(|r| r.front && &r.owner == owner) {
            self.queue.replace_fronts(owner);
            self.tick();
        }
    }

    /// A real click `operation` of `owner` was refused because what was
    /// under its point changed: how many times in a row that click has
    /// been. Another click starts over; `None`, for a click that ended any
    /// other way, forgets it.
    pub fn content_changed(&mut self, owner: &Owner, operation: Option<&str>) -> u32 {
        let Some(operation) = operation else {
            self.changed.remove(owner);
            return 0;
        };
        let entry = self
            .changed
            .entry(owner.clone())
            .or_insert_with(|| (operation.to_string(), 0));
        if entry.0 != operation {
            *entry = (operation.to_string(), 0);
        }
        entry.1 += 1;
        entry.1
    }

    /// What a request does, if it can run.
    pub fn plan(&self, id: RequestId) -> Option<&Plan> {
        self.plans.get(&id)
    }

    /// The loan `id` of `owner` ran, and its call read how it ended. The
    /// result goes, so the same press made again is a new request, not
    /// this one's answer. The session declares itself done unless it has
    /// more waiting, so its grant ends and the pointer and front app go
    /// back without the 30 seconds' wait.
    pub fn loan_done(&mut self, owner: &Owner, id: RequestId) {
        if self.queue.request(id).is_some_and(|r| {
            &r.owner == owner && matches!(r.status, Status::Completed | Status::Stopped(_))
        }) {
            self.queue.forget(id);
        }
        // Done once nothing of the session's waits or runs, on any of its
        // displays.
        if !self.queue.waiting().any(|r| r.owner.same_session(owner))
            && !self
                .queue
                .active()
                .is_some_and(|r| r.owner.same_session(owner))
        {
            let now = self.now();
            self.queue.done(owner, now);
        }
        self.tick();
    }

    /// The agent's call waits for `id` again, if it can run.
    /// Whether this call now counts as one of the request's waiters: it
    /// has a plan to run, and is still queued.
    pub fn attach(&mut self, id: RequestId) -> bool {
        let queued = self
            .queue
            .request(id)
            .is_some_and(|r| r.status == Status::Queued);
        if queued && (self.plans.contains_key(&id) || self.fronts.contains_key(&id)) {
            let now = self.now();
            self.queue.attach(id, now);
            self.tick();
            return true;
        }
        false
    }

    /// Whether a request counts the call that submitted it as a waiter: one
    /// with a plan, still queued.
    pub fn counts_submitter(&self, id: RequestId) -> bool {
        self.plans.contains_key(&id)
            && self
                .queue
                .request(id)
                .is_some_and(|r| r.status == Status::Queued && r.attached())
    }

    /// One look by a call waiting on `id`: whether it keeps waiting. It
    /// waits while the request does, until `expired`, and past it while a
    /// started loan releases its inputs. A call that leaves, however it
    /// leaves, first gives up its place among the waiters (`registered`),
    /// so its request can't run after the call answered (#342).
    pub fn wait_look(
        &mut self,
        id: Option<RequestId>,
        waits: bool,
        registered: &mut bool,
        expired: bool,
        paused: bool,
    ) -> bool {
        let waiting = waits && id.is_some_and(|r| self.awaits(r, paused));
        let running = id.is_some_and(|r| {
            self.queue
                .request(r)
                .is_some_and(|r| matches!(r.status, Status::Running | Status::Stopping(_)))
        });
        let keep = waiting && (running || !expired);
        if !keep
            && std::mem::take(registered)
            && let Some(r) = id
        {
            self.detach(r);
        }
        keep
    }

    /// The agent's call gave up waiting; the request keeps its place.
    pub fn detach(&mut self, id: RequestId) {
        let now = self.now();
        self.queue.detach(id, now);
        self.tick();
    }

    /// The next loan to run, if the grant allows one now.
    pub fn start_loan(&mut self) -> Option<(RequestId, Plan)> {
        if self.queue.pending_end().is_some() {
            return None;
        }
        let now = self.now();
        let id = self.queue.start(now)?;
        // In a held grant this is its session's next input, and may close
        // the pop-up.
        if let Some(held) = self.held.as_mut() {
            held.acted = true;
        }
        let plan = self.plans.get(&id).cloned();
        self.follow_grant();
        if let (Some(plan), Some(request)) = (&plan, self.queue.request(id)) {
            self.ran.push((id, request.owner.display, plan.clone()));
        }
        if plan.is_none() {
            // Not reachable: a request without a plan is never attached.
            self.queue.fail(id);
            self.queue.finish_unsent(id, now);
        }
        self.tick();
        plan.map(|plan| (id, plan))
    }

    /// The executor let go of everything the loan held. `failure` says why
    /// it could not carry the loan out, if it couldn't, and `sent` whether
    /// it sent anything: a loan refused before its press sent nothing, and
    /// leaves a pop-up hold it ran under on (`Queue::finish_unsent`).
    pub fn finish_loan(&mut self, id: RequestId, failure: Option<String>, sent: bool) {
        if let Some(why) = failure {
            self.queue.fail(id);
            self.failures.insert(id, why);
        }
        let now = self.now();
        if sent {
            self.queue.finish(id, now);
        } else {
            self.queue.finish_unsent(id, now);
        }
        if self
            .queue
            .request(id)
            .is_some_and(|r| self.queue.owner(r.owner.display) != Some(&r.owner))
        {
            // End/disconnect retained the active record only until release.
            self.queue.forget(id);
        }
        self.tick();
    }

    /// The running real click `id` opened `popup` of app `pid`: in a grant
    /// the Autonomy Mode opened, the grant is held open for it once the
    /// loan is over (`popup_hold::after_click`, ADR 0028). Call it before
    /// `finish_loan`. Whether the grant is held.
    pub fn popup_opened(&mut self, id: RequestId, pid: i32, popup: Transient) -> bool {
        let now = self.now();
        let held = self
            .queue
            .grant()
            .map(|grant| grant.opened)
            .is_some_and(|by| match popup_hold::after_click(Some(&popup), by, now) {
                popup_hold::After::Hold { until } => self.queue.hold_popup(id, popup.window, until),
                popup_hold::After::Restore => false,
            });
        self.opened.insert(id, (popup, held));
        if held {
            self.held = Some(HeldPopup {
                request: id,
                pid,
                window: popup.window,
                acted: false,
            });
        }
        held
    }

    /// The session sent an input to the display whose pop-up real click
    /// `request` opened: from now on the pop-up may have closed by it.
    pub fn popup_acted(&mut self, request: RequestId) {
        if let Some(held) = self.held.as_mut().filter(|held| held.request == request) {
            held.acted = true;
        }
    }

    /// The pop-up the grant was held for, once: read as the grant ends,
    /// before the user's front app is put back.
    pub fn take_held(&mut self) -> Option<HeldPopup> {
        self.held.take()
    }

    /// The pop-up real click `id` opened, and whether it held the grant.
    pub fn popup_of(&self, id: RequestId) -> Option<(Transient, bool)> {
        self.opened.get(&id).copied()
    }

    /// The session's next input on the display whose pop-up real click
    /// `request` opened is over, one that took no loan: it was `next`, it
    /// sent something or nothing (`sent`), and a pop-up of the held app
    /// was open after it or not (`open_after`). The pop-up may have closed
    /// by it, and the hold ends or goes on by it (`Queue::next_input`).
    /// Whether the hold ended.
    pub fn next_input(
        &mut self,
        request: RequestId,
        next: popup_hold::Next,
        sent: bool,
        open_after: bool,
    ) -> bool {
        self.popup_acted(request);
        let input = if sent {
            popup_hold::Input::Sent
        } else {
            popup_hold::Input::Nothing
        };
        let now = self.now();
        let ended = self.queue.next_input(request, next, input, open_after, now);
        self.tick();
        ended
    }

    /// The pop-up the hold of real click `request` is for left the screen,
    /// and `successor` is a pop-up its app opened since the click, if any
    /// (`Queue::popup_gone`). Whether the hold ended.
    pub fn popup_gone(&mut self, request: RequestId, successor: Option<u32>) -> bool {
        let now = self.now();
        let ended = self.queue.popup_gone(request, successor, now);
        if !ended
            && let Some(window) = self
                .queue
                .popup_hold()
                .filter(|hold| hold.request == request)
                .map(|hold| hold.window)
            && let Some(held) = self.held.as_mut().filter(|held| held.request == request)
        {
            held.window = window;
        }
        self.tick();
        ended
    }

    /// A grant that ended and waits for the executor's cleanup, once no
    /// loan runs. Call `ended` after restoring.
    pub fn ending(&self) -> Option<GrantEnd> {
        self.queue
            .pending_end()
            .filter(|_| self.queue.active().is_none())
    }

    pub fn ended(&mut self, end: GrantEnd) {
        self.queue.acknowledge_end(end.id);
        // The next grant starts with no pop-up of the last one's.
        self.held = None;
        self.tick();
    }

    pub fn request_for(&self, owner: &Owner, id: RequestId) -> Result<(), String> {
        self.queue
            .request(id)
            .filter(|request| &request.owner == owner)
            .map(|_| ())
            .ok_or_else(|| "no input request with that id belongs to this display lifetime".into())
    }

    pub fn approve(&mut self, approval: u64) -> bool {
        let approved = &self.approved;
        let changed = self
            .queue
            .allow_matching(approval, self.now(), |id| !approved.contains(&id));
        self.tick();
        changed
    }

    /// "Let the agent continue" on `display`'s "Waiting for your mouse" line:
    /// opens a user grant only for `display`'s non-protected waiting requests.
    pub fn approve_hands(&mut self, display: DisplayId, approval: u64) -> bool {
        let changed = self.queue.allow_hands(display, approval, self.now());
        self.tick();
        changed
    }

    pub fn decline(&mut self, approval: u64) {
        let approved = &self.approved;
        self.queue
            .decline_matching(approval, self.now(), |id| !approved.contains(&id));
        self.tick();
    }

    pub fn revoke(&mut self) {
        self.queue.user_input();
        self.approved.clear();
        self.tick();
    }

    pub fn withdraw(&mut self, owner: &Owner, id: RequestId) -> Result<bool, String> {
        self.request_for(owner, id)?;
        let changed = self.queue.withdraw(id, owner, self.now());
        self.tick();
        Ok(changed)
    }

    /// Attach or update structured negotiation intent (`purpose` <= 40 chars,
    /// `expect_secs`) on an existing request owned by `owner` (#412).
    #[allow(dead_code)]
    pub fn set_intent(
        &mut self,
        owner: &Owner,
        id: RequestId,
        purpose: Option<&str>,
        expect_secs: Option<u64>,
    ) -> bool {
        self.queue.set_intent(id, owner, purpose, expect_secs)
    }

    /// Move a queued request owned by `owner` behind all currently queued
    /// requests whose display's peer label equals `after` (#412).
    #[allow(dead_code)]
    pub fn defer_after<H>(
        &mut self,
        displays: &Displays<H>,
        owner: &Owner,
        id: RequestId,
        after: &str,
    ) -> Result<(), String> {
        self.request_for(owner, id)?;
        let after_clean = after.trim();
        if after_clean.is_empty() {
            return Err("after peer label is required".into());
        }
        let moved = self
            .queue
            .defer_after(id, owner, after_clean.to_string(), |other| {
                peer_label(displays, other) == after_clean
            });
        if !moved {
            return Err(format!(
                "no queued request found for peer \"{after_clean}\" to defer behind"
            ));
        }
        self.tick();
        Ok(())
    }

    /// Compact shared read-only queue summary across all sessions (`queue: [...]`, #412).
    /// Never exposes other sessions' raw `reason` or `operation` tokens.
    #[allow(dead_code)]
    pub fn queue_summary<H>(&self, displays: &Displays<H>) -> Vec<Value> {
        self.queue
            .entries(self.now(), |owner| peer_label(displays, owner))
            .into_iter()
            .map(|e| e.to_json())
            .collect()
    }

    /// The session is done with real input, on every display it has.
    pub fn done(&mut self, owner: &Owner) {
        let pending: Vec<_> = self
            .queue
            .waiting()
            .filter(|r| r.owner.same_session(owner))
            .map(|r| (r.id, r.owner.clone()))
            .collect();
        for (id, request_owner) in pending {
            self.queue.withdraw(id, &request_owner, self.now());
        }
        // Done with a pop-up it held the front for, too.
        if let Some(request) = self
            .queue
            .popup_hold()
            .filter(|hold| hold.owner.same_session(owner))
            .map(|hold| hold.request)
        {
            self.queue.release_popup(request, self.now());
        }
        self.queue.done(owner, self.now());
        self.forget_terminal(|request_owner| request_owner.same_session(owner));
        self.tick();
    }

    /// `window` went from `display` to another Agent Session, on the
    /// user's word or by Window Turn (ADR 0017, ADR 0030): that display's requests aimed at it stop, a queued one
    /// at once and a running one once its loan lets go. Returns how many.
    pub fn window_given(&mut self, display: DisplayId, window: u32) -> usize {
        let aimed: Vec<(RequestId, Owner)> = self
            .queue
            .waiting()
            .chain(self.queue.active())
            .filter(|r| r.owner.display == display)
            .filter(|r| self.plans.get(&r.id).is_some_and(|p| p.touches(window)))
            .map(|r| (r.id, r.owner.clone()))
            .collect();
        let now = self.now();
        let mut stopped = 0;
        for (id, owner) in aimed {
            if self.queue.withdraw(id, &owner, now) {
                self.failures
                    .insert(id, "this window went to another agent session".into());
                stopped += 1;
            }
        }
        self.tick();
        stopped
    }

    pub fn end_display(&mut self, display: DisplayId) {
        self.queue.end_display(display, self.now());
        self.forget_terminal(|owner| owner.display == display);
        self.tick();
    }

    pub fn disconnect(&mut self, connection: u64) {
        self.queue.disconnect(connection, self.now());
        self.forget_terminal(|owner| owner.connection == connection);
        self.tick();
    }

    fn forget_terminal(&mut self, matches: impl Fn(&Owner) -> bool) {
        let terminal: Vec<_> = self
            .queue
            .requests()
            .filter(|r| r.status.terminal() && matches(&r.owner))
            .map(|r| r.id)
            .collect();
        for id in terminal {
            self.queue.forget(id);
        }
    }

    pub fn takeover(&mut self, display: DisplayId, user: bool) {
        self.queue.takeover(display, user, self.now());
        self.tick();
    }

    /// Returns whether the presentation needs a refresh. While a grant is
    /// open the once-a-second shell tick updates elapsed time too.
    pub fn tick(&mut self) -> bool {
        let was = self.queue.grant().map(|grant| grant.id);
        let admitted: Vec<_> = self
            .queue
            .waiting()
            .filter(|r| self.queue.grant_covers(r))
            .map(|r| r.id)
            .collect();
        self.approved.extend(admitted);
        self.queue.tick(self.now());
        let queue = &self.queue;
        self.approved.retain(|id| {
            queue
                .request(*id)
                .is_some_and(|r| r.status == Status::Queued)
        });
        let requests = &self.queue;
        let retired = &mut self.retired_element_tokens;
        self.plans.retain(|id, plan| {
            let req = requests.request(*id);
            let keep = req.is_some();
            let terminal = req.is_none_or(|r| r.status.terminal());
            if terminal
                && let Plan::Direct(Direct {
                    action: DirectAction::Element { token, .. },
                    ..
                }) = plan
                && *token != 0
            {
                retired.push(*token);
                *token = 0;
            }
            keep
        });
        self.fronts.retain(|id, _| requests.request(*id).is_some());
        self.driven.retain(|id| requests.request(*id).is_some());
        self.outcomes
            .retain(|id, _| requests.request(*id).is_some());
        self.previews.retain(|id| {
            requests
                .request(*id)
                .is_some_and(|r| r.status == Status::Queued)
        });
        self.failures
            .retain(|id, _| requests.request(*id).is_some());
        self.opened.retain(|id, _| requests.request(*id).is_some());
        self.changed
            .retain(|owner, _| requests.owner(owner.display) == Some(owner));
        self.walls.retain(|id, _| requests.request(*id).is_some());
        // Every change to the queue ends here, so what the queue noted
        // just now gets the wall clock's time now.
        let now = wall_now();
        for r in requests.requests() {
            let walls = self.walls.entry(r.id).or_default();
            let stamp = |wall: &mut Option<u64>, noted: Option<u64>| {
                if noted.is_none() {
                    *wall = None;
                } else if wall.is_none() {
                    *wall = Some(now);
                }
            };
            stamp(&mut walls.asked, Some(r.times.asked));
            stamp(&mut walls.allowed, r.times.allowed);
            stamp(&mut walls.started, r.times.started);
            stamp(&mut walls.ended, r.times.ended);
        }
        let ok = self
            .queue
            .active()
            .is_some_and(|r| self.queue.may_send(r.id, &r.owner));
        self.loan_ok.store(ok, Ordering::Relaxed);
        self.follow_grant();
        was.is_some() || self.queue.grant().is_some()
    }

    /// A new grant, or none, starts with no loans run.
    fn follow_grant(&mut self) {
        let grant = self.queue.grant().map(|grant| grant.id);
        if grant != self.ran_grant {
            if self.ran_grant.is_some() && grant.is_none() {
                self.ended_only_direct = !self.ran.is_empty()
                    && self
                        .ran
                        .iter()
                        .all(|(_, _, p)| matches!(p, Plan::Direct(_)));
            } else if grant.is_some() {
                self.ended_only_direct = false;
            }
            self.ran.clear();
            self.ran_grant = grant;
        }
    }

    /// Whether the grant that just ended ran only direct User Display loans,
    /// read once when ending a mode-opened grant so focus stays where the
    /// agent clicked on the user's screen (ADR 0032).
    pub fn take_ended_only_direct(&mut self) -> bool {
        std::mem::take(&mut self.ended_only_direct)
    }

    /// The loans this grant started, oldest first: the last one may still
    /// be running.
    pub fn ran(&self) -> &[(RequestId, DisplayId, Plan)] {
        &self.ran
    }

    /// A waiting request the user has not allowed yet. Status stays queued
    /// for the agent either way; this only decides the card and the
    /// notification. Beside an open mode grant, an uncovered `ask_only`
    /// request (such as a Protected App action) still asks for Allow.
    pub fn asks(&self, id: RequestId) -> bool {
        let mode_grant = self.queue.mode_grant().is_some();
        (self.queue.grant().is_none() || mode_grant)
            && !self.approved.contains(&id)
            && self.queue.request(id).is_some_and(|r| {
                r.status == Status::Queued
                    && !self.queue.grant_covers(r)
                    && (r.ask_only || !crate::autonomy::mode().acts())
            })
    }

    /// In Auto or YOLO, a runnable request waiting for the mode to open a
    /// grant: no card, and the call keeps waiting.
    pub fn mode_waits(&self, id: RequestId) -> bool {
        crate::autonomy::mode().acts()
            && self.queue.grant().is_none()
            && self.plans.contains_key(&id)
            && self
                .queue
                .request(id)
                .is_some_and(|r| r.status == Status::Queued && !r.front && !r.ask_only)
    }

    /// In Auto, whether real input on display `display` has waited
    /// `HANDS_LINE_MS` for the user's hands: its tile says so, with "Let
    /// the agent continue", which is the user's Allow.
    pub fn hands_line(&self, display: DisplayId) -> bool {
        self.hands_preview.contains(&display)
            || (crate::autonomy::mode() == agent_screen_model::autonomy::Mode::Auto
                && self.queue.waiting().any(|r| {
                    r.owner.display == display
                        && self.mode_waits(r.id)
                        && r.times.elapsed_ms(self.now())
                            >= agent_screen_model::user_activity::HANDS_LINE_MS
                }))
    }

    /// Whether any request waits for the mode.
    pub fn mode_wanted(&self) -> bool {
        self.queue
            .waiting()
            .any(|r| self.mode_waits(r.id) && r.attached())
    }

    /// The mode opens a grant: no card, no Allow.
    pub fn open_by_mode(&mut self, mode: agent_screen_model::autonomy::Mode) -> bool {
        let opened = self.queue.open_by_mode(mode, self.now());
        self.waiting_on = None;
        self.tick();
        opened
    }

    /// Whether a call waiting on `id` should keep waiting: for the user's
    /// answer, or, once allowed, for its turn and its run. A request that
    /// only asked for approval has its answer once allowed.
    pub fn awaits(&self, id: RequestId, paused: bool) -> bool {
        let Some(r) = self.queue.request(id) else {
            return false;
        };
        match r.status {
            Status::Queued if paused => false,
            Status::Queued if r.front => r.attached(),
            Status::Queued if self.queue.grant().is_some() => self.plans.contains_key(&id),
            Status::Queued => self.asks(id) || self.mode_waits(id),
            Status::Running | Status::Stopping(_) => true,
            _ => false,
        }
    }

    pub fn approval_count(&self) -> usize {
        self.queue.waiting().filter(|r| self.asks(r.id)).count()
    }

    /// The display the queue's card shows, while it needs one: the first
    /// request still to ask about, or during a grant the user allowed,
    /// the grant's display. A grant the mode opened shows no card: only a
    /// request still to ask about beside it does (ADR 0025).
    pub fn card_display<H>(&self, displays: &Displays<H>) -> Option<DisplayId> {
        if self.queue.grant().is_some() && self.queue.mode_grant().is_none() {
            return self.grant_display(displays);
        }
        self.queue
            .waiting()
            .find(|r| self.asks(r.id))
            .map(|r| r.owner.display)
            .filter(|id| displays.get(*id).is_some())
    }

    /// The display an open grant names, for the card and the Input Bar:
    /// the first request still to ask about, the running loan's display,
    /// the first waiting request's, the last loan's while it is live, or
    /// any live display. None without a grant.
    pub fn grant_display<H>(&self, displays: &Displays<H>) -> Option<DisplayId> {
        self.queue.grant()?;
        self.queue
            .waiting()
            .find(|r| self.asks(r.id))
            .or_else(|| self.queue.active())
            .or_else(|| self.queue.waiting().next())
            .map(|r| r.owner.display)
            .or_else(|| {
                self.ran
                    .last()
                    .map(|(_, display, _)| *display)
                    .filter(|id| displays.get(*id).is_some_and(|d| d.is_live()))
            })
            .or_else(|| displays.list.iter().find(|d| d.is_live()).map(|d| d.id))
            .filter(|id| displays.get(*id).is_some())
    }

    /// When a request was asked, allowed, started and ended, in
    /// milliseconds since 1970, and the waits between, in milliseconds.
    fn timing(&self, id: RequestId, times: &agent_screen_model::input_queue::Times) -> Value {
        let walls = self.walls.get(&id).copied().unwrap_or_default();
        json!({
            "askedAt": walls.asked,
            "allowedAt": walls.allowed,
            "startedAt": walls.started,
            "endedAt": walls.ended,
            "approvalMs": times.approval_ms(),
            "turnMs": times.turn_ms(),
            "runMs": times.run_ms(),
        })
    }

    pub fn elapsed_seconds(&self) -> Option<u64> {
        self.queue
            .grant()
            .map(|grant| self.now().saturating_sub(grant.since_ms) / 1000)
    }

    /// How long the grant has had nothing to run, which ends it at
    /// IDLE_MS. None while a request runs or waits to run.
    pub fn idle_seconds(&self) -> Option<u64> {
        self.queue
            .grant()
            .and_then(|grant| grant.idle_since_ms)
            .map(|idle| self.now().saturating_sub(idle) / 1000)
    }

    /// How long the grant has been held for a pop-up a real click opened,
    /// which ends it at `POPUP_HOLD_CAP_MS` (ADR 0028). None with no hold.
    pub fn popup_hold_seconds(&self) -> Option<u64> {
        let hold = self.queue.popup_hold()?;
        let since = hold.until_ms.saturating_sub(popup_hold::POPUP_HOLD_CAP_MS);
        Some(self.now().saturating_sub(since) / 1000)
    }

    /// Only this owner's requests cross the agent protocol. Other agents'
    /// raw reasons and operation tokens stay in the user's UI; `status_with_queue`
    /// adds the compact shared `queue` summary (peer, opt-in purpose <=40 chars, s, state).
    #[allow(dead_code)]
    pub fn status(&self, owner: &Owner, request_id: Option<RequestId>, paused: bool) -> Value {
        self.status_inner::<()>(None, owner, request_id, paused)
    }

    #[allow(dead_code)]
    pub fn status_with_queue<H>(
        &self,
        displays: &Displays<H>,
        owner: &Owner,
        request_id: Option<RequestId>,
        paused: bool,
    ) -> Value {
        self.status_inner(Some(displays), owner, request_id, paused)
    }

    fn status_inner<H>(
        &self,
        displays: Option<&Displays<H>>,
        owner: &Owner,
        request_id: Option<RequestId>,
        paused: bool,
    ) -> Value {
        let requests: Vec<_> = self
            .queue
            .requests()
            .filter(|request| {
                &request.owner == owner && request_id.is_none_or(|id| id == request.id)
            })
            .map(|request| {
                let position = self
                    .queue
                    .waiting()
                    .position(|r| r.id == request.id)
                    .map(|p| p + 1);
                let state = match request.status {
                    Status::Queued if paused => "takeover",
                    Status::Queued if request.front => "waiting_for_app",
                    Status::Queued if self.queue.grant_covers(request) => "approved",
                    // Nothing will ask the user again, so nothing is left
                    // to wait for.
                    Status::Queued if self.approved.contains(&request.id) => "approval_lapsed",
                    Status::Queued => "queued",
                    Status::Running => "running",
                    Status::Stopping(_) => "stopping",
                    Status::Stopped(_) => "stopped",
                    Status::Completed => "completed",
                    Status::Declined => "declined",
                };
                json!({
                    "requestId": request.id,
                    "state": state,
                    "reason": request.reason,
                    "position": position,
                    "next": (state == "approval_lapsed").then_some(LAPSED_NEXT),
                    "stopReason": match request.status {
                        Status::Stopped(why) | Status::Stopping(why) => Some(format!("{why:?}")),
                        _ => None,
                    },
                    "failure": self.failures.get(&request.id),
                    "runnable": self.plans.contains_key(&request.id)
                        || self.fronts.contains_key(&request.id),
                    "elapsedSeconds": seconds(request.times.elapsed_ms(self.now())),
                    "timing": self.timing(request.id, &request.times),
                    "waitingOn": match state {
                        "queued" if self.mode_waits(request.id) => Some(
                            agent_screen_model::autonomy::mode_waiting_on(
                                request.attached(),
                                self.waiting_on,
                            ),
                        ),
                        "queued" if self.asks(request.id) => Some("approval"),
                        "approved" => Some("turn"),
                        _ => None,
                    },
                })
            })
            .collect();
        json!({
            "executorAvailable": EXECUTOR_AVAILABLE,
            "mode": crate::autonomy::mode().as_str(),
            "grantActive": self.queue.grant().is_some(),
            "openedBy": self.queue.grant().map(|_| match self.queue.mode_grant() {
                Some(_) => "mode",
                None => "user",
            }),
            "elapsedSeconds": self.elapsed_seconds(),
            "popupHold": self.queue.popup_hold().map(|hold| json!({
                "windowId": hold.window,
                "displayId": hold.owner.display,
                "secondsLeft": seconds(hold.until_ms.saturating_sub(self.now())),
            })),
            "waiting": self.queue.waiting().count(),
            "queue": displays.map(|d| self.queue_summary(d)).unwrap_or_default(),
            "requests": requests,
            "note": "Only completed means the action ran: with the user's pointer, or for waiting_for_app through the background route once the user's window of that app no longer had focus. waiting_for_app waits for that, for up to 10 minutes from its ask, and keeps its result for wait. approved means allowed and waiting its turn; a request made with input_queue's request action is then answered: retry the drag or click with real_input while the approval lasts. elapsedSeconds at the top is how long the current approval has lasted, null with none; popupHold names the pop-up a real_input click opened while Agent Screen keeps its app in front for it, until the next input on that display, null with none; a request's elapsedSeconds runs from your ask to its end, or to now. timing gives when it was asked, allowed, started and ended, in milliseconds since 1970: approvalMs is the user's time, turnMs the wait for its turn, runMs the run with the user's pointer. In Auto or YOLO, waitingOn of a queued request says what keeps the mode from running it: userActive, composing, secureInput, systemPrompt or locked from the last look at the user's hands; observerUnavailable, armedHoldUnavailable or inputBusy while Agent Screen can't open a grant yet, and it looks again by itself; pending before the first look; detached when no call waits on it, so nothing runs it until you call input_queue wait or retry the same action.",
        })
    }
}

/// Milliseconds as seconds with one decimal.
fn seconds(ms: u64) -> f64 {
    (ms / 100) as f64 / 10.0
}

#[allow(dead_code)]
fn peer_label<H>(displays: &Displays<H>, owner: &Owner) -> String {
    displays
        .get(owner.display)
        .and_then(|d| {
            d.owner
                .as_ref()
                .map(|o| agent_screen_model::window_turn::peer(&o.client, &o.title))
        })
        .unwrap_or_else(|| format!("display-{}", owner.display))
}

/// Bound a front-queue operation key to `OPERATION_CHARS` without losing
/// trailing content: operations longer than `OPERATION_CHARS` keep a prefix
/// plus a SHA-256 digest of the full payload so distinct long `type` calls
/// sharing a >2,048-char prefix can never rejoin each other.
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

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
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
        for (i, word) in w.iter_mut().take(16).enumerate() {
            *word = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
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
    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::popup_hold::Next;

    fn display_owner(connection: u64) -> DisplayOwner {
        DisplayOwner {
            session_key: format!("session{connection}"),
            client: "Test".into(),
            title: "Queue".into(),
            connection,
        }
    }

    /// Ask's reference for crossing (d), from 0.1.44: a request asks for
    /// the user's Allow, never waits for a mode, and its grant is the
    /// user's, which a touch ends without restoring (ADR 0013).
    #[test]
    fn in_ask_a_request_asks_and_no_mode_opens_a_grant() {
        assert_eq!(
            crate::autonomy::mode(),
            agent_screen_model::autonomy::Mode::Ask
        );
        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        let owner = input.owner(1, 1).unwrap();
        let id = input
            .submit(owner.clone(), "drag".into(), "Move a card".into(), None)
            .unwrap();
        assert!(input.asks(id));
        assert!(!input.mode_waits(id));
        assert!(!input.mode_wanted());
        assert_eq!(
            input.status(&owner, Some(id), false)["requests"][0]["waitingOn"],
            "approval"
        );
        // A look left from Auto or YOLO doesn't outlive the switch to
        // Ask: the request asks for approval.
        input.waiting_on = Some(agent_screen_model::autonomy::ModeWait::Hands(
            agent_screen_model::autonomy::Busy::Active,
        ));
        assert_eq!(
            input.status(&owner, Some(id), false)["requests"][0]["waitingOn"],
            "approval"
        );
        assert!(input.approve(input.queue.approval()));
        assert_eq!(input.queue.mode_grant(), None);
        input.revoke();
        assert_eq!(
            input.queue.pending_end().map(|end| end.restore),
            Some(false)
        );
    }

    #[test]
    fn approval_never_reports_an_unexecuted_action_as_completed() {
        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        let owner = input.owner(1, 1).unwrap();
        let id = input
            .submit(owner.clone(), "drag".into(), "Move a card".into(), None)
            .unwrap();
        assert!(input.approve(input.queue.approval()));
        let state = input.status(&owner, Some(id), false);
        assert_eq!(state["executorAvailable"], true);
        assert_eq!(state["requests"][0]["state"], "approved");
        assert!(input.queue.active().is_none());
    }

    /// Ask: the user allowed a click, and the macOS prompt it opened is
    /// clicked while that grant is still open. The prompt's click is not
    /// in the grant: once the grant ends it shows its own Allow card, and
    /// runs only after that Allow (ADR 0032).
    #[test]
    fn an_each_request_in_an_open_grant_asks_for_its_own_allow() {
        use agent_screen_model::input_queue::IDLE_MS;
        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        let owner = input.owner(1, 1).unwrap();
        input
            .submit(owner.clone(), "click".into(), "Click Save".into(), None)
            .unwrap();
        assert!(input.approve(input.queue.approval()));
        let now = input.now();
        let prompt = input
            .queue
            .enqueue_each(
                owner.clone(),
                "click-prompt".into(),
                "Click Allow in the macOS prompt".into(),
                now,
            )
            .unwrap();
        input.tick();
        assert!(input.queue.grant().is_some_and(|g| g.admits(&owner)));
        let r = input.queue.request(prompt).unwrap();
        assert!(!input.queue.grant_covers(r));
        assert!(!input.approved.contains(&prompt));
        assert_eq!(
            input.status(&owner, Some(prompt), false)["requests"][0]["state"],
            "queued"
        );
        assert_eq!(input.queue.start(now), None);
        // The grant ends by itself: the prompt's click asks, not lapses.
        assert!(input.queue.tick(now + IDLE_MS + 1));
        let end = input.ending().unwrap();
        input.ended(end);
        assert!(input.asks(prompt));
        let state = input.status(&owner, Some(prompt), false);
        assert_eq!(state["requests"][0]["state"], "queued");
        assert_eq!(state["requests"][0]["waitingOn"], "approval");
        assert!(input.approve(input.queue.approval()));
        assert!(input.queue.request(prompt).unwrap().approved);
        assert_eq!(input.queue.start(input.now()), Some(prompt));
    }

    #[test]
    fn an_agent_cannot_see_or_withdraw_another_sessions_request() {
        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        input.register(2, &display_owner(2));
        let a = input.owner(1, 1).unwrap();
        let b = input.owner(2, 2).unwrap();
        let id = input
            .submit(a.clone(), "drag".into(), "Private reason".into(), None)
            .unwrap();
        assert!(input.withdraw(&b, id).is_err());
        assert!(
            input.status(&b, None, false)["requests"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(
            !input
                .status(&b, None, false)
                .to_string()
                .contains("Private reason")
        );
        assert!(input.owner(1, 2).is_err());
    }

    #[test]
    fn a_closed_connection_cannot_submit_work_after_a_display_is_reused() {
        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        let old = input.owner(1, 1).unwrap();
        input.disconnect(1);
        input.register(1, &display_owner(2));
        assert!(
            input
                .submit(old, "late".into(), "Drag".into(), None)
                .is_err()
        );
        assert!(input.owner(1, 2).is_ok());
    }

    #[test]
    fn done_and_closed_owners_do_not_permanently_fill_the_queue() {
        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        let owner = input.owner(1, 1).unwrap();
        for i in 0..agent_screen_model::input_queue::MAX_SESSION_REQUESTS {
            input
                .submit(owner.clone(), format!("drag{i}"), "Drag".into(), None)
                .unwrap();
        }
        assert!(
            input
                .submit(owner.clone(), "overflow".into(), "Drag".into(), None)
                .is_err()
        );
        input.done(&owner);
        assert_eq!(input.queue.requests().count(), 0);
        input
            .submit(owner, "new".into(), "Drag".into(), None)
            .unwrap();
        input.disconnect(1);
        assert_eq!(input.queue.requests().count(), 0);
        input.register(1, &display_owner(2));
        let owner = input.owner(1, 2).unwrap();
        input
            .submit(owner, "other".into(), "Drag".into(), None)
            .unwrap();
        input.end_display(1);
        assert_eq!(input.queue.requests().count(), 0);
    }

    fn drag(x: f64) -> Plan {
        let target = WindowTarget {
            pid: 1,
            window_id: 1,
        };
        let area = Rect::new(0.0, 0.0, 1280.0, 800.0);
        Plan::Drag(Drag {
            target,
            frame: area,
            drop: target,
            drop_frame: area,
            from_pid: target.pid,
            to_pid: target.pid,
            area,
            from: (x, 100.0),
            to: (x + 50.0, 200.0),
            flags: 0,
            aim: None,
        })
    }

    /// A grant Auto opened, with one loan of display 1's session running.
    fn loan_in_auto() -> (InputQueue, Owner, RequestId) {
        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        let owner = input.owner(1, 1).unwrap();
        let click = input
            .submit(owner.clone(), "a".into(), "Click".into(), Some(drag(10.0)))
            .unwrap();
        assert!(input.open_by_mode(agent_screen_model::autonomy::Mode::Auto));
        assert_eq!(input.start_loan().map(|(id, _)| id), Some(click));
        (input, owner, click)
    }

    const CARD: Transient = Transient {
        window: 77,
        bounds: Rect::new(300.0, 150.0, 240.0, 180.0),
    };

    #[test]
    fn a_pop_up_a_real_click_opened_holds_the_modes_grant_past_the_clicks_reply() {
        let (mut input, owner, click) = loan_in_auto();
        assert!(input.popup_opened(click, 7, CARD));
        input.finish_loan(click, None, true);
        assert_eq!(input.popup_of(click), Some((CARD, true)));
        // The click's call read its result and declared the session done:
        // the grant stays, for the agent's next action in the pop-up.
        input.loan_done(&owner, click);
        assert!(input.queue.grant().is_some());
        assert!(input.ending().is_none());
        let status = input.status(&owner, None, false);
        assert_eq!(status["popupHold"]["windowId"], 77);
        assert_eq!(status["popupHold"]["displayId"], 1);
        // The Input Bar counts the hold toward its cap, not the idle time.
        assert_eq!(input.popup_hold_seconds(), Some(0));
        // The next input ran, or the pop-up closed.
        assert!(input.popup_gone(click, None));
        assert!(input.queue.grant().is_none());
        assert!(input.ending().is_some_and(|end| end.restore));
        assert!(input.status(&owner, None, false)["popupHold"].is_null());
        assert_eq!(input.popup_hold_seconds(), None);
    }

    #[test]
    fn input_queue_done_ends_the_hold() {
        let (mut input, owner, click) = loan_in_auto();
        assert!(input.popup_opened(click, 7, CARD));
        input.finish_loan(click, None, true);
        input.loan_done(&owner, click);
        input.done(&owner);
        assert!(input.queue.grant().is_none());
        assert!(input.ending().is_some_and(|end| end.restore));
    }

    #[test]
    fn a_pop_up_in_a_grant_the_user_opened_is_named_and_not_held() {
        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        let owner = input.owner(1, 1).unwrap();
        let click = input
            .submit(owner, "a".into(), "Click".into(), Some(drag(10.0)))
            .unwrap();
        assert!(input.approve(input.queue.approval()));
        assert_eq!(input.start_loan().map(|(id, _)| id), Some(click));
        assert!(!input.popup_opened(click, 7, CARD));
        input.finish_loan(click, None, true);
        assert_eq!(input.popup_of(click), Some((CARD, false)));
        assert!(input.queue.popup_hold().is_none());
        // Nothing held, nothing for the grant's end to learn from.
        assert_eq!(input.take_held(), None);
    }

    #[test]
    fn the_grants_end_reads_the_held_pop_up_and_whether_the_session_acted() {
        // The cap, the user's touch or the closed pop-up ended the hold:
        // the session sent nothing since.
        let (mut input, owner, click) = loan_in_auto();
        assert!(input.popup_opened(click, 7, CARD));
        input.finish_loan(click, None, true);
        input.loan_done(&owner, click);
        assert!(input.popup_gone(click, None));
        let held = input.take_held().unwrap();
        assert_eq!((held.pid, held.window, held.acted), (7, 77, false));
        // Read once.
        assert_eq!(input.take_held(), None);

        // The session's next input ran: it may have closed the pop-up.
        let (mut input, owner, click) = loan_in_auto();
        assert!(input.popup_opened(click, 7, CARD));
        input.finish_loan(click, None, true);
        input.loan_done(&owner, click);
        // Another hold's input marks nothing, and ends nothing.
        assert!(!input.next_input(click + 1, Next::Other, true, true));
        assert!(!input.held.unwrap().acted);
        assert!(input.queue.popup_hold().is_some());
        assert!(input.next_input(click, Next::Other, true, true));
        assert!(input.queue.grant().is_none());
        assert!(input.take_held().unwrap().acted);

        // Its next real click, in the same grant, too.
        let (mut input, owner, click) = loan_in_auto();
        assert!(input.popup_opened(click, 7, CARD));
        input.finish_loan(click, None, true);
        let more = input
            .submit(owner, "b".into(), "Click".into(), Some(drag(20.0)))
            .unwrap();
        assert_eq!(input.start_loan().map(|(id, _)| id), Some(more));
        assert!(input.take_held().unwrap().acted);
    }

    #[test]
    fn typing_keeps_the_hold_and_it_follows_the_apps_results_window() {
        let (mut input, owner, click) = loan_in_auto();
        assert!(input.popup_opened(click, 7, CARD));
        input.finish_loan(click, None, true);
        input.loan_done(&owner, click);
        // Select All, then the query: the app stays in front.
        assert!(!input.next_input(click, Next::Typing, true, true));
        assert!(!input.next_input(click, Next::Typing, true, false));
        assert!(input.queue.grant().is_some());
        // The app drew its results in a new window: the hold follows it,
        // and the grant's end reads that one.
        assert!(!input.popup_gone(click, Some(78)));
        assert_eq!(
            input.status(&owner, None, false)["popupHold"]["windowId"],
            78
        );
        assert_eq!(input.held.unwrap().window, 78);
        // Return chose a result and closed them: the front comes back.
        assert!(input.next_input(click, Next::MovesOn, true, false));
        assert!(input.queue.grant().is_none());
        assert!(input.ending().is_some_and(|end| end.restore));
        let held = input.take_held().unwrap();
        assert_eq!((held.window, held.acted), (78, true));
    }

    #[test]
    fn a_next_input_that_sent_nothing_leaves_the_hold_on() {
        // A background click, refused before its press: the hold stays for
        // the click the agent sends instead.
        let (mut input, owner, click) = loan_in_auto();
        assert!(input.popup_opened(click, 7, CARD));
        input.finish_loan(click, None, true);
        input.loan_done(&owner, click);
        assert!(!input.next_input(click, Next::Other, false, true));
        assert!(input.queue.grant().is_some());
        assert_eq!(
            input.status(&owner, None, false)["popupHold"]["windowId"],
            77
        );
        // It may still have closed the pop-up: nothing is learned from it.
        assert!(input.held.unwrap().acted);
        assert!(input.next_input(click, Next::Other, true, true));
        assert!(input.queue.grant().is_none());
        assert!(input.ending().is_some_and(|end| end.restore));

        // A real click, refused by the loan before its press, as when what
        // is under the point changed: the same.
        let (mut input, owner, click) = loan_in_auto();
        assert!(input.popup_opened(click, 7, CARD));
        input.finish_loan(click, None, true);
        let more = input
            .submit(owner.clone(), "b".into(), "Click".into(), Some(drag(20.0)))
            .unwrap();
        assert_eq!(input.start_loan().map(|(id, _)| id), Some(more));
        input.finish_loan(more, Some("the content changed".into()), false);
        input.loan_done(&owner, more);
        assert!(input.queue.grant().is_some());
        assert_eq!(
            input.queue.popup_hold().map(|hold| hold.request),
            Some(click)
        );
        assert!(input.ending().is_none());
        // One that ran, and opened no pop-up of its own, ends the grant.
        let again = input
            .submit(owner, "c".into(), "Click".into(), Some(drag(30.0)))
            .unwrap();
        assert_eq!(input.start_loan().map(|(id, _)| id), Some(again));
        input.finish_loan(again, None, true);
        assert!(input.queue.grant().is_none());
        assert!(input.ending().is_some_and(|end| end.restore));
    }

    #[test]
    fn a_grants_end_forgets_the_pop_up_it_was_held_for() {
        let (mut input, owner, click) = loan_in_auto();
        assert!(input.popup_opened(click, 7, CARD));
        input.finish_loan(click, None, true);
        input.loan_done(&owner, click);
        assert!(input.popup_gone(click, None));
        let end = input.ending().unwrap();
        input.ended(end);
        assert_eq!(input.take_held(), None);
    }

    #[test]
    fn giving_a_window_away_stops_the_requests_aimed_at_it() {
        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        let owner = input.owner(1, 1).unwrap();
        let on_it = input
            .submit(owner, "a".into(), "Drag".into(), Some(drag(10.0)))
            .unwrap();
        // Another window, or the same window id on another display, is
        // left alone.
        assert_eq!(input.window_given(1, 2), 0);
        assert_eq!(input.window_given(2, 1), 0);
        assert_eq!(
            input.queue.request(on_it).map(|r| r.status),
            Some(Status::Queued)
        );
        assert_eq!(input.window_given(1, 1), 1);
        assert_eq!(
            input.queue.request(on_it).map(|r| r.status),
            Some(Status::Stopped(
                agent_screen_model::input_queue::Stop::Withdrawn
            ))
        );
    }

    #[test]
    fn a_grant_keeps_the_loans_it_ran_in_order_until_it_ends() {
        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        input.register(2, &display_owner(2));
        let first = input.owner(1, 1).unwrap();
        let second = input.owner(2, 2).unwrap();
        let a = input
            .submit(first.clone(), "a".into(), "Drag".into(), Some(drag(10.0)))
            .unwrap();
        let b = input
            .submit(second, "b".into(), "Drag".into(), Some(drag(20.0)))
            .unwrap();
        assert!(input.ran().is_empty());
        assert!(input.approve(input.queue.approval()));
        assert_eq!(input.start_loan().map(|(id, _)| id), Some(a));
        input.finish_loan(a, None, true);
        // The agent read its result: the request goes, its step stays.
        input.loan_done(&first, a);
        assert!(input.queue.request(a).is_none());
        assert_eq!(input.start_loan().map(|(id, _)| id), Some(b));
        let ran: Vec<_> = input
            .ran()
            .iter()
            .map(|(id, d, p)| (*id, *d, p.clone()))
            .collect();
        assert_eq!(ran, vec![(a, 1, drag(10.0)), (b, 2, drag(20.0))]);
        input.finish_loan(b, None, true);
        input.revoke();
        assert!(input.queue.grant().is_none());
        assert!(input.ran().is_empty());
    }

    #[test]
    fn a_finished_request_reports_when_it_was_asked_allowed_started_and_ended() {
        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        let owner = input.owner(1, 1).unwrap();
        let id = input
            .submit(owner.clone(), "a".into(), "Drag".into(), Some(drag(10.0)))
            .unwrap();
        let asked = &input.status(&owner, Some(id), false)["requests"][0];
        let before = wall_now();
        assert!(asked["timing"]["askedAt"].as_u64().unwrap() <= before);
        assert!(asked["timing"]["askedAt"].as_u64().unwrap() + 60_000 > before);
        assert!(asked["timing"]["allowedAt"].is_null());
        assert!(asked["elapsedSeconds"].as_f64().is_some());
        assert!(input.approve(input.queue.approval()));
        assert_eq!(input.start_loan().map(|(id, _)| id), Some(id));
        input.finish_loan(id, None, true);
        let state = input.status(&owner, Some(id), false);
        let r = &state["requests"][0];
        assert_eq!(r["state"], "completed");
        let timing = &r["timing"];
        for key in ["askedAt", "allowedAt", "startedAt", "endedAt"] {
            assert!(timing[key].as_u64().is_some(), "{key}: {timing}");
        }
        for key in ["approvalMs", "turnMs", "runMs"] {
            assert!(timing[key].as_u64().is_some(), "{key}: {timing}");
        }
        assert!(
            timing["endedAt"].as_u64() >= timing["startedAt"].as_u64()
                && timing["startedAt"].as_u64() >= timing["allowedAt"].as_u64()
                && timing["allowedAt"].as_u64() >= timing["askedAt"].as_u64()
        );
        assert_eq!(seconds(1_250), 1.2);
    }

    #[test]
    fn a_call_that_leaves_for_a_takeover_leaves_its_request_detached() {
        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        let owner = input.owner(1, 1).unwrap();
        let id = input
            .submit(owner.clone(), "a".into(), "Drag".into(), Some(drag(10.0)))
            .unwrap();
        let mut registered = input.counts_submitter(id);
        assert!(registered);
        assert!(input.wait_look(Some(id), true, &mut registered, false, false));
        // The user takes the display over: the call answers input_pending,
        // and gives up its place.
        input.takeover(1, true);
        assert!(!input.wait_look(Some(id), true, &mut registered, false, true));
        assert!(!registered);
        assert_eq!(input.queue.request(id).unwrap().waiters, 0);
        // Leaving again changes nothing.
        assert!(!input.wait_look(Some(id), true, &mut registered, true, false));
        assert_eq!(input.queue.request(id).unwrap().waiters, 0);
        // Handed back and allowed, the drag no call waits for doesn't run.
        input.takeover(1, false);
        assert!(input.approve(input.queue.approval()));
        assert_eq!(input.start_loan(), None);
        assert_eq!(input.queue.request(id).unwrap().status, Status::Queued);
    }

    #[test]
    fn a_click_runs_only_while_a_call_still_waits_for_it() {
        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        let owner = input.owner(1, 1).unwrap();
        let id = input
            .submit(owner.clone(), "a".into(), "Drag".into(), Some(drag(10.0)))
            .unwrap();
        let mut first = input.counts_submitter(id);
        let mut second = input.attach(id);
        assert!(first && second);
        // The second call's time is up; the first still waits.
        assert!(!input.wait_look(Some(id), true, &mut second, true, false));
        assert!(input.queue.request(id).unwrap().attached());
        // Then the first's: one deadline decides that it leaves and that it
        // detaches, before its answer is read.
        assert!(!input.wait_look(Some(id), true, &mut first, true, false));
        assert!(!input.queue.request(id).unwrap().attached());
        assert!(input.approve(input.queue.approval()));
        assert_eq!(input.start_loan(), None);
        // A request with no plan never counted its caller.
        let ask = input.submit(owner, "b".into(), "Ask".into(), None).unwrap();
        assert!(!input.counts_submitter(ask) && !input.attach(ask));
    }

    #[test]
    fn paused_displays_are_not_presented_as_approved() {
        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        input.register(2, &display_owner(2));
        let a = input.owner(1, 1).unwrap();
        let b = input.owner(2, 2).unwrap();
        let id = input
            .submit(a.clone(), "a".into(), "Drag".into(), None)
            .unwrap();
        input.submit(b, "b".into(), "Drag".into(), None).unwrap();
        input.takeover(1, true);
        assert!(input.approve(input.queue.approval()));
        assert_eq!(
            input.status(&a, Some(id), true)["requests"][0]["state"],
            "takeover"
        );
    }

    #[test]
    fn hidden_lapsed_protected_request_is_not_approved_beside_mode_grant() {
        use agent_screen_model::input_queue::IDLE_MS;

        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        input.register(2, &display_owner(2));
        input.register(3, &display_owner(3));
        let a = input.owner(1, 1).unwrap();
        let b = input.owner(2, 2).unwrap();
        let c = input.owner(3, 3).unwrap();
        let protected_direct = |pid: i32, x: f64| {
            Plan::Direct(Direct {
                area: Rect::new(0.0, 0.0, 1280.0, 800.0),
                display_name: "Built-in".into(),
                target_pids: Some(EndpointPids::host_only(pid)),
                to_pids: None,
                action: DirectAction::Click {
                    at: (x, 100.0),
                    click: agent_screen_model::real_click::Click::new(
                        agent_screen_model::real_click::Button::Left,
                        1,
                    )
                    .unwrap(),
                    flags: 0,
                },
                needs_allow: true,
            })
        };
        // 1. User approves protected request A (without starting it yet), then
        //    its grant expires on idle while A stays queued (lapsed).
        let id_a = input
            .submit(
                a.clone(),
                "a".into(),
                "Protected A".into(),
                Some(protected_direct(101, 10.0)),
            )
            .unwrap();
        assert!(input.approve(input.queue.approval()));
        assert!(input.approved.contains(&id_a));
        // Pause display 1 so A cannot start while the user grant times out on
        // idle, leaving A queued but lapsed (still present in `self.approved`).
        input.takeover(1, true);
        let now = input.now();
        assert!(!input.queue.tick(now));
        assert!(input.queue.tick(now + IDLE_MS + 1));
        if let Some(end) = input.ending() {
            input.ended(end);
        }
        input.takeover(1, false);
        assert!(input.queue.grant().is_none());
        assert!(!input.queue.request(id_a).unwrap().approved);
        assert!(input.approved.contains(&id_a));

        // 2. An unprotected request opens a mode grant (still running), and a
        //    SECOND protected request B arrives and is shown on the approval
        //    card (A is hidden from the card because `self.approved` still
        //    contains A).
        let unprot = input
            .submit(
                c.clone(),
                "u".into(),
                "Unprotected".into(),
                Some(drag(30.0)),
            )
            .unwrap();
        assert!(input.open_by_mode(agent_screen_model::autonomy::Mode::Auto));
        assert_eq!(input.start_loan().map(|(id, _)| id), Some(unprot));
        let id_b = input
            .submit(
                b.clone(),
                "b".into(),
                "Protected B".into(),
                Some(protected_direct(202, 20.0)),
            )
            .unwrap();
        input.tick();
        assert!(input.asks(id_b));
        assert!(!input.asks(id_a));

        // Approving the card must approve B ONLY — never the hidden lapsed A.
        assert!(input.approve(input.queue.approval()));
        assert!(input.queue.request(id_b).unwrap().approved);
        assert!(!input.queue.request(id_a).unwrap().approved);
        assert_eq!(
            input.status(&a, Some(id_a), false)["requests"][0]["state"],
            "approval_lapsed"
        );
    }

    #[test]
    fn long_front_operations_with_same_prefix_never_collide() {
        let mut input = InputQueue::default();
        input.register(1, &display_owner(1));
        let owner = input.owner(1, 1).unwrap();
        let prefix = "a".repeat(OPERATION_CHARS + 100);
        let op1 = format!("type {{\"text\":\"{prefix}FIRST\"}}");
        let op2 = format!("type {{\"text\":\"{prefix}SECOND\"}}");
        assert_ne!(compact_front_operation(&op1), compact_front_operation(&op2));
        assert!(compact_front_operation(&op1).chars().count() <= OPERATION_CHARS);
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let front = Front {
            method: "type".into(),
            params: serde_json::json!({}),
            pid: 100,
            app: "Notes".into(),
            look: None,
        };
        let req1 = input
            .submit_front(owner.clone(), op1.clone(), "Typing".into(), front)
            .unwrap();
        assert_eq!(input.retry_front(&owner, &op1), Some(req1));
        assert_eq!(input.retry_front(&owner, &op2), None);
    }
}
