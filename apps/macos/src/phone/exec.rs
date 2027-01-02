//! External CLI helper runner with wall-clock timeout, concurrent pipe
//! draining, and a structured `exec:` spawn ledger for clean-Mac verification.

use crate::child_output::output_within;
use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

/// Record one spawned external program in the log ledger (`exec: <path> <args>`).
pub(crate) fn log_spawn<S: AsRef<OsStr>>(program: &Path, args: &[S]) {
    let rendered: Vec<String> = args
        .iter()
        .map(|arg| arg.as_ref().to_string_lossy().into_owned())
        .collect();
    tracing::info!("exec: {} {:?}", program.display(), rendered);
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
    run_cmd_with_env_and_timeout(program, args, &[], timeout)
}

/// Run an external CLI helper with explicit environment overrides and a hard
/// wall-clock timeout.
pub(crate) fn run_cmd_with_env_and_timeout<S: AsRef<OsStr>>(
    program: &Path,
    args: &[S],
    envs: &[(&str, &str)],
    timeout: Duration,
) -> Result<Output, String> {
    log_spawn(program, args);
    let label = program
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("command");
    let mut cmd = Command::new(program);
    cmd.args(args);
    for (key, val) in envs {
        cmd.env(key, val);
    }
    output_within(&mut cmd, timeout).map_err(|e| format!("{label} {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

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
