//! The Display Holder: a process of Agent Screen's that owns every
//! `CGVirtualDisplay`. macOS removes a display when the process that made
//! it ends, so a display outlives an update's restart only in a process
//! that doesn't restart.
//!
//! The app starts `AgentScreen hold-displays` with one end of a socket pair
//! as its standard input, before its first display. Whenever the app goes,
//! by a quit, a crash or a kill, the holder reads the end of the stream and
//! goes too, with every display. Only `Ask::Keep`, just before an update's
//! restart, makes it wait at a socket path for the next run of the app.
//!
//! After an update the holder still runs the old version's code. Change the
//! messages here only by adding to them, and raise `PROTOCOL` for a change
//! an older holder can't serve: the app then lets that holder's displays go.

use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

mod client;
mod fds;
mod raw;
mod server;
#[cfg(test)]
mod tests;

pub(super) use client::{Held, make};
pub(crate) use client::{Resumed, cleared, keep, keeps, pid, resume};
pub(crate) use server::serve;

const PROTOCOL: u32 = 1;

/// A display to make, as `CGVirtualDisplayDescriptor` takes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Spec {
    pub name: String,
    /// The largest size it may take later, in pixels.
    pub max_pixels: (u32, u32),
    pub millimeters: (f64, f64),
    pub vendor: u32,
    pub product: u32,
    pub serial: u32,
    pub mode: Mode,
}

/// The one mode a display runs at, in points.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Mode {
    pub width: u32,
    pub height: u32,
    pub hz: f64,
    pub hidpi: bool,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
enum Ask {
    Make(Spec),
    SetMode {
        id: u32,
        mode: Mode,
    },
    Release {
        id: u32,
    },
    /// Keep every display for the next run of the app, which connects to
    /// `path` within `secs`. It gets `note`, and `fds` descriptors that
    /// follow the answer to this.
    Keep {
        path: PathBuf,
        secs: u64,
        note: String,
        fds: usize,
    },
    /// The next run takes the displays over: the descriptors follow.
    Take,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
enum Answer {
    Made(Option<u32>),
    Done(bool),
}

/// The holder's first line to the app's next run.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Hello {
    protocol: u32,
    pid: u32,
    displays: Vec<u32>,
    note: String,
    fds: usize,
}

/// One line of JSON each way at a time: nothing follows a line until it is
/// answered, so descriptors sent between lines are never read as text.
struct Lines(BufReader<UnixStream>);

impl Lines {
    fn new(stream: UnixStream) -> Self {
        Self(BufReader::new(stream))
    }

    fn stream(&self) -> &UnixStream {
        self.0.get_ref()
    }

    fn send(&self, message: &impl Serialize) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        self.stream().write_all(&line)
    }

    /// The next line; an error once the other end is gone.
    fn receive<T: serde::de::DeserializeOwned>(&mut self) -> std::io::Result<T> {
        let mut line = String::new();
        if self.0.read_line(&mut line)? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        Ok(serde_json::from_str(&line)?)
    }
}
