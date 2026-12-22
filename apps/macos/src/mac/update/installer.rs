//! Sparkle's `Autoupdate`, the process that holds a staged update and
//! installs it once this app is gone. Its exit is the only proof that it
//! won't: Sparkle answers `SPUCancelInstallation` with nothing, and its own
//! probe takes an installer that doesn't reply for gone (2.10.1).

use super::disarming;
use crate::mac::{app, native};
use agent_screen_model::update::Quit;
use objc2_foundation::NSBundle;
use std::cell::RefCell;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(50);

type Waiting = Box<dyn FnOnce(bool)>;

thread_local! {
    /// The quit that waits, told whether it goes ahead.
    static QUIT: RefCell<Option<Waiting>> = const { RefCell::new(None) };
}

/// The app an installer works for: `Autoupdate <bundle id> <home> <user>`.
pub(super) struct Installer {
    pub(super) bundle_id: String,
    pub(super) bundle: PathBuf,
}

impl Installer {
    fn of_this_app() -> Option<Self> {
        let main = NSBundle::mainBundle();
        let bundle = PathBuf::from(main.bundlePath().to_string());
        Some(Self {
            bundle_id: main.bundleIdentifier()?.to_string(),
            bundle: fs_err::canonicalize(&bundle).unwrap_or(bundle),
        })
    }

    pub(super) fn pids(&self) -> Vec<i32> {
        app::process_ids()
            .into_iter()
            .filter(|&pid| {
                app::process_path(pid).is_some_and(|path| {
                    path.file_name().is_some_and(|name| name == "Autoupdate")
                        // Another user's process, such as an installer that
                        // runs as root, hides its arguments.
                        && app::arguments(pid).map_or_else(
                            || path.starts_with(&self.bundle),
                            |arguments| arguments.get(1) == Some(&self.bundle_id),
                        )
                })
            })
            .collect()
    }

    /// Before this app is gone the installer has touched nothing but its
    /// own copy of the update, so ending it there leaves the app whole.
    pub(super) fn end(&self) {
        for pid in self.pids() {
            // SAFETY: `kill` takes any pid and signal and touches no memory. The process is this app's own installer.
            let failed = unsafe { libc::kill(pid, libc::SIGKILL) } != 0;
            if failed {
                let error = std::io::Error::last_os_error();
                tracing::warn!("update: couldn't end the installer {pid}: {error}");
            }
        }
    }
}

/// Whether a staged update's installer runs.
pub(super) fn running() -> bool {
    Installer::of_this_app().is_some_and(|installer| !installer.pids().is_empty())
}

/// Tell `done` on the main thread whether a quit goes ahead: at once unless
/// an installer is being cancelled, else once its process is gone. One that
/// doesn't exit by itself is ended. False when even that fails: quitting
/// would install what was cancelled.
pub(crate) fn when_cancelled(done: impl FnOnce(bool) + 'static) {
    if !disarming() {
        done(true);
        return;
    }
    QUIT.with(|quit| *quit.borrow_mut() = Some(Box::new(done)));
    std::thread::spawn(|| {
        let goes = wait_until_gone(Installer::of_this_app().as_ref());
        native::main_runloop(move || {
            if let Some(done) = QUIT.with(|quit| quit.borrow_mut().take()) {
                done(goes);
            }
        });
    });
}

pub(super) fn wait_until_gone(installer: Option<&Installer>) -> bool {
    let start = Instant::now();
    let mut ended = false;
    loop {
        let running = installer.is_some_and(|installer| !installer.pids().is_empty());
        match Quit::next(start.elapsed(), running, ended) {
            Quit::Wait => std::thread::sleep(POLL),
            Quit::EndInstaller => {
                tracing::warn!("update: the cancelled installer doesn't exit, so the quit ends it");
                if let Some(installer) = installer {
                    installer.end();
                }
                ended = true;
            }
            Quit::Go => return true,
            Quit::Stay => {
                tracing::error!(
                    "update: the cancelled installer still runs and would install once the app \
                     is gone, so the app doesn't quit"
                );
                return false;
            }
        }
    }
}
