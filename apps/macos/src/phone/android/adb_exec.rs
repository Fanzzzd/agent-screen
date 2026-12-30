//! Running `adb` with a timeout, and the wireless `connect`/`disconnect` verbs.

use super::adb_path::adb_resolved;
use super::warn_throttle;
use agent_screen_model::phone::{adb_server_version_mismatch_line, sh_single_quote};
use std::process::Output;
use std::time::Duration;

/// Restart the local ADB daemon (`kill-server` followed by `start-server`) so
/// an offline or stuck USB phone can re-authorize cleanly. Invalidates all
/// cached Android route generations and verified transport IDs before and after
/// the restart because ADB allocates `transport_id` from a process-local
/// counter starting at 1.
pub(crate) fn restart_server() -> Result<(), String> {
    crate::phone::hub::invalidate_all_android_routes();
    match run_adb(&["kill-server"], Duration::from_secs(5)) {
        Ok(out) if !out.status.success() => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            tracing::warn!(
                "adb: kill-server exited {} before restart{}",
                out.status,
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                }
            );
        }
        Ok(_) => {}
        Err(err) => {
            tracing::warn!("adb: kill-server failed before restart: {err}");
        }
    }
    let out = run_adb(&["start-server"], Duration::from_secs(8))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("adb start-server failed ({})", out.status)
        } else {
            stderr
        });
    }
    crate::phone::hub::invalidate_all_android_routes();
    Ok(())
}

fn validate_wireless_arg<'a>(label: &str, raw: &'a str) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("wireless {label} cannot be empty"));
    }
    if trimmed.starts_with('-') {
        return Err(format!(
            "invalid wireless {label} {trimmed:?}: must not start with '-'"
        ));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!(
            "invalid wireless {label} {trimmed:?}: contains whitespace or control characters"
        ));
    }
    Ok(trimmed)
}

/// Classify `adb connect <addr>` output.
///
/// `adb connect` exits `0` even on `"unable to connect"`, `"failed to connect"`,
/// and `"failed to resolve host"`, so require a positive `"connected to "` or
/// `"already connected to "` line.
fn classify_adb_connect_output(
    success: bool,
    stdout: &[u8],
    stderr: &[u8],
) -> Result<String, String> {
    let out = String::from_utf8_lossy(stdout).trim().to_string();
    let err = String::from_utf8_lossy(stderr).trim().to_string();
    if success {
        let connected = out.lines().any(|line| {
            let lower = line.trim().to_ascii_lowercase();
            lower.starts_with("connected to ") || lower.starts_with("already connected to ")
        });
        if connected {
            return Ok(out);
        }
    }
    Err(if !err.is_empty() {
        err
    } else if !out.is_empty() {
        out
    } else {
        "adb connect failed".to_string()
    })
}

/// Connect to a wireless Android device (`adb connect host:port`).
pub(crate) fn connect_wireless(addr: &str) -> Result<String, String> {
    let addr = validate_wireless_arg("address", addr)?;
    let out = run_adb(&["connect", addr], Duration::from_secs(10))?;
    classify_adb_connect_output(out.status.success(), &out.stdout, &out.stderr)
}

/// Disconnect a wireless Android device (`adb disconnect host:port`).
pub(crate) fn disconnect_wireless(addr: &str) -> Result<String, String> {
    let addr = validate_wireless_arg("address", addr)?;
    let out = run_adb(&["disconnect", addr], Duration::from_secs(5))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() || stdout.to_ascii_lowercase().starts_with("error:") {
        return Err(if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("adb disconnect failed ({})", out.status)
        });
    }
    Ok(stdout)
}

/// Whether `adb` reported starting a fresh daemon during this invocation.
pub(super) fn adb_started_daemon(stdout: &[u8], stderr: &[u8]) -> bool {
    for stream in [stdout, stderr] {
        let lower = String::from_utf8_lossy(stream).to_ascii_lowercase();
        if lower.contains("daemon not running") || lower.contains("daemon started successfully") {
            return true;
        }
    }
    false
}

/// Run an `adb` command with a hard wall-clock timeout and concurrent pipe
/// draining so a hung daemon or large screenshot never wedges Agent Screen.
pub(super) fn run_adb(args: &[&str], timeout: Duration) -> Result<Output, String> {
    let (src, bin) = adb_resolved().ok_or_else(|| {
        "adb not found; reinstall Agent Screen or run apps/macos/scripts/adb.sh".to_string()
    })?;
    let out = crate::phone::run_cmd_with_timeout(&bin, args, timeout).map_err(|err| {
        warn_throttle().warn(
            "adb-exec",
            &format!(
                "adb: {} ({}) execution failed: {err}",
                bin.display(),
                src.as_str()
            ),
        );
        err
    })?;
    if adb_started_daemon(&out.stdout, &out.stderr) {
        crate::phone::hub::invalidate_all_android_routes();
    }
    let stdout_lossy = String::from_utf8_lossy(&out.stdout);
    let stderr_lossy = String::from_utf8_lossy(&out.stderr);
    if let Some(line) = adb_server_version_mismatch_line(&stdout_lossy, &stderr_lossy) {
        warn_throttle().warn(
            "adb-version-mismatch",
            &format!(
                "adb: port-5037 server version conflict using {} ({}): {line}",
                bin.display(),
                src.as_str()
            ),
        );
    }
    Ok(out)
}

/// Run `adb -t <transport_id> <args>` only while the local ADB daemon remains
/// at `expected_adb_epoch`, rejecting stale operations across daemon restarts.
pub(super) fn run_adb_transport(
    transport_id: &str,
    expected_adb_epoch: u64,
    args: &[&str],
    timeout: Duration,
) -> Result<Output, String> {
    if crate::phone::hub::adb_daemon_epoch() != expected_adb_epoch {
        return Err("ADB daemon restarted; rediscover the phone before continuing".into());
    }
    let mut full = Vec::with_capacity(args.len() + 2);
    full.push("-t");
    full.push(transport_id);
    full.extend_from_slice(args);
    let out = run_adb(&full, timeout)?;
    if crate::phone::hub::adb_daemon_epoch() != expected_adb_epoch {
        return Err("ADB daemon restarted; rediscover the phone before continuing".into());
    }
    Ok(out)
}

fn check_adb_output(out: Output) -> Result<Vec<u8>, String> {
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let msg = if !stderr.is_empty() { stderr } else { stdout };
        return Err(if msg.is_empty() {
            format!("adb failed with status {}", out.status)
        } else {
            msg
        });
    }
    Ok(out.stdout)
}

/// Run `adb -s <serial> <args>`, failing on a non-zero exit.
#[cfg(test)]
pub(crate) fn run_adb_checked(
    serial: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let mut full = Vec::with_capacity(args.len() + 2);
    full.push("-s");
    full.push(serial);
    full.extend_from_slice(args);
    check_adb_output(run_adb(&full, timeout)?)
}

/// Run `adb -t <transport_id> <args>` bound to `expected_adb_epoch`, failing
/// on a non-zero exit or daemon restart.
pub(crate) fn run_adb_transport_checked(
    transport_id: &str,
    expected_adb_epoch: u64,
    args: &[&str],
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    check_adb_output(run_adb_transport(
        transport_id,
        expected_adb_epoch,
        args,
        timeout,
    )?)
}

/// Quote an agent-supplied argument for the phone's `sh` (see `sh_single_quote`).
pub(super) fn shell_arg(arg: &str) -> Result<String, String> {
    sh_single_quote(arg).ok_or_else(|| {
        "argument has NUL or control characters the phone's shell cannot take".to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_adb_connect_output() {
        // Positive matches succeed (including after daemon startup notices).
        assert!(
            super::classify_adb_connect_output(true, b"connected to 10.0.0.2:5555\n", b"").is_ok()
        );
        assert!(
            super::classify_adb_connect_output(true, b"already connected to 10.0.0.2:5555\n", b"")
                .is_ok()
        );
        assert!(
            super::classify_adb_connect_output(
                true,
                b"* daemon started successfully\nconnected to 10.0.0.2:5555\n",
                b""
            )
            .is_ok()
        );

        // Exit-0 failure strings must return Err.
        let bad_cases: &[&[u8]] = &[
            b"unable to connect to 10.0.0.2:5555: Connection refused\n",
            b"failed to connect to '10.0.0.2:5555': Operation timed out\n",
            b"failed to resolve host 'bad.host': nodename nor servname provided\n",
            b"cannot connect to 10.0.0.2:5555: Connection refused\n",
            b"",
        ];
        for bad in bad_cases {
            assert!(
                super::classify_adb_connect_output(true, bad, b"").is_err(),
                "expected error for {:?}",
                String::from_utf8_lossy(bad)
            );
        }

        // Leading '-' flag injection and empty/whitespace args are rejected.
        assert!(validate_wireless_arg("address", "-H").is_err());
        assert!(validate_wireless_arg("address", " --help").is_err());
        assert!(validate_wireless_arg("address", "").is_err());
        assert!(validate_wireless_arg("address", "10.0.0.2:5555 extra").is_err());
        assert_eq!(
            validate_wireless_arg("address", " 10.0.0.2:5555 ").unwrap(),
            "10.0.0.2:5555"
        );
    }
}
