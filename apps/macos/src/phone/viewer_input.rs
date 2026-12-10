//! Per-phone Viewer input and scroll workers, reaped cleanly on disconnect.
//!
//! Owns:
//! - Per-phone FIFO pointer/type/action worker threads (reaped on `stop_for_phone`)
//! - Per-phone coalescing scroll worker threads (reaped on `stop_for_phone`)
//! - Window-backed direct press/scroll target tracking for iPhone Mirroring and
//!   iOS Simulator
//! - Swipe-wheel scaling, debouncing, and momentum filtering for `WheelMode::Swipe`
//!   routes (WDA and non-scrcpy Android), keeping `ui/viewer.rs` free of backend
//!   wheel scaling math.

use super::{
    ActionKind, ActionOutput, ActionRequest, DirectInput, hub, ios_mirroring, ios_sim, window_input,
};
use agent_screen_model::phone::{PhoneId, PhoneInfo, PhoneRoute, ScrollDirection};
use agent_screen_model::phone_caps::WheelMode;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

type CachedWindow = (
    crate::model::WindowTarget,
    crate::model::Rect,
    crate::model::Rect,
    Instant,
);

type DirectTarget = (
    crate::model::WindowTarget,
    crate::model::Rect,
    crate::model::Rect,
);

#[derive(Clone, Copy)]
struct DirectScreenTarget {
    target: DirectTarget,
    screen: (u32, u32),
}

type PressMap<T> = HashMap<PhoneId, (T, (f64, f64))>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScrollGesture<T> {
    Active(T),
    Rejected,
}

fn pressed_targets() -> &'static Mutex<PressMap<DirectScreenTarget>> {
    static PRESSED: OnceLock<Mutex<PressMap<DirectScreenTarget>>> = OnceLock::new();
    PRESSED.get_or_init(|| Mutex::new(HashMap::new()))
}

type TypeDone = Box<dyn FnOnce(Result<ActionOutput, String>) + Send>;
type ScrollDone = Box<dyn FnOnce(Result<(), String>) + Send>;

enum ViewerQueueItem {
    Drag {
        info: PhoneInfo,
        x: f64,
        y: f64,
        on_done: Option<ScrollDone>,
    },
    Type {
        info: PhoneInfo,
        text: String,
        screenshot: bool,
        on_done: Option<TypeDone>,
    },
    Job(Box<dyn FnOnce() + Send>),
}

#[derive(Default)]
struct ViewerInputQueue {
    items: VecDeque<ViewerQueueItem>,
    shutdown: bool,
}

impl ViewerInputQueue {
    fn push_drag(&mut self, info: PhoneInfo, x: f64, y: f64, on_done: Option<ScrollDone>) {
        if let Some(ViewerQueueItem::Drag {
            info: prev_info,
            x: prev_x,
            y: prev_y,
            on_done: prev_done,
        }) = self.items.back_mut()
            && prev_info.id == info.id
        {
            *prev_info = info;
            *prev_x = x;
            *prev_y = y;
            if let Some(old_cb) = prev_done.take() {
                old_cb(Ok(()));
            }
            *prev_done = on_done;
            return;
        }
        self.items.push_back(ViewerQueueItem::Drag {
            info,
            x,
            y,
            on_done,
        });
    }

    fn push_type(
        &mut self,
        info: PhoneInfo,
        text: String,
        screenshot: bool,
        on_done: Option<TypeDone>,
    ) {
        if !screenshot
            && let Some(ViewerQueueItem::Type {
                info: prev_info,
                text: prev_text,
                screenshot: prev_shot,
                on_done: prev_done,
            }) = self.items.back_mut()
            && !*prev_shot
            && prev_info.id == info.id
        {
            *prev_info = info;
            prev_text.push_str(&text);
            if let Some(old_cb) = prev_done.take() {
                old_cb(Ok(ActionOutput {
                    note: None,
                    apps: None,
                    shot: None,
                }));
            }
            *prev_done = on_done;
            return;
        }
        self.items.push_back(ViewerQueueItem::Type {
            info,
            text,
            screenshot,
            on_done,
        });
    }

    fn push_job(&mut self, job: Box<dyn FnOnce() + Send>) {
        self.items.push_back(ViewerQueueItem::Job(job));
    }

    fn pop_front(&mut self) -> Option<ViewerQueueItem> {
        self.items.pop_front()
    }
}

struct ViewerInputWorker {
    queue: Mutex<ViewerInputQueue>,
    ready: Condvar,
}

type ViewerQueueMap = HashMap<PhoneId, Arc<ViewerInputWorker>>;

fn viewer_queues() -> &'static Mutex<ViewerQueueMap> {
    static QUEUES: OnceLock<Mutex<ViewerQueueMap>> = OnceLock::new();
    QUEUES.get_or_init(|| Mutex::new(HashMap::new()))
}

struct PendingScroll {
    info: PhoneInfo,
    x: f64,
    y: f64,
    dx: f64,
    dy: f64,
    phase: window_input::ScrollPhase,
    on_done: Option<ScrollDone>,
}

/// Pixel-to-swipe-unit divisor for `WheelMode::Swipe` routes (WDA and
/// non-scrcpy Android), matching the previous Viewer trackpad feel without
/// leaking WDA constants into `ui/viewer.rs`.
const SWIPE_WHEEL_PX_SCALE: f64 = 18.0;
/// Sub-threshold scaled delta dropped during `ScrollPhase::Changed` on
/// `WheelMode::Swipe` routes.
const SWIPE_WHEEL_MIN_DELTA: f64 = 0.15;
/// Debounce window at the start of a `WheelMode::Swipe` scroll burst so a tiny
/// initial trackpad tick coalesces with follow-up ticks before locking WDA/ADB.
const SWIPE_SCROLL_DEBOUNCE: Duration = Duration::from_millis(40);
/// Cap accumulated swipe-wheel delta per flick burst so trackpad inertia cannot
/// saturate and queue multi-second overshoots.
const SWIPE_SCROLL_MAX_DELTA: f64 = 6.0;
/// Ignore post-`Ended` macOS momentum ticks for this window until a fresh
/// `ScrollPhase::Began` starts a new trackpad gesture.
const SWIPE_MOMENTUM_COOLDOWN: Duration = Duration::from_millis(550);

struct ScrollQueueState<T = DirectScreenTarget> {
    items: VecDeque<PendingScroll>,
    generation: u64,
    active: Option<ScrollGesture<T>>,
    swipe_debounce_until: Option<Instant>,
    swipe_ended_at: Option<Instant>,
    swipe_mode: bool,
    shutdown: bool,
}

impl<T> Default for ScrollQueueState<T> {
    fn default() -> Self {
        Self {
            items: VecDeque::new(),
            generation: 0,
            active: None,
            swipe_debounce_until: None,
            swipe_ended_at: None,
            swipe_mode: false,
            shutdown: false,
        }
    }
}

fn clamp_swipe_delta(delta: f64) -> f64 {
    delta.clamp(-SWIPE_SCROLL_MAX_DELTA, SWIPE_SCROLL_MAX_DELTA)
}

fn scroll_direction_reversed(prev: f64, next: f64) -> bool {
    prev.abs() >= 0.35 && next.abs() >= 0.35 && prev.signum() != next.signum()
}

impl<T> ScrollQueueState<T> {
    fn make_room(&mut self) {
        use window_input::ScrollPhase;
        if self.items.len() < 4 {
            return;
        }
        // Drop an entire unstarted gesture (`Began` + its `Changed`/`Ended`)
        // atomically rather than evicting `Began` alone and leaving orphaned
        // `Changed`/`Ended` packets behind.
        if let Some(began_idx) = self
            .items
            .iter()
            .position(|i| i.phase == ScrollPhase::Began)
        {
            self.items.truncate(began_idx);
            return;
        }
        if self
            .items
            .front()
            .is_some_and(|i| i.phase == ScrollPhase::Ended)
        {
            self.items.remove(1);
        } else {
            self.items.pop_front();
        }
    }

    fn push_swipe(&mut self, mut item: PendingScroll, now: Instant) {
        use window_input::ScrollPhase;
        self.swipe_mode = true;
        item.dx /= SWIPE_WHEEL_PX_SCALE;
        item.dy /= SWIPE_WHEEL_PX_SCALE;
        if item.phase == ScrollPhase::Changed
            && item.dx.abs() < SWIPE_WHEEL_MIN_DELTA
            && item.dy.abs() < SWIPE_WHEEL_MIN_DELTA
        {
            if let Some(cb) = item.on_done {
                cb(Ok(()));
            }
            return;
        }
        match item.phase {
            ScrollPhase::Began => {
                self.swipe_ended_at = None;
                self.items.clear();
                self.swipe_debounce_until = None;
                if item.dx != 0.0 || item.dy != 0.0 {
                    item.dx = clamp_swipe_delta(item.dx);
                    item.dy = clamp_swipe_delta(item.dy);
                    self.items.push_back(item);
                    self.swipe_debounce_until = Some(now + SWIPE_SCROLL_DEBOUNCE);
                } else if let Some(cb) = item.on_done {
                    cb(Ok(()));
                }
            }
            ScrollPhase::Changed | ScrollPhase::None => {
                if item.phase == ScrollPhase::Changed
                    && self.swipe_ended_at.is_some_and(|ended| {
                        now.saturating_duration_since(ended) < SWIPE_MOMENTUM_COOLDOWN
                    })
                {
                    if let Some(cb) = item.on_done {
                        cb(Ok(()));
                    }
                    return;
                }
                self.swipe_ended_at = None;
                if let Some(back) = self.items.back_mut()
                    && back.info.id == item.info.id
                {
                    let reversed = scroll_direction_reversed(back.dy, item.dy)
                        || scroll_direction_reversed(back.dx, item.dx);
                    back.info = item.info;
                    back.x = item.x;
                    back.y = item.y;
                    if reversed {
                        back.dx = clamp_swipe_delta(item.dx);
                        back.dy = clamp_swipe_delta(item.dy);
                    } else {
                        back.dx = clamp_swipe_delta(back.dx + item.dx);
                        back.dy = clamp_swipe_delta(back.dy + item.dy);
                    }
                    if let Some(old_cb) = back.on_done.take() {
                        old_cb(Ok(()));
                    }
                    back.on_done = item.on_done;
                    return;
                }
                self.items.clear();
                item.dx = clamp_swipe_delta(item.dx);
                item.dy = clamp_swipe_delta(item.dy);
                self.items.push_back(item);
                self.swipe_debounce_until = Some(now + SWIPE_SCROLL_DEBOUNCE);
            }
            ScrollPhase::Ended => {
                self.swipe_ended_at = Some(now);
                // Flush any accumulated debounce burst immediately when fingers lift.
                self.swipe_debounce_until = None;
                if let Some(back) = self.items.back_mut()
                    && back.info.id == item.info.id
                {
                    if item.dx != 0.0 || item.dy != 0.0 {
                        let reversed = scroll_direction_reversed(back.dy, item.dy)
                            || scroll_direction_reversed(back.dx, item.dx);
                        if reversed {
                            back.dx = clamp_swipe_delta(item.dx);
                            back.dy = clamp_swipe_delta(item.dy);
                        } else {
                            back.dx = clamp_swipe_delta(back.dx + item.dx);
                            back.dy = clamp_swipe_delta(back.dy + item.dy);
                        }
                        back.x = item.x;
                        back.y = item.y;
                    }
                    if let Some(old_cb) = back.on_done.take() {
                        old_cb(Ok(()));
                    }
                    back.on_done = item.on_done;
                } else if item.dx.abs() >= 0.35 || item.dy.abs() >= 0.35 {
                    item.dx = clamp_swipe_delta(item.dx);
                    item.dy = clamp_swipe_delta(item.dy);
                    self.items.push_back(item);
                } else if let Some(cb) = item.on_done {
                    cb(Ok(()));
                }
            }
        }
    }

    fn push_at(&mut self, item: PendingScroll, wheel: WheelMode, now: Instant) {
        if wheel == WheelMode::Swipe {
            self.push_swipe(item, now);
            return;
        }
        self.swipe_mode = false;
        use window_input::ScrollPhase;
        match item.phase {
            ScrollPhase::Began => {
                // Keep a queued `Ended` that closes an already-started gesture
                // (any `Ended` before the first unstarted `Began`), while
                // dropping superseded unstarted gestures/deltas.
                let pending_end = self
                    .items
                    .iter()
                    .take_while(|i| i.phase != ScrollPhase::Began)
                    .position(|i| i.phase == ScrollPhase::Ended)
                    .and_then(|idx| self.items.remove(idx));
                self.items.clear();
                if let Some(end) = pending_end {
                    self.items.push_back(end);
                }
                self.items.push_back(item);
            }
            ScrollPhase::Changed | ScrollPhase::None => {
                if let Some(back) = self.items.back_mut()
                    && back.phase == item.phase
                    && back.info.id == item.info.id
                {
                    back.info = item.info;
                    back.x = item.x;
                    back.y = item.y;
                    back.dx += item.dx;
                    back.dy += item.dy;
                    back.on_done = item.on_done;
                    return;
                }
                self.make_room();
                self.items.push_back(item);
            }
            ScrollPhase::Ended => {
                if let Some(back) = self.items.back_mut()
                    && back.phase == ScrollPhase::Ended
                {
                    *back = item;
                    return;
                }
                self.make_room();
                self.items.push_back(item);
            }
        }
    }

    fn push(&mut self, item: PendingScroll, wheel: WheelMode) {
        self.push_at(item, wheel, Instant::now());
    }

    fn clear_and_bump(&mut self) -> u64 {
        self.items.clear();
        self.active = None;
        self.swipe_debounce_until = None;
        self.swipe_ended_at = None;
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }
}

struct ScrollWorker {
    state: Mutex<ScrollQueueState<DirectScreenTarget>>,
    ready: Condvar,
}

type ScrollWorkerMap = HashMap<PhoneId, Arc<ScrollWorker>>;

fn viewer_scroll_workers() -> &'static Mutex<ScrollWorkerMap> {
    static WORKERS: OnceLock<Mutex<ScrollWorkerMap>> = OnceLock::new();
    WORKERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn direct_window(info: &PhoneInfo) -> Result<DirectTarget, String> {
    if info.route == PhoneRoute::IosSimulator {
        // Resolve Simulator.app windows and booted peers live (never reuse a
        // stale cache) so opening or booting a second same-name simulator
        // refuses new ambiguous Viewer input immediately.
        return ios_sim::window_and_content_checked(
            &info.serial,
            &info.name,
            info.os_version.as_deref(),
        )
        .map_err(|err| match err {
            ios_sim::SimulatorWindowError::NotFound => {
                "phone window not available for direct input".into()
            }
            ios_sim::SimulatorWindowError::Ambiguous(count) => format!(
                "refused to route input: {count} Simulator.app windows or booted simulators match {:?}",
                info.name
            ),
            ios_sim::SimulatorWindowError::PeersUnavailable => {
                "refused to route input: could not verify booted simulators via simctl".into()
            }
        });
    }
    static CACHE: OnceLock<Mutex<HashMap<PhoneId, CachedWindow>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let now = Instant::now();
    {
        let g = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&(target, bounds, content, at)) = g.get(&info.id)
            && now.duration_since(at) < Duration::from_millis(300)
        {
            return Ok((target, bounds, content));
        }
    }
    let fresh = match info.route {
        PhoneRoute::IphoneMirroring => ios_mirroring::window_and_content(),
        _ => None,
    }
    .ok_or_else(|| "phone window not available for direct input".to_string())?;
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(info.id.clone(), (fresh.0, fresh.1, fresh.2, now));
    Ok(fresh)
}

/// Dispatch a Simulator/Mirroring scroll event under one shared
/// `ScrollQueueState` mutex protecting `generation` and `active` gesture state:
/// - `resolve_live` (which runs `simctl`) ALWAYS runs with the lock released.
/// - Every `generation == popped_gen` check, `active` update, and in-process
///   `send` runs atomically under the lock so `released()` can never clear a
///   gesture and then have a stale `Began`, `Changed`, or `Ended` restore or
///   post into the disconnected phone.
/// - Trackpad gestures (`Began` -> `Changed*` -> `Ended`) resolve once at
///   `Began`, while discrete wheel ticks (`Changed` with no active gesture, or
///   `None`) resolve live and fail closed.
fn dispatch_scroll_with_tracking<T: Copy>(
    state: &Mutex<ScrollQueueState<T>>,
    popped_gen: u64,
    input: DirectInput,
    resolve_live: impl FnOnce() -> Result<T, String>,
    send: impl FnOnce(T, DirectInput) -> Result<(), String>,
) -> Result<(), String> {
    use window_input::ScrollPhase;
    let DirectInput::Scroll { phase, .. } = input else {
        return Err("expected scroll input".into());
    };
    match phase {
        ScrollPhase::Began => {
            {
                let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
                if g.generation != popped_gen {
                    return Ok(());
                }
                g.active = None;
            }
            let resolved = resolve_live();
            let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
            if g.generation != popped_gen {
                return Ok(());
            }
            match resolved {
                Ok(target) => {
                    g.active = Some(ScrollGesture::Active(target));
                    send(target, input)
                }
                Err(err) => {
                    g.active = Some(ScrollGesture::Rejected);
                    Err(err)
                }
            }
        }
        ScrollPhase::Changed => {
            {
                let g = state.lock().unwrap_or_else(|e| e.into_inner());
                if g.generation != popped_gen {
                    return Ok(());
                }
                match g.active {
                    Some(ScrollGesture::Active(target)) => return send(target, input),
                    Some(ScrollGesture::Rejected) => return Ok(()),
                    None => {}
                }
            }
            let resolved = resolve_live();
            let g = state.lock().unwrap_or_else(|e| e.into_inner());
            if g.generation != popped_gen {
                return Ok(());
            }
            let target = resolved?;
            send(target, input)
        }
        ScrollPhase::Ended => {
            let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
            if g.generation != popped_gen {
                return Ok(());
            }
            match g.active.take() {
                Some(ScrollGesture::Active(target)) => send(target, input),
                Some(ScrollGesture::Rejected) | None => Ok(()),
            }
        }
        ScrollPhase::None => {
            {
                let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
                if g.generation != popped_gen {
                    return Ok(());
                }
                g.active = None;
            }
            let resolved = resolve_live();
            let g = state.lock().unwrap_or_else(|e| e.into_inner());
            if g.generation != popped_gen {
                return Ok(());
            }
            let target = resolved?;
            send(target, input)
        }
    }
}

/// Dispatch `input` using `resolve_live` for new presses while keeping any
/// in-progress drag and release bound to the exact target that received
/// `PointerDown`, so mid-gesture ambiguity never leaves a mouse button pressed.
///
/// The map lock is held ONLY for the short lookup/update, NEVER across
/// `resolve_live` or `send`, so a slow `simctl` call on one phone never blocks
/// the UI or other phones.
fn dispatch_with_press_tracking<T: Copy>(
    pressed: &Mutex<PressMap<T>>,
    phone_id: &str,
    input: DirectInput,
    resolve_live: impl FnOnce() -> Result<T, String>,
    send: impl FnOnce(T, DirectInput) -> Result<(), String>,
) -> Result<(), String> {
    match input {
        DirectInput::PointerDown { x, y, .. } => {
            let target = resolve_live()?;
            send(target, input)?;
            pressed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(phone_id.to_string(), (target, (x, y)));
            Ok(())
        }
        DirectInput::PointerDrag { x, y } => {
            let active = {
                let mut g = pressed.lock().unwrap_or_else(|e| e.into_inner());
                g.get_mut(phone_id).map(|entry| {
                    entry.1 = (x, y);
                    entry.0
                })
            };
            let Some(target) = active else {
                return Ok(());
            };
            send(target, input)
        }
        DirectInput::PointerUp { .. } => {
            let active = pressed
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(phone_id)
                .map(|(target, _)| target);
            let Some(target) = active else {
                return Ok(());
            };
            send(target, input)
        }
        DirectInput::Scroll { .. } => {
            let target = resolve_live()?;
            send(target, input)
        }
    }
}

fn send_direct_to_target(
    (target, bounds, content): DirectTarget,
    screen: (u32, u32),
    input: DirectInput,
) -> Result<(), String> {
    match input {
        DirectInput::PointerDown { x, y, click_count } => {
            let pt = window_input::phone_to_window_point((x, y), screen, content);
            window_input::pointer_down(target, bounds, pt, click_count)
        }
        DirectInput::PointerDrag { x, y } => {
            let pt = window_input::phone_to_window_point((x, y), screen, content);
            window_input::pointer_drag(target, bounds, pt)
        }
        DirectInput::PointerUp { x, y, click_count } => {
            let pt = window_input::phone_to_window_point((x, y), screen, content);
            window_input::pointer_up(target, bounds, pt, click_count)
        }
        DirectInput::Scroll {
            x,
            y,
            dx,
            dy,
            phase,
        } => {
            let pt = window_input::phone_to_window_point((x, y), screen, content);
            window_input::scroll_wheel(target, bounds, pt, dx, dy, phase)
        }
    }
}

/// Dispatch real-time pointer/scroll input to a macOS window-backed phone
/// (`iPhone Mirroring` or `iOS Simulator`), preserving held-press target tracking.
pub(crate) fn dispatch_window_direct(info: &PhoneInfo, input: DirectInput) -> Result<(), String> {
    let screen = info.screen_size;
    dispatch_with_press_tracking(
        pressed_targets(),
        &info.id,
        input,
        || direct_window(info).map(|target| DirectScreenTarget { target, screen }),
        |entry, input| send_direct_to_target(entry.target, entry.screen, input),
    )
}

/// Best-effort release of an already-dispatched Viewer press when `phone_id`
/// dropped out of `core.phones` before the user lifted the mouse button.
/// Runs on the phone's FIFO input thread.
pub fn release_direct_press(phone_id: &str, x: f64, y: f64, click_count: i64) {
    let active = pressed_targets()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(phone_id);
    if let Some((entry, _)) = active
        && let Err(err) = send_direct_to_target(
            entry.target,
            entry.screen,
            DirectInput::PointerUp { x, y, click_count },
        )
    {
        log::warn!("phone: failed to release held direct press for {phone_id}: {err}");
    }
}

/// Map coalesced swipe-wheel deltas (already scaled from Viewer pixels) into a
/// scroll direction and capped magnitude (`1..=6`), dropping tiny noise ticks.
fn coalesced_swipe_scroll(dx: f64, dy: f64) -> Option<(ScrollDirection, u32)> {
    if dx.abs() < 0.35 && dy.abs() < 0.35 {
        return None;
    }
    let (dir, mag) = if dy.abs() >= dx.abs() {
        (
            if dy < 0.0 {
                ScrollDirection::Down
            } else {
                ScrollDirection::Up
            },
            dy.abs(),
        )
    } else {
        (
            if dx < 0.0 {
                ScrollDirection::Right
            } else {
                ScrollDirection::Left
            },
            dx.abs(),
        )
    };
    Some((dir, (mag.round() as u32).clamp(1, 6)))
}

fn cancel_pending_swipe_scroll(phone_id: &str) {
    if let Some(worker) = viewer_scroll_workers()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(phone_id)
        .cloned()
    {
        let mut guard = worker.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.swipe_mode {
            guard.clear_and_bump();
            drop(guard);
            worker.ready.notify_one();
        }
    }
}

fn dispatch_scroll_for_worker(
    info: &PhoneInfo,
    input: DirectInput,
    worker: &ScrollWorker,
    popped_gen: u64,
) -> Result<(), String> {
    let caps = hub::caps(info);
    if caps.wheel == WheelMode::Swipe {
        if worker
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .generation
            != popped_gen
        {
            return Ok(());
        }
        let DirectInput::Scroll { x, y, dx, dy, .. } = input else {
            return Err("expected scroll input".into());
        };
        let Some((dir, amount)) = coalesced_swipe_scroll(dx, dy) else {
            return Ok(());
        };
        let req = ActionRequest {
            kind: ActionKind::Scroll,
            coordinate: Some((x, y)),
            start_coordinate: None,
            duration_ms: None,
            scroll_direction: Some(dir),
            scroll_amount: Some(amount),
            text: None,
            key: None,
            app: None,
            url: None,
            screenshot: false,
        };
        return hub::perform(info, &req).map(|_| ()).map_err(Into::into);
    }

    if matches!(
        info.route,
        PhoneRoute::IphoneMirroring | PhoneRoute::IosSimulator
    ) {
        let screen = info.screen_size;
        return dispatch_scroll_with_tracking(
            &worker.state,
            popped_gen,
            input,
            || direct_window(info).map(|target| DirectScreenTarget { target, screen }),
            |entry, input| send_direct_to_target(entry.target, entry.screen, input),
        );
    }

    if worker
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .generation
        != popped_gen
    {
        return Ok(());
    }
    hub::live_input(info, input).map_err(Into::into)
}

/// Queue a Viewer scroll event on a dedicated per-phone coalescing scroll
/// worker separate from the pointer FIFO (`viewer_queues`), so slow `simctl`
/// lookups or rapid trackpad scroll streams never backlog pointer-up or
/// disconnect cleanup.
pub fn enqueue_viewer_scroll(
    info: PhoneInfo,
    input: DirectInput,
    on_done: impl FnOnce(Result<(), String>) + Send + 'static,
) {
    let DirectInput::Scroll {
        x,
        y,
        dx,
        dy,
        phase,
    } = input
    else {
        log::warn!(
            "phone: enqueue_viewer_scroll called with non-scroll input for {}",
            info.id
        );
        on_done(Err("expected scroll input".into()));
        return;
    };
    let wheel = hub::caps(&info).wheel;
    let phone_id = info.id.clone();
    let worker = {
        let mut map = viewer_scroll_workers()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&phone_id) {
            existing.clone()
        } else {
            let worker = Arc::new(ScrollWorker {
                state: Mutex::new(ScrollQueueState::default()),
                ready: Condvar::new(),
            });
            let worker_bg = worker.clone();
            let name = format!("phone-scroll-{phone_id}");
            if let Err(err) = std::thread::Builder::new().name(name).spawn(move || {
                loop {
                    let (item, popped_gen) = {
                        let mut guard = worker_bg.state.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if guard.items.is_empty() {
                                if guard.shutdown {
                                    return;
                                }
                                guard = worker_bg
                                    .ready
                                    .wait(guard)
                                    .unwrap_or_else(|e| e.into_inner());
                                continue;
                            }
                            if let Some(until) = guard.swipe_debounce_until {
                                let now = Instant::now();
                                if now < until {
                                    let (next_guard, _) = worker_bg
                                        .ready
                                        .wait_timeout(guard, until - now)
                                        .unwrap_or_else(|e| e.into_inner());
                                    guard = next_guard;
                                    continue;
                                }
                                guard.swipe_debounce_until = None;
                            }
                            let item = guard.items.pop_front().unwrap();
                            let gen_id = guard.generation;
                            break (item, gen_id);
                        }
                    };
                    let input = DirectInput::Scroll {
                        x: item.x,
                        y: item.y,
                        dx: item.dx,
                        dy: item.dy,
                        phase: item.phase,
                    };
                    let worker_ref = &worker_bg;
                    let mut result = Ok(());
                    window_input::as_user(|| {
                        result =
                            dispatch_scroll_for_worker(&item.info, input, worker_ref, popped_gen);
                    });
                    if let Some(cb) = item.on_done {
                        cb(result);
                    }
                }
            }) {
                log::warn!("phone: failed to spawn scroll worker for {phone_id}: {err}");
                on_done(Err(format!("failed to start scroll worker: {err}")));
                return;
            }
            map.insert(phone_id, worker.clone());
            worker
        }
    };
    {
        let mut guard = worker.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(
            PendingScroll {
                info,
                x,
                y,
                dx,
                dy,
                phase,
                on_done: Some(Box::new(on_done)),
            },
            wheel,
        );
    }
    worker.ready.notify_one();
}

fn viewer_input_worker(phone_id: &str) -> Result<Arc<ViewerInputWorker>, String> {
    let mut map = viewer_queues().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = map.get(phone_id) {
        return Ok(existing.clone());
    }
    let worker = Arc::new(ViewerInputWorker {
        queue: Mutex::new(ViewerInputQueue::default()),
        ready: Condvar::new(),
    });
    let worker_bg = worker.clone();
    let name = format!("phone-input-{phone_id}");
    std::thread::Builder::new()
        .name(name)
        .spawn(move || {
            loop {
                let item = {
                    let mut guard = worker_bg.queue.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if let Some(item) = guard.pop_front() {
                            break item;
                        }
                        if guard.shutdown {
                            return;
                        }
                        guard = worker_bg
                            .ready
                            .wait(guard)
                            .unwrap_or_else(|e| e.into_inner());
                    }
                };
                match item {
                    ViewerQueueItem::Drag {
                        info,
                        x,
                        y,
                        on_done,
                    } => {
                        let mut res = Ok(());
                        window_input::as_user(|| {
                            res = hub::live_input(&info, DirectInput::PointerDrag { x, y })
                                .map_err(Into::into);
                        });
                        if let Some(cb) = on_done {
                            cb(res);
                        }
                    }
                    ViewerQueueItem::Type {
                        info,
                        text,
                        screenshot,
                        on_done,
                    } => {
                        let req = ActionRequest {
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
                            screenshot,
                        };
                        let mut res = Err(String::new());
                        window_input::as_user(|| {
                            res = hub::perform(&info, &req).map_err(Into::into);
                        });
                        if let Some(cb) = on_done {
                            cb(res);
                        }
                    }
                    ViewerQueueItem::Job(task) => {
                        window_input::as_user(task);
                    }
                }
            }
        })
        .map_err(|err| {
            log::warn!("phone: failed to spawn input worker for {phone_id}: {err}");
            format!("failed to start phone input worker: {err}")
        })?;
    map.insert(phone_id.to_string(), worker.clone());
    Ok(worker)
}

/// Queue a Viewer input job onto a dedicated FIFO worker thread per phone so
/// mouse down/drag/up, scroll events, and keystrokes always execute in strict
/// order without spawning competing threads. The input is the user's own
/// (`window_input::as_user`).
pub fn enqueue_viewer_job(phone_id: &str, job: impl FnOnce() + Send + 'static) {
    cancel_pending_swipe_scroll(phone_id);
    let worker = match viewer_input_worker(phone_id) {
        Ok(w) => w,
        Err(err) => {
            log::warn!("phone: dropping viewer input job for {phone_id}: {err}");
            return;
        }
    };
    {
        let mut guard = worker.queue.lock().unwrap_or_else(|e| e.into_inner());
        guard.push_job(Box::new(job));
    }
    worker.ready.notify_one();
}

/// Queue a Viewer `PointerDrag` onto the per-phone FIFO worker, coalescing
/// consecutive queued drags to the latest coordinate while preserving strict
/// ordering with `PointerDown` and `PointerUp`.
pub fn enqueue_viewer_drag(
    info: PhoneInfo,
    x: f64,
    y: f64,
    on_done: impl FnOnce(Result<(), String>) + Send + 'static,
) {
    cancel_pending_swipe_scroll(&info.id);
    let worker = match viewer_input_worker(&info.id) {
        Ok(w) => w,
        Err(err) => {
            on_done(Err(err));
            return;
        }
    };
    {
        let mut guard = worker.queue.lock().unwrap_or_else(|e| e.into_inner());
        guard.push_drag(info, x, y, Some(Box::new(on_done)));
    }
    worker.ready.notify_one();
}

/// Queue a Viewer `ActionKind::Type` onto the per-phone FIFO worker, batching
/// consecutive non-screenshot typing events into a single `Type` call.
pub fn enqueue_viewer_type(
    info: PhoneInfo,
    text: String,
    screenshot: bool,
    on_done: impl FnOnce(Result<ActionOutput, String>) + Send + 'static,
) {
    cancel_pending_swipe_scroll(&info.id);
    let worker = match viewer_input_worker(&info.id) {
        Ok(w) => w,
        Err(err) => {
            on_done(Err(err));
            return;
        }
    };
    {
        let mut guard = worker.queue.lock().unwrap_or_else(|e| e.into_inner());
        guard.push_type(info, text, screenshot, Some(Box::new(on_done)));
    }
    worker.ready.notify_one();
}

/// Pop any active tracked press for `phone_id` and release it at its last
/// tracked point via `send`.
fn release_tracked_press<T: Copy>(
    pressed: &Mutex<PressMap<T>>,
    phone_id: &str,
    send: impl FnOnce(T, DirectInput) -> Result<(), String>,
) {
    let active = pressed
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(phone_id);
    if let Some((entry, (x, y))) = active
        && let Err(err) = send(
            entry,
            DirectInput::PointerUp {
                x,
                y,
                click_count: 1,
            },
        )
    {
        log::warn!("phone: failed to release tracked press for {phone_id}: {err}");
    }
}

/// Clear active Viewer scroll gestures and lift any held press for `phone_id`
/// while the phone remains connected.
pub(crate) fn release_for_phone(phone_id: &str) {
    if let Some(worker) = viewer_scroll_workers()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(phone_id)
        .cloned()
    {
        worker
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear_and_bump();
        worker.ready.notify_one();
    }
    let existing_worker = viewer_queues()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(phone_id)
        .cloned();
    if let Some(worker) = existing_worker {
        let pid = phone_id.to_string();
        {
            let mut guard = worker.queue.lock().unwrap_or_else(|e| e.into_inner());
            guard.push_job(Box::new(move || {
                release_tracked_press(pressed_targets(), &pid, |entry, input| {
                    send_direct_to_target(entry.target, entry.screen, input)
                });
            }));
        }
        worker.ready.notify_one();
    }
}

/// Tear down and reap both Viewer worker threads (pointer FIFO and scroll) for
/// a disconnected or removed phone so worker threads never leak across
/// plug/unplug cycles.
pub(crate) fn stop_for_phone(phone_id: &str) {
    if let Some(worker) = viewer_scroll_workers()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(phone_id)
    {
        {
            let mut guard = worker.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.clear_and_bump();
            guard.shutdown = true;
        }
        worker.ready.notify_all();
    }
    if let Some(worker) = viewer_queues()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(phone_id)
    {
        let pid = phone_id.to_string();
        {
            let mut guard = worker.queue.lock().unwrap_or_else(|e| e.into_inner());
            guard.push_job(Box::new(move || {
                release_tracked_press(pressed_targets(), &pid, |entry, input| {
                    send_direct_to_target(entry.target, entry.screen, input)
                });
            }));
            guard.shutdown = true;
        }
        worker.ready.notify_all();
    }
}

/// Stop every active Viewer worker thread on app shutdown.
pub(crate) fn shutdown_all() {
    let scroll_ids: Vec<PhoneId> = viewer_scroll_workers()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .cloned()
        .collect();
    let input_ids: Vec<PhoneId> = viewer_queues()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .keys()
        .cloned()
        .collect();
    for id in scroll_ids {
        stop_for_phone(&id);
    }
    for id in input_ids {
        stop_for_phone(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::phone::PhonePlatform;

    #[test]
    fn direct_press_releases_original_target_even_if_lookup_becomes_ambiguous() {
        let pressed = Mutex::new(HashMap::new());
        let mut sent: Vec<(u32, &'static str)> = Vec::new();
        let tag = |i: &DirectInput| match i {
            DirectInput::PointerDown { .. } => "down",
            DirectInput::PointerDrag { .. } => "drag",
            DirectInput::PointerUp { .. } => "up",
            DirectInput::Scroll { .. } => "scroll",
        };

        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerDown {
                x: 10.0,
                y: 20.0,
                click_count: 1,
            },
            || {
                assert!(pressed.try_lock().is_ok());
                Ok(77u32)
            },
            |t, i| {
                assert!(pressed.try_lock().is_ok());
                sent.push((t, tag(&i)));
                Ok(())
            },
        )
        .unwrap();

        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerDrag { x: 15.0, y: 25.0 },
            || Err("ambiguous".into()),
            |t, i| {
                assert!(pressed.try_lock().is_ok());
                sent.push((t, tag(&i)));
                Ok(())
            },
        )
        .unwrap();
        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerUp {
                x: 15.0,
                y: 25.0,
                click_count: 1,
            },
            || Err("ambiguous".into()),
            |t, i| {
                assert!(pressed.try_lock().is_ok());
                sent.push((t, tag(&i)));
                Ok(())
            },
        )
        .unwrap();

        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerDrag { x: 18.0, y: 28.0 },
            || Ok(99u32),
            |t, i| {
                sent.push((t, tag(&i)));
                Ok(())
            },
        )
        .unwrap();
        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerUp {
                x: 15.0,
                y: 25.0,
                click_count: 1,
            },
            || Ok(99u32),
            |t, i| {
                sent.push((t, tag(&i)));
                Ok(())
            },
        )
        .unwrap();
        let err = dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerDown {
                x: 10.0,
                y: 20.0,
                click_count: 1,
            },
            || Err("ambiguous".into()),
            |t, i| {
                sent.push((t, tag(&i)));
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err, "ambiguous");
        assert_eq!(sent, vec![(77, "down"), (77, "drag"), (77, "up")]);
        assert!(pressed.lock().unwrap().is_empty());
    }

    #[test]
    fn disconnect_cleanup_releases_held_press_and_blocks_late_events_on_replacement() {
        let pressed = Mutex::new(HashMap::new());
        let mut sent: Vec<(u32, &'static str, f64, f64)> = Vec::new();
        let record = |sent: &mut Vec<(u32, &'static str, f64, f64)>, t: u32, i: DirectInput| {
            match i {
                DirectInput::PointerDown { x, y, .. } => sent.push((t, "down", x, y)),
                DirectInput::PointerDrag { x, y } => sent.push((t, "drag", x, y)),
                DirectInput::PointerUp { x, y, .. } => sent.push((t, "up", x, y)),
                DirectInput::Scroll { x, y, .. } => sent.push((t, "scroll", x, y)),
            }
            Ok(())
        };

        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerDown {
                x: 10.0,
                y: 20.0,
                click_count: 1,
            },
            || Ok(77u32),
            |t, i| record(&mut sent, t, i),
        )
        .unwrap();
        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerDrag { x: 40.0, y: 55.0 },
            || Err("should not resolve".into()),
            |t, i| record(&mut sent, t, i),
        )
        .unwrap();

        release_tracked_press(&pressed, "ios-sim:udid-1", |t, i| record(&mut sent, t, i));

        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerDrag { x: 42.0, y: 58.0 },
            || Ok(99u32),
            |t, i| record(&mut sent, t, i),
        )
        .unwrap();
        dispatch_with_press_tracking(
            &pressed,
            "ios-sim:udid-1",
            DirectInput::PointerUp {
                x: 42.0,
                y: 58.0,
                click_count: 1,
            },
            || Ok(99u32),
            |t, i| record(&mut sent, t, i),
        )
        .unwrap();

        assert_eq!(
            sent,
            vec![
                (77, "down", 10.0, 20.0),
                (77, "drag", 40.0, 55.0),
                (77, "up", 40.0, 55.0),
            ]
        );
        assert!(pressed.lock().unwrap().is_empty());
    }

    #[test]
    fn scroll_gesture_resolves_once_per_trackpad_gesture_and_coalesces_backlog() {
        use window_input::ScrollPhase;
        let state: Mutex<ScrollQueueState<u32>> = Mutex::new(ScrollQueueState::default());
        let mut lookups = 0usize;
        let mut sent: Vec<(u32, ScrollPhase, f64)> = Vec::new();
        let scroll = |phase: ScrollPhase, dy: f64| DirectInput::Scroll {
            x: 10.0,
            y: 20.0,
            dx: 0.0,
            dy,
            phase,
        };

        dispatch_scroll_with_tracking(
            &state,
            0,
            scroll(ScrollPhase::Began, 0.0),
            || {
                assert!(state.try_lock().is_ok(), "resolve_live must not hold lock");
                lookups += 1;
                Ok(77u32)
            },
            |t, i| {
                if let DirectInput::Scroll { phase, dy, .. } = i {
                    sent.push((t, phase, dy));
                }
                Ok(())
            },
        )
        .unwrap();
        for dy in [4.0, 6.0] {
            dispatch_scroll_with_tracking(
                &state,
                0,
                scroll(ScrollPhase::Changed, dy),
                || {
                    lookups += 1;
                    Err("must not re-lookup during active gesture".into())
                },
                |t, i| {
                    if let DirectInput::Scroll { phase, dy, .. } = i {
                        sent.push((t, phase, dy));
                    }
                    Ok(())
                },
            )
            .unwrap();
        }
        dispatch_scroll_with_tracking(
            &state,
            0,
            scroll(ScrollPhase::Ended, 0.0),
            || {
                lookups += 1;
                Err("must not re-lookup on Ended".into())
            },
            |t, i| {
                if let DirectInput::Scroll { phase, dy, .. } = i {
                    sent.push((t, phase, dy));
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(lookups, 1);
        assert_eq!(
            sent,
            vec![
                (77, ScrollPhase::Began, 0.0),
                (77, ScrollPhase::Changed, 4.0),
                (77, ScrollPhase::Changed, 6.0),
                (77, ScrollPhase::Ended, 0.0),
            ]
        );

        let err = dispatch_scroll_with_tracking(
            &state,
            0,
            scroll(ScrollPhase::Began, 0.0),
            || {
                lookups += 1;
                Err("ambiguous".into())
            },
            |_, _| panic!("must not send on rejected gesture"),
        )
        .unwrap_err();
        assert_eq!(err, "ambiguous");
        dispatch_scroll_with_tracking(
            &state,
            0,
            scroll(ScrollPhase::Changed, 10.0),
            || {
                lookups += 1;
                Ok(88u32)
            },
            |_, _| panic!("must not send during rejected gesture"),
        )
        .unwrap();
        dispatch_scroll_with_tracking(
            &state,
            0,
            scroll(ScrollPhase::Ended, 0.0),
            || {
                lookups += 1;
                Ok(88u32)
            },
            |_, _| panic!("must not send on Ended of rejected gesture"),
        )
        .unwrap();
        assert_eq!(lookups, 2);
        assert!(state.lock().unwrap().active.is_none());

        dispatch_scroll_with_tracking(
            &state,
            0,
            scroll(ScrollPhase::Changed, -12.0),
            || {
                lookups += 1;
                Ok(99u32)
            },
            |t, i| {
                if let DirectInput::Scroll { phase, dy, .. } = i {
                    sent.push((t, phase, dy));
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(lookups, 3);
        assert_eq!(sent.last(), Some(&(99, ScrollPhase::Changed, -12.0)));

        dispatch_scroll_with_tracking(
            &state,
            0,
            scroll(ScrollPhase::Began, 0.0),
            || {
                state.lock().unwrap().clear_and_bump();
                Ok(55u32)
            },
            |_, _| panic!("must not send after disconnect bumped generation"),
        )
        .unwrap();
        assert!(state.lock().unwrap().active.is_none());
        let gen1 = state.lock().unwrap().generation;
        dispatch_scroll_with_tracking(
            &state,
            gen1,
            scroll(ScrollPhase::Began, 0.0),
            || Ok(66u32),
            |_, _| Ok(()),
        )
        .unwrap();
        dispatch_scroll_with_tracking(
            &state,
            0,
            scroll(ScrollPhase::Changed, 5.0),
            || panic!("stale Changed must not resolve"),
            |_, _| panic!("stale Changed must not send"),
        )
        .unwrap();
        dispatch_scroll_with_tracking(
            &state,
            0,
            scroll(ScrollPhase::Ended, 0.0),
            || panic!("stale Ended must not resolve"),
            |_, _| panic!("stale Ended must not send"),
        )
        .unwrap();
        assert_eq!(
            state.lock().unwrap().active,
            Some(ScrollGesture::Active(66))
        );

        let info = PhoneInfo {
            id: "ios-sim:udid-1".into(),
            platform: PhonePlatform::IosSimulator,
            route: PhoneRoute::IosSimulator,
            name: "iPhone 16 (Simulator)".into(),
            serial: "udid-1".into(),
            os_version: Some("iOS 18.2".into()),
            screen_size: (1179, 2556),
            available: true,
            status_note: None,
            is_physical: false,
        };
        let mk = |phase: ScrollPhase, dx: f64, dy: f64| PendingScroll {
            info: info.clone(),
            x: 10.0,
            y: 20.0,
            dx,
            dy,
            phase,
            on_done: None,
        };
        let mut q: ScrollQueueState<u32> = ScrollQueueState::default();
        q.push(mk(ScrollPhase::Began, 0.0, 0.0), WheelMode::Live);
        q.push(mk(ScrollPhase::Changed, 1.0, -5.0), WheelMode::Live);
        q.push(mk(ScrollPhase::Changed, 2.0, -7.0), WheelMode::Live);
        q.push(mk(ScrollPhase::Changed, 3.0, -8.0), WheelMode::Live);
        q.push(mk(ScrollPhase::Ended, 0.0, 0.0), WheelMode::Live);
        assert_eq!(q.items.len(), 3);
        assert_eq!(q.items[0].phase, ScrollPhase::Began);
        assert_eq!(q.items[1].phase, ScrollPhase::Changed);
        assert_eq!((q.items[1].dx, q.items[1].dy), (6.0, -20.0));
        assert_eq!(q.items[2].phase, ScrollPhase::Ended);

        q.push(mk(ScrollPhase::Began, 0.0, 0.0), WheelMode::Live);
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.items[0].phase, ScrollPhase::Began);

        let gen_before_fail = state.lock().unwrap().generation;
        state.lock().unwrap().active = None;
        for phase in [ScrollPhase::Changed, ScrollPhase::None] {
            let g_now = state.lock().unwrap().generation;
            dispatch_scroll_with_tracking(
                &state,
                g_now,
                scroll(phase, -4.0),
                || {
                    state.lock().unwrap().clear_and_bump();
                    Err("stale lookup failure after disconnect".into())
                },
                |_, _| panic!("must not send on failed lookup"),
            )
            .unwrap();
        }
        assert!(state.lock().unwrap().generation > gen_before_fail);

        let _started = q.items.pop_front().unwrap();
        q.push(mk(ScrollPhase::Changed, 0.0, -4.0), WheelMode::Live);
        q.push(mk(ScrollPhase::Ended, 0.0, 0.0), WheelMode::Live);
        q.push(mk(ScrollPhase::Began, 0.0, 0.0), WheelMode::Live);
        assert_eq!(q.items.len(), 2);
        assert_eq!(q.items[0].phase, ScrollPhase::Ended);
        assert_eq!(q.items[1].phase, ScrollPhase::Began);

        q.push(mk(ScrollPhase::Changed, 0.0, -3.0), WheelMode::Live);
        q.push(mk(ScrollPhase::Ended, 0.0, 0.0), WheelMode::Live);
        assert_eq!(q.items.len(), 4);
        q.push(mk(ScrollPhase::Changed, 0.0, -9.0), WheelMode::Live);
        assert_eq!(q.items.len(), 2);
        assert_eq!(q.items[0].phase, ScrollPhase::Ended);
        assert_eq!(q.items[1].phase, ScrollPhase::Changed);
        assert_eq!(q.items[1].dy, -9.0);
    }

    #[test]
    fn viewer_input_queue_coalesces_drags_and_types_while_preserving_down_and_up() {
        let info = PhoneInfo {
            id: "ios-usb:udid-1".into(),
            platform: PhonePlatform::IosUsb,
            route: PhoneRoute::IosWda,
            name: "iPhone".into(),
            serial: "udid-1".into(),
            os_version: None,
            screen_size: (1179, 2556),
            available: true,
            status_note: None,
            is_physical: true,
        };
        let mut q = ViewerInputQueue::default();
        q.push_job(Box::new(|| {}));
        q.push_drag(info.clone(), 10.0, 20.0, None);
        q.push_drag(info.clone(), 15.0, 30.0, None);
        q.push_drag(info.clone(), 25.0, 45.0, None);
        q.push_job(Box::new(|| {}));
        assert_eq!(q.items.len(), 3);
        assert!(matches!(q.pop_front(), Some(ViewerQueueItem::Job(_))));
        match q.pop_front() {
            Some(ViewerQueueItem::Drag { x, y, .. }) => assert_eq!((x, y), (25.0, 45.0)),
            _ => panic!("expected coalesced Drag"),
        }
        assert!(matches!(q.pop_front(), Some(ViewerQueueItem::Job(_))));

        q.push_type(info.clone(), "h".into(), false, None);
        q.push_type(info.clone(), "i".into(), false, None);
        q.push_type(info.clone(), "!".into(), false, None);
        q.push_type(info, "?".into(), true, None);
        assert_eq!(q.items.len(), 2);
        match q.pop_front() {
            Some(ViewerQueueItem::Type {
                text, screenshot, ..
            }) => {
                assert_eq!(text, "hi!");
                assert!(!screenshot);
            }
            _ => panic!("expected batched Type"),
        }
        match q.pop_front() {
            Some(ViewerQueueItem::Type {
                text, screenshot, ..
            }) => {
                assert_eq!(text, "?");
                assert!(screenshot);
            }
            _ => panic!("expected screenshot Type"),
        }
    }

    #[test]
    fn coalesced_swipe_scroll_maps_accumulated_deltas_to_direction_and_clamped_amount() {
        assert_eq!(coalesced_swipe_scroll(0.1, -0.2), None);
        assert_eq!(
            coalesced_swipe_scroll(0.0, -2.6),
            Some((ScrollDirection::Down, 3))
        );
        assert_eq!(
            coalesced_swipe_scroll(0.0, 0.4),
            Some((ScrollDirection::Up, 1))
        );
        assert_eq!(
            coalesced_swipe_scroll(0.0, -45.0),
            Some((ScrollDirection::Down, 6))
        );
        assert_eq!(
            coalesced_swipe_scroll(-4.2, 1.0),
            Some((ScrollDirection::Right, 4))
        );
        assert_eq!(
            coalesced_swipe_scroll(3.8, -0.5),
            Some((ScrollDirection::Left, 4))
        );
    }

    #[test]
    fn swipe_scroll_queue_scales_pixels_debounces_caps_reverses_and_drops_post_ended_momentum() {
        use window_input::ScrollPhase;
        let info = PhoneInfo {
            id: "ios-usb:udid-scroll".into(),
            platform: PhonePlatform::IosUsb,
            route: PhoneRoute::IosWda,
            name: "iPhone".into(),
            serial: "udid-scroll".into(),
            os_version: None,
            screen_size: (1179, 2556),
            available: true,
            status_note: None,
            is_physical: true,
        };
        // Raw pixel inputs (scaled by SWIPE_WHEEL_PX_SCALE = 18.0 inside push_swipe).
        let mk_scaled = |phase: ScrollPhase, dx_units: f64, dy_units: f64| PendingScroll {
            info: info.clone(),
            x: 500.0,
            y: 1200.0,
            dx: dx_units * SWIPE_WHEEL_PX_SCALE,
            dy: dy_units * SWIPE_WHEEL_PX_SCALE,
            phase,
            on_done: None,
        };

        let mut q: ScrollQueueState<u32> = ScrollQueueState::default();
        let t0 = Instant::now();

        // Sub-threshold Changed pixel jitter (< 0.15 * 18 = 2.7 px) is dropped.
        q.push_at(
            mk_scaled(ScrollPhase::Changed, 0.05, -0.10),
            WheelMode::Swipe,
            t0,
        );
        assert!(q.items.is_empty());

        // 1. Began + rapid Changed ticks coalesce into ONE capped burst with 40ms debounce.
        q.push_at(
            mk_scaled(ScrollPhase::Began, 0.0, -0.5),
            WheelMode::Swipe,
            t0,
        );
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.swipe_debounce_until, Some(t0 + SWIPE_SCROLL_DEBOUNCE));
        q.push_at(
            mk_scaled(ScrollPhase::Changed, 0.0, -4.0),
            WheelMode::Swipe,
            t0 + Duration::from_millis(10),
        );
        q.push_at(
            mk_scaled(ScrollPhase::Changed, 0.0, -10.0),
            WheelMode::Swipe,
            t0 + Duration::from_millis(20),
        );
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.items[0].dy, -SWIPE_SCROLL_MAX_DELTA);
        assert_eq!(q.swipe_debounce_until, Some(t0 + SWIPE_SCROLL_DEBOUNCE));

        // 2. Reversing scroll direction replaces stale queued delta instead of dragging old momentum.
        q.push_at(
            mk_scaled(ScrollPhase::Changed, 0.0, 2.0),
            WheelMode::Swipe,
            t0 + Duration::from_millis(25),
        );
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.items[0].dy, 2.0);

        // 3. Ended flushes debounce immediately and suppresses post-Ended macOS momentum ticks.
        let t_end = t0 + Duration::from_millis(30);
        q.push_at(
            mk_scaled(ScrollPhase::Ended, 0.0, 0.0),
            WheelMode::Swipe,
            t_end,
        );
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.swipe_debounce_until, None);
        let flushed = q.items.pop_front().unwrap();
        assert_eq!(flushed.dy, 2.0);

        // Momentum ticks within cooldown are ignored.
        q.push_at(
            mk_scaled(ScrollPhase::Changed, 0.0, 3.0),
            WheelMode::Swipe,
            t_end + Duration::from_millis(100),
        );
        assert!(q.items.is_empty());

        // A fresh Began immediately cancels momentum cooldown and starts a new burst.
        let t_new = t_end + Duration::from_millis(120);
        q.push_at(
            mk_scaled(ScrollPhase::Began, 0.0, 0.0),
            WheelMode::Swipe,
            t_new,
        );
        assert!(q.items.is_empty());
        q.push_at(
            mk_scaled(ScrollPhase::Changed, 0.0, -2.5),
            WheelMode::Swipe,
            t_new + Duration::from_millis(5),
        );
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.items[0].dy, -2.5);

        // 4. Clearing drops queued scrolls and bumps generation.
        let gen_before = q.generation;
        q.clear_and_bump();
        assert!(q.items.is_empty());
        assert_eq!(q.swipe_debounce_until, None);
        assert!(q.generation > gen_before);
    }

    #[test]
    fn stop_for_phone_reaps_worker_threads_cleanly() {
        let pid = format!("test-reap-worker-{}", std::process::id());
        let (tx, rx) = std::sync::mpsc::channel();
        enqueue_viewer_job(&pid, move || {
            let _ = tx.send(());
        });
        rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let weak = {
            let map = viewer_queues().lock().unwrap();
            Arc::downgrade(map.get(&pid).expect("worker registered"))
        };
        stop_for_phone(&pid);
        assert!(!viewer_queues().lock().unwrap().contains_key(&pid));

        let deadline = Instant::now() + Duration::from_secs(2);
        while weak.strong_count() > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            weak.strong_count(),
            0,
            "worker thread must exit and drop its Arc after stop_for_phone"
        );
    }
}
