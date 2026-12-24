//! The holder's side: serve one run of the app, and between two runs wait.

use super::raw::Raw;
use super::{Answer, Ask, Hello, Lines, Mode, PROTOCOL, Spec, fds};
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::net::Shutdown;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

/// Displays as macOS makes them; tests make their own.
pub(super) trait Displays: Sized {
    fn make(spec: &Spec) -> Option<(u32, Self)>;
    fn set_mode(&self, mode: Mode) -> bool;
}

/// `AgentScreen hold-displays`: returns, and the process ends with every
/// display, once the app is gone.
pub(crate) fn serve() -> i32 {
    // Out of the app's session, so nothing that ends the app's processes
    // together ends this one.
    // SAFETY: setsid takes nothing; it fails harmlessly for a group leader.
    unsafe { libc::setsid() };
    // SAFETY: the app gives this process one end of a socket pair as its standard input, which nothing else here uses.
    let app = unsafe { UnixStream::from_raw_fd(libc::STDIN_FILENO) };
    if app.peer_addr().is_err() {
        cli_err!("hold-displays is for Agent Screen's own use.\n");
        return 2;
    }
    hold::<Raw>(app);
    0
}

pub(super) fn hold<D: Displays>(app: UnixStream) {
    let mut displays = BTreeMap::<u32, D>::new();
    let mut lines = Lines::new(app);
    // An error means that this run of the app is gone, or that no next one
    // came in time.
    while let Ok(kept) = converse(&mut lines, &mut displays) {
        drop(lines);
        let Ok(next) = next_run(kept, displays.keys().copied().collect()) else {
            return;
        };
        lines = next;
    }
}

struct Kept {
    listener: UnixListener,
    path: PathBuf,
    until: Instant,
    note: String,
    fds: Vec<OwnedFd>,
}

/// Serve the app until it asks to keep the displays.
fn converse<D: Displays>(
    lines: &mut Lines,
    displays: &mut BTreeMap<u32, D>,
) -> std::io::Result<Kept> {
    loop {
        let answer = match lines.receive()? {
            Ask::Make(spec) => Answer::Made(D::make(&spec).map(|(id, display)| {
                displays.insert(id, display);
                id
            })),
            Ask::SetMode { id, mode } => {
                Answer::Done(displays.get(&id).is_some_and(|d| d.set_mode(mode)))
            }
            Ask::Release { id } => Answer::Done(displays.remove(&id).is_some()),
            Ask::Keep {
                path,
                secs,
                note,
                fds,
            } => {
                if let Ok(listener) = listen(&path) {
                    lines.send(&Answer::Done(true))?;
                    let fds = fds::receive(lines.stream(), fds)?;
                    lines.send(&Answer::Done(true))?;
                    let until = Instant::now() + Duration::from_secs(secs);
                    return Ok(Kept {
                        listener,
                        path,
                        until,
                        note,
                        fds,
                    });
                }
                Answer::Done(false)
            }
            Ask::Take => Answer::Done(false),
        };
        lines.send(&answer)?;
    }
}

fn listen(path: &PathBuf) -> std::io::Result<UnixListener> {
    match fs_err::remove_file(path) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let listener = UnixListener::bind(path)?;
    fs_err::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

/// The app's next run, once it took the displays over.
fn next_run(kept: Kept, displays: Vec<u32>) -> std::io::Result<Lines> {
    let connected = accept_until(&kept.listener, kept.until);
    drop(kept.listener);
    // One run takes them, and a late one finds nothing here.
    fs_err::remove_file(&kept.path)?;
    let stream = connected?;
    stream.set_nonblocking(false)?;
    let _limit = end_at(&stream, kept.until)?;
    let mut lines = Lines::new(stream);
    lines.send(&Hello {
        protocol: PROTOCOL,
        pid: std::process::id(),
        displays,
        note: kept.note,
        fds: kept.fds.len(),
    })?;
    match lines.receive()? {
        Ask::Take => {
            let fds: Vec<_> = kept.fds.iter().map(AsFd::as_fd).collect();
            fds::send(lines.stream(), &fds)?;
            Ok(lines)
        }
        _ => Err(ErrorKind::InvalidData.into()),
    }
}

/// Shut `stream` down at `until`, whatever it waits for then, unless what
/// this returns is dropped before.
fn end_at(stream: &UnixStream, until: Instant) -> std::io::Result<Sender<()>> {
    let (limit, over) = channel();
    let stream = stream.try_clone()?;
    std::thread::Builder::new()
        .name("display-holder-limit".into())
        .spawn(move || {
            let left = until.saturating_duration_since(Instant::now());
            if over.recv_timeout(left) == Err(RecvTimeoutError::Timeout) {
                stream.shutdown(Shutdown::Both).ok();
            }
        })?;
    Ok(limit)
}

fn accept_until(listener: &UnixListener, until: Instant) -> std::io::Result<UnixStream> {
    loop {
        match listener.accept() {
            Ok((stream, _)) => return Ok(stream),
            Err(e) if e.kind() != ErrorKind::WouldBlock => return Err(e),
            Err(_) if Instant::now() >= until => return Err(ErrorKind::TimedOut.into()),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}
