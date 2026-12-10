//! Connected phone control subsystem: discovers and drives Android (ADB),
//! iPhone USB (WebDriverAgent), macOS iPhone Mirroring, and iOS Simulators.

pub mod android;
pub(crate) mod driver;
pub(crate) mod exec;
pub mod frame;
pub(crate) mod hub;
pub(crate) mod ios_capture;
pub(crate) mod ios_cd;
pub mod ios_mirroring;
pub mod ios_sim;
pub mod ios_usb;
pub mod remote;
pub(crate) mod runtime;
pub mod scrcpy;
pub(crate) mod setup;
pub mod stream;
pub(crate) mod synthetic;
pub(crate) mod viewer_input;
pub mod wda;
pub mod window_input;
pub(crate) mod xcode;

use agent_screen_model::phone::{PhoneId, PhoneInfo, PhonePlatform, ScrollDirection};
use agent_screen_model::phone_tree::{PhoneNode, PhoneTree};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Rate-limits repeated warning messages by logical key while logging every
/// first occurrence and every message change immediately.
pub(super) struct WarnThrottle {
    entries: Mutex<HashMap<String, (String, Instant)>>,
    interval: Duration,
}

impl WarnThrottle {
    pub(super) fn new(interval: Duration) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            interval,
        }
    }

    /// Returns `true` when `msg` should be emitted for `key` at `now`.
    fn should_emit_at(&self, key: &str, msg: &str, now: Instant) -> bool {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((prev_msg, last_at)) = guard.get(key)
            && prev_msg == msg
            && now.saturating_duration_since(*last_at) < self.interval
        {
            return false;
        }
        guard.insert(key.to_string(), (msg.to_string(), now));
        true
    }

    pub(super) fn warn(&self, key: &str, msg: &str) {
        if self.should_emit_at(key, msg, Instant::now()) {
            log::warn!("{msg}");
        }
    }

    pub(super) fn clear(&self, key: &str) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key);
    }
}

fn cleanup_child_and_readers(
    label: &str,
    child: &mut std::process::Child,
    out_reader: std::thread::JoinHandle<Vec<u8>>,
    err_reader: std::thread::JoinHandle<Vec<u8>>,
) {
    if let Err(err) = child.kill()
        && err.kind() != std::io::ErrorKind::InvalidInput
    {
        log::warn!("phone: failed to kill {label}: {err}");
    }
    if let Err(err) = child.wait() {
        log::warn!("phone: failed to reap {label}: {err}");
    }
    if out_reader.join().is_err() {
        log::warn!("phone: {label} stdout reader thread panicked during cleanup");
    }
    if err_reader.join().is_err() {
        log::warn!("phone: {label} stderr reader thread panicked during cleanup");
    }
}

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
        .unwrap_or("command")
        .to_string();
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to start {label}: {e}"))?;

    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_label = label.clone();
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = out_pipe
            && let Err(err) = p.read_to_end(&mut buf)
        {
            log::warn!("phone: {out_label} stdout read error: {err}");
        }
        buf
    });
    let err_label = label.clone();
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = err_pipe
            && let Err(err) = p.read_to_end(&mut buf)
        {
            log::warn!("phone: {err_label} stderr read error: {err}");
        }
        buf
    });

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    cleanup_child_and_readers(&label, &mut child, out_reader, err_reader);
                    return Err(format!("{label} timed out after {}s", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                cleanup_child_and_readers(&label, &mut child, out_reader, err_reader);
                return Err(format!("{label} wait error: {e}"));
            }
        }
    };

    let stdout = out_reader.join().map_err(|_| {
        log::warn!("phone: {label} stdout reader thread panicked");
        format!("{label} stdout reader thread panicked")
    })?;
    let stderr = err_reader.join().map_err(|_| {
        log::warn!("phone: {label} stderr reader thread panicked");
        format!("{label} stderr reader thread panicked")
    })?;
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

/// Discover all connected phones across all local and remote backends
/// concurrently. Blocking: call off the main thread.
pub fn discover_all() -> Vec<PhoneInfo> {
    let h_android = std::thread::spawn(|| {
        let mut devs = android::discover();
        remote::merge_remote_android(&mut devs);
        devs
    });
    let h_usb = std::thread::spawn(ios_usb::discover);
    let h_mirror = std::thread::spawn(ios_mirroring::discover);
    let h_sim = std::thread::spawn(ios_sim::discover);
    let h_remote_ios = std::thread::spawn(remote::discover_remote_ios);

    let mut all = Vec::new();
    match h_android.join() {
        Ok(list) => all.extend(list),
        Err(_) => log::warn!("phone: android discovery thread panicked"),
    }
    match h_usb.join() {
        Ok(list) => all.extend(list),
        Err(_) => log::warn!("phone: ios_usb discovery thread panicked"),
    }
    match h_mirror.join() {
        Ok(list) => all.extend(list),
        Err(_) => log::warn!("phone: ios_mirroring discovery thread panicked"),
    }
    match h_sim.join() {
        Ok(list) => all.extend(list),
        Err(_) => log::warn!("phone: ios_sim discovery thread panicked"),
    }
    match h_remote_ios.join() {
        Ok(list) => {
            for info in list {
                if let Some(existing) = all.iter_mut().find(|p| p.id == info.id) {
                    *existing = info;
                } else {
                    all.push(info);
                }
            }
        }
        Err(_) => log::warn!("phone: remote_ios discovery thread panicked"),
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

type TypeDone = Box<dyn FnOnce(Result<ActionOutput, String>) + Send>;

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
    items: std::collections::VecDeque<ViewerQueueItem>,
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
    ready: std::sync::Condvar,
}

type ViewerQueueMap = HashMap<PhoneId, std::sync::Arc<ViewerInputWorker>>;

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

/// Debounce window at the start of an `IosUsb` Viewer scroll burst so a tiny
/// initial trackpad tick coalesces with follow-up ticks before locking WDA.
const IOS_USB_SCROLL_DEBOUNCE: Duration = Duration::from_millis(40);
/// Cap accumulated `IosUsb` Viewer scroll delta per WDA flick burst so trackpad
/// inertia cannot saturate and queue multi-second overshoots.
const IOS_USB_SCROLL_MAX_DELTA: f64 = 6.0;
/// Ignore post-`Ended` macOS momentum ticks for this window until a fresh
/// `ScrollPhase::Began` starts a new trackpad gesture.
const IOS_USB_MOMENTUM_COOLDOWN: Duration = Duration::from_millis(550);

struct ScrollQueueState<T = DirectScreenTarget> {
    items: std::collections::VecDeque<PendingScroll>,
    generation: u64,
    active: Option<ScrollGesture<T>>,
    ios_debounce_until: Option<Instant>,
    ios_ended_at: Option<Instant>,
}

impl<T> Default for ScrollQueueState<T> {
    fn default() -> Self {
        Self {
            items: std::collections::VecDeque::new(),
            generation: 0,
            active: None,
            ios_debounce_until: None,
            ios_ended_at: None,
        }
    }
}

fn clamp_ios_delta(delta: f64) -> f64 {
    delta.clamp(-IOS_USB_SCROLL_MAX_DELTA, IOS_USB_SCROLL_MAX_DELTA)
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

    fn push_ios_usb(&mut self, mut item: PendingScroll, now: Instant) {
        use window_input::ScrollPhase;
        match item.phase {
            ScrollPhase::Began => {
                self.ios_ended_at = None;
                self.items.clear();
                self.ios_debounce_until = None;
                if item.dx != 0.0 || item.dy != 0.0 {
                    item.dx = clamp_ios_delta(item.dx);
                    item.dy = clamp_ios_delta(item.dy);
                    self.items.push_back(item);
                    self.ios_debounce_until = Some(now + IOS_USB_SCROLL_DEBOUNCE);
                } else if let Some(cb) = item.on_done {
                    cb(Ok(()));
                }
            }
            ScrollPhase::Changed | ScrollPhase::None => {
                if item.phase == ScrollPhase::Changed
                    && self.ios_ended_at.is_some_and(|ended| {
                        now.saturating_duration_since(ended) < IOS_USB_MOMENTUM_COOLDOWN
                    })
                {
                    if let Some(cb) = item.on_done {
                        cb(Ok(()));
                    }
                    return;
                }
                self.ios_ended_at = None;
                if let Some(back) = self.items.back_mut()
                    && back.info.id == item.info.id
                {
                    let reversed = scroll_direction_reversed(back.dy, item.dy)
                        || scroll_direction_reversed(back.dx, item.dx);
                    back.info = item.info;
                    back.x = item.x;
                    back.y = item.y;
                    if reversed {
                        back.dx = clamp_ios_delta(item.dx);
                        back.dy = clamp_ios_delta(item.dy);
                    } else {
                        back.dx = clamp_ios_delta(back.dx + item.dx);
                        back.dy = clamp_ios_delta(back.dy + item.dy);
                    }
                    if let Some(old_cb) = back.on_done.take() {
                        old_cb(Ok(()));
                    }
                    back.on_done = item.on_done;
                    return;
                }
                self.items.clear();
                item.dx = clamp_ios_delta(item.dx);
                item.dy = clamp_ios_delta(item.dy);
                self.items.push_back(item);
                self.ios_debounce_until = Some(now + IOS_USB_SCROLL_DEBOUNCE);
            }
            ScrollPhase::Ended => {
                self.ios_ended_at = Some(now);
                // Flush any accumulated debounce burst immediately when fingers lift.
                self.ios_debounce_until = None;
                if let Some(back) = self.items.back_mut()
                    && back.info.id == item.info.id
                {
                    if item.dx != 0.0 || item.dy != 0.0 {
                        let reversed = scroll_direction_reversed(back.dy, item.dy)
                            || scroll_direction_reversed(back.dx, item.dx);
                        if reversed {
                            back.dx = clamp_ios_delta(item.dx);
                            back.dy = clamp_ios_delta(item.dy);
                        } else {
                            back.dx = clamp_ios_delta(back.dx + item.dx);
                            back.dy = clamp_ios_delta(back.dy + item.dy);
                        }
                        back.x = item.x;
                        back.y = item.y;
                    }
                    if let Some(old_cb) = back.on_done.take() {
                        old_cb(Ok(()));
                    }
                    back.on_done = item.on_done;
                } else if item.dx.abs() >= 0.35 || item.dy.abs() >= 0.35 {
                    item.dx = clamp_ios_delta(item.dx);
                    item.dy = clamp_ios_delta(item.dy);
                    self.items.push_back(item);
                } else if let Some(cb) = item.on_done {
                    cb(Ok(()));
                }
            }
        }
    }

    fn push_at(&mut self, item: PendingScroll, now: Instant) {
        if item.info.platform == PhonePlatform::IosUsb {
            self.push_ios_usb(item, now);
            return;
        }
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

    fn push(&mut self, item: PendingScroll) {
        self.push_at(item, Instant::now());
    }

    fn clear_and_bump(&mut self) -> u64 {
        self.items.clear();
        self.active = None;
        self.ios_debounce_until = None;
        self.ios_ended_at = None;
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

/// Map coalesced Viewer wheel deltas into a WDA scroll direction and capped
/// magnitude (`1..=6`), dropping tiny noise ticks below threshold.
fn ios_usb_coalesced_scroll(dx: f64, dy: f64) -> Option<(ScrollDirection, u32)> {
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

fn cancel_pending_ios_usb_scroll(phone_id: &str) {
    if !phone_id.starts_with("ios-usb:") {
        return;
    }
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
    match info.platform {
        PhonePlatform::Android => {
            if worker
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .generation
                != popped_gen
            {
                return Ok(());
            }
            scrcpy::dispatch_direct(info, input)
        }
        PhonePlatform::IosUsb => {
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
            let Some((dir, amount)) = ios_usb_coalesced_scroll(dx, dy) else {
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
            perform(info, &req).map(|_| ())
        }
        PhonePlatform::IphoneMirroring | PhonePlatform::IosSimulator => {
            let screen = info.screen_size;
            dispatch_scroll_with_tracking(
                &worker.state,
                popped_gen,
                input,
                || direct_window(info).map(|target| DirectScreenTarget { target, screen }),
                |entry, input| send_direct_to_target(entry.target, entry.screen, input),
            )
        }
    }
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
            if let Err(err) = std::thread::Builder::new().name(name).spawn(move || {
                loop {
                    let (item, popped_gen) = {
                        let mut guard = worker_bg.state.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if guard.items.is_empty() {
                                guard = worker_bg
                                    .ready
                                    .wait(guard)
                                    .unwrap_or_else(|e| e.into_inner());
                                continue;
                            }
                            if let Some(until) = guard.ios_debounce_until {
                                let now = Instant::now();
                                if now < until {
                                    let (next_guard, _) = worker_bg
                                        .ready
                                        .wait_timeout(guard, until - now)
                                        .unwrap_or_else(|e| e.into_inner());
                                    guard = next_guard;
                                    continue;
                                }
                                guard.ios_debounce_until = None;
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

fn viewer_input_worker(phone_id: &str) -> Result<std::sync::Arc<ViewerInputWorker>, String> {
    let mut map = viewer_queues().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = map.get(phone_id) {
        return Ok(existing.clone());
    }
    let worker = std::sync::Arc::new(ViewerInputWorker {
        queue: Mutex::new(ViewerInputQueue::default()),
        ready: std::sync::Condvar::new(),
    });
    let worker_bg = worker.clone();
    let name = format!("phone-input-{phone_id}");
    std::thread::Builder::new()
        .name(name)
        .spawn(move || {
            loop {
                let item = {
                    let mut guard = worker_bg.queue.lock().unwrap_or_else(|e| e.into_inner());
                    while guard.items.is_empty() {
                        guard = worker_bg
                            .ready
                            .wait(guard)
                            .unwrap_or_else(|e| e.into_inner());
                    }
                    guard.pop_front().unwrap()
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
                            res = dispatch_direct(&info, DirectInput::PointerDrag { x, y });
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
                            res = perform(&info, &req);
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
    cancel_pending_ios_usb_scroll(phone_id);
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
    cancel_pending_ios_usb_scroll(&info.id);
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
    cancel_pending_ios_usb_scroll(&info.id);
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

pub fn shutdown() {
    wda::shutdown_all();
    ios_usb::shutdown_tunnels();
}

/// At launch, off the main thread: stop any orphaned tunnels an earlier run of
/// this instance left behind when it ended without [`shutdown`].
pub fn reap_leftovers() {
    if let Err(err) = std::thread::Builder::new()
        .name("phone-reap-leftovers".into())
        .spawn(ios_usb::reap_leftover_tunnels)
    {
        log::warn!("phone: failed to spawn leftover-tunnel cleanup thread: {err}");
    }
}

/// Whether Peek, the Viewer or the Help Card shows phone `id`, which
/// keeps its stream and connections alive after its Agent Session ends.
/// Main thread only.
pub fn shown(id: &str, cx: &gpui::App) -> bool {
    stream::global().is_some_and(|s| s.read(cx).wanted(id))
}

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

/// Stop what using phone `phone_id` started (active direct input gestures and
/// USB iPhone WDA sessions/connections). Called when the phone goes away, or
/// when no Agent Session uses it and nothing shows it ([`shown`]).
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
    if let Some(udid) = phone_id.strip_prefix("ios-usb:") {
        ios_usb::stop_tunnels(udid);
    }
}

/// Tear down both cached sessions and any managed WDA runner when a phone
/// actually disconnects or is removed by the user.
pub fn disconnected(phone_id: &str) {
    if let Some(udid) = phone_id.strip_prefix("ios-usb:") {
        wda::stop_for_device(udid);
    }
    released(phone_id);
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
            route: agent_screen_model::phone::PhoneRoute::IosSimulator,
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

    #[test]
    fn viewer_input_queue_coalesces_drags_and_types_while_preserving_down_and_up() {
        let info = PhoneInfo {
            id: "ios-usb:udid-1".into(),
            platform: PhonePlatform::IosUsb,
            route: agent_screen_model::phone::PhoneRoute::IosWda,
            name: "iPhone".into(),
            serial: "udid-1".into(),
            os_version: None,
            screen_size: (1179, 2556),
            available: true,
            status_note: None,
            is_physical: true,
        };
        let mut q = ViewerInputQueue::default();
        // PointerDown (Job) -> 3 consecutive PointerDrags -> PointerUp (Job):
        // the 3 drags coalesce to the latest coordinate without touching Down/Up.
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

        // Consecutive non-screenshot Type items merge into a single batch, while
        // a screenshot-bearing Type stays separate.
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
    fn ios_usb_coalesced_scroll_maps_accumulated_deltas_to_direction_and_clamped_amount() {
        assert_eq!(ios_usb_coalesced_scroll(0.1, -0.2), None);
        assert_eq!(
            ios_usb_coalesced_scroll(0.0, -2.6),
            Some((ScrollDirection::Down, 3))
        );
        assert_eq!(
            ios_usb_coalesced_scroll(0.0, 0.4),
            Some((ScrollDirection::Up, 1))
        );
        assert_eq!(
            ios_usb_coalesced_scroll(0.0, -45.0),
            Some((ScrollDirection::Down, 6))
        );
        assert_eq!(
            ios_usb_coalesced_scroll(-4.2, 1.0),
            Some((ScrollDirection::Right, 4))
        );
        assert_eq!(
            ios_usb_coalesced_scroll(3.8, -0.5),
            Some((ScrollDirection::Left, 4))
        );
    }

    #[test]
    fn ios_usb_scroll_queue_debounces_caps_reverses_and_drops_post_ended_momentum() {
        use window_input::ScrollPhase;
        let info = PhoneInfo {
            id: "ios-usb:udid-scroll".into(),
            platform: PhonePlatform::IosUsb,
            route: agent_screen_model::phone::PhoneRoute::IosWda,
            name: "iPhone".into(),
            serial: "udid-scroll".into(),
            os_version: None,
            screen_size: (1179, 2556),
            available: true,
            status_note: None,
            is_physical: true,
        };
        let mk = |phase: ScrollPhase, dx: f64, dy: f64| PendingScroll {
            info: info.clone(),
            x: 500.0,
            y: 1200.0,
            dx,
            dy,
            phase,
            on_done: None,
        };

        let mut q: ScrollQueueState<u32> = ScrollQueueState::default();
        let t0 = Instant::now();

        // 1. Began + rapid Changed ticks coalesce into ONE capped burst with 40ms debounce.
        q.push_at(mk(ScrollPhase::Began, 0.0, -0.5), t0);
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.ios_debounce_until, Some(t0 + IOS_USB_SCROLL_DEBOUNCE));
        q.push_at(
            mk(ScrollPhase::Changed, 0.0, -4.0),
            t0 + Duration::from_millis(10),
        );
        q.push_at(
            mk(ScrollPhase::Changed, 0.0, -10.0),
            t0 + Duration::from_millis(20),
        );
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.items[0].dy, -IOS_USB_SCROLL_MAX_DELTA);
        // Follow-up ticks do not push debounce deadline forward.
        assert_eq!(q.ios_debounce_until, Some(t0 + IOS_USB_SCROLL_DEBOUNCE));

        // 2. Reversing scroll direction replaces stale queued delta instead of dragging old momentum.
        q.push_at(
            mk(ScrollPhase::Changed, 0.0, 2.0),
            t0 + Duration::from_millis(25),
        );
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.items[0].dy, 2.0);

        // 3. Ended flushes debounce immediately and suppresses post-Ended macOS momentum ticks.
        let t_end = t0 + Duration::from_millis(30);
        q.push_at(mk(ScrollPhase::Ended, 0.0, 0.0), t_end);
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.ios_debounce_until, None);
        let flushed = q.items.pop_front().unwrap();
        assert_eq!(flushed.dy, 2.0);

        // Momentum ticks within cooldown are ignored.
        q.push_at(
            mk(ScrollPhase::Changed, 0.0, 3.0),
            t_end + Duration::from_millis(100),
        );
        assert!(q.items.is_empty());

        // A fresh Began immediately cancels momentum cooldown and starts a new burst.
        let t_new = t_end + Duration::from_millis(120);
        q.push_at(mk(ScrollPhase::Began, 0.0, 0.0), t_new);
        assert!(q.items.is_empty());
        q.push_at(
            mk(ScrollPhase::Changed, 0.0, -2.5),
            t_new + Duration::from_millis(5),
        );
        assert_eq!(q.items.len(), 1);
        assert_eq!(q.items[0].dy, -2.5);

        // 4. Clearing (click/action) drops queued scrolls and bumps generation.
        let gen_before = q.generation;
        q.clear_and_bump();
        assert!(q.items.is_empty());
        assert_eq!(q.ios_debounce_until, None);
        assert!(q.generation > gen_before);
    }

    #[test]
    fn warn_throttle_emits_first_change_and_after_interval_and_resets_on_clear() {
        let throttle = WarnThrottle::new(Duration::from_secs(30));
        let t0 = Instant::now();
        assert!(throttle.should_emit_at("k", "err A", t0));
        assert!(!throttle.should_emit_at("k", "err A", t0 + Duration::from_secs(10)));
        // Message change emits immediately.
        assert!(throttle.should_emit_at("k", "err B", t0 + Duration::from_secs(11)));
        assert!(!throttle.should_emit_at("k", "err B", t0 + Duration::from_secs(40)));
        // Interval elapsed emits again.
        assert!(throttle.should_emit_at("k", "err B", t0 + Duration::from_secs(41)));
        // Clearing resets suppression immediately.
        throttle.clear("k");
        assert!(throttle.should_emit_at("k", "err B", t0 + Duration::from_secs(42)));
    }
}
