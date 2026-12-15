#!/usr/bin/env bash
# Compile-rejection self-test for crates/model/clippy.toml OS-isolation rules.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
clippy_toml="$repo/crates/model/clippy.toml"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

mkdir -p "$tmp/src"
cp "$clippy_toml" "$tmp/clippy.toml"

cat > "$tmp/Cargo.toml" <<'TOML'
[package]
name = "model-isolation-probe"
version = "0.1.0"
edition = "2024"
TOML

# 1. Pure domain code must pass cleanly under crates/model/clippy.toml.
cat > "$tmp/src/lib.rs" <<'RS'
pub fn pure_domain(a: i32, b: i32) -> i32 {
    a.saturating_add(b)
}
RS

CARGO_TARGET_DIR="$tmp/target" CARGO_INCREMENTAL=0 \
  cargo clippy --manifest-path "$tmp/Cargo.toml" --offline --quiet -- \
  -D clippy::disallowed_methods -D clippy::disallowed_types
echo "ok   pure domain code passes model clippy rules"

# 2. Every OS/thread/socket/fs/path/env/process/stdio/time probe must trigger a
#    Clippy disallowed_methods or disallowed_types error on its exact line.
cat > "$tmp/src/lib.rs" <<'RS'
use std::net::ToSocketAddrs as _;
use std::path::Path;
use std::time::Duration;

pub fn probe_thread_spawn() { let _ = std::thread::spawn(|| ()); } // PROBE:thread_spawn
pub fn probe_thread_scope() { std::thread::scope(|s| { let _ = s.spawn(|| ()); }); } // PROBE:thread_scope
pub fn probe_thread_builder() { let _ = std::thread::Builder::new().spawn(|| ()); } // PROBE:thread_builder
pub fn probe_thread_sleep() { std::thread::sleep(Duration::from_millis(1)); } // PROBE:thread_sleep
pub fn probe_unix_stream_pair() { let _ = std::os::unix::net::UnixStream::pair(); } // PROBE:unix_stream_pair
pub fn probe_unix_listener_bind() { let _ = std::os::unix::net::UnixListener::bind("/tmp/x"); } // PROBE:unix_listener_bind
pub fn probe_unix_datagram_pair() { let _ = std::os::unix::net::UnixDatagram::pair(); } // PROBE:unix_datagram_pair
pub fn probe_tcp_listener() { let _ = std::net::TcpListener::bind("127.0.0.1:0"); } // PROBE:tcp_listener
pub fn probe_tcp_stream() { let _ = std::net::TcpStream::connect("127.0.0.1:1"); } // PROBE:tcp_stream
pub fn probe_udp_socket() { let _ = std::net::UdpSocket::bind("127.0.0.1:0"); } // PROBE:udp_socket
pub fn probe_dns_lookup() { let _ = "localhost:80".to_socket_addrs(); } // PROBE:dns_lookup
pub fn probe_fs_read() { let _ = std::fs::read_to_string("/tmp/x"); } // PROBE:fs_read
pub fn probe_path_exists() { let _ = Path::new(".").exists(); } // PROBE:path_exists
pub fn probe_env_var() { let _ = std::env::var("HOME"); } // PROBE:env_var
pub fn probe_process_command() { let _ = std::process::Command::new("true"); } // PROBE:process_command
pub fn probe_stdio() { let _ = (std::io::stdin(), std::io::stdout(), std::io::stderr()); } // PROBE:stdio
pub fn probe_time_now() { let _ = (std::time::Instant::now(), std::time::SystemTime::now()); } // PROBE:time_now
RS

diag_file="$tmp/clippy.json"
if CARGO_TARGET_DIR="$tmp/target" CARGO_INCREMENTAL=0 \
  cargo clippy --manifest-path "$tmp/Cargo.toml" --offline --message-format=json -- \
  -D clippy::disallowed_methods -D clippy::disallowed_types > "$diag_file" 2>/dev/null; then
  echo "FAIL OS probes unexpectedly compiled cleanly under crates/model/clippy.toml"
  exit 1
fi

python3 - "$tmp/src/lib.rs" "$diag_file" <<'PY'
import json
import re
import sys

src_path, diag_path = sys.argv[1], sys.argv[2]
probes = {}
with open(src_path, encoding="utf-8") as fh:
    for lineno, line in enumerate(fh, 1):
        match = re.search(r"// PROBE:([a-z0-9_]+)", line)
        if match:
            probes[lineno] = match.group(1)

disallowed_lines = set()
scope_hits = 0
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
        if code not in ("clippy::disallowed_methods", "clippy::disallowed_types"):
            continue
        for span in inner.get("spans", []):
            if span.get("is_primary"):
                line = span.get("line_start")
                disallowed_lines.add(line)
                if probes.get(line) == "thread_scope":
                    scope_hits += 1

failed = 0
for lineno, name in sorted(probes.items()):
    if lineno in disallowed_lines:
        print(f"ok   probe {name} rejected by clippy")
    else:
        print(f"FAIL probe {name} (line {lineno}) was NOT rejected by clippy")
        failed = 1

# thread_scope exercises both std::thread::scope and std::thread::Scope::spawn.
if scope_hits < 2:
    print(f"FAIL probe thread_scope expected >= 2 disallowed hits (scope + Scope::spawn), got {scope_hits}")
    failed = 1

sys.exit(failed)
PY
