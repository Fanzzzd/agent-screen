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
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Making a display takes WindowServer under a second; a holder silent for
/// this long is stuck.
const ANSWER_WAIT: Duration = Duration::from_secs(30);

/// `keep` runs as the app quits, on the main thread, and asks nothing of
/// WindowServer.
const KEEP_WAIT: Duration = Duration::from_secs(3);

struct Link {
    /// None once it failed. It then stays, and no other holder starts,
    /// until the app has let go of the displays that went with it
    /// (`cleared`).
    lines: Option<Lines>,
    pid: u32,
    /// Which holder of this run it is: a new one can give out the id of a
    /// display that went with an earlier one.
    epoch: u64,
}

impl Link {
    fn end_if_stuck(&self, answer: &Result<Answer>) {
        if answer
            .as_ref()
            .is_err_and(|e| e.kind() == ErrorKind::WouldBlock)
        {
            // SAFETY: a signal to the holder this run started or took over, which still has its end of the socket.
            unsafe { libc::kill(self.pid.cast_signed(), libc::SIGKILL) };
        }
    }
}

struct Links {
    current: Option<Link>,
    epoch: u64,
}

static LINKS: Mutex<Links> = Mutex::new(Links {
    current: None,
    epoch: 0,
});

/// The displays stay for the next run, so this one changes none. Apart from
/// `LINKS`, which is locked while the holder answers.
static KEPT: AtomicBool = AtomicBool::new(false);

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
    if keeps() || links.failed() {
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
        self.current
            .as_ref()
            .is_some_and(|l| l.epoch == epoch && l.lines.is_some())
    }

    fn failed(&self) -> bool {
        self.current.as_ref().is_some_and(|l| l.lines.is_none())
    }

    /// Ask the holder and wait for its answer. One that fails is let go,
    /// and its displays with it.
    fn ask(&mut self, ask: &Ask) -> Result<Answer> {
        let link = self.current.as_mut().ok_or(ErrorKind::NotConnected)?;
        let lines = link.lines.as_mut().ok_or(ErrorKind::NotConnected)?;
        let answer = lines.send(ask).and_then(|()| lines.receive());
        if let Err(error) = &answer {
            tracing::error!("displays: the holder {} failed: {error}", link.pid);
            link.end_if_stuck(&answer);
            link.lines = None;
        }
        answer
    }

    fn clear(&mut self) {
        if self.failed() {
            self.current = None;
        }
    }

    fn connect(&mut self, lines: Lines, pid: u32) -> Result<()> {
        limit(lines.stream(), ANSWER_WAIT)?;
        self.epoch += 1;
        watch(pid, self.epoch)?;
        self.current = Some(Link {
            lines: Some(lines),
            pid,
            epoch: self.epoch,
        });
        Ok(())
    }
}

fn limit(stream: &UnixStream, wait: Duration) -> Result<()> {
    stream.set_read_timeout(Some(wait))?;
    stream.set_write_timeout(Some(wait))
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
            if let Some(link) = links.current.as_mut().filter(|l| l.epoch == epoch)
                && !keeps()
            {
                link.lines = None;
                tracing::error!("displays: the holder is gone, and its displays with it");
                native::main_async(|| native::send(Native::DisplaysLost));
            }
        })?;
    Ok(())
}

/// The app has let go of every display that went with a failed holder: the
/// next display may start another one.
pub(crate) fn cleared() {
    LINKS.lock().clear();
}

/// Keep every display for the next run of the app, which `resume`s them
/// at `path` within `wait` with `note` and `fds`. From here on this run
/// removes no display. False when the holder can't, and nothing changed.
pub(crate) fn keep(path: &Path, wait: Duration, note: String, fds: &[BorrowedFd<'_>]) -> bool {
    let Some(mut links) = LINKS.try_lock_for(KEEP_WAIT) else {
        return false;
    };
    let Some(lines) = links.current.as_ref().and_then(|l| l.lines.as_ref()) else {
        return false;
    };
    if fds.len() > fds::MOST || limit(lines.stream(), KEEP_WAIT).is_err() {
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
    KEPT.store(true, Ordering::Release);
    let confirmed = links.current.as_mut().is_some_and(|link| {
        let Some(mut lines) = link.lines.take() else {
            return false;
        };
        let answer = fds::send(lines.stream(), fds).and_then(|()| lines.receive());
        // It may keep them all the same, for a next run that then resumes
        // what this one is about to dismiss.
        link.end_if_stuck(&answer);
        matches!(answer, Ok(Answer::Done(true)))
    });
    KEPT.store(confirmed, Ordering::Release);
    confirmed
}

/// Whether the displays stay for the next run of the app.
pub(crate) fn keeps() -> bool {
    KEPT.load(Ordering::Acquire)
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
    /// The handle of display `id`, once. None when the holder is gone.
    pub(in crate::mac::display) fn held(&mut self, id: u32) -> Option<Held> {
        let at = self.displays.iter().position(|&d| d == id)?;
        self.displays.swap_remove(at);
        let epoch = self.epoch;
        LINKS.lock().is_current(epoch).then(|| Held { id, epoch })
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
    limit(&stream, ANSWER_WAIT)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_other_holder_starts_until_the_lost_displays_are_cleared() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let mut links = Links {
            current: Some(Link {
                lines: Some(Lines::new(ours)),
                pid: 0,
                epoch: 1,
            }),
            epoch: 1,
        };
        links.clear();
        assert!(links.is_current(1) && !links.failed());
        drop(theirs);
        assert!(links.ask(&Ask::Release { id: 40 }).is_err());
        assert!(links.failed() && !links.is_current(1));
        assert!(links.ask(&Ask::Release { id: 40 }).is_err());
        links.clear();
        assert!(links.current.is_none());
    }

    #[test]
    fn a_holder_that_never_confirms_it_keeps_the_displays_is_ended() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let mut process = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        LINKS.lock().current = Some(Link {
            lines: Some(Lines::new(ours)),
            pid: process.id(),
            epoch: 1,
        });
        let holder = std::thread::spawn(move || {
            let mut lines = Lines::new(theirs);
            lines.receive::<Ask>().unwrap();
            lines.send(&Answer::Done(true)).unwrap();
            lines
        });
        let kept = keep(Path::new("unused"), Duration::ZERO, String::new(), &[]);
        assert!(!kept && !keeps());
        assert!(!process.wait().unwrap().success());
        drop(holder.join().unwrap());
        cleared();
    }

    #[test]
    fn a_display_whose_holder_went_before_it_was_resumed_blocks_nothing() {
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut resumed = Resumed {
                note: (),
                fds: Vec::new(),
                displays: vec![7],
                epoch: u64::MAX,
            };
            done.send(resumed.held(7).is_none()).ok();
        });
        assert_eq!(finished.recv_timeout(Duration::from_secs(5)), Ok(true));
    }
}
