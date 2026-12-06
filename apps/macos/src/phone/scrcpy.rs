//! Live Android streams through scrcpy-server v5.0.1, as the official client
//! runs it (`app/src/server.c`): the server, pushed to the phone, streams
//! H.264 over an `adb forward` tunnel and takes touches, keys, scrolls and
//! text on a second socket. VideoToolbox decodes the stream on the GPU into
//! the same IOSurface-backed 420f buffers `SCStream` gives, at up to 60 FPS,
//! and input lands in a few milliseconds instead of an `adb shell input`
//! process per event.

use super::{ActionKind, ActionRequest, DirectInput, android};
use agent_screen_model::phone::{PhoneInfo, PhoneKey, scroll_to_swipe};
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
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Where the server lives on the phone while a session runs.
pub const DEVICE_JAR: &str = "/data/local/tmp/agent-screen-scrcpy-server.jar";
/// The stream's longest side, as the polling path's frames had it.
const MAX_SIZE: u32 = 1080;
const BIT_RATE: u32 = 4_000_000;
/// How long `app_process` may take to boot and listen.
const CONNECT_DEADLINE: Duration = Duration::from_secs(6);
/// A packet larger than this is a broken stream, not a frame.
const MAX_PACKET: u32 = 16 * 1024 * 1024;
/// Touch moves of a swipe, one per 60 Hz frame.
const SWIPE_STEP_MS: u64 = 16;
/// Bound every control socket write so a wedged peer never hangs input or teardown.
const CONTROL_WRITE_TIMEOUT: Duration = Duration::from_millis(500);
/// Consecutive H.264 setup/decode failures before ending the session so the
/// supervisor falls back to screenshot polling and retries cleanly.
const MAX_DECODE_ERRORS: u32 = 15;

/// The server file, from `AGENTSCREEN_SCRCPY_SERVER`, the app bundle's
/// resources, or the workspace's `target/` for bare `cargo run`.
pub fn server_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("AGENTSCREEN_SCRCPY_SERVER").map(PathBuf::from)
        && p.is_file()
    {
        return Some(p);
    }
    if let Some(dir) = objc2_foundation::NSBundle::mainBundle().resourcePath() {
        let p = PathBuf::from(dir.to_string()).join("scrcpy-server");
        if p.is_file() {
            return Some(p);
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
        if status != 0 && frame.is_none() {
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

/// The input half of a live session: messages go straight to the server.
pub struct Control {
    serial: String,
    socket: Mutex<TcpStream>,
    video_size: Mutex<(u32, u32)>,
    alive: AtomicBool,
}

impl Control {
    fn set_video_size(&self, size: (u32, u32)) {
        *self.video_size.lock().unwrap_or_else(|e| e.into_inner()) = size;
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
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
            self.alive.store(false, Ordering::Release);
            let _ = socket.shutdown(Shutdown::Both);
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
}

/// Where control messages go: a live session's socket, or one action's
/// [`Tracked`] view of it. The gestures are written once here, over `send`.
trait Wire {
    /// Write one whole control message. An `Err` means the server did not
    /// get this message.
    fn send(&self, msg: &[u8]) -> Result<(), String>;

    /// The frame size the server streams now; touches must name it.
    fn video_size(&self) -> (u32, u32);

    fn position(&self, point: (f64, f64), source: (u32, u32)) -> Position {
        proto::to_video_position(point, source, self.video_size())
    }

    /// One finger event at `point`, in `source` pixels (the phone's screen).
    fn touch(
        &self,
        action: TouchAction,
        point: (f64, f64),
        source: (u32, u32),
    ) -> Result<(), String> {
        self.send(&touch_message(action, self.position(point, source)))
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
}

fn touch_message(action: TouchAction, position: Position) -> Vec<u8> {
    let pressure = if action == TouchAction::Up { 0.0 } else { 1.0 };
    proto::inject_touch(
        action,
        proto::POINTER_ID_GENERIC_FINGER,
        position,
        pressure,
        0,
        0,
    )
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

    fn touch(
        &self,
        action: TouchAction,
        point: (f64, f64),
        source: (u32, u32),
    ) -> Result<(), String> {
        self.send(&touch_message(action, self.position(point, source)))?;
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

/// A Viewer pointer or scroll event through the live session of `info`.
pub fn dispatch_direct(info: &PhoneInfo, input: DirectInput) -> Result<(), String> {
    let control = control(&info.serial).ok_or("no live scrcpy session for this phone")?;
    let source = info.screen_size;
    match input {
        DirectInput::PointerDown { x, y, .. } => control.touch(TouchAction::Down, (x, y), source),
        DirectInput::PointerDrag { x, y } => control.touch(TouchAction::Move, (x, y), source),
        DirectInput::PointerUp { x, y, .. } => control.touch(TouchAction::Up, (x, y), source),
        DirectInput::Scroll { x, y, dx, dy, .. } => {
            // A Mac wheel delta in points; Android's wheel goes by notches,
            // about a line each. Content follows the fingers either way.
            let (h, v) = wheel_notches(dx, dy);
            if h == 0.0 && v == 0.0 {
                return Ok(());
            }
            control.scroll((x, y), source, h, v)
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
    if let Some(finger) = tracked.finger.get() {
        let _ = wire.touch(TouchAction::Up, finger.point, finger.source);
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
                if !proto::injectable_text(text) {
                    return Ok(None);
                }
                Self::Text(text)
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
        let port = free_port()?;
        let socket = proto::socket_name(scid);
        android::adb(
            serial,
            &[
                "forward",
                &format!("tcp:{port}"),
                &format!("localabstract:{socket}"),
            ],
            Duration::from_secs(5),
        )?;
        let mut half = Starting {
            serial: serial.to_string(),
            port,
            forwarded: true,
            child: None,
        };
        half.child = Some(spawn_server(serial, scid)?);

        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let mut video = connect_video(addr, &mut half)?;
        let control_socket = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
            .map_err(|e| format!("scrcpy control socket: {e}"))?;
        let _ = control_socket.set_nodelay(true);
        let _ = control_socket.set_write_timeout(Some(CONTROL_WRITE_TIMEOUT));
        let control_shutdown = control_socket
            .try_clone()
            .map_err(|e| format!("scrcpy control socket clone: {e}"))?;
        // Connected: the tunnel has done its job, as the official client does.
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
        let _ = video.set_read_timeout(None);

        // The control socket also carries device messages (clipboard, acks);
        // drain them so the server never blocks writing.
        if let Ok(mut incoming) = control_socket.try_clone() {
            let _ = std::thread::Builder::new()
                .name("scrcpy-control-drain".into())
                .spawn(move || {
                    let mut sink = [0u8; 1024];
                    while matches!(incoming.read(&mut sink), Ok(n) if n > 0) {}
                });
        }
        let control = Arc::new(Control {
            serial: serial.to_string(),
            socket: Mutex::new(control_socket),
            video_size: Mutex::new((width, height)),
            alive: AtomicBool::new(true),
        });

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
                    control.alive.store(false, Ordering::Release);
                    ended.store(true, Ordering::Release);
                })
                .map_err(|e| e.to_string())?
        };

        registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(serial.to_string(), Arc::downgrade(&control));
        log::info!("scrcpy stream of {serial} started at {width}x{height}");
        Ok(Session {
            serial: half.serial.clone(),
            port,
            forwarded: false,
            control,
            control_shutdown,
            video,
            stop,
            ended,
            frames,
            child: half.child.take(),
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
        self.control.alive.store(false, Ordering::Release);
        unregister(&self.control);
        // Closing both sockets ends the server (it stops when the control
        // socket closes) and unblocks the reader and any in-flight write without
        // waiting on `control.socket`'s mutex.
        let _ = self.video.shutdown(Shutdown::Both);
        let _ = self.control_shutdown.shutdown(Shutdown::Both);
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        if let Some(child) = self.child.take() {
            reap(child, Duration::from_millis(1500));
        }
        if self.forwarded {
            remove_forward(&self.serial, self.port);
        }
        log::info!(
            "scrcpy stream of {} stopped after {} frames",
            self.serial,
            self.frames.load(Ordering::Relaxed)
        );
    }
}

fn session_ended(video_ended: &AtomicBool, control: &Control) -> bool {
    video_ended.load(Ordering::Acquire) || !control.is_alive()
}

/// What a session holds before it is complete, so an early return still
/// stops the server and removes the tunnel.
struct Starting {
    serial: String,
    port: u16,
    forwarded: bool,
    child: Option<Child>,
}

impl Starting {
    fn remove_forward(&mut self) {
        if std::mem::take(&mut self.forwarded) {
            remove_forward(&self.serial, self.port);
        }
    }
}

impl Drop for Starting {
    fn drop(&mut self) {
        if let Some(child) = self.child.take() {
            reap(child, Duration::ZERO);
        }
        self.remove_forward();
    }
}

fn remove_forward(serial: &str, port: u16) {
    if let Err(e) = android::adb(
        serial,
        &["forward", "--remove", &format!("tcp:{port}")],
        Duration::from_secs(3),
    ) {
        log::debug!("adb forward --remove tcp:{port} on {serial}: {e}");
    }
}

/// Wait up to `grace` for the server's `adb shell` to exit, then kill it.
fn reap(mut child: Child, grace: Duration) {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if started.elapsed() < grace => std::thread::sleep(Duration::from_millis(20)),
            _ => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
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
        let _ = std::thread::Builder::new()
            .name("scrcpy-server-log".into())
            .spawn(move || {
                for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                    let line = line.trim();
                    if !line.is_empty() {
                        log::warn!("scrcpy-server {serial}: {line}");
                    }
                }
            });
    }
    Ok(child)
}

/// Connect the video socket. The tunnel accepts before the server listens,
/// so a connection counts once the server's dummy byte arrives.
fn connect_video(addr: SocketAddr, half: &mut Starting) -> Result<TcpStream, String> {
    let deadline = Instant::now() + CONNECT_DEADLINE;
    loop {
        if let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_millis(500)) {
            let _ = s.set_read_timeout(Some(Duration::from_millis(1500)));
            let mut byte = [0u8; 1];
            if matches!(s.read(&mut byte), Ok(1)) {
                return Ok(s);
            }
        }
        if let Some(child) = half.child.as_mut()
            && let Ok(Some(status)) = child.try_wait()
        {
            return Err(format!("scrcpy-server exited before listening ({status})"));
        }
        if Instant::now() >= deadline {
            return Err("scrcpy-server did not start listening in time".into());
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

/// Read packets until the stream ends; returns why it ended.
fn read_video(
    mut video: TcpStream,
    control: &Control,
    stop: &AtomicBool,
    frames: &AtomicU64,
    on_frame: &dyn Fn(CVPixelBuffer),
) -> String {
    let mut decoder = match Decoder::new() {
        Ok(d) => d,
        Err(e) => return e,
    };
    let mut header = [0u8; HEADER_LEN];
    let mut packet = Vec::with_capacity(256 * 1024);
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
                }
            }
            Header::Packet { config, len, .. } => {
                if len == 0 || len > MAX_PACKET {
                    return format!("invalid packet length {len}");
                }
                packet.resize(len as usize, 0);
                if let Err(e) = video.read_exact(&mut packet) {
                    return format!("read: {e}");
                }
                if let Some((sps, pps)) = proto::parameter_sets(&packet) {
                    match decoder.configure(sps, pps) {
                        Ok(()) => configured = true,
                        Err(status) => {
                            configured = false;
                            errors += 1;
                            log::warn!("H.264 decoder setup failed ({status}), {errors} in a row");
                            if errors >= MAX_DECODE_ERRORS {
                                return format!(
                                    "H.264 decoder setup failed {errors} times in a row ({status})"
                                );
                            }
                            let _ = control.reset_video();
                        }
                    }
                }
                if config {
                    continue;
                }
                if !configured {
                    errors += 1;
                    if errors >= MAX_DECODE_ERRORS {
                        return format!("H.264 decoder stayed unconfigured for {errors} packets");
                    }
                    continue;
                }
                let avcc = proto::annex_b_to_avcc(&packet);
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
                            let _ = control.reset_video();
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

fn free_port() -> Result<u16, String> {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| format!("no free local port for scrcpy: {e}"))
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
        attempts: Cell<usize>,
        sent: std::cell::RefCell<Vec<Vec<u8>>>,
    }

    impl TestWire {
        fn failing_at(fail_at: usize) -> Self {
            Self {
                fail_at,
                ends: true,
                attempts: Cell::new(0),
                sent: Default::default(),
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
            SCREEN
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
                text: Some("你好".into()),
                ..request(ActionKind::Type)
            },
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

        let control = Control {
            serial: "test-serial".into(),
            socket: Mutex::new(client),
            video_size: Mutex::new((1080, 2400)),
            alive: AtomicBool::new(true),
        };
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
