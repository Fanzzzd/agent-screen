//! Reading EraMesh (its `eramesh.sock`, then the CLI) and Tailscale
//! (`tailscale status --json`), read-only.

use super::warn_throttle;
use crate::phone::android::{check_executable_file, is_executable_file};
use crate::phone::run_cmd_with_timeout;
use agent_screen_model::remote_phone::is_mesh_daemon_stopped_stderr;
use serde_json::Value;
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MESH_CMD_TIMEOUT: Duration = Duration::from_millis(1500);
const ERAMESH_SOCK_NAME: &str = "eramesh.sock";
const ERAMESH_SOCK_MAX_BYTES: u64 = 1024 * 1024;

fn find_eramesh_bin() -> Option<PathBuf> {
    if let Some(raw) = std::env::var_os("ERAMESH_BIN").filter(|s| !s.is_empty()) {
        let p = PathBuf::from(raw);
        match check_executable_file(&p) {
            Ok(()) => {
                warn_throttle().clear("eramesh-env-bin");
                return Some(p);
            }
            Err(reason) => {
                warn_throttle().warn(
                    "eramesh-env-bin",
                    &format!(
                        "remote: ERAMESH_BIN={} is unusable ({reason}); falling back to standard locations",
                        p.display()
                    ),
                );
            }
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let local = PathBuf::from(home).join(".local/share/eramesh/bin/eramesh");
        if is_executable_file(&local) {
            return Some(local);
        }
    }
    for path in ["/opt/homebrew/bin/eramesh", "/usr/local/bin/eramesh"] {
        let p = Path::new(path);
        if is_executable_file(p) {
            return Some(p.to_path_buf());
        }
    }
    find_in_path("eramesh")
}

/// Ordered candidate EraMesh state directories (deduplicated):
/// 1. `$ERAMESH_STATE`
/// 2. `desktop.json` `state_dir`
/// 3. `~/Library/Application Support/dev.erasuite.eramesh/mesh` (`EraMesh.app` default)
/// 4. `~/.eramesh` (CLI default)
/// 5. `~/.local/state/eramesh`
fn eramesh_state_dir_candidates(env_state: Option<&Path>, home: Option<&Path>) -> Vec<PathBuf> {
    let mut raw = Vec::new();
    if let Some(dir) = env_state
        && !dir.as_os_str().is_empty()
    {
        raw.push(dir.to_path_buf());
    }
    if let Some(home) = home {
        let desktop_cfg =
            home.join("Library/Application Support/dev.erasuite.eramesh/desktop.json");
        match fs_err::read_to_string(&desktop_cfg) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(val) => {
                    warn_throttle().clear("eramesh-desktop-json");
                    if let Some(dir) = val
                        .get("state_dir")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        raw.push(PathBuf::from(dir));
                    }
                }
                Err(err) => {
                    warn_throttle().warn(
                        "eramesh-desktop-json",
                        &format!(
                            "remote: failed to parse EraMesh desktop config {}: {err}",
                            desktop_cfg.display()
                        ),
                    );
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                warn_throttle().warn(
                    "eramesh-desktop-json",
                    &format!(
                        "remote: failed to read EraMesh desktop config {}: {err}",
                        desktop_cfg.display()
                    ),
                );
            }
        }
        raw.push(home.join("Library/Application Support/dev.erasuite.eramesh/mesh"));
        raw.push(home.join(".eramesh"));
        raw.push(home.join(".local/state/eramesh"));
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for dir in raw {
        if seen.insert(dir.clone()) {
            out.push(dir);
        }
    }
    out
}

fn eramesh_socket_path(dir: &Path) -> Option<PathBuf> {
    let sock = dir.join(ERAMESH_SOCK_NAME);
    match fs_err::symlink_metadata(&sock) {
        Ok(meta) => meta.file_type().is_socket().then_some(sock),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            warn_throttle().warn(
                &format!("eramesh-sock-stat:{}", sock.display()),
                &format!(
                    "remote: failed to inspect EraMesh socket {}: {err}",
                    sock.display()
                ),
            );
            None
        }
    }
}

#[cfg(unix)]
fn unix_peer_matches_euid(stream: &UnixStream) -> Result<bool, std::io::Error> {
    use std::os::fd::AsRawFd;
    let mut euid: libc::uid_t = 0;
    let mut egid: libc::gid_t = 0;
    // SAFETY: `stream.as_raw_fd()` is an open Unix domain socket owned by
    // `stream`, `euid`/`egid` are valid stack pointers, and `geteuid` has no
    // preconditions.
    unsafe {
        if libc::getpeereid(stream.as_raw_fd(), &raw mut euid, &raw mut egid) != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(euid == libc::geteuid())
    }
}

#[derive(Debug)]
enum ErameshSocketError {
    /// Stale `eramesh.sock` left behind by a stopped daemon (`ECONNREFUSED`).
    ConnectRefused,
    /// Real transport, timeout, ownership, framing, or JSON parse failure.
    Other(String),
}

fn query_eramesh_socket(sock_path: &Path, timeout: Duration) -> Result<Value, ErameshSocketError> {
    let mut stream = UnixStream::connect(sock_path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::ConnectionRefused {
            ErameshSocketError::ConnectRefused
        } else {
            ErameshSocketError::Other(format!("connect failed: {err}"))
        }
    })?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| ErameshSocketError::Other(format!("set_read_timeout failed: {e}")))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| ErameshSocketError::Other(format!("set_write_timeout failed: {e}")))?;
    match unix_peer_matches_euid(&stream) {
        Ok(true) => {}
        Ok(false) => {
            return Err(ErameshSocketError::Other(
                "refused socket owned by another user".into(),
            ));
        }
        Err(err) => {
            return Err(ErameshSocketError::Other(format!(
                "getpeereid failed: {err}"
            )));
        }
    }
    stream
        .write_all(b"{\"cmd\":\"status\"}\n")
        .map_err(|e| ErameshSocketError::Other(format!("write failed: {e}")))?;
    stream
        .flush()
        .map_err(|e| ErameshSocketError::Other(format!("flush failed: {e}")))?;

    let mut reader = BufReader::new(stream.take(ERAMESH_SOCK_MAX_BYTES + 1));
    let mut buf = Vec::new();
    let deadline = Instant::now() + timeout;
    loop {
        let chunk = match reader.fill_buf() {
            Ok(c) => c,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(ErameshSocketError::Other(format!("read failed: {err}"))),
        };
        if chunk.is_empty() {
            break;
        }
        if let Some(nl) = chunk.iter().position(|&b| b == b'\n') {
            let take = nl + 1;
            buf.extend_from_slice(&chunk[..take]);
            reader.consume(take);
            break;
        }
        let len = chunk.len();
        buf.extend_from_slice(chunk);
        reader.consume(len);
        if buf.len() as u64 > ERAMESH_SOCK_MAX_BYTES {
            return Err(ErameshSocketError::Other(format!(
                "response exceeded {ERAMESH_SOCK_MAX_BYTES} byte limit"
            )));
        }
        if Instant::now() >= deadline {
            return Err(ErameshSocketError::Other("read timed out".into()));
        }
    }
    if buf.is_empty() {
        return Err(ErameshSocketError::Other("empty response".into()));
    }
    if buf.len() as u64 > ERAMESH_SOCK_MAX_BYTES {
        return Err(ErameshSocketError::Other(format!(
            "response exceeded {ERAMESH_SOCK_MAX_BYTES} byte limit"
        )));
    }
    if buf.last() != Some(&b'\n') {
        return Err(ErameshSocketError::Other(
            "response truncated before newline".into(),
        ));
    }
    serde_json::from_slice::<Value>(&buf)
        .map_err(|e| ErameshSocketError::Other(format!("invalid JSON: {e}")))
}

fn eramesh_json_is_active(val: &Value) -> bool {
    let ok = val.get("ok").and_then(Value::as_bool).unwrap_or(true);
    let running = val.get("running").and_then(Value::as_bool).unwrap_or(true);
    ok && running
}

struct ErameshDirProbe {
    active: Option<Value>,
    saw_error: Option<String>,
}

fn query_eramesh_from_dirs_detailed(dirs: &[PathBuf], timeout: Duration) -> ErameshDirProbe {
    let mut saw_error: Option<String> = None;
    // Prefer directories that actually contain a live `eramesh.sock`.
    for dir in dirs {
        let Some(sock) = eramesh_socket_path(dir) else {
            continue;
        };
        let key = format!("eramesh-sock:{}", sock.display());
        match query_eramesh_socket(&sock, timeout) {
            Ok(val) => {
                warn_throttle().clear(&key);
                if eramesh_json_is_active(&val) {
                    return ErameshDirProbe {
                        active: Some(val),
                        saw_error: None,
                    };
                }
            }
            Err(ErameshSocketError::ConnectRefused) => {
                tracing::debug!(
                    "remote: stale EraMesh socket {} refused connection",
                    sock.display()
                );
            }
            Err(ErameshSocketError::Other(reason)) => {
                let full = format!("{}: {reason}", sock.display());
                warn_throttle().warn(&key, &format!("remote: EraMesh socket {full}"));
                saw_error = Some(full);
            }
        }
    }
    ErameshDirProbe {
        active: None,
        saw_error,
    }
}

#[cfg(test)]
fn query_eramesh_from_dirs(dirs: &[PathBuf], timeout: Duration) -> Option<Value> {
    query_eramesh_from_dirs_detailed(dirs, timeout).active
}

pub(super) fn query_eramesh_status() -> Option<Value> {
    let env_state = std::env::var_os("ERAMESH_STATE")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let dirs = eramesh_state_dir_candidates(env_state.as_deref(), home.as_deref());

    // 1. Direct `eramesh.sock` query (works with `EraMesh.app` without CLI).
    let probe = query_eramesh_from_dirs_detailed(&dirs, MESH_CMD_TIMEOUT);
    if let Some(val) = probe.active {
        warn_throttle().clear("eramesh-cli");
        return Some(val);
    }

    // 2. Fallback to CLI if installed.
    let bin = find_eramesh_bin()?;
    if let Some(ref sock_err) = probe.saw_error {
        warn_throttle().warn(
            "eramesh-cli-fallback",
            &format!(
                "remote: eramesh.sock failed ({sock_err}); falling back to CLI {}",
                bin.display()
            ),
        );
    }
    let state_dir = dirs
        .iter()
        .find(|d| eramesh_socket_path(d).is_some())
        .or_else(|| dirs.iter().find(|d| d.is_dir()));
    let mut args: Vec<OsString> = vec![OsString::from("status"), OsString::from("--json")];
    if let Some(dir) = state_dir {
        args.push(OsString::from("--state"));
        args.push(dir.as_os_str().to_os_string());
    }
    let out = match run_cmd_with_timeout(&bin, &args, MESH_CMD_TIMEOUT) {
        Ok(out) => out,
        Err(err) => {
            warn_throttle().warn(
                "eramesh-cli",
                &format!("remote: {} status --json failed: {err}", bin.display()),
            );
            return None;
        }
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        if is_mesh_daemon_stopped_stderr(&detail) {
            tracing::debug!(
                "remote: {} status --json indicates stopped daemon: {detail}",
                bin.display()
            );
            warn_throttle().clear("eramesh-cli");
        } else {
            warn_throttle().warn(
                "eramesh-cli",
                &format!(
                    "remote: {} status --json exited {}{}",
                    bin.display(),
                    out.status,
                    if detail.is_empty() {
                        String::new()
                    } else {
                        format!(": {detail}")
                    }
                ),
            );
        }
        return None;
    }
    match serde_json::from_slice(&out.stdout) {
        Ok(val) => {
            warn_throttle().clear("eramesh-cli");
            Some(val)
        }
        Err(err) => {
            warn_throttle().warn(
                "eramesh-cli",
                &format!(
                    "remote: {} status --json returned invalid JSON: {err}",
                    bin.display()
                ),
            );
            None
        }
    }
}

fn tailscale_bin_candidates() -> Vec<PathBuf> {
    let mut raw = vec![
        PathBuf::from("/opt/homebrew/bin/tailscale"),
        PathBuf::from("/usr/local/bin/tailscale"),
        PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale"),
    ];
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            raw.push(dir.join("tailscale"));
        }
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for p in raw {
        if !is_executable_file(&p) {
            continue;
        }
        let key = fs_err::canonicalize(&p).unwrap_or_else(|_| p.clone());
        if seen.insert(key) {
            out.push(p);
        }
    }
    out
}

fn query_tailscale_status_from_bins(bins: &[PathBuf], timeout: Duration) -> Option<Value> {
    let mut fallback: Option<Value> = None;
    let mut real_errors: Vec<String> = Vec::new();
    for bin in bins {
        let out = match run_cmd_with_timeout(bin, &["status", "--json"], timeout) {
            Ok(out) => out,
            Err(err) => {
                real_errors.push(format!("{}: {err}", bin.display()));
                continue;
            }
        };
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            let detail = if !stderr.is_empty() { stderr } else { stdout };
            if is_mesh_daemon_stopped_stderr(&detail) {
                tracing::debug!(
                    "remote: {} status --json indicates stopped/disconnected daemon: {detail}",
                    bin.display()
                );
            } else {
                real_errors.push(format!(
                    "{}: exit {}{}",
                    bin.display(),
                    out.status,
                    if detail.is_empty() {
                        String::new()
                    } else {
                        format!(" ({detail})")
                    }
                ));
            }
            continue;
        }
        let val = match serde_json::from_slice::<Value>(&out.stdout) {
            Ok(val) => val,
            Err(err) => {
                real_errors.push(format!("{}: invalid JSON ({err})", bin.display()));
                continue;
            }
        };
        if val.get("BackendState").and_then(Value::as_str) == Some("Running") {
            if !real_errors.is_empty() {
                warn_throttle().warn(
                    "tailscale-cli-fallback",
                    &format!(
                        "remote: Tailscale CLI fallback to {} after earlier binary errors: {}",
                        bin.display(),
                        real_errors.join("; ")
                    ),
                );
            } else {
                warn_throttle().clear("tailscale-cli-fallback");
            }
            warn_throttle().clear("tailscale-cli");
            return Some(val);
        }
        if fallback.is_none() {
            fallback = Some(val);
        }
    }
    if fallback.is_some() {
        warn_throttle().clear("tailscale-cli");
    } else if !real_errors.is_empty() {
        warn_throttle().warn(
            "tailscale-cli",
            &format!(
                "remote: tailscale status --json failed: {}",
                real_errors.join("; ")
            ),
        );
    }
    fallback
}

pub(super) fn query_tailscale_status() -> Option<Value> {
    let bins = tailscale_bin_candidates();
    query_tailscale_status_from_bins(&bins, MESH_CMD_TIMEOUT)
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    fn make_temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("as-{tag}-{}-{seq}", std::process::id()));
        fs_err::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn eramesh_unix_socket_query_and_state_dir_precedence_without_cli() {
        let home = make_temp_dir("emh");
        let desktop_dir = home.join("Library/Application Support/dev.erasuite.eramesh");
        fs_err::create_dir_all(&desktop_dir).unwrap();
        let custom_dir = home.join("custom-state");
        fs_err::write(
            desktop_dir.join("desktop.json"),
            json!({"state_dir": custom_dir.to_string_lossy()}).to_string(),
        )
        .unwrap();
        let env_dir = home.join("env-state");
        let cands = eramesh_state_dir_candidates(Some(&env_dir), Some(&home));
        assert_eq!(cands[0], env_dir);
        assert_eq!(cands[1], custom_dir);
        assert_eq!(cands[2], desktop_dir.join("mesh"));
        assert_eq!(cands[3], home.join(".eramesh"));
        assert_eq!(cands[4], home.join(".local/state/eramesh"));

        // Live Unix socket test: empty dir and stopped daemon are skipped; live dir answers without CLI.
        let dir_empty = make_temp_dir("em1");
        let dir_stopped = make_temp_dir("em2");
        let dir_live = make_temp_dir("em3");
        let dir_oversize = make_temp_dir("em4");

        let stopped_listener = UnixListener::bind(dir_stopped.join(ERAMESH_SOCK_NAME)).unwrap();
        let stopped_server = std::thread::spawn(move || {
            let (mut conn, _) = stopped_listener.accept().unwrap();
            let mut req = String::new();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            reader.read_line(&mut req).ok();
            writeln!(conn, r#"{{"running":false,"error":"stopped"}}"#).ok();
        });

        let sock_path = dir_live.join(ERAMESH_SOCK_NAME);
        let listener = UnixListener::bind(&sock_path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut req = String::new();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            reader.read_line(&mut req).unwrap();
            assert_eq!(req.trim(), r#"{"cmd":"status"}"#);
            let resp = json!({
                "ok": true,
                "name": "desktop-mac",
                "members": [
                    {"name": "desktop-mac", "me": true, "mesh_ipv4": "10.223.1.2", "connected": true, "expired": false}
                ]
            });
            writeln!(conn, "{resp}").unwrap();
        });

        let val = query_eramesh_from_dirs(
            &[dir_empty.clone(), dir_stopped.clone(), dir_live.clone()],
            Duration::from_secs(2),
        )
        .expect("expected direct Unix socket status response");
        stopped_server.join().unwrap();
        server.join().unwrap();
        assert_eq!(val.get("name").and_then(Value::as_str), Some("desktop-mac"));

        // Oversized (> 1 MiB) responses must be rejected cleanly.
        let oversize_sock = dir_oversize.join(ERAMESH_SOCK_NAME);
        let oversize_listener = UnixListener::bind(&oversize_sock).unwrap();
        let oversize_server = std::thread::spawn(move || {
            let (mut conn, _) = oversize_listener.accept().unwrap();
            let mut req = String::new();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            reader.read_line(&mut req).ok();
            let huge = vec![b'x'; usize::try_from(ERAMESH_SOCK_MAX_BYTES).unwrap() + 64];
            conn.write_all(&huge).ok();
            conn.write_all(b"\n").ok();
        });
        match query_eramesh_socket(&oversize_sock, Duration::from_secs(2)) {
            Err(ErameshSocketError::Other(msg)) => {
                assert!(msg.contains("byte limit"), "unexpected error: {msg}");
            }
            other => panic!("expected oversize socket error, got {other:?}"),
        }
        oversize_server.join().unwrap();

        fs_err::remove_dir_all(&home).ok();
        fs_err::remove_dir_all(&dir_empty).ok();
        fs_err::remove_dir_all(&dir_stopped).ok();
        fs_err::remove_dir_all(&dir_live).ok();
        fs_err::remove_dir_all(&dir_oversize).ok();
    }

    #[test]
    fn tailscale_status_falls_through_failing_binary_to_working_one() {
        let dir = make_temp_dir("tsb");
        let bad = dir.join("ts-bad");
        let good = dir.join("ts-good");
        fs_err::write(&bad, "#!/bin/sh\nexit 1\n").unwrap();
        fs_err::write(
            &good,
            "#!/bin/sh\necho '{\"BackendState\":\"Running\",\"Self\":{\"HostName\":\"mac\"}}'\n",
        )
        .unwrap();
        fs_err::set_permissions(&bad, std::fs::Permissions::from_mode(0o755)).unwrap();
        fs_err::set_permissions(&good, std::fs::Permissions::from_mode(0o755)).unwrap();

        // macOS scans each new executable on its first launch, which takes seconds under load.
        let val = query_tailscale_status_from_bins(&[bad, good], Duration::from_secs(30))
            .expect("expected second tailscale binary to succeed");
        assert_eq!(
            val.get("BackendState").and_then(Value::as_str),
            Some("Running")
        );
        fs_err::remove_dir_all(&dir).ok();
    }
}
