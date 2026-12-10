//! Live Android streams through scrcpy-server v5.0.1, as the official client
//! runs it (`app/src/server.c`): the server, pushed to the phone, streams
//! H.264 over an `adb forward` tunnel and takes touches, keys, scrolls and
//! text on a second socket. VideoToolbox decodes the stream on the GPU into
//! the same IOSurface-backed 420f buffers `SCStream` gives, at up to 60 FPS,
//! and input lands in a few milliseconds instead of an `adb shell input`
//! process per event.

use super::{ActionKind, ActionRequest, DirectInput, WarnThrottle, android};
use agent_screen_model::phone::{PhoneInfo, PhoneKey, is_app_bundle_exe_path, scroll_to_swipe};
use agent_screen_model::scrcpy::{
    self as proto, CODEC_H264, DEVICE_NAME_LEN, HEADER_LEN, Header, KeyAction, Position,
    TouchAction,
};
use core_foundation::base::TCFType;
use core_video::pixel_buffer::{CVPixelBuffer, CVPixelBufferRef};
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::hash::{BuildHasher, Hasher};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Where the server lives on the phone while a session runs.
pub const DEVICE_JAR: &str = "/data/local/tmp/agent-screen-scrcpy-server.jar";
/// The stream's longest side, as the polling path's frames had it.
const MAX_SIZE: u32 = 1080;
const BIT_RATE: u32 = 8_000_000;
/// How long `app_process` may take to boot and listen (including high-latency links).
const CONNECT_DEADLINE: Duration = Duration::from_secs(10);
/// A packet larger than this is a broken stream, not a frame.
const MAX_PACKET: u32 = 16 * 1024 * 1024;
/// Touch moves of a swipe, one per 60 Hz frame.
const SWIPE_STEP_MS: u64 = 16;
/// Bound every control socket write so a wedged peer never hangs input or teardown.
const CONTROL_WRITE_TIMEOUT: Duration = Duration::from_millis(500);
/// Wait ceiling for `ACK_CLIPBOARD` after sending `SET_CLIPBOARD(paste = true)`.
const CLIPBOARD_ACK_TIMEOUT: Duration = Duration::from_secs(2);
/// Inter-chunk settle delay after `ACK_CLIPBOARD` so Android's async
/// `KEYCODE_PASTE` finishes before the next chunk overwrites the clipboard.
const CLIPBOARD_CHUNK_SETTLE: Duration = Duration::from_millis(80);
/// Distinct finger pointer IDs so concurrent direct Viewer touches and sleeping
/// agent gestures never collide in `scrcpy-server`'s `PointersState`.
const POINTER_ID_AGENT_FINGER: u64 = proto::POINTER_ID_GENERIC_FINGER;
const POINTER_ID_DIRECT_FINGER: u64 = proto::POINTER_ID_VIRTUAL_FINGER;
/// Consecutive H.264 setup/decode failures before ending the session so the
/// supervisor falls back to screenshot polling and retries cleanly.
const MAX_DECODE_ERRORS: u32 = 15;

fn warn_throttle() -> &'static WarnThrottle {
    static THROTTLE: OnceLock<WarnThrottle> = OnceLock::new();
    THROTTLE.get_or_init(|| WarnThrottle::new(Duration::from_secs(30)))
}

/// The server file, from `AGENTSCREEN_SCRCPY_SERVER`, the app bundle's
/// resources, or the workspace's `target/` for bare `cargo run`.
pub fn server_path() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("AGENTSCREEN_SCRCPY_SERVER").filter(|s| !s.is_empty()) {
        let p = PathBuf::from(raw);
        if p.is_file() {
            warn_throttle().clear("scrcpy-env-path");
            return Some(p);
        }
        warn_throttle().warn(
            "scrcpy-env-path",
            &format!(
                "scrcpy: AGENTSCREEN_SCRCPY_SERVER={} does not exist; falling back to bundled server",
                p.display()
            ),
        );
    }
    let in_bundle = objc2_foundation::NSBundle::mainBundle()
        .executablePath()
        .is_some_and(|e| is_app_bundle_exe_path(&e.to_string()));
    if let Some(dir) = objc2_foundation::NSBundle::mainBundle().resourcePath() {
        let p = PathBuf::from(dir.to_string()).join("scrcpy-server");
        if p.is_file() {
            warn_throttle().clear("scrcpy-bundled-path");
            return Some(p);
        }
        if in_bundle {
            warn_throttle().warn(
                "scrcpy-bundled-path",
                &format!(
                    "scrcpy: bundled scrcpy-server missing at {}; falling back to dev target",
                    p.display()
                ),
            );
        }
    }
    let dev = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../target/scrcpy-v5.0.1/scrcpy-server"
    ));
    dev.is_file().then_some(dev)
}

// MARK: VideoToolbox decoder

unsafe extern "C" {
    fn ASVideoDecoderCreate() -> *mut c_void;
    fn ASVideoDecoderDestroy(dec: *mut c_void);
    fn ASVideoDecoderConfigureH264(
        dec: *mut c_void,
        sps: *const u8,
        sps_len: usize,
        pps: *const u8,
        pps_len: usize,
    ) -> i32;
    fn ASVideoDecoderDecodeAvcc(
        dec: *mut c_void,
        data: *const u8,
        len: usize,
        status: *mut i32,
    ) -> CVPixelBufferRef;
}

/// `kVTInvalidSessionErr`: the decoder rebuilt its session and needs a key frame.
const VT_INVALID_SESSION: i32 = -12903;

/// An H.264 decoder that turns AVCC access units into GPU pixel buffers.
pub struct Decoder(NonNull<c_void>);

// SAFETY: the native decoder has no thread affinity; one thread uses it at a time.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Self, String> {
        NonNull::new(unsafe { ASVideoDecoderCreate() })
            .map(Self)
            .ok_or_else(|| "could not allocate the H.264 decoder".to_string())
    }

    /// Set the stream's SPS and PPS; the same pair keeps the running session.
    pub fn configure(&mut self, sps: &[u8], pps: &[u8]) -> Result<(), i32> {
        let status = unsafe {
            ASVideoDecoderConfigureH264(
                self.0.as_ptr(),
                sps.as_ptr(),
                sps.len(),
                pps.as_ptr(),
                pps.len(),
            )
        };
        if status == 0 { Ok(()) } else { Err(status) }
    }

    /// Decode one AVCC access unit synchronously.
    pub fn decode(&mut self, avcc: &[u8]) -> Result<Option<CVPixelBuffer>, i32> {
        let mut status = 0;
        let raw = unsafe {
            ASVideoDecoderDecodeAvcc(self.0.as_ptr(), avcc.as_ptr(), avcc.len(), &mut status)
        };
        let frame = (!raw.is_null()).then(|| unsafe { CVPixelBuffer::wrap_under_create_rule(raw) });
        if status != 0 {
            return Err(status);
        }
        Ok(frame)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe { ASVideoDecoderDestroy(self.0.as_ptr()) }
    }
}

// MARK: Control

#[derive(Default)]
struct AckState {
    acked: Option<u64>,
    closed: bool,
}

/// Synchronizes `SET_CLIPBOARD` paste chunks against server `ACK_CLIPBOARD`
/// device messages (mirroring scrcpy's `sc_acksync`).
struct AckSync {
    state: Mutex<AckState>,
    cv: Condvar,
}

impl AckSync {
    fn new() -> Self {
        Self {
            state: Mutex::new(AckState::default()),
            cv: Condvar::new(),
        }
    }

    fn ack(&self, seq: u64) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.acked = Some(g.acked.map_or(seq, |prev| prev.max(seq)));
        self.cv.notify_all();
    }

    fn close(&self) {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        g.closed = true;
        self.cv.notify_all();
    }

    fn wait(&self, seq: u64, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if g.acked.is_some_and(|a| a >= seq) {
                return Ok(());
            }
            if g.closed {
                return Err("scrcpy control socket closed while waiting for clipboard ack".into());
            }
            let Some(rem) = deadline
                .checked_duration_since(Instant::now())
                .filter(|d| !d.is_zero())
            else {
                return Err(format!("timed out waiting for scrcpy clipboard ack {seq}"));
            };
            let (next_g, wait_res) = self
                .cv
                .wait_timeout(g, rem)
                .unwrap_or_else(|e| e.into_inner());
            g = next_g;
            if wait_res.timed_out() && !g.acked.is_some_and(|a| a >= seq) {
                if g.closed {
                    return Err(
                        "scrcpy control socket closed while waiting for clipboard ack".into(),
                    );
                }
                return Err(format!("timed out waiting for scrcpy clipboard ack {seq}"));
            }
        }
    }
}

/// The input half of a live session: messages go straight to the server.
pub struct Control {
    serial: String,
    socket: Mutex<TcpStream>,
    video_size: Mutex<(u32, u32)>,
    alive: AtomicBool,
    clipboard_seq: AtomicU64,
    ack_sync: AckSync,
}

impl Control {
    fn new(serial: String, socket: TcpStream, video_size: (u32, u32)) -> Self {
        Self {
            serial,
            socket: Mutex::new(socket),
            video_size: Mutex::new(video_size),
            alive: AtomicBool::new(true),
            clipboard_seq: AtomicU64::new(0),
            ack_sync: AckSync::new(),
        }
    }

    fn set_video_size(&self, size: (u32, u32)) {
        *self.video_size.lock().unwrap_or_else(|e| e.into_inner()) = size;
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    fn mark_dead(&self) {
        self.alive.store(false, Ordering::Release);
        self.ack_sync.close();
    }

    /// Ask for a fresh config packet and key frame.
    pub fn reset_video(&self) -> Result<(), String> {
        self.send(&proto::reset_video())
    }

    fn send_with(
        &self,
        msg: &[u8],
        check_alive: impl FnOnce(&Self) -> bool,
        write: impl FnOnce(&mut TcpStream, &[u8]) -> std::io::Result<()>,
    ) -> Result<(), String> {
        let mut socket = self.socket.lock().unwrap_or_else(|e| e.into_inner());
        if !check_alive(self) {
            return Err("the scrcpy session ended".into());
        }
        write(&mut socket, msg).map_err(|e| {
            self.mark_dead();
            if let Err(shut_err) = socket.shutdown(Shutdown::Both)
                && shut_err.kind() != std::io::ErrorKind::NotConnected
            {
                log::debug!(
                    "scrcpy: control socket shutdown after write failure on {}: {shut_err}",
                    self.serial
                );
            }
            format!("scrcpy control socket of {}: {e}", self.serial)
        })
    }
}

impl Wire for Control {
    /// Every failure leaves the session ended: it had ended already, or the
    /// write failed and ends it here. Checking `alive` and shutting down the
    /// socket under the same lock guarantees no queued writer can append bytes
    /// onto a truncated frame after a partial write, and tells the server to
    /// exit rather than keeping a dead control channel open.
    fn send(&self, msg: &[u8]) -> Result<(), String> {
        self.send_with(msg, Control::is_alive, |socket, msg| socket.write_all(msg))
    }

    fn video_size(&self) -> (u32, u32) {
        *self.video_size.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn next_clipboard_seq(&self) -> u64 {
        self.clipboard_seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn wait_clipboard_ack(&self, seq: u64) -> Result<(), String> {
        self.ack_sync.wait(seq, CLIPBOARD_ACK_TIMEOUT)
    }

    fn clipboard_settle(&self) -> Duration {
        CLIPBOARD_CHUNK_SETTLE
    }
}

/// Where control messages go: a live session's socket, or one action's
/// [`Tracked`] view of it. The gestures are written once here, over `send`.
trait Wire {
    /// Write one whole control message. An `Err` means the server did not
    /// get this message.
    fn send(&self, msg: &[u8]) -> Result<(), String>;

    /// The frame size the server streams now; touches must name it.
    fn video_size(&self) -> (u32, u32);

    /// Next monotonic sequence number for `SET_CLIPBOARD`, or `0` on wires that
    /// do not synchronize against server `ACK_CLIPBOARD` messages.
    fn next_clipboard_seq(&self) -> u64 {
        proto::CLIPBOARD_SEQUENCE_INVALID
    }

    /// Wait for `ACK_CLIPBOARD(seq)` from `scrcpy-server`.
    fn wait_clipboard_ack(&self, _seq: u64) -> Result<(), String> {
        Ok(())
    }

    /// Inter-chunk settle delay between consecutive `SET_CLIPBOARD` pastes.
    fn clipboard_settle(&self) -> Duration {
        Duration::ZERO
    }

    fn position(&self, point: (f64, f64), source: (u32, u32)) -> Position {
        proto::to_video_position(point, source, self.video_size())
    }

    /// One finger event with an explicit pointer ID at `point` in `source` pixels.
    fn touch_with_pointer(
        &self,
        pointer_id: u64,
        action: TouchAction,
        point: (f64, f64),
        source: (u32, u32),
    ) -> Result<(), String> {
        self.send(&touch_message(
            pointer_id,
            action,
            self.position(point, source),
        ))
    }

    /// One agent finger event at `point`, in `source` pixels (the phone's screen).
    fn touch(
        &self,
        action: TouchAction,
        point: (f64, f64),
        source: (u32, u32),
    ) -> Result<(), String> {
        self.touch_with_pointer(POINTER_ID_AGENT_FINGER, action, point, source)
    }

    fn tap(&self, point: (f64, f64), source: (u32, u32)) -> Result<(), String> {
        self.touch(TouchAction::Down, point, source)?;
        self.touch(TouchAction::Up, point, source)
    }

    /// Press at `point` for `hold`, then lift.
    fn long_press(
        &self,
        point: (f64, f64),
        hold: Duration,
        source: (u32, u32),
    ) -> Result<(), String> {
        self.touch(TouchAction::Down, point, source)?;
        std::thread::sleep(hold);
        self.touch(TouchAction::Up, point, source)
    }

    /// A finger dragged from `from` to `to` over `duration_ms`, moving once a frame.
    fn swipe(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
        source: (u32, u32),
    ) -> Result<(), String> {
        let points = proto::swipe_points(from, to, duration_ms, SWIPE_STEP_MS);
        let step = Duration::from_millis(duration_ms / (points.len() as u64 - 1).max(1));
        self.touch(TouchAction::Down, points[0], source)?;
        for &p in &points[1..] {
            std::thread::sleep(step);
            self.touch(TouchAction::Move, p, source)?;
        }
        self.touch(TouchAction::Up, to, source)
    }

    /// A mouse wheel at `point`, in notches (positive `v` scrolls up).
    fn scroll(&self, point: (f64, f64), source: (u32, u32), h: f32, v: f32) -> Result<(), String> {
        self.send(&proto::inject_scroll(self.position(point, source), h, v, 0))
    }

    /// Press and release Android key `keycode`.
    fn key(&self, keycode: u32) -> Result<(), String> {
        self.send(&proto::inject_keycode(KeyAction::Down, keycode, 0, 0))?;
        self.send(&proto::inject_keycode(KeyAction::Up, keycode, 0, 0))
    }

    /// Type ASCII `text` ([`proto::injectable_text`]).
    fn text(&self, text: &str) -> Result<(), String> {
        for chunk in proto::text_chunks(text) {
            self.send(&proto::inject_text(chunk))?;
        }
        Ok(())
    }

    /// Type Unicode/Chinese/multiline `text` via `SET_CLIPBOARD(paste = true)`:
    /// `scrcpy-server` writes the Android clipboard through Binder and sends
    /// `KEYCODE_PASTE` on Android 7.0+ without switching the user's IME.
    fn paste_text(&self, text: &str) -> Result<(), String> {
        let chunks = proto::clipboard_text_chunks(text)?;
        let last = chunks.len().saturating_sub(1);
        for (i, chunk) in chunks.iter().enumerate() {
            let seq = self.next_clipboard_seq();
            self.send(&proto::set_clipboard(seq, true, chunk))?;
            if seq != proto::CLIPBOARD_SEQUENCE_INVALID {
                self.wait_clipboard_ack(seq)?;
            }
            if i < last {
                let settle = self.clipboard_settle();
                if !settle.is_zero() {
                    std::thread::sleep(settle);
                }
            }
        }
        Ok(())
    }
}

fn touch_message(pointer_id: u64, action: TouchAction, position: Position) -> Vec<u8> {
    let pressure = if action == TouchAction::Up { 0.0 } else { 1.0 };
    proto::inject_touch(action, pointer_id, position, pressure, 0, 0)
}

#[derive(Clone, Copy)]
struct DownFinger {
    point: (f64, f64),
    source: (u32, u32),
}

/// One action's view of a wire: whether any of its messages got through, and
/// where it left a finger down.
struct Tracked<'a, W: Wire> {
    wire: &'a W,
    sent: Cell<bool>,
    finger: Cell<Option<DownFinger>>,
}

impl<W: Wire> Wire for Tracked<'_, W> {
    fn send(&self, msg: &[u8]) -> Result<(), String> {
        self.wire.send(msg)?;
        self.sent.set(true);
        Ok(())
    }

    fn video_size(&self) -> (u32, u32) {
        self.wire.video_size()
    }

    fn next_clipboard_seq(&self) -> u64 {
        self.wire.next_clipboard_seq()
    }

    fn wait_clipboard_ack(&self, seq: u64) -> Result<(), String> {
        self.wire.wait_clipboard_ack(seq)
    }

    fn clipboard_settle(&self) -> Duration {
        self.wire.clipboard_settle()
    }

    fn touch(
        &self,
        action: TouchAction,
        point: (f64, f64),
        source: (u32, u32),
    ) -> Result<(), String> {
        self.send(&touch_message(
            POINTER_ID_AGENT_FINGER,
            action,
            self.position(point, source),
        ))?;
        self.finger
            .set((action != TouchAction::Up).then_some(DownFinger { point, source }));
        Ok(())
    }
}

type Registry = Mutex<HashMap<String, Weak<Control>>>;

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(Registry::default)
}

/// The live session's input for phone `serial`, while one runs.
pub fn control(serial: &str) -> Option<Arc<Control>> {
    registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(serial)
        .and_then(Weak::upgrade)
        .filter(|c| c.is_alive())
}

/// Whether input to phone `serial` can go through a live scrcpy session.
pub fn is_live(serial: &str) -> bool {
    control(serial).is_some()
}

fn unregister(control: &Arc<Control>) {
    let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
    if map
        .get(&control.serial)
        .is_some_and(|w| w.as_ptr() == Arc::as_ptr(control))
    {
        map.remove(&control.serial);
    }
}

// MARK: Input routing

/// Orient `source` (usually portrait `wm size`) to match the live `video`
/// frame's aspect orientation so orientation-dependent gestures such as
/// `scroll_to_swipe` stay centered on landscape screens instead of clamping
/// onto the bottom gesture bar. Falls back to `video` if `source` has a zero
/// dimension (e.g. `probe_size` failed during discovery).
fn orient_source(source: (u32, u32), video: (u32, u32)) -> (u32, u32) {
    let (vw, vh) = video;
    let (mut sw, mut sh) = source;
    if (sw == 0 || sh == 0) && vw > 0 && vh > 0 {
        return (vw, vh);
    }
    if sw > 0 && sh > 0 && vw > 0 && vh > 0 && (sw > sh) != (vw > vh) && sw != sh && vw != vh {
        std::mem::swap(&mut sw, &mut sh);
    }
    (sw, sh)
}

/// A Viewer pointer or scroll event through the live session of `info`.
pub fn dispatch_direct(info: &PhoneInfo, input: DirectInput) -> Result<(), String> {
    let control = control(&info.serial).ok_or("no live scrcpy session for this phone")?;
    dispatch_direct_on(control.as_ref(), info.screen_size, input)
}

fn dispatch_direct_on(
    wire: &impl Wire,
    source: (u32, u32),
    input: DirectInput,
) -> Result<(), String> {
    let source = orient_source(source, wire.video_size());
    match input {
        DirectInput::PointerDown { x, y, .. } => {
            wire.touch_with_pointer(POINTER_ID_DIRECT_FINGER, TouchAction::Down, (x, y), source)
        }
        DirectInput::PointerDrag { x, y } => {
            wire.touch_with_pointer(POINTER_ID_DIRECT_FINGER, TouchAction::Move, (x, y), source)
        }
        DirectInput::PointerUp { x, y, .. } => {
            wire.touch_with_pointer(POINTER_ID_DIRECT_FINGER, TouchAction::Up, (x, y), source)
        }
        DirectInput::Scroll { x, y, dx, dy, .. } => {
            // A Mac wheel delta in points; Android's wheel goes by notches,
            // about a line each. Content follows the fingers either way.
            let (h, v) = wheel_notches(dx, dy);
            if h == 0.0 && v == 0.0 {
                return Ok(());
            }
            wire.scroll((x, y), source, h, v)
        }
    }
}

/// Viewer wheel points to Android notches: 24 points a notch, content
/// following the fingers as on the Mac.
fn wheel_notches(dx: f64, dy: f64) -> (f32, f32) {
    ((-dx / 24.0) as f32, (dy / 24.0) as f32)
}

/// How far an action got on the live session, which decides whether `adb`
/// may still run it.
#[derive(Debug, PartialEq)]
pub enum PerformOutcome {
    /// Nothing was tried: there is no live session, or the action needs
    /// `adb` (launching apps, URLs, Unicode text, a key with no Android code).
    Unavailable,
    /// Every message was sent.
    Done,
    /// The session failed before the phone got any of the action. `adb` can
    /// run all of it.
    FailedBeforeSend(String),
    /// The session failed after the phone got part of the action. Running it
    /// again through `adb` would repeat that part.
    PartialFailure(String),
    /// The request lacks a parameter. No route can run it.
    Invalid(String),
}

/// Run `req` through the live session of `info`.
pub fn perform(info: &PhoneInfo, req: &ActionRequest) -> PerformOutcome {
    match control(&info.serial) {
        Some(control) => perform_on(control.as_ref(), info.screen_size, req),
        None => PerformOutcome::Unavailable,
    }
}

fn perform_on(wire: &impl Wire, source: (u32, u32), req: &ActionRequest) -> PerformOutcome {
    let source = orient_source(source, wire.video_size());
    let gesture = match Gesture::of(req, source) {
        Ok(Some(gesture)) => gesture,
        Ok(None) => return PerformOutcome::Unavailable,
        Err(e) => return PerformOutcome::Invalid(e),
    };
    let tracked = Tracked {
        wire,
        sent: Cell::new(false),
        finger: Cell::new(None),
    };
    let Err(e) = gesture.run(&tracked, source) else {
        return PerformOutcome::Done;
    };
    if !tracked.sent.get() {
        return PerformOutcome::FailedBeforeSend(e);
    }
    // Lift a finger the action left down. A session that ended takes no more
    // messages, so this reaches the phone only when the failure left it alive.
    if let Some(finger) = tracked.finger.get()
        && let Err(lift_err) = wire.touch(TouchAction::Up, finger.point, finger.source)
    {
        log::debug!("scrcpy: cleanup finger-up after partial failure did not send: {lift_err}");
    }
    PerformOutcome::PartialFailure(e)
}

/// What a request asks of the live session, with every parameter checked
/// before the first message goes out.
#[derive(Debug, PartialEq)]
enum Gesture<'a> {
    Tap((f64, f64)),
    DoubleTap((f64, f64)),
    LongPress((f64, f64), Duration),
    Swipe {
        from: (f64, f64),
        to: (f64, f64),
        duration_ms: u64,
    },
    Key(u32),
    Text(&'a str),
    ClipboardPaste(&'a str),
}

impl<'a> Gesture<'a> {
    /// `Ok(None)` when the action needs `adb`, `Err` when the request lacks
    /// a parameter.
    fn of(req: &'a ActionRequest, source: (u32, u32)) -> Result<Option<Self>, String> {
        let at = |what: &str| {
            req.coordinate
                .ok_or_else(|| format!("coordinate is required for {what}"))
        };
        Ok(Some(match req.kind {
            ActionKind::Tap => Self::Tap(at("tap")?),
            ActionKind::DoubleTap => Self::DoubleTap(at("double_tap")?),
            ActionKind::LongPress => {
                let hold = req.duration_ms.unwrap_or(700).clamp(300, 5000);
                Self::LongPress(at("long_press")?, Duration::from_millis(hold))
            }
            ActionKind::Swipe => {
                let from = req
                    .start_coordinate
                    .ok_or("start_coordinate is required for swipe")?;
                Self::Swipe {
                    from,
                    to: at("swipe")?,
                    duration_ms: req.duration_ms.unwrap_or(300).clamp(50, 5000),
                }
            }
            ActionKind::Scroll => {
                let dir = req
                    .scroll_direction
                    .ok_or("scroll_direction is required for scroll")?;
                let amount = req.scroll_amount.unwrap_or(5);
                let (from, to, duration_ms) = scroll_to_swipe(req.coordinate, dir, amount, source);
                Self::Swipe {
                    from,
                    to,
                    duration_ms,
                }
            }
            ActionKind::Key => {
                let key = req.key.as_deref().ok_or("key is required for key")?;
                // `adb` names what is wrong with a key Android has no code for.
                match PhoneKey::parse(key).and_then(|k| k.android_keycode()) {
                    Some(code) => Self::Key(code),
                    None => return Ok(None),
                }
            }
            ActionKind::Type => {
                let text = req.text.as_deref().ok_or("text is required for type")?;
                if text.is_empty() || proto::injectable_text(text) {
                    Self::Text(text)
                } else {
                    // Validate control chars before returning a gesture so
                    // invalid text fails cleanly instead of falling back to adb.
                    proto::validate_clipboard_text(text)?;
                    Self::ClipboardPaste(text)
                }
            }
            ActionKind::LaunchApp | ActionKind::OpenUrl | ActionKind::ListApps => return Ok(None),
        }))
    }

    fn run(&self, wire: &impl Wire, source: (u32, u32)) -> Result<(), String> {
        match *self {
            Self::Tap(p) => wire.tap(p, source),
            Self::DoubleTap(p) => {
                wire.tap(p, source)?;
                std::thread::sleep(Duration::from_millis(60));
                wire.tap(p, source)
            }
            Self::LongPress(p, hold) => wire.long_press(p, hold, source),
            Self::Swipe {
                from,
                to,
                duration_ms,
            } => wire.swipe(from, to, duration_ms, source),
            Self::Key(code) => wire.key(code),
            Self::Text(text) => wire.text(text),
            Self::ClipboardPaste(text) => wire.paste_text(text),
        }
    }
}

// MARK: Session

/// One running scrcpy server for a phone, from start to teardown.
pub struct Session {
    serial: String,
    port: u16,
    forwarded: bool,
    control: Arc<Control>,
    /// Cloned handle of the control socket so `Drop` can shut it down without
    /// waiting on `control.socket`'s mutex if a write is blocked.
    control_shutdown: TcpStream,
    video: TcpStream,
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    frames: Arc<AtomicU64>,
    child: Option<Child>,
    reader: Option<JoinHandle<()>>,
}

impl Session {
    /// Push the server, start it, connect, and stream
    /// decoded frames to `on_frame` from a reader thread. Blocking (about a
    /// second while `app_process` boots): call off the main thread.
    pub fn start(
        serial: &str,
        on_frame: impl Fn(CVPixelBuffer) + Send + 'static,
    ) -> Result<Session, String> {
        let jar = server_path().ok_or(
            "scrcpy-server is missing; run apps/macos/scripts/scrcpy.sh or set AGENTSCREEN_SCRCPY_SERVER",
        )?;
        push_server(serial, &jar)?;

        let scid = random_scid();
        let socket = proto::socket_name(scid);
        let forward_out = android::adb(
            serial,
            &["forward", "tcp:0", &format!("localabstract:{socket}")],
            Duration::from_secs(5),
        )?;
        let port = parse_tcp0_forward_port(&forward_out)?;
        let mut half = Starting {
            serial: serial.to_string(),
            scid,
            port,
            forwarded: true,
            child: None,
        };
        half.child = Some(spawn_server(serial, scid)?);

        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let mut video = connect_video(addr, &mut half)?;
        let control_socket = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
            .map_err(|e| format!("scrcpy control socket: {e}"))?;
        if let Err(e) = control_socket.set_nodelay(true) {
            log::warn!("scrcpy: failed to enable TCP_NODELAY on control socket for {serial}: {e}");
        }
        control_socket
            .set_write_timeout(Some(CONTROL_WRITE_TIMEOUT))
            .map_err(|e| format!("scrcpy control socket write timeout: {e}"))?;
        let control_shutdown = control_socket
            .try_clone()
            .map_err(|e| format!("scrcpy control socket clone: {e}"))?;
        let control_incoming = control_socket
            .try_clone()
            .map_err(|e| format!("scrcpy control socket clone: {e}"))?;
        // Connected: the tunnel has done its job, as the official client does.
        // If removal fails, `half.forwarded` remains `true` so `Session::drop` retries it.
        half.remove_forward();

        video
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|e| e.to_string())?;
        let mut name = [0u8; DEVICE_NAME_LEN];
        video
            .read_exact(&mut name)
            .map_err(|e| format!("scrcpy device name: {e}"))?;
        let mut codec = [0u8; 4];
        video
            .read_exact(&mut codec)
            .map_err(|e| format!("scrcpy codec: {e}"))?;
        match u32::from_be_bytes(codec) {
            CODEC_H264 => {}
            0 => return Err("the phone disabled the scrcpy video stream".into()),
            1 => return Err("scrcpy could not configure the phone's video encoder".into()),
            other => return Err(format!("scrcpy sent unexpected codec {other:#010x}")),
        }
        let mut header = [0u8; HEADER_LEN];
        video
            .read_exact(&mut header)
            .map_err(|e| format!("scrcpy session header: {e}"))?;
        let Header::Session { width, height, .. } = proto::parse_header(&header) else {
            return Err("scrcpy did not open with a session header".into());
        };
        if width == 0 || height == 0 {
            return Err(format!(
                "scrcpy sent an invalid video size {width}x{height}"
            ));
        }
        video
            .set_read_timeout(None)
            .map_err(|e| format!("scrcpy video socket clear read timeout: {e}"))?;

        let control = Arc::new(Control::new(
            serial.to_string(),
            control_socket,
            (width, height),
        ));
        // The control socket carries device messages (clipboard, ACK_CLIPBOARD);
        // parse them so clipboard pastes synchronize per chunk and EOF ends the session.
        spawn_control_drain(control_incoming, control.clone())?;

        let stop = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(AtomicBool::new(false));
        let frames = Arc::new(AtomicU64::new(0));
        let reader = {
            let video = video.try_clone().map_err(|e| e.to_string())?;
            let control = control.clone();
            let (stop, ended, frames) = (stop.clone(), ended.clone(), frames.clone());
            let name = proto::parse_device_name(&name);
            std::thread::Builder::new()
                .name(format!("scrcpy-video-{serial}"))
                .spawn(move || {
                    let why = read_video(video, &control, &stop, &frames, &on_frame);
                    if !stop.load(Ordering::Relaxed) {
                        log::warn!("scrcpy stream of {name} ({}) ended: {why}", control.serial);
                    }
                    control.mark_dead();
                    ended.store(true, Ordering::Release);
                })
                .map_err(|e| e.to_string())?
        };

        registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(serial.to_string(), Arc::downgrade(&control));
        log::info!("scrcpy stream of {serial} started at {width}x{height}");
        let forwarded = std::mem::take(&mut half.forwarded);
        let child = half.child.take();
        Ok(Session {
            serial: half.serial.clone(),
            port,
            forwarded,
            control,
            control_shutdown,
            video,
            stop,
            ended,
            frames,
            child,
            reader: Some(reader),
        })
    }

    /// Whether the stream stopped by itself (the phone went away, the server
    /// died, or the control socket failed and shut down).
    pub fn ended(&self) -> bool {
        session_ended(&self.ended, &self.control)
    }

    #[cfg(test)]
    pub fn control(&self) -> &Arc<Control> {
        &self.control
    }

    /// Frames decoded so far.
    #[cfg(test)]
    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }
}

impl Drop for Session {
    /// Blocking for up to about a second: drop off the main thread.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.control.mark_dead();
        unregister(&self.control);
        // Closing both sockets ends the server (it stops when the control
        // socket closes) and unblocks the reader and any in-flight write without
        // waiting on `control.socket`'s mutex.
        if let Err(err) = self.video.shutdown(Shutdown::Both)
            && err.kind() != std::io::ErrorKind::NotConnected
        {
            log::debug!("scrcpy: video socket shutdown on {}: {err}", self.serial);
        }
        if let Err(err) = self.control_shutdown.shutdown(Shutdown::Both)
            && err.kind() != std::io::ErrorKind::NotConnected
        {
            log::debug!("scrcpy: control socket shutdown on {}: {err}", self.serial);
        }
        if let Some(reader) = self.reader.take()
            && reader.join().is_err()
        {
            log::warn!(
                "scrcpy: video reader thread of {} panicked during teardown",
                self.serial
            );
        }
        if let Some(child) = self.child.take() {
            reap(child, Duration::from_millis(1500));
        }
        if self.forwarded && !remove_forward(&self.serial, self.port) {
            log::warn!(
                "scrcpy: leftover adb forward tcp:{} on {} could not be removed",
                self.port,
                self.serial
            );
        }
        log::info!(
            "scrcpy stream of {} stopped after {} frames",
            self.serial,
            self.frames.load(Ordering::Relaxed)
        );
    }
}

fn spawn_control_drain(incoming: TcpStream, control: Arc<Control>) -> Result<(), String> {
    std::thread::Builder::new()
        .name(format!("scrcpy-control-drain-{}", control.serial))
        .spawn(move || drain_control(incoming, control))
        .map(|_| ())
        .map_err(|e| format!("could not spawn scrcpy control drain thread: {e}"))
}

fn drain_control(mut incoming: TcpStream, control: Arc<Control>) {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    'read: loop {
        match incoming.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                loop {
                    match proto::deserialize_device_msg(&buf) {
                        proto::DeviceMsgParse::Message { msg, consumed } => {
                            if let proto::DeviceMsg::AckClipboard(seq) = msg {
                                control.ack_sync.ack(seq);
                            }
                            buf.drain(..consumed);
                        }
                        proto::DeviceMsgParse::Incomplete => break,
                        proto::DeviceMsgParse::Invalid(why) => {
                            log::warn!(
                                "scrcpy control device message framing error on {}: {why}; ending session",
                                control.serial
                            );
                            break 'read;
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                if control.is_alive() {
                    log::warn!(
                        "scrcpy control socket read error on {}: {e}",
                        control.serial
                    );
                }
                break;
            }
        }
    }
    control.mark_dead();
}

fn session_ended(video_ended: &AtomicBool, control: &Control) -> bool {
    video_ended.load(Ordering::Acquire) || !control.is_alive()
}

/// What a session holds before it is complete, so an early return still
/// stops the server and removes the tunnel.
struct Starting {
    serial: String,
    scid: u32,
    port: u16,
    forwarded: bool,
    child: Option<Child>,
}

impl Starting {
    fn remove_forward(&mut self) {
        if self.forwarded && remove_forward(&self.serial, self.port) {
            self.forwarded = false;
        }
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            reap(child, Duration::ZERO);
            // Killing local `adb shell` without a PTY does not deliver SIGHUP
            // to `app_process` blocked in `accept()` on the phone; clean up
            // any orphaned server for this exact `scid` on best effort.
            kill_remote_server(&self.serial, self.scid);
        }
        self.remove_forward();
    }
}

fn kill_remote_server(serial: &str, scid: u32) {
    let pattern = format!("scid={scid:08x}");
    if let Err(err) = android::adb(
        serial,
        &["shell", "pkill", "-f", &pattern],
        Duration::from_secs(2),
    ) {
        // `pkill` exits with status 1 when the remote server already stopped.
        if err.contains("exit status: 1") {
            log::debug!("scrcpy: remote cleanup pkill {pattern} on {serial}: {err}");
        } else {
            log::warn!("scrcpy: remote cleanup pkill {pattern} on {serial} failed: {err}");
        }
    }
}

fn remove_forward(serial: &str, port: u16) -> bool {
    match android::adb(
        serial,
        &["forward", "--remove", &format!("tcp:{port}")],
        Duration::from_secs(3),
    ) {
        Ok(_) => true,
        Err(e) => {
            log::warn!("scrcpy: adb forward --remove tcp:{port} on {serial} failed: {e}");
            false
        }
    }
}

/// Parse the kernel-assigned host port printed by `adb forward tcp:0 ...`.
fn parse_tcp0_forward_port(stdout: &[u8]) -> Result<u16, String> {
    let text = String::from_utf8_lossy(stdout);
    for line in text.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('*') {
            continue;
        }
        if let Ok(port) = trimmed.parse::<u16>()
            && port > 0
        {
            return Ok(port);
        }
        return Err(format!(
            "unexpected adb forward tcp:0 output: {:?}",
            text.trim()
        ));
    }
    Err("adb forward tcp:0 returned no port".into())
}

/// Wait up to `grace` for the server's `adb shell` to exit, then kill it.
fn reap(mut child: Child, grace: Duration) {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if started.elapsed() < grace => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => break,
            Err(err) => {
                log::warn!("scrcpy: failed to poll adb shell child during reap: {err}");
                break;
            }
        }
    }
    if let Err(err) = child.kill()
        && err.kind() != std::io::ErrorKind::InvalidInput
    {
        log::warn!("scrcpy: failed to kill adb shell child: {err}");
    }
    if let Err(err) = child.wait() {
        log::warn!("scrcpy: failed to wait on adb shell child: {err}");
    }
}

/// Push the server for this session. It unlinks its own file once it starts
/// (its `cleanup`), so a size check would always miss: pushing the 734 KB
/// file takes 20 to 30 ms, less than the `stat` round trip that would check.
fn push_server(serial: &str, jar: &std::path::Path) -> Result<(), String> {
    let jar = jar.to_string_lossy();
    android::adb(serial, &["push", &jar, DEVICE_JAR], Duration::from_secs(30))
        .map(|_| ())
        .map_err(|e| format!("could not push scrcpy-server to {serial}: {e}"))
}

fn spawn_server(serial: &str, scid: u32) -> Result<Child, String> {
    let adb = android::adb_path().ok_or("adb not found")?;
    let mut child = Command::new(adb)
        .args(["-s", serial, "shell"])
        .arg(format!("CLASSPATH={DEVICE_JAR}"))
        .args(["app_process", "/", "com.genymobile.scrcpy.Server"])
        .args(proto::server_args(scid, MAX_SIZE, BIT_RATE))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start scrcpy-server: {e}"))?;
    // The server logs warnings and errors; keep them in the app's log.
    for pipe in [
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    ]
    .into_iter()
    .flatten()
    {
        let serial = serial.to_string();
        if let Err(err) = std::thread::Builder::new()
            .name("scrcpy-server-log".into())
            .spawn(move || {
                for line in BufReader::new(pipe).lines() {
                    match line {
                        Ok(line) => {
                            let line = line.trim();
                            if !line.is_empty() {
                                log::warn!("scrcpy-server {serial}: {line}");
                            }
                        }
                        Err(err) => {
                            log::debug!("scrcpy-server {serial} log pipe read error: {err}");
                            break;
                        }
                    }
                }
            })
        {
            reap(child, Duration::ZERO);
            return Err(format!("could not spawn scrcpy-server log reader: {err}"));
        }
    }
    Ok(child)
}

/// Connect the video socket. The tunnel accepts before the server listens,
/// so a connection counts once the server's dummy byte arrives.
fn connect_video(addr: SocketAddr, half: &mut Starting) -> Result<TcpStream, String> {
    connect_video_with(addr, Instant::now() + CONNECT_DEADLINE, || {
        if let Some(child) = half.child.as_mut() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    return Err(format!("scrcpy-server exited before listening ({status})"));
                }
                Ok(None) => {}
                Err(err) => {
                    return Err(format!("failed to poll scrcpy-server process: {err}"));
                }
            }
        }
        Ok(())
    })
}

fn connect_video_with(
    addr: SocketAddr,
    deadline: Instant,
    mut check_child: impl FnMut() -> Result<(), String>,
) -> Result<TcpStream, String> {
    loop {
        check_child()?;
        let Some(remaining) = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
        else {
            return Err("scrcpy-server did not start listening in time".into());
        };
        match TcpStream::connect_timeout(&addr, remaining.min(Duration::from_millis(500))) {
            Ok(mut s) => {
                // Once accepted, keep THIS socket across read timeouts so we
                // never open a second connection that `scrcpy-server` would
                // mistake for the control socket. Retry with a new connection
                // only when ADB closes or resets the tunnel before the server listens.
                loop {
                    check_child()?;
                    let Some(rem) = deadline
                        .checked_duration_since(Instant::now())
                        .filter(|d| !d.is_zero())
                    else {
                        return Err("scrcpy-server did not send dummy byte in time".into());
                    };
                    s.set_read_timeout(Some(rem.min(Duration::from_millis(200))))
                        .map_err(|e| format!("scrcpy video socket read timeout: {e}"))?;
                    let mut byte = [0u8; 1];
                    match s.read(&mut byte) {
                        Ok(1) => return Ok(s),
                        Ok(0) => break,
                        Ok(_) => unreachable!(),
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::WouldBlock
                                    | std::io::ErrorKind::TimedOut
                                    | std::io::ErrorKind::Interrupted
                            ) =>
                        {
                            continue;
                        }
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::ConnectionReset
                                    | std::io::ErrorKind::ConnectionAborted
                                    | std::io::ErrorKind::BrokenPipe
                            ) =>
                        {
                            break;
                        }
                        Err(e) => return Err(format!("scrcpy video socket read: {e}")),
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionRefused
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::WouldBlock
                ) => {}
            Err(e) => return Err(format!("scrcpy video socket connect: {e}")),
        }
        check_child()?;
        if Instant::now() >= deadline {
            return Err("scrcpy-server did not start listening in time".into());
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

/// Read packets until the stream ends; returns why it ended.
fn read_video(
    video: TcpStream,
    control: &Control,
    stop: &AtomicBool,
    frames: &AtomicU64,
    on_frame: &dyn Fn(CVPixelBuffer),
) -> String {
    let mut video = BufReader::with_capacity(64 * 1024, video);
    let mut decoder = match Decoder::new() {
        Ok(d) => d,
        Err(e) => return e,
    };
    let mut header = [0u8; HEADER_LEN];
    let mut packet = Vec::with_capacity(256 * 1024);
    let mut avcc = Vec::with_capacity(256 * 1024);
    let mut param_sets = proto::ParameterSets::new();
    let mut resync = proto::KeyframeResync::default();
    let mut configured = false;
    let mut errors = 0u32;
    while !stop.load(Ordering::Relaxed) {
        if let Err(e) = video.read_exact(&mut header) {
            return format!("read: {e}");
        }
        match proto::parse_header(&header) {
            Header::Session { width, height, .. } => {
                if width > 0 && height > 0 {
                    control.set_video_size((width, height));
                } else {
                    log::warn!(
                        "scrcpy: ignoring invalid session frame size {width}x{height} on {}",
                        control.serial
                    );
                }
                param_sets.reset();
                configured = false;
                resync.arm();
            }
            Header::Packet {
                config,
                key_frame,
                len,
                ..
            } => {
                if len == 0 || len > MAX_PACKET {
                    return format!("invalid packet length {len}");
                }
                packet.resize(len as usize, 0);
                if let Err(e) = video.read_exact(&mut packet) {
                    return format!("read: {e}");
                }
                let (param_changed, has_idr) =
                    proto::parse_annex_b_frame_into(&mut param_sets, &packet, &mut avcc);
                if param_changed && let Some((sps, pps)) = param_sets.pair() {
                    match decoder.configure(sps, pps) {
                        Ok(()) => configured = true,
                        Err(status) => {
                            configured = false;
                            param_sets.reset();
                            errors += 1;
                            log::warn!("H.264 decoder setup failed ({status}), {errors} in a row");
                            if errors >= MAX_DECODE_ERRORS {
                                return format!(
                                    "H.264 decoder setup failed {errors} times in a row ({status})"
                                );
                            }
                            resync.arm();
                            if let Err(reset_err) = control.reset_video() {
                                log::warn!(
                                    "scrcpy: reset_video after decoder setup error failed on {}: {reset_err}",
                                    control.serial
                                );
                                return format!(
                                    "H.264 decoder setup failed ({status}) and reset_video failed: {reset_err}"
                                );
                            }
                        }
                    }
                }
                if config {
                    continue;
                }
                let is_key_frame = key_frame || has_idr;
                if !configured {
                    if resync.is_awaiting() && !is_key_frame {
                        match resync.on_packet(false) {
                            proto::ResyncAction::Skip => continue,
                            proto::ResyncAction::Exhausted => {
                                return format!(
                                    "H.264 decoder stayed unconfigured without a key frame for {} packets",
                                    resync.skipped()
                                );
                            }
                            proto::ResyncAction::Decode => {}
                        }
                    }
                    errors += 1;
                    if errors >= MAX_DECODE_ERRORS {
                        return format!("H.264 decoder stayed unconfigured for {errors} packets");
                    }
                    continue;
                }
                match resync.on_packet(is_key_frame) {
                    proto::ResyncAction::Skip => continue,
                    proto::ResyncAction::Exhausted => {
                        return format!(
                            "H.264 decoder received {} non-key frames without a key frame",
                            resync.skipped()
                        );
                    }
                    proto::ResyncAction::Decode => {}
                }
                if avcc.is_empty() {
                    continue;
                }
                match decoder.decode(&avcc) {
                    Ok(Some(frame)) => {
                        errors = 0;
                        frames.fetch_add(1, Ordering::Relaxed);
                        on_frame(frame);
                    }
                    Ok(None) => {}
                    Err(status) => {
                        errors += 1;
                        if errors == 1 || errors.is_power_of_two() {
                            log::warn!("H.264 decode failed ({status}), {errors} in a row");
                        }
                        // A new key frame resynchronizes the decoder; persistent
                        // failures end the session so polling takes over.
                        if errors >= MAX_DECODE_ERRORS {
                            return format!(
                                "H.264 decode failed {errors} times in a row (last {status})"
                            );
                        }
                        if status == VT_INVALID_SESSION || errors == 3 {
                            resync.arm();
                            if let Err(reset_err) = control.reset_video() {
                                log::warn!(
                                    "scrcpy: reset_video after decode error ({status}) failed on {}: {reset_err}",
                                    control.serial
                                );
                                return format!(
                                    "H.264 decode failed ({status}) and reset_video failed: {reset_err}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    "stopped".into()
}

fn random_scid() -> u32 {
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default(),
    );
    h.write_u32(std::process::id());
    (h.finish() as u32) & 0x7fff_ffff
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_follows_the_fingers() {
        // Fingers moving down on the trackpad (positive dy) reveal content
        // above: Android's positive vertical scroll.
        assert_eq!(wheel_notches(0.0, 48.0), (-0.0, 2.0));
        assert_eq!(wheel_notches(24.0, 0.0), (-1.0, 0.0));
    }

    #[test]
    fn scids_are_31_bit() {
        for _ in 0..64 {
            assert!(random_scid() <= 0x7fff_ffff);
        }
    }

    const SCREEN: (u32, u32) = (1080, 2400);
    const TOUCH_UP: u8 = TouchAction::Up as u8;

    /// A wire that refuses its `fail_at`th message, counted from 1 (0 takes
    /// them all). `ends` refuses every later one too, as a session that ended
    /// does.
    struct TestWire {
        fail_at: usize,
        ends: bool,
        video: (u32, u32),
        attempts: Cell<usize>,
        sent: std::cell::RefCell<Vec<Vec<u8>>>,
    }

    impl TestWire {
        fn failing_at(fail_at: usize) -> Self {
            Self {
                fail_at,
                ends: true,
                video: SCREEN,
                attempts: Cell::new(0),
                sent: Default::default(),
            }
        }

        fn with_video(video: (u32, u32)) -> Self {
            Self {
                video,
                ..Self::failing_at(0)
            }
        }

        fn sent(&self) -> usize {
            self.sent.borrow().len()
        }
    }

    impl Wire for TestWire {
        fn send(&self, msg: &[u8]) -> Result<(), String> {
            let n = self.attempts.get() + 1;
            self.attempts.set(n);
            if self.fail_at != 0 && (n == self.fail_at || (self.ends && n > self.fail_at)) {
                return Err("test wire refused the message".into());
            }
            self.sent.borrow_mut().push(msg.to_vec());
            Ok(())
        }

        fn video_size(&self) -> (u32, u32) {
            self.video
        }
    }

    fn request(kind: ActionKind) -> ActionRequest {
        ActionRequest {
            kind,
            coordinate: None,
            start_coordinate: None,
            duration_ms: None,
            scroll_direction: None,
            scroll_amount: None,
            text: None,
            key: None,
            app: None,
            url: None,
            screenshot: false,
        }
    }

    /// One complete request of each kind the live session runs, with the
    /// number of messages it takes.
    fn complete_requests() -> Vec<(ActionRequest, usize)> {
        use agent_screen_model::phone::ScrollDirection;
        let at = Some((540.0, 1200.0));
        let swipe_messages =
            |ms| proto::swipe_points((0.0, 0.0), (1.0, 1.0), ms, SWIPE_STEP_MS).len() + 1;
        let scroll_ms = scroll_to_swipe(at, ScrollDirection::Down, 1, SCREEN).2;
        vec![
            (
                ActionRequest {
                    coordinate: at,
                    ..request(ActionKind::Tap)
                },
                2,
            ),
            (
                ActionRequest {
                    coordinate: at,
                    ..request(ActionKind::DoubleTap)
                },
                4,
            ),
            (
                ActionRequest {
                    coordinate: at,
                    duration_ms: Some(300),
                    ..request(ActionKind::LongPress)
                },
                2,
            ),
            (
                ActionRequest {
                    start_coordinate: Some((540.0, 1800.0)),
                    coordinate: at,
                    duration_ms: Some(50),
                    ..request(ActionKind::Swipe)
                },
                swipe_messages(50),
            ),
            (
                ActionRequest {
                    coordinate: at,
                    scroll_direction: Some(ScrollDirection::Down),
                    scroll_amount: Some(1),
                    ..request(ActionKind::Scroll)
                },
                swipe_messages(scroll_ms),
            ),
            (
                ActionRequest {
                    key: Some("home".into()),
                    ..request(ActionKind::Key)
                },
                2,
            ),
            (
                ActionRequest {
                    text: Some("x".repeat(650)),
                    ..request(ActionKind::Type)
                },
                3,
            ),
        ]
    }

    #[test]
    fn an_action_whose_messages_all_go_out_is_done() {
        for (req, messages) in complete_requests() {
            let wire = TestWire::failing_at(0);
            assert_eq!(
                perform_on(&wire, SCREEN, &req),
                PerformOutcome::Done,
                "{:?}",
                req.kind
            );
            assert_eq!(wire.sent(), messages, "{:?}", req.kind);
        }
    }

    #[test]
    fn a_failure_on_the_first_message_leaves_the_action_to_adb() {
        for (req, _) in complete_requests() {
            let wire = TestWire::failing_at(1);
            assert!(
                matches!(
                    perform_on(&wire, SCREEN, &req),
                    PerformOutcome::FailedBeforeSend(_)
                ),
                "{:?}",
                req.kind
            );
            assert_eq!(wire.sent(), 0, "{:?}", req.kind);
        }
    }

    #[test]
    fn a_failure_after_the_first_message_is_partial() {
        for (req, messages) in complete_requests() {
            for fail_at in [2, messages] {
                let wire = TestWire::failing_at(fail_at);
                assert!(
                    matches!(
                        perform_on(&wire, SCREEN, &req),
                        PerformOutcome::PartialFailure(_)
                    ),
                    "{:?} failing at message {fail_at}",
                    req.kind
                );
                assert_eq!(wire.sent(), fail_at - 1, "{:?}", req.kind);
            }
        }
    }

    #[test]
    fn text_over_one_message_fails_partway_between_chunks() {
        let req = ActionRequest {
            text: Some("x".repeat(301)),
            ..request(ActionKind::Type)
        };
        let wire = TestWire::failing_at(2);
        assert!(matches!(
            perform_on(&wire, SCREEN, &req),
            PerformOutcome::PartialFailure(_)
        ));
        assert_eq!(
            *wire.sent.borrow(),
            vec![proto::inject_text(&"x".repeat(300))]
        );
    }

    #[test]
    fn a_request_missing_a_parameter_is_invalid_and_sends_nothing() {
        use agent_screen_model::phone::ScrollDirection;
        let cases = [
            (request(ActionKind::Tap), "coordinate is required for tap"),
            (
                request(ActionKind::DoubleTap),
                "coordinate is required for double_tap",
            ),
            (
                request(ActionKind::LongPress),
                "coordinate is required for long_press",
            ),
            (
                ActionRequest {
                    coordinate: Some((1.0, 1.0)),
                    ..request(ActionKind::Swipe)
                },
                "start_coordinate is required for swipe",
            ),
            (
                ActionRequest {
                    start_coordinate: Some((1.0, 1.0)),
                    ..request(ActionKind::Swipe)
                },
                "coordinate is required for swipe",
            ),
            (
                ActionRequest {
                    scroll_amount: Some(3),
                    ..request(ActionKind::Scroll)
                },
                "scroll_direction is required for scroll",
            ),
            (request(ActionKind::Key), "key is required for key"),
            (request(ActionKind::Type), "text is required for type"),
        ];
        for (req, why) in cases {
            let wire = TestWire::failing_at(0);
            assert_eq!(
                perform_on(&wire, SCREEN, &req),
                PerformOutcome::Invalid(why.into())
            );
            assert_eq!(wire.attempts.get(), 0, "{why}");
        }
        // Scroll takes the screen's middle when it has no coordinate.
        let scroll = ActionRequest {
            scroll_direction: Some(ScrollDirection::Up),
            scroll_amount: Some(1),
            ..request(ActionKind::Scroll)
        };
        assert_eq!(
            perform_on(&TestWire::failing_at(0), SCREEN, &scroll),
            PerformOutcome::Done
        );
    }

    #[test]
    fn actions_only_adb_runs_are_unavailable() {
        let cases = [
            request(ActionKind::LaunchApp),
            request(ActionKind::OpenUrl),
            request(ActionKind::ListApps),
            ActionRequest {
                key: Some("no_such_key".into()),
                ..request(ActionKind::Key)
            },
        ];
        for req in cases {
            let wire = TestWire::failing_at(0);
            assert_eq!(
                perform_on(&wire, SCREEN, &req),
                PerformOutcome::Unavailable,
                "{:?}",
                req.kind
            );
            assert_eq!(wire.attempts.get(), 0, "{:?}", req.kind);
        }
    }

    #[test]
    fn unicode_text_uses_scrcpy_clipboard_paste() {
        let wire = TestWire::failing_at(0);
        let req = ActionRequest {
            text: Some("你好，世界".into()),
            ..request(ActionKind::Type)
        };
        assert_eq!(perform_on(&wire, SCREEN, &req), PerformOutcome::Done);
        assert_eq!(
            *wire.sent.borrow(),
            vec![proto::set_clipboard(
                proto::CLIPBOARD_SEQUENCE_INVALID,
                true,
                "你好，世界"
            )]
        );

        let bad = ActionRequest {
            text: Some("bad\u{0000}nul".into()),
            ..request(ActionKind::Type)
        };
        assert!(matches!(
            perform_on(&TestWire::failing_at(0), SCREEN, &bad),
            PerformOutcome::Invalid(_)
        ));
    }

    #[test]
    fn a_finger_left_down_lifts_when_the_wire_still_takes_messages() {
        let long_press = ActionRequest {
            coordinate: Some((540.0, 1200.0)),
            duration_ms: Some(300),
            ..request(ActionKind::LongPress)
        };
        // The lift fails once and the session lives: one more lift goes out.
        let wire = TestWire {
            ends: false,
            ..TestWire::failing_at(2)
        };
        assert!(matches!(
            perform_on(&wire, SCREEN, &long_press),
            PerformOutcome::PartialFailure(_)
        ));
        let actions: Vec<u8> = wire.sent.borrow().iter().map(|m| m[1]).collect();
        assert_eq!(actions, vec![TouchAction::Down as u8, TOUCH_UP]);

        // A session that ended takes nothing more.
        let wire = TestWire::failing_at(2);
        assert!(matches!(
            perform_on(&wire, SCREEN, &long_press),
            PerformOutcome::PartialFailure(_)
        ));
        assert_eq!(wire.sent(), 1);

        // Between a double tap's taps no finger is down: nothing to lift.
        let double_tap = ActionRequest {
            coordinate: Some((540.0, 1200.0)),
            ..request(ActionKind::DoubleTap)
        };
        let wire = TestWire {
            ends: false,
            ..TestWire::failing_at(3)
        };
        assert!(matches!(
            perform_on(&wire, SCREEN, &double_tap),
            PerformOutcome::PartialFailure(_)
        ));
        assert_eq!(wire.sent(), 2);
    }

    #[test]
    fn a_failed_control_write_shuts_down_the_socket_and_checks_alive_under_lock() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).expect("connect loopback");
        let (mut peer, _) = listener.accept().expect("accept loopback");
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

        let control = Control::new("test-serial".into(), client, (1080, 2400));
        let video_ended = AtomicBool::new(false);
        assert!(!session_ended(&video_ended, &control));

        // First writer sends a partial frame prefix onto the loopback stream,
        // then fails with a write timeout. `std::sync::Mutex` is non-reentrant,
        // so `WouldBlock` inside `check_alive` proves the liveness check runs
        // strictly while `control.socket` is locked (zero scheduler timing).
        let mut first_checked_under_lock = false;
        let r1 = control.send_with(
            b"PARTIAL",
            |c| {
                first_checked_under_lock = matches!(
                    c.socket.try_lock(),
                    Err(std::sync::TryLockError::WouldBlock)
                );
                c.is_alive()
            },
            |socket, msg| {
                socket.write_all(msg)?;
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "simulated write timeout after partial prefix",
                ))
            },
        );
        assert!(
            first_checked_under_lock,
            "is_alive must run while control.socket is locked"
        );
        assert!(r1.is_err(), "partial write should fail on timeout");
        assert!(!control.is_alive());
        assert!(
            session_ended(&video_ended, &control),
            "control failure must mark the session ended so the supervisor restarts it"
        );

        // Any writer entering after (or queued behind) the failed write checks
        // `is_alive` under `control.socket`, sees `false`, and writes nothing.
        let mut second_checked_under_lock = false;
        let mut second_wrote = false;
        let r2 = control.send_with(
            b"TAIL",
            |c| {
                second_checked_under_lock = matches!(
                    c.socket.try_lock(),
                    Err(std::sync::TryLockError::WouldBlock)
                );
                c.is_alive()
            },
            |socket, msg| {
                second_wrote = true;
                socket.write_all(msg)
            },
        );
        assert!(
            second_checked_under_lock,
            "follow-up is_alive check must run under control.socket lock"
        );
        assert!(!second_wrote, "follow-up writer must not touch the socket");
        assert_eq!(r2, Err("the scrcpy session ended".into()));

        // `peer` must hit EOF (proving `Control::send` shut down the socket
        // while `control` is still alive) with only the truncated prefix.
        let mut received = Vec::new();
        peer.read_to_end(&mut received)
            .expect("peer should see EOF from socket shutdown");
        assert_eq!(
            received, b"PARTIAL",
            "follow-up writer bytes must not land after a partial control write"
        );
    }

    #[test]
    fn landscape_scroll_centers_on_video_frame() {
        use agent_screen_model::phone::ScrollDirection;

        // Portrait `wm size` (1080x2400) while phone is rotated landscape (1080x488).
        let wire = TestWire::with_video((1080, 488));
        let req = ActionRequest {
            scroll_direction: Some(ScrollDirection::Down),
            scroll_amount: Some(5),
            ..request(ActionKind::Scroll)
        };
        assert_eq!(perform_on(&wire, (1080, 2400), &req), PerformOutcome::Done);
        let msgs = wire.sent.borrow();
        assert!(msgs.len() >= 2);
        let decode_pos = |m: &[u8]| {
            let x = i32::from_be_bytes([m[10], m[11], m[12], m[13]]);
            let y = i32::from_be_bytes([m[14], m[15], m[16], m[17]]);
            let w = u16::from_be_bytes([m[18], m[19]]);
            let h = u16::from_be_bytes([m[20], m[21]]);
            (x, y, w, h)
        };
        let (dx, dy, dw, dh) = decode_pos(msgs.first().unwrap());
        let (ux, uy, uw, uh) = decode_pos(msgs.last().unwrap());
        assert_eq!((dw, dh), (1080, 488));
        assert_eq!((uw, uh), (1080, 488));
        // Centered horizontally at 540 (not 243) and safely above the bottom gesture bar (not 487).
        assert_eq!(dx, 540);
        assert_eq!(ux, 540);
        assert!(
            (260..=360).contains(&dy),
            "expected centered start y in landscape, got {dy}"
        );
        assert!(
            (120..=240).contains(&uy),
            "expected centered end y in landscape, got {uy}"
        );
        assert!(uy < dy);
        // Zero source dimensions fall back to live video size.
        assert_eq!(orient_source((0, 0), (1080, 488)), (1080, 488));
    }

    #[test]
    fn direct_and_agent_touches_use_distinct_pointer_ids() {
        let wire = TestWire::failing_at(0);
        dispatch_direct_on(
            &wire,
            SCREEN,
            DirectInput::PointerDown {
                x: 200.0,
                y: 400.0,
                click_count: 1,
            },
        )
        .unwrap();
        dispatch_direct_on(
            &wire,
            SCREEN,
            DirectInput::PointerDrag { x: 220.0, y: 420.0 },
        )
        .unwrap();
        dispatch_direct_on(
            &wire,
            SCREEN,
            DirectInput::PointerUp {
                x: 220.0,
                y: 420.0,
                click_count: 1,
            },
        )
        .unwrap();
        let tap = ActionRequest {
            coordinate: Some((540.0, 1200.0)),
            ..request(ActionKind::Tap)
        };
        assert_eq!(perform_on(&wire, SCREEN, &tap), PerformOutcome::Done);

        let msgs = wire.sent.borrow();
        assert_eq!(msgs.len(), 5);
        let ptr_id = |m: &[u8]| u64::from_be_bytes(m[2..10].try_into().unwrap());
        let direct_ids: Vec<u64> = msgs[..3].iter().map(|m| ptr_id(m)).collect();
        let agent_ids: Vec<u64> = msgs[3..].iter().map(|m| ptr_id(m)).collect();
        assert_eq!(direct_ids, vec![POINTER_ID_DIRECT_FINGER; 3]);
        assert_eq!(agent_ids, vec![POINTER_ID_AGENT_FINGER; 2]);
        assert_ne!(POINTER_ID_DIRECT_FINGER, POINTER_ID_AGENT_FINGER);
        assert_ne!(POINTER_ID_DIRECT_FINGER, proto::POINTER_ID_MOUSE);
        assert_ne!(POINTER_ID_AGENT_FINGER, proto::POINTER_ID_MOUSE);
    }

    #[test]
    fn parse_tcp0_forward_port() {
        assert_eq!(super::parse_tcp0_forward_port(b"54321\n"), Ok(54321));
        assert_eq!(super::parse_tcp0_forward_port(b"  49152 \r\n"), Ok(49152));
        assert_eq!(
            super::parse_tcp0_forward_port(b"* daemon started successfully\n61234\n"),
            Ok(61234)
        );
        assert!(super::parse_tcp0_forward_port(b"0\n").is_err());
        assert!(super::parse_tcp0_forward_port(b"").is_err());
        assert!(super::parse_tcp0_forward_port(b"error: cannot bind listener\n").is_err());
        assert!(super::parse_tcp0_forward_port(b"70000\n").is_err());
    }

    #[test]
    fn connect_video_retries_eof_not_timeout() {
        use std::sync::atomic::AtomicUsize;

        // 1. Immediate EOF (ADB accepted before server listened) retries and succeeds.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_bg = accepts.clone();
        let server = std::thread::spawn(move || {
            let (first, _) = listener.accept().unwrap();
            accepts_bg.fetch_add(1, Ordering::SeqCst);
            drop(first);
            let (mut second, _) = listener.accept().unwrap();
            accepts_bg.fetch_add(1, Ordering::SeqCst);
            second.write_all(&[0u8]).unwrap();
        });
        let stream =
            connect_video_with(addr, Instant::now() + Duration::from_secs(3), || Ok(())).unwrap();
        drop(stream);
        server.join().unwrap();
        assert_eq!(accepts.load(Ordering::SeqCst), 2);

        // 2. Slow dummy byte (> 200ms inner read timeout) stays on the SAME socket.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_bg = accepts.clone();
        let server = std::thread::spawn(move || {
            let (mut first, _) = listener.accept().unwrap();
            accepts_bg.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(320));
            first.write_all(&[0u8]).unwrap();
        });
        let stream =
            connect_video_with(addr, Instant::now() + Duration::from_secs(3), || Ok(())).unwrap();
        drop(stream);
        server.join().unwrap();
        assert_eq!(accepts.load(Ordering::SeqCst), 1);

        // 3. Stalled dummy byte hits deadline WITHOUT opening a second connection.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let accepts = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let (accepts_bg, done_bg) = (accepts.clone(), done.clone());
        let server = std::thread::spawn(move || {
            let mut held = Vec::new();
            while !done_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((s, _)) => {
                        accepts_bg.fetch_add(1, Ordering::SeqCst);
                        held.push(s);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        let res = connect_video_with(addr, Instant::now() + Duration::from_millis(450), || Ok(()));
        done.store(true, Ordering::Relaxed);
        server.join().unwrap();
        assert!(res.is_err());
        assert_eq!(accepts.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn paste_text_waits_for_ack_per_chunk() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();

        let incoming = client.try_clone().unwrap();
        let control = Arc::new(Control::new("test-serial".into(), client, SCREEN));
        spawn_control_drain(incoming, control.clone()).unwrap();

        // 36,000 UTF-8 bytes splits into two <= 32 KiB chunks.
        let text = "你".repeat(12_000);
        let expected = text.clone();
        let control_bg = control.clone();
        let sender = std::thread::spawn(move || control_bg.paste_text(&text));

        let read_set_clipboard = |sock: &mut TcpStream| -> (u64, bool, Vec<u8>) {
            let mut hdr = [0u8; 14];
            sock.read_exact(&mut hdr).unwrap();
            assert_eq!(hdr[0], 9, "expected MSG_SET_CLIPBOARD");
            let seq = u64::from_be_bytes(hdr[1..9].try_into().unwrap());
            let paste = hdr[9] != 0;
            let len = u32::from_be_bytes(hdr[10..14].try_into().unwrap()) as usize;
            assert!(len <= proto::SET_CLIPBOARD_CHUNK_LEN);
            let mut body = vec![0u8; len];
            sock.read_exact(&mut body).unwrap();
            (seq, paste, body)
        };

        let (seq1, paste1, body1) = read_set_clipboard(&mut peer);
        assert_eq!(seq1, 1);
        assert!(paste1);

        // Chunk 2 must NOT arrive before ACK_CLIPBOARD(1).
        peer.set_read_timeout(Some(Duration::from_millis(120)))
            .unwrap();
        let mut probe = [0u8; 1];
        assert!(
            matches!(
                peer.read(&mut probe),
                Err(ref e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    )
            ),
            "second clipboard chunk must wait for ACK_CLIPBOARD(1)"
        );

        // Send an unrelated clipboard device message (type 0) followed by ACK_CLIPBOARD(1).
        let mut reply1 = vec![proto::DEVICE_MSG_TYPE_CLIPBOARD];
        reply1.extend_from_slice(&4u32.to_be_bytes());
        reply1.extend_from_slice(b"prev");
        reply1.push(proto::DEVICE_MSG_TYPE_ACK_CLIPBOARD);
        reply1.extend_from_slice(&seq1.to_be_bytes());
        peer.write_all(&reply1).unwrap();

        peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let (seq2, paste2, body2) = read_set_clipboard(&mut peer);
        assert_eq!(seq2, 2);
        assert!(paste2);

        let mut reply2 = vec![proto::DEVICE_MSG_TYPE_ACK_CLIPBOARD];
        reply2.extend_from_slice(&seq2.to_be_bytes());
        peer.write_all(&reply2).unwrap();

        sender.join().unwrap().expect("paste_text should succeed");
        let combined = format!(
            "{}{}",
            String::from_utf8(body1).unwrap(),
            String::from_utf8(body2).unwrap()
        );
        assert_eq!(combined, expected);
        drop(peer);
    }

    #[test]
    fn control_eof_marks_session_ended() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (peer, _) = listener.accept().unwrap();

        let incoming = client.try_clone().unwrap();
        let control = Arc::new(Control::new("test-serial".into(), client, SCREEN));
        spawn_control_drain(incoming, control.clone()).unwrap();

        let video_ended = AtomicBool::new(false);
        assert!(control.is_alive());
        assert!(!session_ended(&video_ended, &control));

        // Closing the server end triggers EOF on `scrcpy-control-drain`.
        drop(peer);
        let deadline = Instant::now() + Duration::from_secs(2);
        while control.is_alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!control.is_alive());
        assert!(session_ended(&video_ended, &control));
        // Waiting on AckSync after control EOF must fail immediately rather than timing out.
        let started = Instant::now();
        assert!(control.ack_sync.wait(1, Duration::from_secs(2)).is_err());
        assert!(started.elapsed() < Duration::from_millis(200));
    }

    /// Streams each phone in `AGENTSCREEN_SCRCPY_SERIALS` (comma-separated),
    /// measures frame rate and input latency, and checks the teardown:
    /// `AGENTSCREEN_SCRCPY_SERIALS=8C9X1L66Y,emulator-5640 cargo test -p
    /// agent-screen scrcpy::tests::live -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs connected Android phones"]
    fn live() {
        let Ok(serials) = std::env::var("AGENTSCREEN_SCRCPY_SERIALS") else {
            eprintln!("SKIP AGENTSCREEN_SCRCPY_SERIALS is not set");
            return;
        };
        for serial in serials.split(',').filter(|s| !s.is_empty()) {
            live_one(serial);
        }
    }

    fn live_one(serial: &str) {
        use core_video::pixel_buffer::kCVPixelFormatType_420YpCbCr8BiPlanarFullRange;
        let size = android::probe_size(serial).expect("wm size");
        let arrivals: Arc<Mutex<Vec<Instant>>> = Arc::default();
        let bad: Arc<AtomicU64> = Arc::default();
        let started = Instant::now();
        let session = {
            let arrivals = arrivals.clone();
            let bad = bad.clone();
            Session::start(serial, move |pb| {
                let ok = pb.get_pixel_format() == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
                    && !unsafe { CVPixelBufferGetIOSurface(pb.as_concrete_TypeRef()) }.is_null();
                if !ok {
                    bad.fetch_add(1, Ordering::Relaxed);
                }
                arrivals.lock().unwrap().push(Instant::now());
            })
            .expect("scrcpy session")
        };
        let connect = started.elapsed();
        while session.frames() == 0 && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        let first = started.elapsed();
        let control = session.control().clone();
        let video = control.video_size();
        println!(
            "{serial}: connected in {} ms, first frame at {} ms, video {}x{}, screen {}x{}",
            connect.as_millis(),
            first.as_millis(),
            video.0,
            video.1,
            size.0,
            size.1
        );
        assert!(session.frames() > 0, "no decoded frame");

        // Frame rate while a list scrolls: Settings, swiped up and down.
        // The server woke the screen; an insecure keyguard steps aside.
        let _ = android::adb(
            serial,
            &["shell", "wm", "dismiss-keyguard"],
            Duration::from_secs(5),
        );
        android::adb(
            serial,
            &["shell", "am", "start", "-a", "android.settings.SETTINGS"],
            Duration::from_secs(5),
        )
        .expect("open settings");
        std::thread::sleep(Duration::from_millis(1200));
        let (w, h) = (size.0 as f64, size.1 as f64);
        let before = session.frames();
        let t0 = Instant::now();
        for i in 0..6 {
            let (a, b) = if i % 2 == 0 {
                ((w * 0.5, h * 0.75), (w * 0.5, h * 0.3))
            } else {
                ((w * 0.5, h * 0.3), (w * 0.5, h * 0.75))
            };
            control.swipe(a, b, 400, size).expect("swipe");
            std::thread::sleep(Duration::from_millis(100));
        }
        let secs = t0.elapsed().as_secs_f64();
        let fps = (session.frames() - before) as f64 / secs;
        println!(
            "{serial}: {:.1} FPS decoded over {secs:.1} s of scrolling",
            fps
        );

        // Input round trip: a touch move to the first frame it causes,
        // each probe starting from a still screen.
        let quiet = |arrivals: &Mutex<Vec<Instant>>| {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                let last = arrivals.lock().unwrap().last().copied();
                if last.is_none_or(|t| t.elapsed() > Duration::from_millis(400))
                    || Instant::now() > deadline
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            arrivals.lock().unwrap().len()
        };
        let next_frame = |arrivals: &Mutex<Vec<Instant>>, n: usize, t: Instant| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while arrivals.lock().unwrap().len() == n && Instant::now() < deadline {
                std::thread::sleep(Duration::from_micros(500));
            }
            arrivals
                .lock()
                .unwrap()
                .get(n)
                .map(|at| at.duration_since(t).as_millis() as u64)
        };
        let x = w * 0.5;
        let mut scrcpy_ms = Vec::new();
        let mut send_us = Vec::new();
        for _ in 0..8 {
            let (y0, y1) = (h * 0.6, h * 0.5);
            let n = quiet(&arrivals);
            let t = Instant::now();
            control.touch(TouchAction::Down, (x, y0), size).unwrap();
            send_us.push(t.elapsed().as_micros() as u64);
            // A finger keeps moving, once a frame, until the picture follows.
            let mut y = y0;
            let deadline = t + Duration::from_secs(2);
            while arrivals.lock().unwrap().len() == n && Instant::now() < deadline {
                y = (y - 6.0).max(y1);
                control.touch(TouchAction::Move, (x, y), size).unwrap();
                std::thread::sleep(Duration::from_millis(8));
            }
            scrcpy_ms.extend(next_frame(&arrivals, n, t));
            // Hold still before lifting, so the list doesn't fling.
            std::thread::sleep(Duration::from_millis(300));
            control.touch(TouchAction::Up, (x, y), size).unwrap();
        }
        // The same with `adb shell input swipe`, the old path.
        let mut adb_ms = Vec::new();
        for _ in 0..4 {
            let (y0, y1) = (h * 0.6, h * 0.5);
            let args = [
                "shell".to_string(),
                "input".into(),
                "swipe".into(),
                format!("{}", x as i64),
                format!("{}", y0 as i64),
                format!("{}", x as i64),
                format!("{}", y1 as i64),
                format!("{}", (h * 0.1 / 0.75) as u64),
            ];
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let n = quiet(&arrivals);
            let t = Instant::now();
            let handle = {
                let serial = serial.to_string();
                let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
                std::thread::spawn(move || {
                    let args: Vec<&str> = args.iter().map(String::as_str).collect();
                    android::adb(&serial, &args, Duration::from_secs(5))
                })
            };
            adb_ms.extend(next_frame(&arrivals, n, t));
            handle.join().unwrap().unwrap();
        }
        scrcpy_ms.sort_unstable();
        adb_ms.sort_unstable();
        send_us.sort_unstable();
        println!(
            "{serial}: input to frame, scrcpy median {} ms {:?}; adb input median {} ms {:?}; send median {} us",
            scrcpy_ms.get(scrcpy_ms.len() / 2).copied().unwrap_or(0),
            scrcpy_ms,
            adb_ms.get(adb_ms.len() / 2).copied().unwrap_or(0),
            adb_ms,
            send_us[send_us.len() / 2]
        );
        let _ = control.key(3); // HOME
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(
            bad.load(Ordering::Relaxed),
            0,
            "a frame was not IOSurface 420f"
        );
        assert!(is_live(serial));

        let t = Instant::now();
        drop(control);
        drop(session);
        println!("{serial}: teardown {} ms", t.elapsed().as_millis());
        assert!(!is_live(serial));
        std::thread::sleep(Duration::from_millis(500));
        let forwards = android::adb(serial, &["forward", "--list"], Duration::from_secs(3))
            .map(|o| String::from_utf8_lossy(&o).into_owned())
            .unwrap_or_default();
        assert!(
            !forwards.contains("scrcpy_"),
            "leftover forward on {serial}: {forwards}"
        );
        let ps = android::adb(
            serial,
            &["shell", "ps", "-A", "-o", "PID,ARGS"],
            Duration::from_secs(5),
        )
        .map(|o| String::from_utf8_lossy(&o).into_owned())
        .unwrap_or_default();
        assert!(
            !ps.contains("com.genymobile.scrcpy"),
            "leftover server on {serial}: {ps}"
        );
        println!("{serial}: no leftover forward or server process");
    }

    unsafe extern "C" {
        fn CVPixelBufferGetIOSurface(pb: CVPixelBufferRef) -> *const c_void;
    }
}
