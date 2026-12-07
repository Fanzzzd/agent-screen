//! Connected phone control subsystem: discovers and drives Android (ADB),
//! iPhone USB (WebDriverAgent), macOS iPhone Mirroring, and iOS Simulators.

pub mod android;
pub mod frame;
pub mod ios_mirroring;
pub mod ios_sim;
pub mod ios_usb;
pub mod scrcpy;
pub mod stream;
pub mod window_input;

use agent_screen_model::phone::{PhoneId, PhoneInfo, PhonePlatform, ScrollDirection};
use agent_screen_model::phone_tree::{PhoneNode, PhoneTree};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Run an external CLI helper (`adb`, `xcrun`, `idevice_id`, …) with a hard
/// wall-clock timeout and concurrent stdout/stderr draining so hung mobile
/// daemons or large binary captures never deadlock Agent Screen
/// (mobile-mcp #359, #450).
pub fn run_cmd_with_timeout<S: AsRef<OsStr>>(
    program: &Path,
    args: &[S],
    timeout: Duration,
) -> Result<Output, String> {
    let label = program
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("command");
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to start {label}: {e}"))?;

    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = out_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = err_pipe {
            let _ = p.read_to_end(&mut buf);
        }
        buf
    });

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = out_reader.join();
                    let _ = err_reader.join();
                    return Err(format!("{label} timed out after {}s", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_reader.join();
                let _ = err_reader.join();
                return Err(format!("{label} wait error: {e}"));
            }
        }
    };

    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

#[derive(Clone, Debug)]
pub struct PhoneShot {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    Tap,
    DoubleTap,
    LongPress,
    Swipe,
    Scroll,
    Type,
    Key,
    LaunchApp,
    OpenUrl,
    ListApps,
}

#[derive(Clone, Debug)]
pub struct ActionRequest {
    pub kind: ActionKind,
    pub coordinate: Option<(f64, f64)>,
    pub start_coordinate: Option<(f64, f64)>,
    pub duration_ms: Option<u64>,
    pub scroll_direction: Option<ScrollDirection>,
    pub scroll_amount: Option<u32>,
    pub text: Option<String>,
    pub key: Option<String>,
    pub app: Option<String>,
    pub url: Option<String>,
    pub screenshot: bool,
}

#[derive(Clone, Debug)]
pub struct ActionOutput {
    pub note: Option<String>,
    pub apps: Option<Vec<String>>,
    pub shot: Option<PhoneShot>,
}

// MARK: Synthetic test phones (debug/e2e builds only)

#[derive(Default)]
struct TestPhones {
    devices: HashMap<PhoneId, PhoneInfo>,
    last_actions: HashMap<PhoneId, Vec<String>>,
    /// The keys each phone pressed, by name, in order.
    last_keys: HashMap<PhoneId, Vec<String>>,
    /// The Viewer's direct pointer and scroll input each phone took.
    last_direct: HashMap<PhoneId, Vec<String>>,
    /// A phone standing in for a window-backed one (iPhone Mirroring,
    /// Simulator) whose window is this: its input passes the same check.
    windows: HashMap<PhoneId, crate::model::WindowTarget>,
    /// A phone whose every action fails with this reason.
    failures: HashMap<PhoneId, String>,
}

fn test_phones() -> &'static Mutex<TestPhones> {
    static TEST: OnceLock<Mutex<TestPhones>> = OnceLock::new();
    TEST.get_or_init(|| Mutex::new(TestPhones::default()))
}

/// Register a synthetic connected phone for isolated debug/e2e testing.
/// `window`: the phone stands in for a window-backed phone with that
/// window, and its input passes the check theirs does. `fail`: every
/// action fails with that reason.
pub fn register_test_phone(
    info: PhoneInfo,
    window: Option<crate::model::WindowTarget>,
    fail: Option<String>,
) {
    let mut g = test_phones().lock().unwrap_or_else(|e| e.into_inner());
    let id = info.id.clone();
    g.devices.insert(id.clone(), info);
    match window {
        Some(window) => g.windows.insert(id.clone(), window),
        None => g.windows.remove(&id),
    };
    match fail {
        Some(fail) => g.failures.insert(id, fail),
        None => g.failures.remove(&id),
    };
}

pub fn remove_test_phone(id: &str) {
    let mut g = test_phones().lock().unwrap_or_else(|e| e.into_inner());
    g.devices.remove(id);
    g.last_actions.remove(id);
    g.last_keys.remove(id);
    g.last_direct.remove(id);
    g.windows.remove(id);
    g.failures.remove(id);
}

/// What a test phone took: its actions, the keys among them, and the
/// Viewer's direct pointer and scroll input.
pub fn test_phone_record(id: &str) -> (Vec<String>, Vec<String>, Vec<String>) {
    let g = test_phones().lock().unwrap_or_else(|e| e.into_inner());
    let list = |m: &HashMap<PhoneId, Vec<String>>| m.get(id).cloned().unwrap_or_default();
    (
        list(&g.last_actions),
        list(&g.last_keys),
        list(&g.last_direct),
    )
}

/// A test phone's stand-in window and failure, when it has them.
fn test_phone_setup(id: &str) -> (Option<crate::model::WindowTarget>, Option<String>) {
    let g = test_phones().lock().unwrap_or_else(|e| e.into_inner());
    (g.windows.get(id).copied(), g.failures.get(id).cloned())
}

pub(crate) fn is_test_phone(id: &str) -> bool {
    test_phones()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .devices
        .contains_key(id)
}

/// Discover all connected phones across all 4 backends concurrently.
/// Blocking: call off the main thread.
pub fn discover_all() -> Vec<PhoneInfo> {
    let h_android = std::thread::spawn(android::discover);
    let h_usb = std::thread::spawn(ios_usb::discover);
    let h_mirror = std::thread::spawn(ios_mirroring::discover);
    let h_sim = std::thread::spawn(ios_sim::discover);

    let mut all = Vec::new();
    if let Ok(list) = h_android.join() {
        all.extend(list);
    }
    if let Ok(list) = h_usb.join() {
        all.extend(list);
    }
    if let Ok(list) = h_mirror.join() {
        all.extend(list);
    }
    if let Ok(list) = h_sim.join() {
        all.extend(list);
    }
    let synthetic: Vec<PhoneInfo> = test_phones()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .devices
        .values()
        .cloned()
        .collect();
    all.extend(synthetic);
    all
}

/// Capture a PNG screenshot from `info`. Blocking: call off the main thread.
pub fn capture(info: &PhoneInfo) -> Result<PhoneShot, String> {
    if is_test_phone(&info.id) {
        let (w, h) = info.screen_size;
        let png = frame::solid_test_png(w, h)?;
        return Ok(PhoneShot {
            png,
            width: w,
            height: h,
        });
    }
    match info.platform {
        PhonePlatform::Android => android::capture(&info.serial),
        PhonePlatform::IosUsb => ios_usb::capture(&info.serial),
        PhonePlatform::IphoneMirroring => ios_mirroring::capture(),
        PhonePlatform::IosSimulator => ios_sim::capture(&info.serial),
    }
}

/// Read the UI accessibility hierarchy of `info`. Blocking: call off the main thread.
pub fn ui_tree(info: &PhoneInfo) -> Result<PhoneTree, String> {
    if is_test_phone(&info.id) {
        let (w, h) = (info.screen_size.0 as i32, info.screen_size.1 as i32);
        return Ok(PhoneTree {
            roots: vec![
                PhoneNode {
                    number: Some(1),
                    role: "button".into(),
                    label: Some("Continue".into()),
                    value: None,
                    resource_id: Some("btn_continue".into()),
                    bounds: [w / 4, h / 2 - 40, (w * 3) / 4, h / 2 + 40],
                    clickable: true,
                    scrollable: false,
                    editable: false,
                    password: false,
                    checked: None,
                    focused: false,
                    enabled: true,
                    children: Vec::new(),
                },
                PhoneNode {
                    number: Some(2),
                    role: "text_field".into(),
                    label: Some("Search".into()),
                    value: None,
                    resource_id: Some("search_input".into()),
                    bounds: [40, 140, w - 40, 220],
                    clickable: true,
                    scrollable: false,
                    editable: true,
                    password: false,
                    checked: None,
                    focused: false,
                    enabled: true,
                    children: Vec::new(),
                },
            ],
            total_numbered: 2,
        });
    }
    match info.platform {
        PhonePlatform::Android => android::ui_tree(&info.serial),
        PhonePlatform::IosUsb => ios_usb::ui_tree(&info.serial),
        PhonePlatform::IphoneMirroring => ios_mirroring::ui_tree(),
        PhonePlatform::IosSimulator => ios_sim::ui_tree(&info.serial),
    }
}

/// Perform an action on `info`. Blocking: call off the main thread.
pub fn perform(info: &PhoneInfo, req: &ActionRequest) -> Result<ActionOutput, String> {
    if is_test_phone(&info.id) {
        let (window, fail) = test_phone_setup(&info.id);
        if let Some(window) = window {
            window_input::guard(window)?;
        }
        if let Some(fail) = fail {
            return Err(fail);
        }
        {
            let mut g = test_phones().lock().unwrap_or_else(|e| e.into_inner());
            g.last_actions
                .entry(info.id.clone())
                .or_default()
                .push(format!("{:?}", req.kind));
            if let Some(key) = req.key.clone() {
                g.last_keys.entry(info.id.clone()).or_default().push(key);
            }
        }
        let shot = if req.screenshot {
            Some(capture(info)?)
        } else {
            None
        };
        return Ok(ActionOutput {
            note: Some("executed on synthetic test phone".into()),
            apps: (req.kind == ActionKind::ListApps).then(|| vec!["com.example.demo".into()]),
            shot,
        });
    }
    match info.platform {
        PhonePlatform::Android => android::perform(info, req),
        PhonePlatform::IosUsb => ios_usb::perform(info, req),
        PhonePlatform::IphoneMirroring => ios_mirroring::perform(info, req),
        PhonePlatform::IosSimulator => ios_sim::perform(info, req),
    }
}

/// Real-time direct pointer/scroll event forwarded from the Phone Viewer to
/// macOS window-backed phones (`iPhone Mirroring` and `iOS Simulator`) and
/// to Android phones while their scrcpy session is live ([`takes_direct`]).
#[derive(Clone, Copy, Debug)]
pub enum DirectInput {
    PointerDown {
        x: f64,
        y: f64,
        click_count: i64,
    },
    PointerDrag {
        x: f64,
        y: f64,
    },
    PointerUp {
        x: f64,
        y: f64,
        click_count: i64,
    },
    Scroll {
        x: f64,
        y: f64,
        dx: f64,
        dy: f64,
        phase: window_input::ScrollPhase,
    },
}

/// Whether the Viewer can stream pointer and wheel events to `info` as they
/// happen, instead of sending one gesture after the mouse comes up.
pub fn takes_direct(info: &PhoneInfo) -> bool {
    match info.platform {
        PhonePlatform::IphoneMirroring | PhonePlatform::IosSimulator => true,
        PhonePlatform::Android => scrcpy::is_live(&info.serial),
        PhonePlatform::IosUsb => false,
    }
}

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

type ViewerQueueMap = HashMap<PhoneId, std::sync::mpsc::Sender<Box<dyn FnOnce() + Send>>>;

fn viewer_queues() -> &'static Mutex<ViewerQueueMap> {
    static QUEUES: OnceLock<Mutex<ViewerQueueMap>> = OnceLock::new();
    QUEUES.get_or_init(|| Mutex::new(HashMap::new()))
}

type ScrollDone = Box<dyn FnOnce(Result<(), String>) + Send>;

struct PendingScroll {
    info: PhoneInfo,
    x: f64,
    y: f64,
    dx: f64,
    dy: f64,
    phase: window_input::ScrollPhase,
    on_done: Option<ScrollDone>,
}

struct ScrollQueueState<T = DirectScreenTarget> {
    items: std::collections::VecDeque<PendingScroll>,
    generation: u64,
    active: Option<ScrollGesture<T>>,
}

impl<T> Default for ScrollQueueState<T> {
    fn default() -> Self {
        Self {
            items: std::collections::VecDeque::new(),
            generation: 0,
            active: None,
        }
    }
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

    fn push(&mut self, item: PendingScroll) {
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

    fn clear_and_bump(&mut self) -> u64 {
        self.items.clear();
        self.active = None;
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }
}

struct ScrollWorker {
    state: Mutex<ScrollQueueState<DirectScreenTarget>>,
    ready: std::sync::Condvar,
}

type ScrollWorkerMap = HashMap<PhoneId, std::sync::Arc<ScrollWorker>>;

fn viewer_scroll_workers() -> &'static Mutex<ScrollWorkerMap> {
    static WORKERS: OnceLock<Mutex<ScrollWorkerMap>> = OnceLock::new();
    WORKERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn direct_window(info: &PhoneInfo) -> Result<DirectTarget, String> {
    if info.platform == PhonePlatform::IosSimulator {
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
    let fresh = match info.platform {
        PhonePlatform::IphoneMirroring => ios_mirroring::window_and_content(),
        _ => None,
    }
    .ok_or_else(|| "phone window not available for direct input".to_string())?;
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(info.id.clone(), (fresh.0, fresh.1, fresh.2, now));
    Ok(fresh)
}

/// Dispatch a Simulator scroll event under one shared `ScrollQueueState` mutex
/// protecting `generation` and `active` gesture state:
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
        return Ok(());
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
            // Only drag while an active press is tracked; never route an
            // unmatched drag (e.g. after disconnect cleanup or rejected down)
            // to a replacement window.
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
            // If disconnect cleanup already released the press (or down failed),
            // never fall through to live lookup and send a stray release to a
            // newly rediscovered replacement window.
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

/// Best-effort release of an already-dispatched Viewer press when `phone_id`
/// dropped out of `core.phones` before the user lifted the mouse button.
/// Runs on the phone's FIFO input thread.
pub fn release_direct_press(phone_id: &str, x: f64, y: f64, click_count: i64) {
    let active = pressed_targets()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(phone_id);
    if let Some((entry, _)) = active {
        let _ = send_direct_to_target(
            entry.target,
            entry.screen,
            DirectInput::PointerUp { x, y, click_count },
        );
    }
}

/// Dispatch a real-time pointer/scroll event directly to a macOS-window-backed
/// phone (`iPhone Mirroring` or `iOS Simulator`) or to an Android phone with
/// a live scrcpy session. Zero sleeps, zero screenshots.
pub fn dispatch_direct(info: &PhoneInfo, input: DirectInput) -> Result<(), String> {
    if is_test_phone(&info.id) {
        let (window, fail) = test_phone_setup(&info.id);
        if let Some(window) = window
            && matches!(input, DirectInput::PointerDown { .. })
        {
            window_input::guard(window)?;
        }
        if let Some(fail) = fail {
            return Err(fail);
        }
        let name = match input {
            DirectInput::PointerDown { .. } => "PointerDown",
            DirectInput::PointerDrag { .. } => "PointerDrag",
            DirectInput::PointerUp { .. } => "PointerUp",
            DirectInput::Scroll { .. } => "Scroll",
        };
        let mut g = test_phones().lock().unwrap_or_else(|e| e.into_inner());
        g.last_direct
            .entry(info.id.clone())
            .or_default()
            .push(name.into());
        return Ok(());
    }
    if info.platform == PhonePlatform::Android {
        return scrcpy::dispatch_direct(info, input);
    }
    let screen = info.screen_size;
    dispatch_with_press_tracking(
        pressed_targets(),
        &info.id,
        input,
        || direct_window(info).map(|target| DirectScreenTarget { target, screen }),
        |entry, input| send_direct_to_target(entry.target, entry.screen, input),
    )
}

fn dispatch_scroll_for_worker(
    info: &PhoneInfo,
    input: DirectInput,
    worker: &ScrollWorker,
    popped_gen: u64,
) -> Result<(), String> {
    if is_test_phone(&info.id) {
        return dispatch_direct(info, input);
    }
    let screen = info.screen_size;
    dispatch_scroll_with_tracking(
        &worker.state,
        popped_gen,
        input,
        || direct_window(info).map(|target| DirectScreenTarget { target, screen }),
        |entry, input| send_direct_to_target(entry.target, entry.screen, input),
    )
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
        return;
    };
    let phone_id = info.id.clone();
    let worker = {
        let mut map = viewer_scroll_workers()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(&phone_id) {
            existing.clone()
        } else {
            let worker = std::sync::Arc::new(ScrollWorker {
                state: Mutex::new(ScrollQueueState::default()),
                ready: std::sync::Condvar::new(),
            });
            let worker_bg = worker.clone();
            let name = format!("phone-scroll-{phone_id}");
            let _ = std::thread::Builder::new().name(name).spawn(move || {
                loop {
                    let (item, popped_gen) = {
                        let mut guard = worker_bg.state.lock().unwrap_or_else(|e| e.into_inner());
                        while guard.items.is_empty() {
                            guard = worker_bg
                                .ready
                                .wait(guard)
                                .unwrap_or_else(|e| e.into_inner());
                        }
                        let item = guard.items.pop_front().unwrap();
                        let gen_id = guard.generation;
                        (item, gen_id)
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
            });
            map.insert(phone_id, worker.clone());
            worker
        }
    };
    {
        let mut guard = worker.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(PendingScroll {
            info,
            x,
            y,
            dx,
            dy,
            phase,
            on_done: Some(Box::new(on_done)),
        });
    }
    worker.ready.notify_one();
}

/// Queue a Viewer input job onto a dedicated FIFO worker thread per phone so
/// mouse down/drag/up, scroll events, and keystrokes always execute in strict
/// order without spawning competing threads. The input is the user's own
/// (`window_input::as_user`).
pub fn enqueue_viewer_job(phone_id: &str, job: impl FnOnce() + Send + 'static) {
    use std::sync::mpsc;
    let tx = {
        let mut map = viewer_queues().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = map.get(phone_id) {
            existing.clone()
        } else {
            let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
            let name = format!("phone-input-{phone_id}");
            let _ = std::thread::Builder::new().name(name).spawn(move || {
                while let Ok(task) = rx.recv() {
                    window_input::as_user(task);
                }
            });
            map.insert(phone_id.to_string(), tx.clone());
            tx
        }
    };
    let _ = tx.send(Box::new(job));
}

pub fn shutdown() {
    ios_usb::shutdown_tunnels();
}

/// At launch, off the main thread: stop the tunnels an earlier run of this
/// instance listed and left behind when it ended without [`shutdown`].
pub fn reap_leftovers() {
    std::thread::spawn(ios_usb::reap_leftover_tunnels);
}

/// Whether Peek, the Viewer or the Help Card shows phone `id`, which
/// keeps its tunnels after its Agent Session ends. Main thread only.
pub fn shown(id: &str, cx: &gpui::App) -> bool {
    stream::global().is_some_and(|s| s.read(cx).wanted(id))
}

/// Stop what using phone `phone_id` started: a USB iPhone's `iproxy`
/// tunnels. Called when the phone goes away, or when no Agent Session
/// uses it and nothing shows it ([`shown`]); using or showing it again
/// starts them on demand.
/// Pop any active tracked press for `phone_id` and release it at its last
/// tracked point via `send`. Used by [`released`] on the phone's FIFO thread.
fn release_tracked_press<T: Copy>(
    pressed: &Mutex<PressMap<T>>,
    phone_id: &str,
    send: impl FnOnce(T, DirectInput) -> Result<(), String>,
) {
    let active = pressed
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(phone_id);
    if let Some((entry, (x, y))) = active {
        let _ = send(
            entry,
            DirectInput::PointerUp {
                x,
                y,
                click_count: 1,
            },
        );
    }
}

pub fn released(phone_id: &str) {
    // Discard any pending or active Simulator scroll gesture atomically under
    // its queue mutex, bumping generation so no in-flight lookup or popped
    // event can cache or post into the disconnected phone.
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
    }
    // Never discard an active Viewer press synchronously outside the phone's
    // FIFO input queue: if a PointerUp is already queued it must finish first;
    // otherwise release any leftover held press on the same FIFO thread.
    let existing_tx = viewer_queues()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(phone_id)
        .cloned();
    if let Some(tx) = existing_tx {
        let pid = phone_id.to_string();
        let _ = tx.send(Box::new(move || {
            release_tracked_press(pressed_targets(), &pid, |entry, input| {
                send_direct_to_target(entry.target, entry.screen, input)
            });
        }));
    }
    if let Some(udid) = phone_id.strip_prefix("ios-usb:") {
        ios_usb::stop_tunnels(udid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_cmd_with_timeout_kills_hung_subprocess() {
        // Regression (mobile-mcp #359, #450): hung CLI helpers must fail fast
        // instead of wedging discovery or capture indefinitely.
        let started = Instant::now();
        let err = run_cmd_with_timeout(Path::new("/bin/sleep"), &["5"], Duration::from_millis(120))
            .unwrap_err();
        assert!(err.contains("timed out"), "unexpected error: {err}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "timeout took too long: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn run_cmd_with_timeout_drains_large_stdout_without_pipe_deadlock() {
        // Output > 256 KB exceeds macOS default 64 KB pipe buffer and would
        // deadlock if stdout were read only after wait().
        let out = run_cmd_with_timeout(
            Path::new("/bin/sh"),
            &["-c", "dd if=/dev/zero bs=1024 count=256 2>/dev/null"],
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 256 * 1024);
    }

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

        // Press succeeds on window 77; lock is NOT held during resolve_live or send.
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

        // Ambiguity appears mid-gesture: drag and release STILL finish on 77.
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

        // Once released (or after disconnect cleanup + rediscovery), stray
        // late PointerDrag and PointerUp must NOT hit a replacement window,
        // while a fresh PointerDown resolves live and refuses ambiguity.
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

        // Phone disconnects mid-drag: FIFO cleanup releases on 77 at last_point (40, 55).
        release_tracked_press(&pressed, "ios-sim:udid-1", |t, i| record(&mut sent, t, i));

        // Phone rediscovers on replacement window 99: late drag/up from the old
        // gesture must NOT touch replacement window 99.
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

        // Trackpad gesture: Began resolves once (with lock released during
        // lookup); Changed* and Ended reuse target with zero extra lookups.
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

        // Rejected trackpad gesture: Began fails once; Changed and Ended do
        // zero extra lookups and send nothing.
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

        // Discrete wheel (Changed with no active Began) resolves live.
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

        // Disconnect (`clear_and_bump`) mid-Began lookup prevents caching or
        // posting, and skips stale popped Changed/Ended events too.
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
        // A stale popped Changed/Ended from gen 0 must NOT dispatch into gen 1.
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

        // ScrollQueueState coalesces consecutive Changed deltas, bounds queue
        // depth, and preserves a queued Ended for an already-started gesture
        // when the next Began arrives.
        let info = PhoneInfo {
            id: "ios-sim:udid-1".into(),
            platform: PhonePlatform::IosSimulator,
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
        q.push(mk(ScrollPhase::Began, 0.0, 0.0));
        q.push(mk(ScrollPhase::Changed, 1.0, -5.0));
        q.push(mk(ScrollPhase::Changed, 2.0, -7.0));
        q.push(mk(ScrollPhase::Changed, 3.0, -8.0));
        q.push(mk(ScrollPhase::Ended, 0.0, 0.0));
        assert_eq!(q.items.len(), 3);
        assert_eq!(q.items[0].phase, ScrollPhase::Began);
        assert_eq!(q.items[1].phase, ScrollPhase::Changed);
        assert_eq!((q.items[1].dx, q.items[1].dy), (6.0, -20.0));
        assert_eq!(q.items[2].phase, ScrollPhase::Ended);

        // Unstarted gesture (Began still in queue) is superseded by a new Began.
        q.push(mk(ScrollPhase::Began, 0.0, 0.0));
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.items[0].phase, ScrollPhase::Began);

        // Disconnect mid-failed lookup on discrete Changed/None suppresses the
        // stale lookup error rather than flashing a refusal after release.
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

        // Already-started gesture (Began popped, Changed + Ended queued): a new
        // Began preserves the pending Ended so Simulator finishes gesture 1 first.
        let _started = q.items.pop_front().unwrap();
        q.push(mk(ScrollPhase::Changed, 0.0, -4.0));
        q.push(mk(ScrollPhase::Ended, 0.0, 0.0));
        q.push(mk(ScrollPhase::Began, 0.0, 0.0));
        assert_eq!(q.items.len(), 2);
        assert_eq!(q.items[0].phase, ScrollPhase::Ended);
        assert_eq!(q.items[1].phase, ScrollPhase::Began);

        // Overflow behind [Ended1, Began2, Changed2, Ended2] drops the entire
        // unstarted gesture 2 atomically (keeping Ended1) rather than evicting
        // Began2 alone and leaving orphaned Changed2/Ended2 packets.
        q.push(mk(ScrollPhase::Changed, 0.0, -3.0));
        q.push(mk(ScrollPhase::Ended, 0.0, 0.0));
        assert_eq!(q.items.len(), 4);
        q.push(mk(ScrollPhase::Changed, 0.0, -9.0));
        assert_eq!(q.items.len(), 2);
        assert_eq!(q.items[0].phase, ScrollPhase::Ended);
        assert_eq!(q.items[1].phase, ScrollPhase::Changed);
        assert_eq!(q.items[1].dy, -9.0);
    }
}
