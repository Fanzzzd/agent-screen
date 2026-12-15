#!/usr/bin/env python3
"""Check the dependency rules ARCHITECTURE.md describes.

Two levels:

1. Crates (hard rules, no ratchet). `cargo metadata` must show each
   workspace crate depending only on the workspace crates CRATE_DEPS allows.
   `crates/model` may not depend on OS/IO/runtime crates
   (MODEL_FORBIDDEN_CRATES); `crates/{model,store,mcp}` may use no macOS
   binding crate (MACOS_CRATES).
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
import subprocess
import sys
from pathlib import Path
from typing import Dict, List, Optional, Set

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
    "agent-screen-store": {"agent-screen-model"},
    "agent-screen-mcp": {"agent-screen-model", "agent-screen-store"},
    "agent-screen-tests": {"agent-screen-model", "agent-screen-store"},
    "agent-screen": {
        "agent-screen-colorsync",
        "agent-screen-mcp",
        "agent-screen-model",
        "agent-screen-store",
    },
}

# crates/model holds OS-free domain rules: pure crates (serde, thiserror,
# rustc-hash, hex, bitflags, strum, smol_str, ...) are allowed, while
# OS/syscall/FFI (`*-sys`), I/O, async-runtime, storage, logging, network,
# GPU/windowing, and CLI crates are forbidden in normal dependencies.
MODEL_FORBIDDEN_CRATES = re.compile(
    r"^(.*[-_]sys|libc|rustix|nix|errno|mach2|redox_syscall|redox_users|"
    r"libredox|ntapi|windows.*|winapi.*|winreg|wio|uds_windows|wasi.*|"
    r"android_system_properties|hermit-abi|fs[-_]err|dunce|same-file|dirs|"
    r"home|tempfile|walkdir|glob|plist|memmap2|libloading|dlib|which|"
    r"notify.*|fsevent.*|signal-hook.*|ctrlc|sysinfo|sys-locale|"
    r"iana-time-zone.*|web-time|tauri-winrt-notification|oo7|ashpd|zbus.*|"
    r"atspi.*|accesskit_(macos|unix|windows|atspi_common)|x11|xcb|wayland.*|"
    r"dwrote|calloop|async-(fs|io|net|process|signal|executor|std|"
    r"global-executor)|smol|tokio.*|pollster|blocking|futures-executor|"
    r"scheduler|mio|polling|socket2|rusqlite|rsqlite-vfs|sqlite.*|sqlx.*|"
    r"sled|redb|reqwest|hyper.*|http_client|tungstenite|rmcp|clap.*|log|"
    r"zlog|tracing.*|ztracing.*|env_logger|fern|slog.*|wgpu.*|ash|glow|"
    r"khronos-egl|raw-window-handle|winit.*)$"
)

PORTABLE_CRATES = {"agent-screen-model", "agent-screen-store", "agent-screen-mcp"}
MACOS_CRATES = re.compile(
    r"^(objc.*|block2?|cocoa.*|core-foundation.*|core-graphics.*|core-text.*|"
    r"core-video.*|core-media.*|dispatch2?|screencapturekit.*|gpui|"
    r"gpui_(apple|linux|macos|macros|platform|util|web|wgpu|windows)|metal.*|"
    r"io-surface|mach2|accesskit_macos|apple-.*|cgl|raw-window-metal|"
    r"zed-.*|wgpu-core-deps-apple)$"
)

APP_SRC = "apps/macos/src"

# Module -> modules it must not name. A module is a top-level folder or a
# root file (by stem) of apps/macos/src. Lower layers first.
RUNTIME = {"control", "core", "ui"}
FORBIDDEN: Dict[str, Set[str]] = {
    # OS bridges: macOS calls only, no runtime, UI or other bridges.
    "mac": RUNTIME | {"web", "phone", "loan", "transit"},
    "phone": RUNTIME | {"web", "loan", "transit"},
    # Services the runtime composes.
    "web": RUNTIME | {"loan", "phone"},
    "loan": RUNTIME | {"web", "phone"},
    "app_notes": RUNTIME,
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


def module_of(rel: str) -> str:
    inner = rel[len(APP_SRC) + 1 :]
    if inner.startswith("control/debug/") or inner == "control/debug_visual.rs":
        return "control/debug"
    head = inner.split("/", 1)[0]
    return head[:-3] if head.endswith(".rs") else head


def scan_modules(root: Path) -> Set[Site]:
    sites: Set[Site] = set()
    src = root / APP_SRC
    for path in sorted(src.rglob("*.rs")):
        rel = path.relative_to(root).as_posix()
        source = module_of(rel)
        forbidden = FORBIDDEN.get(source)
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


def check_crates(root: Path, metadata: Optional[Path]) -> List[str]:
    if metadata is not None:
        raw = metadata.read_text()
    else:
        raw = subprocess.run(
            ["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked"],
            cwd=root,
            stdout=subprocess.PIPE,
            text=True,
            check=True,
        ).stdout
    packages = json.loads(raw)["packages"]
    names = {p["name"] for p in packages}
    errors: List[str] = []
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
            if name == "agent-screen-model" and dep.get("kind") is None:
                if MODEL_FORBIDDEN_CRATES.match(dname):
                    errors.append(
                        f"agent-screen-model must stay OS-free; {dname} is forbidden by "
                        f"MODEL_FORBIDDEN_CRATES ({SCRIPT})"
                    )
    return errors


def main() -> int:
    default_root = Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=default_root)
    parser.add_argument("--ratchet", type=Path, default=None)
    parser.add_argument("--base-ratchet", type=Path, default=None)
    parser.add_argument("--metadata", type=Path, default=None, help="cargo metadata JSON")
    parser.add_argument("--tighten", action="store_true")
    parser.add_argument("--bootstrap", action="store_true", help="Record a newly added rule.")
    parser.add_argument("--summary", action="store_true")
    args = parser.parse_args()

    root = args.root.resolve()
    ratchet_path = args.ratchet or (root / ".config/architecture-ratchet.txt")
    ratchet, parse_errors = load_ratchet(ratchet_path)
    crate_errors = check_crates(root, args.metadata)
    if args.base_ratchet is not None:
        base, base_errors = load_ratchet(args.base_ratchet)
        parse_errors += base_errors + check_base(ratchet, base)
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
