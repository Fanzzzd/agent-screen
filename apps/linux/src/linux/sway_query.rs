//! Questions to Sway from the input thread. They end at a deadline, or at
//! once when their command is cancelled, however Sway stalls.

use super::input::{CANCEL_SLICE, TaskCancel};
use super::sway_ipc::{MSG_GET_TREE, SwayWindow, exchange, parse_windows};
use super::wayland_io::poll_fd_until;
use anyhow::Result;
use socket2::{Domain, SockAddr, Socket, Type};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd as _;
use std::path::Path;
use std::time::Instant;

/// The windows of the Sway at `sway_sock`, if it says so by `deadline`.
pub(crate) fn read_windows_until(
    sway_sock: &Path,
    deadline: Instant,
    cancel: &TaskCancel<'_>,
) -> Result<Vec<SwayWindow>> {
    let mut sway = Bounded {
        socket: Socket::new(Domain::UNIX, Type::STREAM, None)?,
        deadline,
        cancel,
    };
    sway.connect(sway_sock)?;
    let tree = exchange(&mut sway, MSG_GET_TREE, &[])?;
    Ok(parse_windows(&tree))
}

struct Bounded<'a> {
    socket: Socket,
    deadline: Instant,
    cancel: &'a TaskCancel<'a>,
}

impl Bounded<'_> {
    fn connect(&self, sway_sock: &Path) -> io::Result<()> {
        self.socket.set_nonblocking(true)?;
        let address = SockAddr::unix(sway_sock)?;
        loop {
            self.check()?;
            match self.socket.connect(&address) {
                // Sway has not taken earlier callers yet. No poll tells when it has.
                Err(why) if why.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(self.slice().saturating_duration_since(Instant::now()));
                }
                done => return done,
            }
        }
    }

    fn check(&self) -> io::Result<()> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other("input command cancelled"));
        }
        if Instant::now() >= self.deadline {
            let why = "the compositor did not answer in time";
            return Err(io::Error::new(ErrorKind::TimedOut, why));
        }
        Ok(())
    }

    /// When a wait must look for its end again.
    fn slice(&self) -> Instant {
        self.deadline.min(Instant::now() + CANCEL_SLICE)
    }

    /// Take `step` once the socket is ready for it.
    fn when_ready<T>(
        &mut self,
        events: libc::c_short,
        mut step: impl FnMut(&mut Socket) -> io::Result<T>,
    ) -> io::Result<T> {
        loop {
            self.check()?;
            match step(&mut self.socket) {
                Err(why) if why.kind() == ErrorKind::WouldBlock => {
                    // The next step tells what ended the wait.
                    poll_fd_until(self.socket.as_raw_fd(), events, self.slice(), "Sway").ok();
                }
                done => return done,
            }
        }
    }
}

impl Read for Bounded<'_> {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        self.when_ready(libc::POLLIN, |socket| socket.read(into))
    }
}

impl Write for Bounded<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.when_ready(libc::POLLOUT, |socket| socket.write(bytes))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "sway_query_tests.rs"]
mod tests;
