//! Deadline-bounded Wayland socket polling and event queue dispatch.
//!
//! `wayland-client`'s `EventQueue::roundtrip` and `blocking_dispatch` block on
//! an unbounded `poll(..., None)`. Using these helpers guarantees stalled
//! compositors time out cleanly instead of hanging capture or input workers.

use anyhow::Result;
use std::os::fd::{AsFd as _, AsRawFd as _, RawFd};
use std::time::Instant;
use wayland_client::backend::WaylandError;
use wayland_client::{Connection, EventQueue};

/// Poll `fd` for `events` (`POLLIN` or `POLLOUT`) strictly bounded by `deadline`.
pub(crate) fn poll_fd_until(
    fd: RawFd,
    events: libc::c_short,
    deadline: Instant,
    label: &str,
) -> Result<()> {
    let mut pfd = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            anyhow::bail!("{label} timed out");
        }
        let ms = i32::try_from(rem.as_millis()).unwrap_or(i32::MAX).max(1);
        // SAFETY: `pfd` points to one valid `libc::pollfd` for the open Wayland socket fd.
        let rc = unsafe { libc::poll(&raw mut pfd, 1, ms) };
        if rc > 0 {
            return Ok(());
        }
        if rc == 0 {
            anyhow::bail!("{label} timed out");
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err.into());
        }
    }
}

/// Flush outgoing Wayland requests without blocking past `deadline`.
pub(crate) fn flush_until<S>(
    conn: &Connection,
    eq: &EventQueue<S>,
    deadline: Instant,
    label: &str,
) -> Result<()> {
    loop {
        match eq.flush() {
            Ok(()) => return Ok(()),
            Err(WaylandError::Io(ref e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                poll_fd_until(conn.as_fd().as_raw_fd(), libc::POLLOUT, deadline, label)?;
            }
            Err(err) => return Err(err.into()),
        }
    }
}

/// Dispatch already-queued Wayland events or wait for new socket events up to `deadline`.
pub(crate) fn dispatch_once_until<S>(
    conn: &Connection,
    eq: &mut EventQueue<S>,
    state: &mut S,
    deadline: Instant,
    label: &str,
) -> Result<()> {
    if eq.dispatch_pending(state)? > 0 {
        return Ok(());
    }
    flush_until(conn, eq, deadline, label)?;
    let Some(guard) = eq.prepare_read() else {
        eq.dispatch_pending(state)?;
        return Ok(());
    };
    let fd = guard.connection_fd().as_raw_fd();
    if let Err(err) = poll_fd_until(fd, libc::POLLIN, deadline, label) {
        drop(guard);
        return Err(err);
    }
    match guard.read() {
        Ok(_) => {}
        Err(WaylandError::Io(ref e)) if e.kind() == std::io::ErrorKind::WouldBlock => {}
        Err(err) => return Err(err.into()),
    }
    eq.dispatch_pending(state)?;
    Ok(())
}
