//! Starting a scrcpy server on the phone, tunnelling its sockets, and tearing it down.

use super::control::{Control, register, session_ended, spawn_control_drain, unregister};
use super::video::read_video;
use super::{BIT_RATE, CONNECT_DEADLINE, CONTROL_WRITE_TIMEOUT, DEVICE_JAR, MAX_SIZE, server_path};
use crate::phone::android;
use agent_screen_model::scrcpy::{self as proto, CODEC_H264, DEVICE_NAME_LEN, HEADER_LEN, Header};
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;
use std::hash::{BuildHasher, Hasher};
use std::io::{BufRead, BufReader, Read};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

// MARK: Session

#[derive(Clone)]
enum AdbTarget {
    Transport {
        id: String,
        adb_epoch: u64,
    },
    #[cfg(test)]
    Serial(String),
}

impl AdbTarget {
    fn daemon_lease(&self) -> Result<Option<android::AdbDaemonLease>, String> {
        match self {
            Self::Transport { adb_epoch, .. } => android::adb_daemon_lease(*adb_epoch).map(Some),
            #[cfg(test)]
            Self::Serial(_) => Ok(None),
        }
    }

    fn flag_and_value(&self) -> (&'static str, &str) {
        match self {
            Self::Transport { id, .. } => ("-t", id.as_str()),
            #[cfg(test)]
            Self::Serial(serial) => ("-s", serial.as_str()),
        }
    }

    fn run(&self, args: &[&str], timeout: Duration) -> Result<Vec<u8>, String> {
        match self {
            Self::Transport { id, adb_epoch } => {
                android::adb_transport(id, *adb_epoch, args, timeout)
            }
            #[cfg(test)]
            Self::Serial(serial) => android::adb(serial, args, timeout),
        }
    }
}

/// One running scrcpy server for a phone, from start to teardown.
pub(crate) struct Session {
    serial: String,
    target: AdbTarget,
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
    _daemon_lease: Option<android::AdbDaemonLease>,
    reader: Option<JoinHandle<()>>,
}

impl Session {
    /// Push the server, start it on the verified ADB `transport_id`, connect,
    /// and stream decoded frames to `on_frame` from a reader thread. Blocking
    /// (about a second while `app_process` boots): call off the main thread.
    pub(crate) fn start_on_transport(
        serial: &str,
        transport_id: &str,
        adb_epoch: u64,
        owner_id: u64,
        startup_cancelled: impl Fn() -> bool,
        control_revoked: Arc<dyn Fn() -> bool + Send + Sync>,
        on_frame: impl Fn(CFRetained<CVPixelBuffer>) + Send + 'static,
    ) -> Result<Self, String> {
        Self::start_with_target(
            serial,
            &AdbTarget::Transport {
                id: transport_id.to_owned(),
                adb_epoch,
            },
            owner_id,
            startup_cancelled,
            control_revoked,
            on_frame,
        )
    }

    #[cfg(test)]
    pub(crate) fn start(
        serial: &str,
        owner_id: u64,
        startup_cancelled: impl Fn() -> bool,
        control_revoked: Arc<dyn Fn() -> bool + Send + Sync>,
        on_frame: impl Fn(CFRetained<CVPixelBuffer>) + Send + 'static,
    ) -> Result<Self, String> {
        Self::start_with_target(
            serial,
            &AdbTarget::Serial(serial.to_owned()),
            owner_id,
            startup_cancelled,
            control_revoked,
            on_frame,
        )
    }

    fn start_with_target(
        serial: &str,
        target: &AdbTarget,
        owner_id: u64,
        startup_cancelled: impl Fn() -> bool,
        control_revoked: Arc<dyn Fn() -> bool + Send + Sync>,
        on_frame: impl Fn(CFRetained<CVPixelBuffer>) + Send + 'static,
    ) -> Result<Self, String> {
        let check_cancelled = || {
            if startup_cancelled() {
                Err("scrcpy startup cancelled".to_string())
            } else {
                Ok(())
            }
        };
        check_cancelled()?;
        let jar = server_path().ok_or(
            "scrcpy-server is missing; run apps/macos/scripts/scrcpy.sh or set AGENTSCREEN_SCRCPY_SERVER",
        )?;
        push_server(target, serial, &jar)?;
        check_cancelled()?;

        let scid = random_scid();
        let socket = proto::socket_name(scid);
        let forward_out = target.run(
            &["forward", "tcp:0", &format!("localabstract:{socket}")],
            Duration::from_secs(5),
        )?;
        let port = parse_tcp0_forward_port(&forward_out)?;
        let mut half = Starting {
            serial: serial.to_string(),
            target: target.clone(),
            scid,
            port,
            forwarded: true,
            child: None,
            _daemon_lease: None,
        };
        check_cancelled()?;
        let (child, daemon_lease) = spawn_server(target, serial, scid)?;
        half.child = Some(child);
        half._daemon_lease = daemon_lease;

        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let mut video = connect_video(addr, &mut half, &startup_cancelled)?;
        check_cancelled()?;
        let (control_socket, control_shutdown, control_incoming) =
            connect_control_sockets(addr, serial)?;
        // Connected: the tunnel has done its job, as the official client does.
        // If removal fails, `half.forwarded` remains `true` so `Session::drop` retries it.
        half.remove_forward();

        let (device_name, width, height) = read_video_handshake(&mut video)?;
        check_cancelled()?;

        let control = Arc::new(Control::new(
            serial.to_string(),
            control_socket,
            (width, height),
            owner_id,
            control_revoked,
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
            std::thread::Builder::new()
                .name(format!("scrcpy-video-{serial}"))
                .spawn(move || {
                    let why = read_video(video, &control, &stop, &frames, &on_frame);
                    if !stop.load(Ordering::Relaxed) {
                        tracing::warn!(
                            "scrcpy stream of {device_name} ({}) ended: {why}",
                            control.serial
                        );
                    }
                    control.mark_dead();
                    ended.store(true, Ordering::Release);
                })
                .map_err(|e| e.to_string())?
        };

        let forwarded = std::mem::take(&mut half.forwarded);
        let child = half.child.take();
        let daemon_lease = half._daemon_lease.take();
        let session = Self {
            serial: half.serial.clone(),
            target: half.target.clone(),
            port,
            forwarded,
            control,
            control_shutdown,
            video,
            stop,
            ended,
            frames,
            child,
            _daemon_lease: daemon_lease,
            reader: Some(reader),
        };
        if !register(&session.control, || !startup_cancelled()) {
            return Err("scrcpy startup cancelled".to_string());
        }
        tracing::info!("scrcpy stream of {serial} started at {width}x{height}");
        Ok(session)
    }

    /// Whether the stream stopped by itself (the phone went away, the server
    /// died, or the control socket failed and shut down).
    pub(crate) fn ended(&self) -> bool {
        session_ended(&self.ended, &self.control)
    }

    pub(crate) fn control(&self) -> &Arc<Control> {
        &self.control
    }

    /// Frames decoded so far.
    #[cfg(test)]
    pub(crate) fn frames(&self) -> u64 {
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
            tracing::debug!("scrcpy: video socket shutdown on {}: {err}", self.serial);
        }
        if let Err(err) = self.control_shutdown.shutdown(Shutdown::Both)
            && err.kind() != std::io::ErrorKind::NotConnected
        {
            tracing::debug!("scrcpy: control socket shutdown on {}: {err}", self.serial);
        }
        if let Some(reader) = self.reader.take()
            && reader.join().is_err()
        {
            tracing::warn!(
                "scrcpy: video reader thread of {} panicked during teardown",
                self.serial
            );
        }
        if let Some(child) = self.child.take() {
            reap(child, Duration::from_millis(1500));
        }
        if self.forwarded && !remove_forward(&self.target, &self.serial, self.port) {
            tracing::warn!(
                "scrcpy: leftover adb forward tcp:{} on {} could not be removed",
                self.port,
                self.serial
            );
        }
        tracing::info!(
            "scrcpy stream of {} stopped after {} frames",
            self.serial,
            self.frames.load(Ordering::Relaxed)
        );
    }
}

/// What a session holds before it is complete, so an early return still
/// stops the server and removes the tunnel.
struct Starting {
    serial: String,
    target: AdbTarget,
    scid: u32,
    port: u16,
    forwarded: bool,
    child: Option<Child>,
    _daemon_lease: Option<android::AdbDaemonLease>,
}

impl Starting {
    fn remove_forward(&mut self) {
        if self.forwarded && remove_forward(&self.target, &self.serial, self.port) {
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
            kill_remote_server(&self.target, &self.serial, self.scid);
        }
        self.remove_forward();
    }
}

fn kill_remote_server(target: &AdbTarget, serial: &str, scid: u32) {
    let pattern = format!("scid={scid:08x}");
    if let Err(err) = target.run(&["shell", "pkill", "-f", &pattern], Duration::from_secs(2)) {
        // `pkill` exits with status 1 when the remote server already stopped.
        if err.contains("exit status: 1") {
            tracing::debug!("scrcpy: remote cleanup pkill {pattern} on {serial}: {err}");
        } else {
            tracing::warn!("scrcpy: remote cleanup pkill {pattern} on {serial} failed: {err}");
        }
    }
}

fn remove_forward(target: &AdbTarget, serial: &str, port: u16) -> bool {
    match target.run(
        &["forward", "--remove", &format!("tcp:{port}")],
        Duration::from_secs(3),
    ) {
        Ok(_) => true,
        Err(e) => {
            tracing::warn!("scrcpy: adb forward --remove tcp:{port} on {serial} failed: {e}");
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

/// Open scrcpy's control socket and return its write, shutdown, and incoming
/// clones.
fn connect_control_sockets(
    addr: SocketAddr,
    serial: &str,
) -> Result<(TcpStream, TcpStream, TcpStream), String> {
    let control_socket = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
        .map_err(|e| format!("scrcpy control socket: {e}"))?;
    if let Err(e) = control_socket.set_nodelay(true) {
        tracing::warn!("scrcpy: failed to enable TCP_NODELAY on control socket for {serial}: {e}");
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
    Ok((control_socket, control_shutdown, control_incoming))
}

/// Read scrcpy's initial device name, codec ID, and session dimensions, then
/// clear the handshake read timeout before streaming frames.
fn read_video_handshake(video: &mut TcpStream) -> Result<(String, u32, u32), String> {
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
    Ok((proto::parse_device_name(&name), width, height))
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
                tracing::warn!("scrcpy: failed to poll adb shell child during reap: {err}");
                break;
            }
        }
    }
    if let Err(err) = child.kill()
        && err.kind() != std::io::ErrorKind::InvalidInput
    {
        tracing::warn!("scrcpy: failed to kill adb shell child: {err}");
    }
    if let Err(err) = child.wait() {
        tracing::warn!("scrcpy: failed to wait on adb shell child: {err}");
    }
}

/// Push the server for this session. It unlinks its own file once it starts
/// (its `cleanup`), so a size check would always miss: pushing the 734 KB
/// file takes 20 to 30 ms, less than the `stat` round trip that would check.
fn push_server(target: &AdbTarget, serial: &str, jar: &std::path::Path) -> Result<(), String> {
    let jar = jar.to_string_lossy();
    target
        .run(&["push", &jar, DEVICE_JAR], Duration::from_secs(30))
        .map(|_| ())
        .map_err(|e| format!("could not push scrcpy-server to {serial}: {e}"))
}

fn spawn_server(
    target: &AdbTarget,
    serial: &str,
    scid: u32,
) -> Result<(Child, Option<android::AdbDaemonLease>), String> {
    let lease = target.daemon_lease()?;
    let adb = android::adb_path().ok_or("adb not found")?;
    let (flag, target_val) = target.flag_and_value();
    let mut cmd = Command::new(adb);
    if let Some(ref lease) = lease {
        for (key, val) in lease.env_vars() {
            cmd.env(key, val);
        }
    }
    let mut child = cmd
        .args([flag, target_val, "shell"])
        .arg(format!("CLASSPATH={DEVICE_JAR}"))
        .args(["app_process", "/", "com.genymobile.scrcpy.Server"])
        .args(proto::server_args(scid, MAX_SIZE, BIT_RATE))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start scrcpy-server: {e}"))?;
    if lease.as_ref().is_some_and(|l| !l.is_valid()) {
        reap(child, Duration::ZERO);
        return Err("ADB daemon restarted; rediscover the phone before continuing".into());
    }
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
                                tracing::warn!("scrcpy-server {serial}: {line}");
                            }
                        }
                        Err(err) => {
                            tracing::debug!("scrcpy-server {serial} log pipe read error: {err}");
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
    Ok((child, lease))
}

/// Connect the video socket. The tunnel accepts before the server listens,
/// so a connection counts once the server's dummy byte arrives.
fn connect_video(
    addr: SocketAddr,
    half: &mut Starting,
    cancelled: &impl Fn() -> bool,
) -> Result<TcpStream, String> {
    connect_video_with(addr, Instant::now() + CONNECT_DEADLINE, || {
        if cancelled() {
            return Err("scrcpy startup cancelled".to_string());
        }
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
                            ) => {}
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

#[expect(
    clippy::cast_possible_truncation,
    reason = "the scid keeps the hash's low 31 bits"
)]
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
    use std::io::Write;

    #[test]
    fn scids_are_31_bit() {
        for _ in 0..64 {
            assert!(random_scid() <= 0x7fff_ffff);
        }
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
                        assert_eq!(held.len(), 1, "the stalled socket must stay open");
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
}
