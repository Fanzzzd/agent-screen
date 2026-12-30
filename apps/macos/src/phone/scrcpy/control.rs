//! The input socket of a live session: clipboard acks, the `Wire` every
//! gesture is written on, and the registry of live sessions by serial.

use super::{
    CLIPBOARD_ACK_TIMEOUT, CLIPBOARD_CHUNK_SETTLE, POINTER_ID_AGENT_FINGER, SWIPE_STEP_MS,
};
use agent_screen_model::scrcpy::{self as proto, KeyAction, Position, TouchAction};
use parking_lot::{Condvar, Mutex};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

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
        let mut g = self.state.lock();
        g.acked = Some(g.acked.map_or(seq, |prev| prev.max(seq)));
        self.cv.notify_all();
    }

    fn close(&self) {
        let mut g = self.state.lock();
        g.closed = true;
        self.cv.notify_all();
    }

    fn wait(&self, seq: u64, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let mut g = self.state.lock();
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
            self.cv.wait_for(&mut g, rem);
        }
    }
}

/// The input half of a live session: messages go straight to the server.
pub(crate) struct Control {
    pub(super) serial: String,
    owner_id: u64,
    cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    socket: Mutex<TcpStream>,
    video_size: Mutex<(u32, u32)>,
    alive: AtomicBool,
    clipboard_seq: AtomicU64,
    ack_sync: AckSync,
}

impl Control {
    pub(super) fn new(
        serial: String,
        socket: TcpStream,
        video_size: (u32, u32),
        owner_id: u64,
        cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            serial,
            owner_id,
            cancelled,
            socket: Mutex::new(socket),
            video_size: Mutex::new(video_size),
            alive: AtomicBool::new(true),
            clipboard_seq: AtomicU64::new(0),
            ack_sync: AckSync::new(),
        }
    }

    pub(super) fn set_video_size(&self, size: (u32, u32)) {
        *self.video_size.lock() = size;
    }

    pub(crate) fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !self.is_revoked()
    }

    pub(super) fn is_revoked(&self) -> bool {
        (self.cancelled)()
    }

    pub(super) fn mark_dead(&self) {
        self.alive.store(false, Ordering::Release);
        self.ack_sync.close();
    }

    /// Ask for a fresh config packet and key frame.
    pub(crate) fn reset_video(&self) -> Result<(), String> {
        self.send(&proto::reset_video())
    }

    pub(super) fn send_with(
        &self,
        msg: &[u8],
        check_alive: impl FnOnce(&Self) -> bool,
        write: impl FnOnce(&mut TcpStream, &[u8]) -> std::io::Result<()>,
    ) -> Result<(), String> {
        let mut socket = self.socket.lock();
        if !check_alive(self) {
            return Err("the scrcpy session ended".into());
        }
        write(&mut socket, msg).map_err(|e| {
            self.mark_dead();
            if let Err(shut_err) = socket.shutdown(Shutdown::Both)
                && shut_err.kind() != std::io::ErrorKind::NotConnected
            {
                tracing::debug!(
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
        self.send_with(msg, Self::is_alive, Write::write_all)
    }

    fn video_size(&self) -> (u32, u32) {
        *self.video_size.lock()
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
pub(super) trait Wire {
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

pub(super) fn touch_message(pointer_id: u64, action: TouchAction, position: Position) -> Vec<u8> {
    let pressure = if action == TouchAction::Up { 0.0 } else { 1.0 };
    proto::inject_touch(action, pointer_id, position, pressure, 0, 0)
}

type Registry = Mutex<HashMap<String, Weak<Control>>>;

fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(Registry::default)
}

/// Publish `control` as the active session for its serial unless startup was
/// cancelled, the control was already revoked, or a newer live session owns
/// the serial.
pub(super) fn register(control: &Arc<Control>, allow: impl FnOnce() -> bool) -> bool {
    let mut map = registry().lock();
    if !allow() || !control.is_alive() {
        return false;
    }
    if let Some(existing) = map.get(&control.serial).and_then(Weak::upgrade)
        && existing.is_alive()
        && existing.owner_id > control.owner_id
    {
        return false;
    }
    map.insert(control.serial.clone(), Arc::downgrade(control));
    true
}

pub(super) enum ControlLookup {
    Live(Arc<Control>),
    Revoked,
    None,
}

/// Inspect the registered session for `serial`, distinguishing an active
/// session from one explicitly revoked (e.g. failed Android identity check).
pub(super) fn lookup(serial: &str) -> ControlLookup {
    let Some(c) = registry().lock().get(serial).and_then(Weak::upgrade) else {
        return ControlLookup::None;
    };
    let alive = c.alive.load(Ordering::Acquire);
    if c.is_revoked() {
        ControlLookup::Revoked
    } else if alive {
        ControlLookup::Live(c)
    } else {
        ControlLookup::None
    }
}

/// The live session's input for phone `serial`, while one runs.
pub(super) fn control(serial: &str) -> Option<Arc<Control>> {
    match lookup(serial) {
        ControlLookup::Live(c) => Some(c),
        ControlLookup::Revoked | ControlLookup::None => None,
    }
}

/// Whether input to phone `serial` can go through a live scrcpy session.
pub(crate) fn is_live(serial: &str) -> bool {
    control(serial).is_some()
}

type DirectTouches = Mutex<HashMap<String, (Weak<Control>, u64)>>;

fn direct_touches() -> &'static DirectTouches {
    static TOUCHES: OnceLock<DirectTouches> = OnceLock::new();
    TOUCHES.get_or_init(DirectTouches::default)
}

pub(super) fn set_direct_touch(
    serial: &str,
    phone_id: &str,
    control: &Arc<Control>,
    route_gen: u64,
) {
    let mut map = direct_touches().lock();
    if crate::phone::hub::route_generation(phone_id) != route_gen || !control.is_alive() {
        return;
    }
    if map
        .get(serial)
        .is_some_and(|(_, existing_gen)| *existing_gen > route_gen)
    {
        return;
    }
    map.insert(serial.to_string(), (Arc::downgrade(control), route_gen));
}

pub(super) fn current_direct_touch(serial: &str, expected_gen: u64) -> Option<Arc<Control>> {
    direct_touches()
        .lock()
        .get(serial)
        .filter(|(_, route_gen)| *route_gen == expected_gen)
        .and_then(|(w, _)| w.upgrade())
        .filter(|c| c.is_alive())
}

pub(super) fn take_direct_touch(serial: &str, expected_gen: u64) -> Option<Arc<Control>> {
    let mut map = direct_touches().lock();
    let matches = map
        .get(serial)
        .is_some_and(|(_, route_gen)| *route_gen == expected_gen);
    if !matches {
        return None;
    }
    map.remove(serial)
        .and_then(|(w, _)| w.upgrade())
        .filter(|c| c.is_alive())
}

pub(super) fn unregister(control: &Arc<Control>) {
    let mut map = registry().lock();
    if map
        .get(&control.serial)
        .is_some_and(|w| w.as_ptr() == Arc::as_ptr(control))
    {
        map.remove(&control.serial);
    }
}

pub(super) fn spawn_control_drain(
    incoming: TcpStream,
    control: Arc<Control>,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name(format!("scrcpy-control-drain-{}", control.serial))
        .spawn(move || drain_control(incoming, &control))
        .map(|_| ())
        .map_err(|e| format!("could not spawn scrcpy control drain thread: {e}"))
}

fn drain_control(mut incoming: TcpStream, control: &Control) {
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
                            tracing::warn!(
                                "scrcpy control device message framing error on {}: {why}; ending session",
                                control.serial
                            );
                            break 'read;
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                if control.is_alive() {
                    tracing::warn!(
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

pub(super) fn session_ended(video_ended: &AtomicBool, control: &Control) -> bool {
    video_ended.load(Ordering::Acquire) || !control.is_alive()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: (u32, u32) = (1080, 2400);

    #[test]
    fn a_failed_control_write_shuts_down_the_socket_and_checks_alive_under_lock() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).expect("connect loopback");
        let (mut peer, _) = listener.accept().expect("accept loopback");
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

        let control = Control::new(
            "test-serial".into(),
            client,
            (1080, 2400),
            0,
            Arc::new(|| false),
        );
        let video_ended = AtomicBool::new(false);
        assert!(!session_ended(&video_ended, &control));

        // First writer sends a partial frame prefix onto the loopback stream,
        // then fails with a write timeout. The mutex is non-reentrant,
        // so a failed try_lock inside `check_alive` proves the liveness check runs
        // strictly while `control.socket` is locked (zero scheduler timing).
        let mut first_checked_under_lock = false;
        let r1 = control.send_with(
            b"PARTIAL",
            |c| {
                first_checked_under_lock = c.socket.try_lock().is_none();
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
                second_checked_under_lock = c.socket.try_lock().is_none();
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
    fn paste_text_waits_for_ack_per_chunk() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = TcpStream::connect(addr).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(3))).unwrap();

        let incoming = client.try_clone().unwrap();
        let control = Arc::new(Control::new(
            "test-serial".into(),
            client,
            SCREEN,
            0,
            Arc::new(|| false),
        ));
        spawn_control_drain(incoming, control.clone()).unwrap();

        // 36,000 UTF-8 bytes splits into two <= 32 KiB chunks.
        let text = "你".repeat(12_000);
        let expected = text.clone();
        let control_bg = control;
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
        let control = Arc::new(Control::new(
            "test-serial".into(),
            client,
            SCREEN,
            0,
            Arc::new(|| false),
        ));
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

    #[test]
    fn registry_rejects_stale_owner_and_hides_cancelled_control() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let c1 = TcpStream::connect(addr).unwrap();
        let (_p1, _) = listener.accept().unwrap();
        let c2 = TcpStream::connect(addr).unwrap();
        let (_p2, _) = listener.accept().unwrap();

        let serial = "test-registry-owner-order";
        let newer_cancelled = Arc::new(AtomicBool::new(false));
        let newer_flag = newer_cancelled.clone();
        let newer = Arc::new(Control::new(
            serial.into(),
            c1,
            SCREEN,
            2,
            Arc::new(move || newer_flag.load(Ordering::Acquire)),
        ));
        let older = Arc::new(Control::new(
            serial.into(),
            c2,
            SCREEN,
            1,
            Arc::new(|| false),
        ));

        assert!(!register(&newer, || false));
        assert!(register(&newer, || true));
        assert!(!register(&older, || true));
        assert!(Arc::ptr_eq(&control(serial).unwrap(), &newer));

        newer_cancelled.store(true, Ordering::Release);
        assert!(matches!(lookup(serial), ControlLookup::Revoked));
        assert!(control(serial).is_none());
        assert!(!is_live(serial));
        assert!(newer.reset_video().is_err());

        unregister(&newer);
    }

    #[test]
    fn direct_touch_owner_stays_bound_across_session_replacement() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let c1 = TcpStream::connect(addr).unwrap();
        let (_p1, _) = listener.accept().unwrap();
        let c2 = TcpStream::connect(addr).unwrap();
        let (_p2, _) = listener.accept().unwrap();

        let serial = "test-direct-touch-owner";
        let first = Arc::new(Control::new(
            serial.into(),
            c1,
            SCREEN,
            1,
            Arc::new(|| false),
        ));
        let second = Arc::new(Control::new(
            serial.into(),
            c2,
            SCREEN,
            2,
            Arc::new(|| false),
        ));

        let phone_id = format!("android:{serial}");
        let gen0 = crate::phone::hub::route_generation(&phone_id);
        assert!(register(&first, || true));
        set_direct_touch(serial, &phone_id, &first, gen0);
        assert!(register(&second, || true));
        assert!(Arc::ptr_eq(&control(serial).unwrap(), &second));
        assert!(current_direct_touch(serial, gen0.wrapping_add(1)).is_none());
        assert!(take_direct_touch(serial, gen0.wrapping_add(1)).is_none());
        assert!(Arc::ptr_eq(
            &current_direct_touch(serial, gen0).unwrap(),
            &first
        ));
        assert!(Arc::ptr_eq(
            &take_direct_touch(serial, gen0).unwrap(),
            &first
        ));
        assert!(take_direct_touch(serial, gen0).is_none());

        // A stale PointerDown cannot overwrite a newer generation's touch entry.
        crate::phone::hub::revoke_route_generation(&phone_id);
        let gen1 = crate::phone::hub::route_generation(&phone_id);
        set_direct_touch(serial, &phone_id, &second, gen1);
        set_direct_touch(serial, &phone_id, &first, gen0);
        assert!(Arc::ptr_eq(
            &take_direct_touch(serial, gen1).unwrap(),
            &second
        ));

        unregister(&second);
    }
}
