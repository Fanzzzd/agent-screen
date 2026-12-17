#!/usr/bin/env bash
# Compile-rejection self-test for crates/model no_std facade + clippy.toml rules.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
clippy_toml="$repo/crates/model/clippy.toml"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# 1. Verify the no_std + private host.rs facade blocks raw `std` and `host::std`.
mkdir -p "$tmp/facade/src"
cp "$repo/crates/model/src/host.rs" "$tmp/facade/src/host.rs"
cat > "$tmp/facade/Cargo.toml" <<'TOML'
[package]
name = "model-facade-probe"
version = "0.1.0"
edition = "2024"
TOML

cat > "$tmp/facade/src/lib.rs" <<'RS'
#![no_std]
mod host;
pub fn leak_std() { let _ = std::fs::read("/tmp/x"); }
RS
if CARGO_TARGET_DIR="$tmp/target" CARGO_INCREMENTAL=0 \
  cargo check --manifest-path "$tmp/facade/Cargo.toml" --offline --quiet >/dev/null 2>&1; then
  echo "FAIL raw std::fs::read unexpectedly compiled under #![no_std]"
  exit 1
fi
echo "ok   no_std facade rejects raw std::fs::read"

cat > "$tmp/facade/src/lib.rs" <<'RS'
#![no_std]
mod host;
pub fn leak_root_std() { let _ = ::std::fs::read("/tmp/x"); }
RS
if CARGO_TARGET_DIR="$tmp/target" CARGO_INCREMENTAL=0 \
  cargo check --manifest-path "$tmp/facade/Cargo.toml" --offline --quiet >/dev/null 2>&1; then
  echo "FAIL root ::std::fs::read unexpectedly compiled under #![no_std]"
  exit 1
fi
echo "ok   no_std facade rejects root ::std::fs::read"

cat > "$tmp/facade/src/lib.rs" <<'RS'
#![no_std]
mod host;
pub fn leak_host_std() { let _ = crate::host::std::fs::read("/tmp/x"); }
RS
if CARGO_TARGET_DIR="$tmp/target" CARGO_INCREMENTAL=0 \
  cargo check --manifest-path "$tmp/facade/Cargo.toml" --offline --quiet >/dev/null 2>&1; then
  echo "FAIL crate::host::std unexpectedly compiled as public"
  exit 1
fi
echo "ok   no_std facade keeps host::std private"

cp "$clippy_toml" "$tmp/facade/clippy.toml"
cat > "$tmp/facade/src/lib.rs" <<'RS'
#![no_std]
mod host;
pub fn leak_instant_now() { let _ = crate::host::Instant::now(); } // PROBE:std::time::Instant::now
pub fn leak_instant_elapsed(t: crate::host::Instant) { let _ = t.elapsed(); } // PROBE:std::time::Instant::elapsed
pub fn leak_path_exists() { let _ = crate::host::Path::new(".").exists(); } // PROBE:std::path::Path::exists
RS
facade_diag="$tmp/facade-clippy.json"
if CARGO_TARGET_DIR="$tmp/target" CARGO_INCREMENTAL=0 \
  cargo clippy --manifest-path "$tmp/facade/Cargo.toml" --offline --message-format=json -- \
  -D clippy::disallowed_methods -D clippy::disallowed_types > "$facade_diag" 2>/dev/null; then
  echo "FAIL host.rs re-exported OS methods unexpectedly passed model clippy rules"
  exit 1
fi
python3 - "$tmp/facade/src/lib.rs" "$facade_diag" <<'PY'
import json
import re
import sys

src_path, diag_path = sys.argv[1], sys.argv[2]
probes = {}
with open(src_path, encoding="utf-8") as fh:
    for lineno, line in enumerate(fh, 1):
        match = re.search(r"// PROBE:(\S+)", line)
        if match:
            probes[lineno] = match.group(1)

line_messages = {}
unexpected = []
with open(diag_path, encoding="utf-8") as fh:
    for raw in fh:
        raw = raw.strip()
        if not raw:
            continue
        msg = json.loads(raw)
        if msg.get("reason") != "compiler-message":
            continue
        inner = msg.get("message", {})
        code = (inner.get("code") or {}).get("code", "")
        if code in ("clippy::disallowed_methods", "clippy::disallowed_types"):
            rendered = inner.get("message", "") + "\n" + inner.get("rendered", "")
            for span in inner.get("spans", []):
                if span.get("is_primary"):
                    line_messages.setdefault(span.get("line_start"), []).append(rendered)
        elif inner.get("level") == "error" and inner.get("spans"):
            unexpected.append(inner.get("rendered", inner.get("message", "")))

if unexpected:
    print("FAIL unexpected compiler errors in host facade clippy probe:")
    for err in unexpected:
        print(err)
    sys.exit(1)

for lineno, banned_path in sorted(probes.items()):
    msgs = line_messages.get(lineno, [])
    if not any(banned_path in text for text in msgs):
        print(f"FAIL host facade probe {banned_path} (line {lineno}) had no matching disallowed diagnostic")
        sys.exit(1)
print("ok   no_std host.rs re-exports still trigger clippy disallowed_methods")
PY

# 2. Pure domain code must pass cleanly under crates/model/clippy.toml.
mkdir -p "$tmp/clippy/src"
cp "$clippy_toml" "$tmp/clippy/clippy.toml"
cat > "$tmp/clippy/Cargo.toml" <<'TOML'
[package]
name = "model-isolation-probe"
version = "0.1.0"
edition = "2024"
TOML

cat > "$tmp/clippy/src/lib.rs" <<'RS'
pub fn pure_domain(a: i32, b: i32) -> i32 {
    a.saturating_add(b)
}
RS
CARGO_TARGET_DIR="$tmp/target" CARGO_INCREMENTAL=0 \
  cargo clippy --manifest-path "$tmp/clippy/Cargo.toml" --offline --quiet -- \
  -D clippy::disallowed_methods -D clippy::disallowed_types
echo "ok   pure domain code passes model clippy rules"

# 3. Every OS/time/path/thread/socket/stdio probe sits alone on its own line and
#    must trigger a Clippy disallowed diagnostic naming that exact banned path.
cat > "$tmp/clippy/src/lib.rs" <<'RS'
use std::net::ToSocketAddrs as _;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// Residual inherent methods of `crates/model/src/host.rs` items (all 12):
pub fn p_instant_now() { let _ = Instant::now(); } // PROBE:std::time::Instant::now
pub fn p_instant_elapsed(t: Instant) { let _ = t.elapsed(); } // PROBE:std::time::Instant::elapsed
pub fn p_path_canonicalize() { let _ = Path::new(".").canonicalize(); } // PROBE:std::path::Path::canonicalize
pub fn p_path_exists() { let _ = Path::new(".").exists(); } // PROBE:std::path::Path::exists
pub fn p_path_is_dir() { let _ = Path::new(".").is_dir(); } // PROBE:std::path::Path::is_dir
pub fn p_path_is_file() { let _ = Path::new(".").is_file(); } // PROBE:std::path::Path::is_file
pub fn p_path_is_symlink() { let _ = Path::new(".").is_symlink(); } // PROBE:std::path::Path::is_symlink
pub fn p_path_metadata() { let _ = Path::new(".").metadata(); } // PROBE:std::path::Path::metadata
pub fn p_path_read_dir() { let _ = Path::new(".").read_dir(); } // PROBE:std::path::Path::read_dir
pub fn p_path_read_link() { let _ = Path::new(".").read_link(); } // PROBE:std::path::Path::read_link
pub fn p_path_symlink_metadata() { let _ = Path::new(".").symlink_metadata(); } // PROBE:std::path::Path::symlink_metadata
pub fn p_path_try_exists() { let _ = Path::new(".").try_exists(); } // PROBE:std::path::Path::try_exists

// Test-target and general std OS-isolation rules (one call per line):
pub fn p_system_time_now() { let _ = SystemTime::now(); } // PROBE:std::time::SystemTime::now
pub fn p_system_time_elapsed() { let _ = UNIX_EPOCH.elapsed(); } // PROBE:std::time::SystemTime::elapsed
pub fn p_thread_spawn() { let _ = std::thread::spawn(|| ()); } // PROBE:std::thread::spawn
pub fn p_thread_scope() { std::thread::scope(|_| ()); } // PROBE:std::thread::scope
pub fn p_thread_scope_spawn<'a>(s: &'a std::thread::Scope<'a, 'a>) { let _ = s.spawn(|| ()); } // PROBE:std::thread::Scope::spawn
pub fn p_thread_builder() { let _ = std::thread::Builder::new().spawn(|| ()); } // PROBE:std::thread::Builder::spawn
pub fn p_thread_sleep() { std::thread::sleep(Duration::from_millis(1)); } // PROBE:std::thread::sleep
pub fn p_unix_stream_pair() { let _ = std::os::unix::net::UnixStream::pair(); } // PROBE:std::os::unix::net::UnixStream::pair
pub fn p_unix_listener_bind() { let _ = std::os::unix::net::UnixListener::bind("/tmp/x"); } // PROBE:std::os::unix::net::UnixListener::bind
pub fn p_unix_datagram_pair() { let _ = std::os::unix::net::UnixDatagram::pair(); } // PROBE:std::os::unix::net::UnixDatagram::pair
pub fn p_unix_parent_id() { let _ = std::os::unix::process::parent_id(); } // PROBE:std::os::unix::process::parent_id
pub fn p_tcp_listener() { let _ = std::net::TcpListener::bind("127.0.0.1:0"); } // PROBE:std::net::TcpListener::bind
pub fn p_tcp_stream() { let _ = std::net::TcpStream::connect("127.0.0.1:1"); } // PROBE:std::net::TcpStream::connect
pub fn p_udp_socket() { let _ = std::net::UdpSocket::bind("127.0.0.1:0"); } // PROBE:std::net::UdpSocket::bind
pub fn p_dns_lookup() { let _ = "localhost:80".to_socket_addrs(); } // PROBE:std::net::ToSocketAddrs::to_socket_addrs
pub fn p_fs_read() { let _ = std::fs::read_to_string("/tmp/x"); } // PROBE:std::fs::read_to_string
pub fn p_env_var() { let _ = std::env::var("HOME"); } // PROBE:std::env::var
pub fn p_process_command() { let _ = std::process::Command::new("true"); } // PROBE:std::process::Command
pub fn p_stdin() { let _ = std::io::stdin(); } // PROBE:std::io::stdin
pub fn p_stdout() { let _ = std::io::stdout(); } // PROBE:std::io::stdout
pub fn p_stderr() { let _ = std::io::stderr(); } // PROBE:std::io::stderr
RS

diag_file="$tmp/clippy.json"
if CARGO_TARGET_DIR="$tmp/target" CARGO_INCREMENTAL=0 \
  cargo clippy --manifest-path "$tmp/clippy/Cargo.toml" --offline --message-format=json -- \
  -D clippy::disallowed_methods -D clippy::disallowed_types > "$diag_file" 2>/dev/null; then
  echo "FAIL OS probes unexpectedly compiled cleanly under crates/model/clippy.toml"
  exit 1
fi

python3 - "$tmp/clippy/src/lib.rs" "$diag_file" <<'PY'
import json
import re
import sys

REQUIRED_HOST_PROBES = {
    "std::time::Instant::now",
    "std::time::Instant::elapsed",
    "std::path::Path::canonicalize",
    "std::path::Path::exists",
    "std::path::Path::is_dir",
    "std::path::Path::is_file",
    "std::path::Path::is_symlink",
    "std::path::Path::metadata",
    "std::path::Path::read_dir",
    "std::path::Path::read_link",
    "std::path::Path::symlink_metadata",
    "std::path::Path::try_exists",
}

src_path, diag_path = sys.argv[1], sys.argv[2]
probes = {}
with open(src_path, encoding="utf-8") as fh:
    for lineno, line in enumerate(fh, 1):
        match = re.search(r"// PROBE:(\S+)", line)
        if match:
            probes[lineno] = match.group(1)

missing_required = sorted(REQUIRED_HOST_PROBES - set(probes.values()))
if missing_required:
    print(f"FAIL missing required host.rs probes: {missing_required}")
    sys.exit(1)

line_messages = {}
unexpected = []
with open(diag_path, encoding="utf-8") as fh:
    for raw in fh:
        raw = raw.strip()
        if not raw:
            continue
        msg = json.loads(raw)
        if msg.get("reason") != "compiler-message":
            continue
        inner = msg.get("message", {})
        code = (inner.get("code") or {}).get("code", "")
        if code in ("clippy::disallowed_methods", "clippy::disallowed_types"):
            rendered = inner.get("message", "") + "\n" + inner.get("rendered", "")
            for span in inner.get("spans", []):
                if span.get("is_primary"):
                    line_messages.setdefault(span.get("line_start"), []).append(rendered)
        elif inner.get("level") == "error" and inner.get("spans"):
            unexpected.append(inner.get("rendered", inner.get("message", "")))

if unexpected:
    print("FAIL unexpected compiler errors in clippy probe:")
    for err in unexpected:
        print(err)
    sys.exit(1)

failed = 0
for lineno, banned_path in sorted(probes.items()):
    msgs = line_messages.get(lineno, [])
    if any(banned_path in text for text in msgs):
        print(f"ok   probe {banned_path} rejected by clippy")
    else:
        print(f"FAIL probe {banned_path} (line {lineno}) had no matching disallowed diagnostic")
        failed = 1

sys.exit(failed)
PY
