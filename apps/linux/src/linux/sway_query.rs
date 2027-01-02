//! Questions to Sway from the input thread and for element actions. They end at
//! a deadline, or at once when their command is cancelled, however Sway stalls.

use super::input::{CANCEL_SLICE, CancelGuard, ControlWatch, TaskCancel};
use super::sway_ipc::{
    MSG_GET_TREE, MSG_RUN_COMMAND, SwayWindow, check_command_reply, exchange, parse_windows,
};
use super::wayland_io::poll_fd_until;
use anyhow::Result;
use serde_json::Value;
use socket2::{Domain, SockAddr, Socket, Type};
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::AsRawFd as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// The windows of the Sway at `sway_sock`, if it says so by `deadline`.
pub(crate) fn read_windows_until(
    sway_sock: &Path,
    deadline: Instant,
    cancel: &TaskCancel<'_>,
) -> Result<Vec<SwayWindow>> {
    let tree = ask_until(sway_sock, MSG_GET_TREE, &[], deadline, cancel)?;
    Ok(parse_windows(&tree))
}

/// Have the Sway at `sway_sock` raise `window` and give it the keyboard focus.
pub(crate) fn focus_until(
    sway_sock: &Path,
    window: i64,
    deadline: Instant,
    cancel: &TaskCancel<'_>,
) -> Result<()> {
    let command = format!("[con_id={window}] focus");
    let command = command.as_bytes();
    let reply = ask_until(sway_sock, MSG_RUN_COMMAND, command, deadline, cancel)?;
    check_command_reply(&reply)
}

fn ask_until(
    sway_sock: &Path,
    message: u32,
    payload: &[u8],
    deadline: Instant,
    cancel: &TaskCancel<'_>,
) -> Result<Value> {
    let mut sway = Bounded {
        socket: Socket::new(Domain::UNIX, Type::STREAM, None)?,
        deadline,
        cancel,
    };
    sway.connect(&SockAddr::unix(sway_sock)?)?;
    exchange(&mut sway, message, payload)
}

/// As [`read_windows_until`], for an agent's action that waits on an async
/// worker, which stays free meanwhile. It ends after `patience`, or at once
/// when dropped or once `control` has seen a Takeover, over by now or not.
pub(crate) async fn read_windows_within(
    sway_sock: PathBuf,
    patience: Duration,
    control: ControlWatch,
) -> Result<Vec<SwayWindow>> {
    let deadline = Instant::now() + patience;
    let task = Arc::new(AtomicBool::new(false));
    let _guard = CancelGuard {
        flag: task.clone(),
        disarmed: false,
    };
    tokio::task::spawn_blocking(move || {
        read_windows_until(&sway_sock, deadline, &control.cancel(&task))
    })
    .await?
}

struct Bounded<'a> {
    socket: Socket,
    deadline: Instant,
    cancel: &'a TaskCancel<'a>,
}

impl Bounded<'_> {
    fn connect(&self, address: &SockAddr) -> io::Result<()> {
        self.socket.set_nonblocking(true)?;
        loop {
            self.check()?;
            match self.socket.connect(address) {
                // Sway has not taken earlier callers yet. No poll tells when it has.
                Err(why) if why.kind() == ErrorKind::WouldBlock => {
                    std::thread::sleep(self.slice().saturating_duration_since(Instant::now()));
                }
                // The connection is being made.
                Err(why) if why.raw_os_error() == Some(libc::EINPROGRESS) => {
                    return self.connected();
                }
                done => return done,
            }
        }
    }

    /// Wait for a connection being made, and tell how it went.
    fn connected(&self) -> io::Result<()> {
        let fd = self.socket.as_raw_fd();
        while poll_fd_until(fd, libc::POLLOUT, self.slice(), "Sway").is_err() {
            self.check()?;
        }
        self.socket.take_error()?.map_or(Ok(()), Err)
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
