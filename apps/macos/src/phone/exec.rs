//! External CLI helper runner with wall-clock timeout, concurrent pipe
//! draining, and a structured `exec:` spawn ledger for clean-Mac verification.

use std::ffi::OsStr;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Record one spawned external program in the log ledger (`exec: <path> <args>`).
pub(crate) fn log_spawn<S: AsRef<OsStr>>(program: &Path, args: &[S]) {
    let rendered: Vec<String> = args
        .iter()
        .map(|arg| arg.as_ref().to_string_lossy().into_owned())
        .collect();
    tracing::info!("exec: {} {:?}", program.display(), rendered);
}

fn cleanup_child_and_readers(
    label: &str,
    child: &mut std::process::Child,
    out_reader: std::thread::JoinHandle<Vec<u8>>,
    err_reader: std::thread::JoinHandle<Vec<u8>>,
) {
    if let Err(err) = child.kill()
        && err.kind() != std::io::ErrorKind::InvalidInput
    {
        tracing::warn!("phone: failed to kill {label}: {err}");
    }
    if let Err(err) = child.wait() {
        tracing::warn!("phone: failed to reap {label}: {err}");
    }
    if out_reader.join().is_err() {
        tracing::warn!("phone: {label} stdout reader thread panicked during cleanup");
    }
    if err_reader.join().is_err() {
        tracing::warn!("phone: {label} stderr reader thread panicked during cleanup");
    }
}

/// Run an external CLI helper (`adb`, `xcrun`, `xcode-select`, `curl`, …) with
/// a hard wall-clock timeout and concurrent stdout/stderr draining so hung
/// mobile daemons or large binary captures never deadlock Agent Screen
/// (mobile-mcp #359, #450).
pub(crate) fn run_cmd_with_timeout<S: AsRef<OsStr>>(
    program: &Path,
    args: &[S],
    timeout: Duration,
) -> Result<Output, String> {
    log_spawn(program, args);
    let label = program
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("command")
        .to_string();
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to start {label}: {e}"))?;

    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_label = label.clone();
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = out_pipe
            && let Err(err) = p.read_to_end(&mut buf)
        {
            tracing::warn!("phone: {out_label} stdout read error: {err}");
        }
        buf
    });
    let err_label = label.clone();
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut p) = err_pipe
            && let Err(err) = p.read_to_end(&mut buf)
        {
            tracing::warn!("phone: {err_label} stderr read error: {err}");
        }
        buf
    });

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    cleanup_child_and_readers(&label, &mut child, out_reader, err_reader);
                    return Err(format!("{label} timed out after {}s", timeout.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => {
                cleanup_child_and_readers(&label, &mut child, out_reader, err_reader);
                return Err(format!("{label} wait error: {e}"));
            }
        }
    };

    let stdout = out_reader.join().map_err(|_| {
        tracing::warn!("phone: {label} stdout reader thread panicked");
        format!("{label} stdout reader thread panicked")
    })?;
    let stderr = err_reader.join().map_err(|_| {
        tracing::warn!("phone: {label} stderr reader thread panicked");
        format!("{label} stderr reader thread panicked")
    })?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_cmd_with_timeout_kills_hung_subprocess() {
        // Regression (mobile-mcp #359, #450): hung CLI helpers must fail fast
        // instead of wedging discovery or capture indefinitely.
        let started = Instant::now();
        let err = run_cmd_with_timeout(Path::new("/bin/sleep"), &["5"], Duration::from_millis(120))
            .unwrap_err();
        assert!(err.contains("timed out"), "unexpected error: {err}");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "timeout took too long: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn run_cmd_with_timeout_drains_large_stdout_without_pipe_deadlock() {
        // Output > 256 KB exceeds macOS default 64 KB pipe buffer and would
        // deadlock if stdout were read only after wait().
        let out = run_cmd_with_timeout(
            Path::new("/bin/sh"),
            &["-c", "dd if=/dev/zero bs=1024 count=256 2>/dev/null"],
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 256 * 1024);
    }
}
