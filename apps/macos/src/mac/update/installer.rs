//! Sparkle's `Autoupdate`, the process that holds a staged update and
//! installs it once this app is gone. Its exit is the only proof that it
//! won't: Sparkle answers `SPUCancelInstallation` with nothing, and its own
//! probe takes an installer that doesn't reply for gone (2.11.2).
//!
//! Sparkle runs the copy in its own framework, inside the app it updates.
//! That path is what makes an installer this app's: another copy of Agent
//! Screen has the same bundle id, and an installer with the same arguments.

use crate::mac::app;
use agent_screen_model::update::Quit;
use objc2_foundation::NSBundle;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(50);
const PROGRAM: &str = "Autoupdate";

/// A process by its pid and its start, in microseconds, which a later
/// process with the same pid doesn't share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Process {
    pub(super) pid: i32,
    pub(super) start: u64,
}

/// What the process table says of an app's installer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Presence {
    Absent,
    Running(Vec<Process>),
    /// The table can't be read, or has a process that may be the installer
    /// and that this user can't tell apart or end.
    Unknown,
}

/// What macOS shows of one process, or why it doesn't.
pub(super) struct Seen {
    pub(super) start: io::Result<u64>,
    pub(super) executable: io::Result<PathBuf>,
    pub(super) name: io::Result<String>,
    /// `<its own path> <app> <bundle id> <type> <home> <user> <restricted>`
    /// for an `Autoupdate` of Sparkle 2.11.2. One of 2.10.1, which can still
    /// run when the version it installed starts, has `<its own path>
    /// <bundle id> <home> <user>`.
    pub(super) arguments: Option<Vec<String>>,
}

impl Seen {
    /// The start comes first: a pid that changes hands in between then
    /// carries one that `Installer::end` finds changed.
    fn of(pid: i32) -> Self {
        let start = app::process_start(pid);
        let executable = app::executable(pid);
        Self {
            start,
            name: app::short_name(pid),
            // Only what the path leaves open needs them.
            arguments: executable.is_err().then(|| app::arguments(pid)).flatten(),
            executable,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// It isn't this app's installer, or it has exited.
    Other,
    /// It is, and started then.
    Ours(u64),
    Unclear,
}

/// The installer of the app at `bundle`, a path as the kernel gives it.
pub(super) struct Installer {
    pub(super) bundle: PathBuf,
    pub(super) bundle_id: String,
}

impl Installer {
    /// The one of the app whose main program is `executable`. None for a
    /// program outside an app, which has no Sparkle.
    fn of(executable: &Path) -> Option<Self> {
        let contents = executable.parent()?.parent()?;
        let bundle = contents.parent()?.into();
        let bundle_id = NSBundle::mainBundle().bundleIdentifier()?.to_string();
        contents
            .ends_with("Contents")
            .then_some(Self { bundle, bundle_id })
    }

    /// Whether `arguments` are those of another app's installer: they don't
    /// have this app's bundle id, whose place differs between Sparkle's
    /// versions. Having it proves nothing: every copy of this app does.
    fn for_another_app(&self, arguments: Option<&[String]>) -> bool {
        arguments
            .is_some_and(|arguments| arguments.len() > 1 && !arguments.contains(&self.bundle_id))
    }

    fn judge(&self, seen: &Seen) -> Verdict {
        let gone = |error: &io::Error| error.raw_os_error() == Some(libc::ESRCH);
        match &seen.executable {
            Ok(path) if path.ends_with(PROGRAM) && path.starts_with(&self.bundle) => {
                match &seen.start {
                    Ok(start) => Verdict::Ours(*start),
                    Err(error) if gone(error) => Verdict::Other,
                    Err(_) => Verdict::Unclear,
                }
            }
            Ok(_) => Verdict::Other,
            Err(error) if gone(error) => Verdict::Other,
            Err(_) => match &seen.name {
                Ok(name) if name != PROGRAM => Verdict::Other,
                Err(error) if gone(error) => Verdict::Other,
                // An app that replaced itself leaves its installer without
                // a path until that exits.
                Ok(_) if self.for_another_app(seen.arguments.as_deref()) => Verdict::Other,
                _ => Verdict::Unclear,
            },
        }
    }

    pub(super) fn presence(&self) -> Presence {
        self.presence_among(app::all_process_ids(), Seen::of)
    }

    pub(super) fn presence_among(
        &self,
        pids: io::Result<Vec<i32>>,
        see: impl Fn(i32) -> Seen,
    ) -> Presence {
        let pids = match pids {
            Ok(pids) => pids,
            Err(error) => {
                tracing::warn!("update: couldn't list the processes: {error}");
                return Presence::Unknown;
            }
        };
        let mut ours = Vec::new();
        let mut unclear = false;
        for pid in pids {
            match self.judge(&see(pid)) {
                Verdict::Ours(start) => ours.push(Process { pid, start }),
                Verdict::Unclear => {
                    tracing::warn!("update: process {pid} may be the installer");
                    unclear = true;
                }
                Verdict::Other => {}
            }
        }
        if !ours.is_empty() {
            Presence::Running(ours)
        } else if unclear {
            Presence::Unknown
        } else {
            Presence::Absent
        }
    }

    /// End those of `processes` that still are this app's installer. Before
    /// this app is gone it has touched nothing but its own copy of the
    /// update, so ending it there leaves the app whole.
    pub(super) fn end(&self, processes: &[Process]) {
        for &Process { pid, start } in processes {
            if self.judge(&Seen::of(pid)) != Verdict::Ours(start) {
                continue;
            }
            // SAFETY: `kill` takes any pid and signal and touches no memory. The process is this app's own installer.
            let failed = unsafe { libc::kill(pid, libc::SIGKILL) } != 0;
            if failed {
                let error = io::Error::last_os_error();
                tracing::warn!("update: couldn't end the installer {pid}: {error}");
            }
        }
    }
}

/// This app's installer. The error: macOS doesn't say where this app is.
fn of_this_app() -> io::Result<Option<Installer>> {
    app::executable(crate::num::own_pid()).map(|path| Installer::of(&path))
}

/// This app's installer in the process table now.
pub(super) fn presence() -> Presence {
    match of_this_app() {
        Ok(None) => Presence::Absent,
        Ok(Some(installer)) => installer.presence(),
        Err(error) => {
            tracing::warn!("update: couldn't read this app's own path: {error}");
            Presence::Unknown
        }
    }
}

/// End those of `processes` that still are this app's installer. Whether
/// they are gone shows in the next `presence`.
pub(super) fn end(processes: &[Process]) {
    if let Ok(Some(installer)) = of_this_app() {
        installer.end(processes);
    }
}

/// Whether launchd has no job left for this app's installer.
pub(super) fn job_is_gone() -> bool {
    match of_this_app() {
        Ok(None) => true,
        Ok(Some(installer)) => installer.job_is_gone(),
        Err(_) => false,
    }
}

/// Whether a staged update's installer runs, or may.
pub(super) fn may_run() -> bool {
    presence() != Presence::Absent
}

/// The time a quit waits in.
pub(super) trait Clock {
    /// Since the wait began.
    fn elapsed(&self) -> Duration;
    fn sleep(&self, time: Duration);
}

impl Clock for Instant {
    fn elapsed(&self) -> Duration {
        Self::elapsed(self)
    }
    fn sleep(&self, time: Duration) {
        std::thread::sleep(time);
    }
}

/// Wait until `look` finds no cancelled installer any more, and `end` one
/// that doesn't exit by itself. False when it may still run or start after
/// that.
pub(super) fn wait_until_gone(
    clock: &impl Clock,
    look: impl Fn() -> Presence,
    end: impl Fn(&[Process]),
) -> bool {
    let mut ended = false;
    loop {
        let presence = look();
        let step = Quit::next(clock.elapsed(), presence != Presence::Absent, ended);
        match step {
            Quit::Go => return true,
            Quit::Stay => {
                tracing::error!(
                    "update: the cancelled installer may still run and would install once the \
                     app is gone, so the app doesn't quit ({presence:?})"
                );
                return false;
            }
            Quit::EndInstaller => {
                tracing::warn!("update: the cancelled installer doesn't exit, so the quit ends it");
                ended = true;
            }
            Quit::Wait => {}
        }
        if ended && let Presence::Running(processes) = &presence {
            end(processes);
        }
        clock.sleep(POLL);
    }
}
