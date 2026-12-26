#!/usr/bin/env python3
"""Check the dependency rules ARCHITECTURE.md describes.

Two levels:

1. Crates (hard rules, no ratchet). `cargo metadata` must show each
   workspace crate depending only on the workspace crates CRATE_DEPS allows.
   `crates/model` may not depend (directly or transitively) on OS/IO/runtime
   crates (MODEL_TRANSITIVE_FORBIDDEN); `crates/{model,store,mcp}` may use no
   macOS binding crate (MACOS_CRATES).
2. App modules (ratcheted). Inside apps/macos/src a lower layer must not
   reach up: `mac/` is the OS bridge and names no runtime or UI module,
   `control/` names no `ui/` module, and so on (FORBIDDEN). Existing
   references are counted per (rule, file) in .config/architecture-ratchet.txt
   and may only fall, as in check-lint-ratchet.py.

Usage:
    .github/scripts/check-architecture.py            # check
    .github/scripts/check-architecture.py --tighten  # lock in progress
"""

from __future__ import annotations

import argparse
import json
import re
import runpy
import subprocess
import sys
from pathlib import Path
from typing import Any, Dict, List, Optional, Set, Tuple

sys.path.insert(0, str(Path(__file__).resolve().parent))
from ratchet_lib import (  # noqa: E402
    Site,
    bootstrap,
    check,
    check_base,
    count_sites,
    emit_error,
    load_ratchet,
    report,
    tighten,
    write_ratchet,
)

SCRIPT = ".github/scripts/check-architecture.py"
HEADER = f"""\
# Decreasing architecture ratchet, checked by {SCRIPT}.
# Format: <count> <from>-><to> <repo_relative_path>
#
# Each entry counts `crate::<to>` references in a file of module <from>
# that the layering forbids. Never add entries or raise a count; after
# removing references, run the script with --tighten.
"""

# Workspace crate -> workspace crates it may depend on (any kind).
CRATE_DEPS: Dict[str, Set[str]] = {
    "agent-screen-model": set(),
    "agent-screen-colorsync": set(),
    "agent-screen-revision": set(),
    "agent-screen-store": {"agent-screen-model"},
    "agent-screen-mcp": {"agent-screen-model", "agent-screen-store"},
    "agent-screen-ui": {"agent-screen-model"},
    "agent-screen-tests": {"agent-screen-model", "agent-screen-store"},
    "agent-screen": {
        "agent-screen-colorsync",
        "agent-screen-mcp",
        "agent-screen-model",
        "agent-screen-revision",
        "agent-screen-store",
        "agent-screen-ui",
    },
    "agent-screen-linux": {
        "agent-screen-mcp",
        "agent-screen-model",
        "agent-screen-revision",
        "agent-screen-store",
        "agent-screen-ui",
    },
    "agent-screen-windows": {
        "agent-screen-mcp",
        "agent-screen-model",
        "agent-screen-revision",
        "agent-screen-store",
        "agent-screen-ui",
    },
}

# crates/model holds OS-free domain rules: pure crates (serde, thiserror,
# rustc-hash, hex, bitflags, strum, smol_str, ...) are allowed, while
# OS/syscall/FFI (`*-sys`), I/O, terminal, async-runtime, storage, logging,
# network, GPU/windowing, and CLI crates are forbidden both directly and
# transitively through `cargo metadata`'s resolved normal dependency graph.
MODEL_TRANSITIVE_FORBIDDEN = re.compile(
    r"^(.*[-_]sys|libc|rustix|nix|errno|mach2|redox_syscall|redox_users|"
    r"libredox|ntapi|windows.*|winapi.*|winreg|wio|uds_windows|wasi.*|"
    r"android_system_properties|hermit-abi|getrandom|num_cpus|backtrace|"
    r"console|anstyle-wincon|anstyle-query|anstream|termcolor|"
    r"is_terminal_polyfill|fs[-_]err|dunce|same-file|dirs|home|tempfile|"
    r"walkdir|glob|plist|memmap2|libloading|dlib|which|notify.*|fsevent.*|"
    r"signal-hook.*|ctrlc|sysinfo|sys-locale|iana-time-zone.*|web-time|"
    r"tauri-winrt-notification|oo7|ashpd|zbus.*|atspi.*|"
    r"accesskit_(macos|unix|windows|atspi_common)|x11|xcb|wayland.*|dwrote|"
    r"calloop|async-(fs|io|net|process|signal|executor|std|global-executor)|"
    r"smol|tokio.*|pollster|blocking|futures|futures-executor|scheduler|mio|"
    r"polling|socket2|rusqlite|rsqlite-vfs|sqlite.*|sqlx.*|sled|redb|reqwest|"
    r"hyper.*|http_client|tungstenite|rmcp|clap.*|log|zlog|tracing.*|"
    r"ztracing.*|env_logger|fern|slog.*|wgpu.*|ash|glow|khronos-egl|"
    r"raw-window-handle|winit.*)$"
)

PORTABLE_CRATES = {"agent-screen-model", "agent-screen-store", "agent-screen-mcp"}
UI_FORBIDDEN_CRATES = re.compile(
    r"^(objc.*|block2?|cocoa.*|core-foundation.*|core-graphics.*|core-text.*|"
    r"core-video.*|core-media.*|dispatch2?|screencapturekit.*|metal.*|"
    r"windows.*|winapi.*|wayland.*|x11|x11rb.*|xcb|xkbcommon.*|ashpd|zbus.*|"
    r"ksni|pipewire.*|libspa.*|gpui_platform.*)$"
)
MACOS_CRATES = re.compile(
    r"^(objc.*|block2?|cocoa.*|core-foundation.*|core-graphics.*|core-text.*|"
    r"core-video.*|core-media.*|dispatch2?|screencapturekit.*|gpui|"
    r"gpui_(apple|linux|macos|macros|platform.*|renderer_.*|util|web|wgpu|windows)|metal.*|"
    r"io-surface|mach2|accesskit_macos|apple-.*|cgl|raw-window-metal|"
    r"zed-.*|wgpu-core-deps-apple)$"
)

MODEL_SRC = "crates/model/src"
MODEL_NO_STD_ATTR = re.compile(r"#!\[\s*cfg_attr\(\s*not\(\s*test\s*\)\s*,\s*no_std\s*\)\s*\]")
EXTERN_STD = re.compile(r"\b(?:(pub(?:\([^)]*\))?)\s+)?extern\s+crate\s+std\b")
HOST_USE_SINGLE = re.compile(r"^pub\(crate\)\s+use\s+(std::[A-Za-z0-9_:]+)$")
HOST_USE_GROUP = re.compile(r"^pub\(crate\)\s+use\s+(std::[A-Za-z0-9_:]+)::\{([^}]+)\}$")
ALLOWED_HOST_STD_ITEMS = frozenset({
    "std::collections::HashMap",
    "std::collections::HashSet",
    "std::ffi::OsStr",
    "std::path::Component",
    "std::path::Path",
    "std::path::PathBuf",
    "std::sync::Mutex",
    "std::sync::MutexGuard",
    "std::sync::PoisonError",
    "std::sync::RwLock",
    "std::time::Instant",
})

APP_SRC = "apps/macos/src"
WINDOWS_APP_SRC = "apps/windows/src"
LINUX_APP_SRC = "apps/linux/src"

WINDOWS_FORBIDDEN: Dict[str, Set[str]] = {
    "win": {"i18n", "core", "control", "ui", "cli"},
    "i18n": {"win", "core", "control", "ui", "cli"},
    "core": {"control", "ui", "cli"},
    "control": {"ui", "cli"},
    "ui": {"cli"},
}

# Module -> modules it must not name. A module is a top-level folder or a
# root file (by stem) of apps/macos/src. Lower layers first.
RUNTIME = {"control", "core", "ui"}
LINUX_FORBIDDEN: Dict[str, Set[str]] = {
    "state": {"linux", "web", "core", "control", "ui"},
    "linux": {"web", "core", "control", "ui"},
    "web": {"linux", "core", "control", "ui"},
    "core": {"control", "ui"},
    "control": {"ui"},
}
FORBIDDEN: Dict[str, Set[str]] = {
    # OS bridges: macOS calls only, no runtime, UI or other bridges.
    "mac": RUNTIME | {"web", "phone", "loan", "transit"},
    "phone": RUNTIME | {"web", "loan", "transit"},
    # Services the runtime composes.
    "web": RUNTIME | {"loan", "phone"},
    "loan": RUNTIME | {"web", "phone"},
    "autonomy": RUNTIME,
    "crash": RUNTIME,
    "dismissal": RUNTIME,
    "i18n": RUNTIME,
    "lifecycle": RUNTIME,
    "logger": RUNTIME,
    "num": RUNTIME | {"mac", "phone", "web", "loan", "transit"},
    "park_side": RUNTIME,
    "reports": RUNTIME,
    "state": RUNTIME,
    "try_once": RUNTIME,
    "transit": {"ui"},
    # Runtime: the shared Core and production control socket serve the UI,
    # never the other way round. `control/debug` (ADR 0036 test-only UI
    # inspection & preview hooks) sits above `ui` by design and is routed as
    # its own module in `module_of`.
    "core": {"ui", "control"},
    "control": {"ui"},
}

CRATE_PATH = re.compile(r"\bcrate::(\{|[A-Za-z_][A-Za-z0-9_]*)")
IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")


def strip_comment(line: str) -> str:
    idx = line.find("//")
    return line if idx < 0 else line[:idx]


def grouped_heads(text: str, start: int) -> List[str]:
    """Top-level names in `crate::{a::b, c}` starting at the `{`."""
    depth, i, item, heads = 0, start, "", []
    while i < len(text):
        ch = text[i]
        if ch == "{":
            depth += 1
            if depth == 1:
                i += 1
                continue
        elif ch == "}":
            depth -= 1
            if depth == 0:
                break
        if depth == 1 and ch == ",":
            heads.append(item)
            item = ""
        elif depth >= 1:
            item += ch
        i += 1
    heads.append(item)
    names = []
    for h in heads:
        m = IDENT.search(h)
        if m:
            names.append(m.group(0))
    return names


def scan_app_modules(
    root: Path,
    app_src: str,
    forbidden_map: Dict[str, Set[str]],
    *,
    allow_debug_ui: bool,
) -> Set[Site]:
    sites: Set[Site] = set()
    src = root / app_src
    if not src.is_dir():
        return sites
    for path in sorted(src.rglob("*.rs")):
        rel = path.relative_to(root).as_posix()
        inner = rel[len(app_src) + 1 :]
        if allow_debug_ui and (
            inner.startswith("control/debug/") or inner == "control/debug_visual.rs"
        ):
            source = "control/debug"
        else:
            head = inner.split("/", 1)[0]
            source = head[:-3] if head.endswith(".rs") else head
        forbidden = forbidden_map.get(source)
        if not forbidden:
            continue
        lines = [strip_comment(l) for l in path.read_text().splitlines()]
        text = "\n".join(lines)
        line_starts = [0]
        for l in lines:
            line_starts.append(line_starts[-1] + len(l) + 1)
        for m in CRATE_PATH.finditer(text):
            names = grouped_heads(text, m.start(1)) if m.group(1) == "{" else [m.group(1)]
            for target in names:
                if target in forbidden:
                    line = next(n for n, s in enumerate(line_starts[1:], 1) if s > m.start())
                    col = m.start() - line_starts[line - 1] + 1
                    sites.add(
                        (
                            f"{source}->{target}",
                            rel,
                            line,
                            col,
                            f"`{source}` must not reach up to `crate::{target}` (ARCHITECTURE.md)",
                        )
                    )
    return sites


def module_rules(script: Path) -> Set[str]:
    """Every `<from>-><to>` rule the copy of this script at `script` checks."""
    scope = runpy.run_path(str(script))
    return {
        f"{source}->{target}"
        for name in ("FORBIDDEN", "WINDOWS_FORBIDDEN", "LINUX_FORBIDDEN")
        for source, targets in scope.get(name, {}).items()
        for target in targets
    }


def scan_modules(root: Path) -> Set[Site]:
    return (
        scan_app_modules(root, APP_SRC, FORBIDDEN, allow_debug_ui=True)
        | scan_app_modules(root, WINDOWS_APP_SRC, WINDOWS_FORBIDDEN, allow_debug_ui=False)
        | scan_app_modules(root, LINUX_APP_SRC, LINUX_FORBIDDEN, allow_debug_ui=False)
    )


def check_model_transitive(meta: Dict[str, Any]) -> List[str]:
    resolve = meta.get("resolve")
    if not resolve:
        return []
    pkgs = {p["id"]: p["name"] for p in meta["packages"] if "id" in p}
    nodes = {n["id"]: n for n in resolve.get("nodes", [])}
    member_ids = set(meta["workspace_members"]) if "workspace_members" in meta else None
    model_id = next(
        (
            pid
            for pid, pname in pkgs.items()
            if pname == "agent-screen-model"
            and (member_ids is None or pid in member_ids)
        ),
        None,
    )
    if model_id is None or model_id not in nodes:
        return []
    seen: Set[str] = {model_id}
    stack: List[Tuple[str, List[str]]] = [(model_id, ["agent-screen-model"])]
    errors: List[str] = []
    while stack:
        cur, chain = stack.pop()
        for dep in nodes.get(cur, {}).get("deps", []):
            kinds = dep.get("dep_kinds")
            if kinds is not None and not any(dk.get("kind") is None for dk in kinds):
                continue
            pid = dep["pkg"]
            if pid in seen:
                continue
            seen.add(pid)
            dname = pkgs.get(pid, pid)
            path = chain + [dname]
            if MACOS_CRATES.match(dname) or MODEL_TRANSITIVE_FORBIDDEN.match(dname):
                errors.append(
                    f"agent-screen-model must stay OS-free; transitive dependency "
                    f"{' -> '.join(path)} is forbidden ({SCRIPT})"
                )
            else:
                stack.append((pid, path))
    return errors


def check_host_facade(host_path: Path, host_rel: str) -> List[str]:
    """Ensure `crates/model/src/host.rs` contains only private `extern crate std` and allowlisted re-exports."""
    if not host_path.is_file():
        return []
    errors: List[str] = []
    # Strip line/doc comments and collapse whitespace to parse semicolon-delimited items.
    cleaned = " ".join(
        strip_comment(line).strip() for line in host_path.read_text().splitlines()
    ).strip()
    if not cleaned:
        return errors
    if not cleaned.endswith(";"):
        return [f"{host_rel}: only `extern crate std;` and allowlisted `pub(crate) use std::...;` items are permitted ({SCRIPT})"]
    for raw_stmt in cleaned[:-1].split(";"):
        stmt = " ".join(raw_stmt.split())
        if not stmt:
            continue
        if stmt == "extern crate std":
            continue
        m_single = HOST_USE_SINGLE.match(stmt)
        if m_single:
            item = m_single.group(1)
            if item not in ALLOWED_HOST_STD_ITEMS:
                errors.append(f"{host_rel}: disallowed std facade export `{item}` ({SCRIPT})")
            continue
        m_group = HOST_USE_GROUP.match(stmt)
        if m_group:
            prefix = m_group.group(1)
            names = [part.strip() for part in m_group.group(2).split(",") if part.strip()]
            if not names:
                errors.append(f"{host_rel}: empty std facade import `{stmt}` ({SCRIPT})")
                continue
            for name in names:
                item = f"{prefix}::{name}"
                if item not in ALLOWED_HOST_STD_ITEMS:
                    errors.append(f"{host_rel}: disallowed std facade export `{item}` ({SCRIPT})")
            continue
        errors.append(
            f"{host_rel}: unexpected item `{stmt}` in std facade (only `extern crate std;` and allowlisted `pub(crate) use std::...;` are permitted) ({SCRIPT})"
        )
    return errors


def check_model_no_std(root: Path) -> List[str]:
    """Enforce `#![cfg_attr(not(test), no_std)]` and a single private `extern crate std` facade."""
    src = root / MODEL_SRC
    lib = src / "lib.rs"
    if not lib.is_file():
        return []
    errors: List[str] = []
    lib_text = "\n".join(strip_comment(line) for line in lib.read_text().splitlines())
    if not MODEL_NO_STD_ATTR.search(lib_text):
        errors.append(
            f"{MODEL_SRC}/lib.rs must declare `#![cfg_attr(not(test), no_std)]` ({SCRIPT})"
        )
    host_rel = f"{MODEL_SRC}/host.rs"
    for path in sorted(src.rglob("*.rs")):
        rel = path.relative_to(root).as_posix()
        for lineno, raw in enumerate(path.read_text().splitlines(), 1):
            m = EXTERN_STD.search(strip_comment(raw))
            if not m:
                continue
            if rel != host_rel:
                errors.append(
                    f"{rel}:{lineno}: `extern crate std` is only allowed privately in {host_rel} ({SCRIPT})"
                )
            elif m.group(1) is not None:
                errors.append(
                    f"{rel}:{lineno}: `extern crate std` in {host_rel} must be private ({SCRIPT})"
                )
    errors.extend(check_host_facade(src / "host.rs", host_rel))
    return errors


def check_viewer_motion(root: Path) -> List[str]:
    """Only the motion adapter and its native replay read or write pointer fields."""
    portal = root / APP_SRC / "mac/viewer_input/portal"
    bypass = re.compile(r"\b(?:PortalInput|MotionDeltas|read_motion|entry_motion)\b")
    fields = re.compile(
        r"\b(?:MouseEventDelta[XY]|EventUnacceleratedPointerMovement[XY]|"
        r"CGEventCopyIOHIDEvent|IOHIDEventGetFloatValue)\b"
    )
    errors = []
    for path in sorted(portal.rglob("*.rs")):
        rel = path.relative_to(portal).as_posix()
        if rel == "motion.rs":
            continue
        replay = rel == "hid/replay.rs" or rel.startswith("hid/replay/")
        for number, line in enumerate(path.read_text().splitlines(), 1):
            code = strip_comment(line)
            if replay and (hit := bypass.search(code)):
                errors.append(
                    f"{path.relative_to(root)}:{number}: {hit[0]} bypasses native pointer delivery. "
                    "Pass a CGEvent through Replay::send."
                )
            elif not replay and (hit := fields.search(code)):
                errors.append(
                    f"{path.relative_to(root)}:{number}: {hit[0]} belongs in portal/motion.rs. "
                    "Use read_motion for input or MotionDeltas::write for delivery."
                )
    return errors


def check_crates(root: Path, metadata: Optional[Path]) -> List[str]:
    if metadata is not None:
        raw = metadata.read_text()
    else:
        raw = subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--locked"],
            cwd=root,
            stdout=subprocess.PIPE,
            text=True,
            check=True,
        ).stdout
    meta = json.loads(raw)
    all_packages = meta["packages"]
    if "workspace_members" in meta:
        member_ids = set(meta["workspace_members"])
        packages = [p for p in all_packages if p.get("id") in member_ids]
    else:
        packages = all_packages
    names = {p["name"] for p in packages}
    errors: List[str] = []
    device_ids = {p["id"] for p in all_packages if p["name"] == "idevice" and "id" in p}
    for node in (meta.get("resolve") or {}).get("nodes", []):
        if node["id"] in device_ids:
            for feature in sorted({"xctest", "wda"}.intersection(node.get("features", []))):
                errors.append(f"USB iPhone control must not enable idevice/{feature}")
    for pkg in packages:
        name = pkg["name"]
        if name not in CRATE_DEPS:
            errors.append(f"{name}: new workspace crate; give it a CRATE_DEPS rule in {SCRIPT}")
            continue
        for dep in pkg["dependencies"]:
            dname = dep["name"]
            if dname in names or dname in CRATE_DEPS:
                if dname not in CRATE_DEPS[name]:
                    errors.append(f"{name} must not depend on {dname} (ARCHITECTURE.md layers)")
                continue
            if name in PORTABLE_CRATES and MACOS_CRATES.match(dname):
                errors.append(f"{name} must stay portable but depends on {dname}")
            if name == "agent-screen-ui" and UI_FORBIDDEN_CRATES.match(dname):
                errors.append(
                    f"agent-screen-ui must stay OS-agnostic; {dname} is forbidden ({SCRIPT})"
                )
            if name == "agent-screen-model" and dep.get("kind") is None:
                if MODEL_TRANSITIVE_FORBIDDEN.match(dname):
                    errors.append(
                        f"agent-screen-model must stay OS-free; {dname} is forbidden ({SCRIPT})"
                    )
    errors.extend(check_model_transitive(meta))
    return errors


def main() -> int:
    default_root = Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=default_root)
    parser.add_argument("--ratchet", type=Path, default=None)
    parser.add_argument("--base-ratchet", type=Path, default=None)
    parser.add_argument(
        "--base-script",
        type=Path,
        default=None,
        help="With --base-ratchet: the base's copy of this script, whose rules gain no entries.",
    )
    parser.add_argument("--metadata", type=Path, default=None, help="cargo metadata JSON")
    parser.add_argument("--tighten", action="store_true")
    parser.add_argument("--bootstrap", action="store_true", help="Record a newly added rule.")
    parser.add_argument("--summary", action="store_true")
    args = parser.parse_args()

    root = args.root.resolve()
    ratchet_path = args.ratchet or (root / ".config/architecture-ratchet.txt")
    ratchet, parse_errors = load_ratchet(ratchet_path)
    crate_errors = check_crates(root, args.metadata) + check_model_no_std(root) + check_viewer_motion(root)
    if args.base_ratchet is not None:
        base, base_errors = load_ratchet(args.base_ratchet)
        known = module_rules(args.base_script) if args.base_script else set()
        parse_errors += base_errors + check_base(ratchet, base, known)
    if parse_errors or crate_errors:
        for err in parse_errors + crate_errors:
            emit_error(None, None, err)
        return 1

    sites = scan_modules(root)
    counts = count_sites(sites)
    if args.bootstrap:
        ratchet = bootstrap(ratchet, counts)
        write_ratchet(ratchet_path, HEADER, ratchet)
    elif args.tighten:
        ratchet = tighten(ratchet, counts)
        write_ratchet(ratchet_path, HEADER, ratchet)

    if args.summary:
        per_rule: Dict[str, int] = {}
        for (rule, _rel), count in ratchet.items():
            per_rule[rule] = per_rule.get(rule, 0) + count
        for rule, count in sorted(per_rule.items(), key=lambda kv: -kv[1]):
            print(f"{count:6d} {rule}")

    errors = check(counts, ratchet, sites, SCRIPT)
    if errors:
        return report(errors)
    print(
        f"Architecture holds: crate rules pass; {sum(ratchet.values())} legacy "
        f"module references in {len(ratchet)} (rule, file) pairs."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
