//! The crash record and the running marker, per instance in the state
//! folder (issue #379, `agent_screen_model::crash`): `crash-<instance>.json`,
//! which the panic hook writes, and `running-<instance>.json`, which a
//! launch writes and a clean quit removes. The next launch reads both and
//! offers the crash on the crash card.

use agent_screen_model::crash::{self as model, Marker, Record};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

/// The crash the card offers, until Report… or Dismiss.
static PENDING: Mutex<Option<Record>> = Mutex::new(None);

fn file(name: &str) -> PathBuf {
    let instance = agent_screen_mcp::endpoint::instance().unwrap_or_else(|| "default".into());
    agent_screen_mcp::endpoint::state_dir().join(format!("{name}-{instance}.json"))
}

fn record_path() -> PathBuf {
    file("crash")
}

fn marker_path() -> PathBuf {
    file("running")
}

fn read(path: &PathBuf) -> Option<serde_json::Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn write(path: &PathBuf, value: &serde_json::Value) {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    if let Err(error) = std::fs::write(path, value.to_string()) {
        log::warn!("crash: {}: {error}", path.display());
    }
}

/// In the panic hook, before anything that can fail: the record of this
/// panic, with `backtrace` as `Backtrace` prints it.
pub(crate) fn write_panic(info: &std::panic::PanicHookInfo<'_>, backtrace: &str) {
    let payload = info.payload();
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("");
    let location = info.location().map(|l| (l.file(), l.line(), l.column()));
    // The record stays on disk: no home folder or account name in it.
    // Plain replaces only: nothing in the hook that could panic again.
    let mut message = message.to_string();
    for (key, marker) in [("HOME", "~"), ("USER", "[user]")] {
        if let Ok(value) = std::env::var(key)
            && value.len() >= 3
        {
            message = message.replace(&value, marker);
        }
    }
    let record = Record::panic(
        &agent_screen_mcp::diagnostics::release_version(env!("CARGO_PKG_VERSION")),
        crate::reports::now_ms(),
        std::process::id(),
        &message,
        location,
        backtrace,
    );
    let path = record_path();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).ok();
    }
    std::fs::write(path, record.to_json().to_string()).ok();
}

/// A panic off the main thread the app lived through: it didn't quit, so
/// the crash it offers, if any, is the one from before.
pub(crate) fn lived_on() {
    match PENDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
    {
        Some(earlier) => write(&record_path(), &earlier.to_json()),
        None => {
            std::fs::remove_file(record_path()).ok();
        }
    }
}

/// Whether the marker's process still runs: Agent Screen's binary, and,
/// when the marker knows it, the same start, so a reused pid (an
/// `AgentScreen mcp` pipe runs the same binary) isn't taken for it.
fn runs_agent_screen(marker: &Marker) -> bool {
    agent_screen_mcp::process::identity(i64::from(marker.pid)).is_some_and(|i| {
        i.executable.ends_with("/AgentScreen")
            && (marker.start_us == 0 || i.start_us == marker.start_us)
    })
}

/// This boot's session id, `kern.bootsessionuuid`: fixed for a boot,
/// whatever NTP or sleep do to the clock. Empty when macOS won't say.
fn boot_session() -> String {
    let name = c"kern.bootsessionuuid";
    let mut buf = [0u8; 64];
    let mut size = buf.len();
    // SAFETY: sysctlbyname writes at most `size` bytes into `buf`.
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return String::new();
    }
    let bytes = &buf[..size.min(buf.len())];
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

/// The marker's path for the SIGTERM handler, set before it is installed
/// and never freed: an atomic load is all the handler does to find it.
static MARKER_C: std::sync::atomic::AtomicPtr<libc::c_char> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// Write end of the self-pipe that wakes the SIGTERM cleanup thread so
/// recordings finalize outside signal context.
static SIGTERM_PIPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// Set on the first SIGTERM so a second SIGTERM exits immediately instead of
/// waiting for recording finalization.
static SIGTERM_SEEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A logout or `kill` ends an accessory app with SIGTERM, often without
/// its quit hook: that is a quit, not a crash. On the first SIGTERM, wake
/// the background cleanup thread over a non-blocking pipe (async-signal-safe)
/// so active recordings finalize cleanly before the process exits with
/// SIGTERM. A second SIGTERM (or a missing pipe) unlinks the marker and
/// re-raises SIGTERM immediately. Only async-signal-safe calls.
extern "C" fn on_sigterm(_: libc::c_int) {
    let first = !SIGTERM_SEEN.swap(true, std::sync::atomic::Ordering::AcqRel);
    let fd = SIGTERM_PIPE.load(std::sync::atomic::Ordering::Acquire);
    if first && fd >= 0 {
        let byte: u8 = 1;
        // SAFETY: `write` is async-signal-safe and the write end is non-blocking.
        let n = unsafe { libc::write(fd, (&raw const byte).cast(), 1) };
        if n == 1 {
            return;
        }
    }
    let path = MARKER_C.load(std::sync::atomic::Ordering::Acquire);
    if !path.is_null() {
        // SAFETY: unlink, signal and raise are async-signal-safe; `path`
        // is a leaked NUL-terminated string set before the handler was.
        unsafe {
            libc::unlink(path);
        }
    }
    // SAFETY: as above.
    unsafe {
        libc::signal(libc::SIGTERM, libc::SIG_DFL);
        libc::raise(libc::SIGTERM);
    }
}

fn spawn_sigterm_watcher() {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `pipe` writes two valid file descriptors on success.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return;
    }
    let (read_fd, write_fd) = (fds[0], fds[1]);
    // SAFETY: setting FD_CLOEXEC and O_NONBLOCK on our newly created pipe fds.
    unsafe {
        for fd in [read_fd, write_fd] {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
        let wflags = libc::fcntl(write_fd, libc::F_GETFL);
        if wflags >= 0 {
            libc::fcntl(write_fd, libc::F_SETFL, wflags | libc::O_NONBLOCK);
        }
    }
    let spawned = std::thread::Builder::new()
        .name("sigterm-watcher".into())
        .spawn(move || {
            let mut byte = 0u8;
            loop {
                // SAFETY: reading 1 byte from our pipe read end.
                let n = unsafe { libc::read(read_fd, (&raw mut byte).cast(), 1) };
                if n > 0 {
                    break;
                }
                if n == 0 {
                    return;
                }
                if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                    return;
                }
            }
            // Normal thread context: finalize active recordings, cancel starts,
            // finish the Autonomy saves a Stop left running, remove the
            // running marker, flush logs, then end with SIGTERM.
            crate::mac::recording::stop_all();
            crate::autonomy::drain_saves();
            clean_quit();
            let _ = crate::lifecycle::flush();
            // SAFETY: restoring default SIGTERM disposition and re-raising.
            unsafe {
                libc::signal(libc::SIGTERM, libc::SIG_DFL);
                libc::raise(libc::SIGTERM);
            }
        });
    if spawned.is_ok() {
        SIGTERM_PIPE.store(write_fd, std::sync::atomic::Ordering::Release);
    } else {
        // SAFETY: closing unused fds if thread spawn failed.
        unsafe {
            libc::close(read_fd);
            libc::close(write_fd);
        }
    }
}

fn catch_sigterm() {
    use std::os::unix::ffi::OsStrExt;
    if let Ok(path) = std::ffi::CString::new(marker_path().as_os_str().as_bytes())
        && MARKER_C
            .compare_exchange(
                std::ptr::null_mut(),
                path.into_raw(),
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok()
    {
        spawn_sigterm_watcher();
        // SAFETY: installs a handler that makes only async-signal-safe calls.
        unsafe {
            libc::signal(
                libc::SIGTERM,
                on_sigterm as extern "C" fn(libc::c_int) as libc::sighandler_t,
            );
        }
    }
}

/// At launch, once this app owns the instance: what the last launch left,
/// and this launch's marker. A process that crashed past the panic hook
/// lingers while macOS writes its crash report, so a marker's process that
/// still runs gets up to 5 s to go.
pub(crate) fn at_launch() {
    let own = std::process::id();
    let record = read(&record_path()).and_then(|v| Record::from_json(&v));
    let boot = boot_session();
    let marker = read(&marker_path())
        .and_then(|v| Marker::from_json(&v))
        .filter(|m| {
            let this_boot = m.from_this_boot(&boot);
            if !this_boot {
                log::info!("crash: the running marker is from an earlier boot; not a crash");
            }
            this_boot
        });
    let alive = marker.as_ref().is_some_and(|m| {
        m.pid != own
            && record.as_ref().is_none_or(|r| r.shown)
            && (0..50).all(|_| {
                let alive = runs_agent_screen(m);
                if alive {
                    std::thread::sleep(Duration::from_millis(100));
                }
                alive
            })
    });
    let launch = model::at_launch(
        record,
        marker.as_ref(),
        own,
        alive,
        crate::reports::now_ms(),
    );
    if launch.drop_record {
        log::info!("crash: the card showed the last crash at an earlier launch; dropped");
        std::fs::remove_file(record_path()).ok();
    }
    if let Some(record) = &launch.show {
        log::info!(
            "crash: the last launch quit unexpectedly ({:?}, version {}); the crash card offers a report",
            record.kind,
            record.version
        );
        write(&record_path(), &record.to_json());
    }
    write(
        &marker_path(),
        &Marker {
            pid: own,
            version: agent_screen_mcp::diagnostics::release_version(env!("CARGO_PKG_VERSION")),
            started_ms: crate::reports::now_ms(),
            boot,
            start_us: agent_screen_mcp::process::identity(i64::from(own)).map_or(0, |i| i.start_us),
        }
        .to_json(),
    );
    catch_sigterm();
    *PENDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = launch.show;
}

/// The crash the card offers.
pub(crate) fn pending() -> Option<Record> {
    PENDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// The card showed the crash: a launch after this one drops it.
pub(crate) fn mark_shown() {
    let mut pending = PENDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(record) = pending.as_mut().filter(|r| !r.shown) {
        record.shown = true;
        write(&record_path(), &record.to_json());
    }
}

/// Report… or Dismiss: the record goes.
pub(crate) fn resolve() {
    PENDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    std::fs::remove_file(record_path()).ok();
}

/// A clean quit: the next launch finds no marker. Another launch's marker
/// stays.
pub(crate) fn clean_quit() {
    let path = marker_path();
    let own = read(&path)
        .and_then(|v| Marker::from_json(&v))
        .is_some_and(|m| m.pid == std::process::id());
    if own {
        std::fs::remove_file(path).ok();
    }
}

/// The crash as the Bug Report Card's report: version, diagnostics and
/// the record, redacted as `report_issue` redacts. Runs `id` and `scutil`
/// (`reports::who`), so call it off the main thread.
pub(crate) fn filing(record: &Record, aerospace: bool) -> agent_screen_model::report::Filing {
    use agent_screen_model::report::{self as report_model, Facts, Filing, Redactor};
    let build = agent_screen_mcp::diagnostics::build_identity(env!("CARGO_PKG_VERSION"));
    // The running build's revision says nothing of an older crashed one.
    let same = record.version == build.package_version;
    let facts = Facts {
        version: record.version.clone(),
        revision: build.git_revision.filter(|_| same),
        dirty: build.dirty.filter(|_| same),
        macos: Some(crate::reports::macos_version()),
        client: None,
        client_version: None,
        aerospace: Some(aerospace),
        diagnostics: serde_json::json!({
            "running_app": agent_screen_mcp::diagnostics::app_identity(env!("CARGO_PKG_VERSION")),
            "crashed_version": record.version,
            "crash_kind": format!("{:?}", record.kind),
            "update_channel": crate::mac::update::channel().as_str(),
        }),
        log: Vec::new(),
    };
    let (name, private) = crate::reports::who();
    let mut redactor = Redactor::new(Vec::<String>::new(), agent_screen_mcp::report::tool_names())
        .with_private(private.into_iter().chain(std::env::var("USER").ok()));
    if let Some(name) = name {
        redactor = redactor.with_name(&name);
    }
    let report = model::report(record, &facts, &redactor);
    let (url, _) = report_model::form_url(&report);
    Filing {
        agent: "Agent Screen".into(),
        title: report.title.clone(),
        fingerprint: report.fingerprint.clone(),
        url,
        body: report.review(),
    }
}
