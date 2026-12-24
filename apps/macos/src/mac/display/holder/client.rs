//! The app's side: one holder at a time, started before the first display.

use super::{Answer, Ask, Hello, Lines, Mode, PROTOCOL, Spec, fds};
use crate::mac::native::{self, Native};
use agent_screen_mcp::pipe::watch_exit;
use parking_lot::Mutex;
use std::io::{Error, ErrorKind, Result};
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

/// Making a display takes WindowServer under a second; a holder silent for
/// this long is stuck.
const ANSWER_WAIT: Duration = Duration::from_secs(30);

struct Link {
    lines: Lines,
    pid: u32,
    /// Which holder of this run it is: a new one can give out the id of a
    /// display that went with an earlier one.
    epoch: u64,
}

struct Links {
    current: Option<Link>,
    epoch: u64,
    /// The displays stay for the next run, so this one changes none.
    kept: bool,
}

static LINKS: Mutex<Links> = Mutex::new(Links {
    current: None,
    epoch: 0,
    kept: false,
});

/// A display the holder has for this run. Dropping it removes the display,
/// unless the displays stay for the next run.
pub(in crate::mac::display) struct Held {
    id: u32,
    epoch: u64,
}

impl Held {
    pub(in crate::mac::display) fn set_mode(&self, mode: Mode) -> bool {
        self.ask(&Ask::SetMode { id: self.id, mode })
    }

    fn ask(&self, ask: &Ask) -> bool {
        let mut links = LINKS.lock();
        links.is_current(self.epoch) && matches!(links.ask(ask), Ok(Answer::Done(true)))
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.ask(&Ask::Release { id: self.id });
    }
}

/// A new display, with its id. None when macOS refused it.
pub(in crate::mac::display) fn make(spec: Spec) -> Option<(u32, Held)> {
    let mut links = LINKS.lock();
    if links.kept {
        return None;
    }
    if links.current.is_none()
        && let Err(error) = start(&mut links)
    {
        tracing::error!("displays: the holder didn't start: {error}");
        return None;
    }
    match links.ask(&Ask::Make(spec)) {
        Ok(Answer::Made(id)) => id.map(|id| {
            let epoch = links.epoch;
            (id, Held { id, epoch })
        }),
        Ok(Answer::Done(_)) | Err(_) => None,
    }
}

impl Links {
    fn is_current(&self, epoch: u64) -> bool {
        self.current.as_ref().is_some_and(|l| l.epoch == epoch)
    }

    /// Ask the holder and wait for its answer. One that fails is let go,
    /// and its displays with it.
    fn ask(&mut self, ask: &Ask) -> Result<Answer> {
        let link = self.current.as_mut().ok_or(ErrorKind::NotConnected)?;
        let answer = link.lines.send(ask).and_then(|()| link.lines.receive());
        if let Err(error) = &answer {
            tracing::error!("displays: the holder {} failed: {error}", link.pid);
            if error.kind() == ErrorKind::WouldBlock {
                // SAFETY: a signal to the holder this run started or took over, which still has its end of the socket.
                unsafe { libc::kill(link.pid.cast_signed(), libc::SIGKILL) };
            }
            self.current = None;
        }
        answer
    }

    fn connect(&mut self, lines: Lines, pid: u32) -> Result<()> {
        lines.stream().set_read_timeout(Some(ANSWER_WAIT))?;
        self.epoch += 1;
        watch(pid, self.epoch)?;
        self.current = Some(Link {
            lines,
            pid,
            epoch: self.epoch,
        });
        Ok(())
    }
}

fn start(links: &mut Links) -> Result<()> {
    let (ours, theirs) = UnixStream::pair()?;
    let mut holder = Command::new(std::env::current_exe()?)
        .arg("hold-displays")
        .current_dir("/")
        .stdin(OwnedFd::from(theirs))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let pid = holder.id();
    std::thread::Builder::new()
        .name("display-holder-reap".into())
        .spawn(move || holder.wait())?;
    tracing::info!("displays: holder {pid} started");
    links.connect(Lines::new(ours), pid)
}

/// Tell the app when the holder of `epoch` goes while its displays are in
/// use: macOS removed them all.
fn watch(pid: u32, epoch: u64) -> Result<()> {
    std::thread::Builder::new()
        .name("display-holder-watch".into())
        .spawn(move || {
            if let Err(error) = watch_exit(pid.cast_signed()) {
                tracing::error!("displays: can't watch the holder {pid}: {error}");
                return;
            }
            let mut links = LINKS.lock();
            if links.is_current(epoch) {
                links.current = None;
            }
            if links.epoch == epoch && !links.kept {
                tracing::error!("displays: the holder is gone, and its displays with it");
                native::main_async(|| native::send(Native::DisplaysLost));
            }
        })?;
    Ok(())
}

/// Keep every display for the next run of the app, which `resume`s them
/// at `path` within `wait` with `note` and `fds`. From here on this run
/// removes no display. False when the holder can't, and nothing changed.
pub(crate) fn keep(path: &Path, wait: Duration, note: String, fds: &[BorrowedFd<'_>]) -> bool {
    let mut links = LINKS.lock();
    if links.current.is_none() || fds.len() > fds::MOST {
        return false;
    }
    let ask = Ask::Keep {
        path: path.into(),
        secs: wait.as_secs(),
        note,
        fds: fds.len(),
    };
    if !matches!(links.ask(&ask), Ok(Answer::Done(true))) {
        return false;
    }
    // The holder keeps only once it has the descriptors. Its end closes
    // right after.
    links.kept = true;
    let kept = links.current.as_mut().is_some_and(|link| {
        fds::send(link.lines.stream(), fds).is_ok()
            && matches!(link.lines.receive(), Ok(Answer::Done(true)))
    });
    links.kept = kept;
    links.current = None;
    kept
}

/// Whether the displays stay for the next run of the app.
pub(crate) fn keeps() -> bool {
    LINKS.lock().kept
}

/// The holder's pid, as macOS lists it.
pub(crate) fn pid() -> Option<u32> {
    LINKS.lock().current.as_ref().map(|l| l.pid)
}

/// What the last run left at the holder.
pub(crate) struct Resumed<N> {
    pub note: N,
    pub fds: Vec<OwnedFd>,
    displays: Vec<u32>,
    epoch: u64,
}

impl<N> Resumed<N> {
    /// The handle of display `id`, once.
    pub(in crate::mac::display) fn held(&mut self, id: u32) -> Option<Held> {
        let at = self.displays.iter().position(|&d| d == id)?;
        self.displays.swap_remove(at);
        Some(Held {
            id,
            epoch: self.epoch,
        })
    }
}

/// A display nobody asked for by now goes.
impl<N> Drop for Resumed<N> {
    fn drop(&mut self) {
        for id in std::mem::take(&mut self.displays) {
            drop(Held {
                id,
                epoch: self.epoch,
            });
        }
    }
}

/// Resume the displays the last run kept at `path`, if it did. `read`
/// makes sense of its note; when it can't, or the holder's protocol is
/// another, the holder and its displays go.
pub(crate) fn resume<N>(path: &Path, read: impl FnOnce(&str) -> Option<N>) -> Option<Resumed<N>> {
    let stream = UnixStream::connect(path).ok()?;
    let taken = greet(stream, read);
    if let Err(error) = &taken {
        tracing::warn!("displays: the last run's displays go: {error}");
    }
    taken.ok()
}

fn greet<N>(stream: UnixStream, read: impl FnOnce(&str) -> Option<N>) -> Result<Resumed<N>> {
    stream.set_read_timeout(Some(ANSWER_WAIT))?;
    let mut lines = Lines::new(stream);
    let hello: Hello = lines.receive()?;
    if hello.protocol != PROTOCOL {
        return Err(Error::other(format!("protocol {}", hello.protocol)));
    }
    let note = read(&hello.note).ok_or_else(|| Error::other("a note of another version"))?;
    lines.send(&Ask::Take)?;
    let fds = fds::receive(lines.stream(), hello.fds)?;
    let mut links = LINKS.lock();
    links.connect(lines, hello.pid)?;
    Ok(Resumed {
        note,
        fds,
        displays: hello.displays,
        epoch: links.epoch,
    })
}
