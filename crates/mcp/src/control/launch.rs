//! Starting the Agent Screen app on demand when the control socket or named
//! pipe is not yet listening.

use super::ControlError;
use crate::endpoint::{self, Reader, Writer};
#[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
use std::path::Path;
#[cfg(any(target_os = "linux", windows, test))]
use std::path::PathBuf;

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn unavailable(detail: &str) -> ControlError {
    ControlError::new(
        "unavailable",
        format!(
            "The Agent Screen app is not running and could not be started ({detail}). Ask the user to open Agent Screen."
        ),
    )
}

#[cfg(target_os = "macos")]
/// Start the Agent Screen app in the background and connect once it listens.
/// The server is the app's own binary, so it opens the bundle around
/// itself; a bare build opens the installed app by bundle id.
pub(super) async fn start_app(first: std::io::Error) -> Result<(Reader, Writer), ControlError> {
    let bundle = std::env::current_exe().ok().and_then(|exe| {
        exe.ancestors()
            .find(|p| p.extension().is_some_and(|e| e == "app"))
            .map(Path::to_path_buf)
    });
    let mut open = std::process::Command::new("/usr/bin/open");
    open.arg("-g");
    match &bundle {
        Some(app) => open.arg(app),
        None => open.args(["-b", "app.agentscreen.AgentScreen"]),
    };
    let status = open.status().map_err(|e| unavailable(&e.to_string()))?;
    if !status.success() {
        return Err(unavailable(&format!(
            "open exited with {status}; first error: {first}"
        )));
    }
    for _ in 0..75 {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        if let Ok(ends) = endpoint::connect().await {
            return Ok(ends);
        }
    }
    Err(unavailable("it did not answer within 15 s"))
}

#[cfg(any(target_os = "linux", test))]
/// Only launch `agent-screen-linux` when the control socket is missing or
/// stale (`ConnectionRefused`). Permission or other I/O errors are surfaced.
pub(super) fn should_launch_linux_app(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
    )
}

#[cfg(any(target_os = "linux", test))]
fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let Ok(meta) = fs_err::metadata(path) else {
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: `cpath` is a valid NUL-terminated path for a read-only `access(2)` check.
        unsafe { libc::access(cpath.as_ptr(), libc::X_OK) == 0 }
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

#[cfg(any(target_os = "linux", test))]
/// Resolve `agent-screen-linux` without fork-looping a standalone
/// `agent-screen-mcp` binary.
pub(super) fn linux_app_exe_in(current: &Path, fallbacks: &[PathBuf]) -> Option<PathBuf> {
    let name = current.file_name().and_then(std::ffi::OsStr::to_str)?;
    if name == "agent-screen-linux" {
        return Some(current.to_path_buf());
    }
    if let Some(sibling) = current.parent().map(|dir| dir.join("agent-screen-linux"))
        && is_executable_file(&sibling)
    {
        return Some(sibling);
    }
    fallbacks
        .iter()
        .map(|dir| dir.join("agent-screen-linux"))
        .find(|candidate| is_executable_file(candidate))
}

#[cfg(target_os = "linux")]
/// Start `agent-screen-linux` detached in its own process group with null
/// stdio and wait for its control socket to listen.
pub(super) async fn start_app(first: std::io::Error) -> Result<(Reader, Writer), ControlError> {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let mut fallbacks = Vec::new();
    if endpoint::instance().is_none() {
        if let Some(path) = std::env::var_os("PATH") {
            fallbacks.extend(std::env::split_paths(&path));
        }
        if let Some(home) = dirs::home_dir() {
            fallbacks.push(home.join(".local/bin"));
        }
        fallbacks.push(PathBuf::from("/usr/local/bin"));
        fallbacks.push(PathBuf::from("/usr/bin"));
    }
    let Some(app) = std::env::current_exe()
        .ok()
        .and_then(|exe| linux_app_exe_in(&exe, &fallbacks))
    else {
        return Err(unavailable(&format!(
            "agent-screen-linux not found; first error: {first}"
        )));
    };
    // Spawn an independent OS reaper thread before starting the daemon so
    // thread-creation failure cannot leak a zombie and waiting on the long-lived
    // daemon never blocks Tokio runtime shutdown.
    let (child_tx, child_rx) = std::sync::mpsc::sync_channel::<std::process::Child>(1);
    std::thread::Builder::new()
        .name("app-reap".into())
        .spawn(move || {
            if let Ok(mut child) = child_rx.recv() {
                child.wait().ok();
            }
        })
        .map_err(|e| unavailable(&format!("reaper thread: {e}; first error: {first}")))?;

    let child = std::process::Command::new(&app)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| unavailable(&format!("{}: {e}; first error: {first}", app.display())))?;
    child_tx.send(child).ok();
    for _ in 0..75 {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        if let Ok(ends) = endpoint::connect().await {
            return Ok(ends);
        }
    }
    Err(unavailable("it did not answer within 15 s"))
}

#[cfg(any(windows, test))]
/// Only launch `AgentScreen.exe` when the control named pipe is absent.
/// `ERROR_PIPE_BUSY` means a server already owns the pipe, so spawning a
/// second app instance would race with it.
pub(super) fn should_launch_windows_app(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound && !endpoint::is_pipe_busy(error)
}

#[cfg(any(windows, test))]
/// Resolve the Windows `AgentScreen.exe` to launch without fork-looping a
/// standalone `agent-screen-mcp.exe` binary.
pub(super) fn windows_app_exe_in(current: &Path, fallbacks: &[PathBuf]) -> Option<PathBuf> {
    let name = current.file_name().and_then(std::ffi::OsStr::to_str)?;
    if name.eq_ignore_ascii_case("AgentScreen.exe") {
        return Some(current.to_path_buf());
    }
    if let Some(sibling) = current.parent().map(|dir| dir.join("AgentScreen.exe"))
        && sibling.is_file()
    {
        return Some(sibling);
    }
    fallbacks
        .iter()
        .map(|dir| dir.join("AgentScreen.exe"))
        .find(|candidate| candidate.is_file())
}

#[cfg(windows)]
/// Start `AgentScreen.exe` detached with null stdio handles and wait for its
/// named pipe to answer.
pub(super) async fn start_app(first: std::io::Error) -> Result<(Reader, Writer), ControlError> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut fallbacks = Vec::new();
    if endpoint::instance().is_none() {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            fallbacks.push(PathBuf::from(local).join(r"Programs\Agent Screen"));
        }
        if let Some(program_files) = std::env::var_os("PROGRAMFILES") {
            fallbacks.push(PathBuf::from(program_files).join("Agent Screen"));
        }
    }
    let Some(app) = std::env::current_exe()
        .ok()
        .and_then(|exe| windows_app_exe_in(&exe, &fallbacks))
    else {
        return Err(unavailable(&format!(
            "AgentScreen.exe not found; first error: {first}"
        )));
    };
    std::process::Command::new(&app)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| unavailable(&format!("{}: {e}; first error: {first}", app.display())))?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let sleep = std::time::Duration::from_millis(200).min(deadline - now);
        tokio::time::sleep(sleep).await;
        if let Ok(ends) = endpoint::connect_until(deadline).await {
            return Ok(ends);
        }
    }
    Err(unavailable("it did not answer within 15 s"))
}
