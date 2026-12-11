#!/usr/bin/env python3
"""Decreasing ratchet for lints the workspace does not pass yet.

`[workspace.lints]` in Cargo.toml holds the lints every file already passes;
CI denies them. This script holds the stricter set the code is migrating to
(uv's pedantic baseline plus unwrap, unsafe and visibility rules). It runs
Clippy with that set as warnings, counts the diagnostics per (lint, file),
and compares the counts with .config/lint-ratchet.txt:

- A file whose count for a lint rises above its budget fails.
- A (lint, file) pair missing from the ratchet fails: new code passes every
  ratcheted lint from the start.
- A count that falls below its budget fails until the budget is lowered
  (`--tighten`), so progress is locked in.
- `--base-ratchet` fails when the ratchet adds an entry or raises a budget
  compared with the base branch's copy. A lint new to RATCHET_FLAGS may
  bring its entries in once, with `--bootstrap`.

Migrate a file by fixing its diagnostics (or adding
`#[expect(clippy::..., reason = "...")]` where the code is right), then run
`--tighten`. When a lint has no entries left, move it to
`[workspace.lints]` in Cargo.toml as "deny" and delete it from RATCHET_FLAGS.

Usage:
    .github/scripts/check-lint-ratchet.py            # check
    .github/scripts/check-lint-ratchet.py --tighten  # lock in progress
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from collections import defaultdict
from pathlib import Path
from typing import Dict, Iterable, List, Set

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

SCRIPT = ".github/scripts/check-lint-ratchet.py"
HEADER = f"""\
# Decreasing lint ratchet, checked by {SCRIPT}.
# Format: <count> <lint> <repo_relative_path>
#
# Rules:
# - Never add entries or raise a count. New code passes every ratcheted lint.
# - After fixing diagnostics, run the script with --tighten to lower counts.
"""

# Order matters: a later flag overrides an earlier one for the same lint.
RATCHET_FLAGS: List[str] = [
    # rustc
    "-Wunreachable_pub",
    # uv's pedantic baseline, with the same noisy lints allowed.
    "-Wclippy::pedantic",
    "-Aclippy::implicit_hasher",
    "-Aclippy::map_unwrap_or",
    "-Aclippy::match_same_arms",
    "-Aclippy::missing_errors_doc",
    "-Aclippy::missing_panics_doc",
    "-Aclippy::module_name_repetitions",
    "-Aclippy::must_use_candidate",
    "-Aclippy::similar_names",
    "-Aclippy::if_not_else",
    "-Aclippy::used_underscore_binding",
    "-Aclippy::unnecessary_debug_formatting",
    # Restriction and nursery lints uv and Zed deny, plus crash and
    # silent-failure guards.
    "-Wclippy::cognitive_complexity",
    "-Wclippy::exit",
    "-Wclippy::ignore_without_reason",
    "-Wclippy::let_underscore_must_use",
    "-Wclippy::print_stderr",
    "-Wclippy::print_stdout",
    "-Wclippy::undocumented_unsafe_blocks",
    "-Wclippy::unwrap_used",
    "-Wclippy::use_self",
]

IGNORED_PREFIXES = ("vendor/",)



def run_clippy(root: Path) -> Iterable[str]:
    env = dict(os.environ)
    # The ratchet reads warnings; a job-wide deny would turn them into errors.
    env["CARGO_BUILD_WARNINGS"] = "warn"
    cmd = [
        "cargo",
        "clippy",
        "--workspace",
        "--all-targets",
        "--locked",
        "--message-format=json",
        "--quiet",
        "--",
        *RATCHET_FLAGS,
    ]
    proc = subprocess.run(
        cmd, cwd=root, env=env, stdout=subprocess.PIPE, text=True, check=False
    )
    if proc.returncode != 0:
        sys.stdout.write(proc.stdout[-4000:])
        raise SystemExit(f"error: cargo clippy failed with exit code {proc.returncode}")
    return proc.stdout.splitlines()


def parse_sites(lines: Iterable[str]) -> Set[Site]:
    """Unique warning sites; the same span from a bin and its test target counts once."""
    sites: Set[Site] = set()
    for line in lines:
        try:
            msg = json.loads(line)
        except ValueError:
            continue
        if msg.get("reason") != "compiler-message":
            continue
        diag = msg.get("message") or {}
        code = (diag.get("code") or {}).get("code")
        if not code or diag.get("level") != "warning":
            continue
        spans = [s for s in diag.get("spans", []) if s.get("is_primary")]
        if not spans:
            continue
        span = spans[0]
        path = span["file_name"]
        if path.startswith("/") or path.startswith(IGNORED_PREFIXES):
            continue
        sites.add(
            (code, path, span["line_start"], span["column_start"], diag.get("message", ""))
        )
    return sites


def main() -> int:
    default_root = Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=default_root)
    parser.add_argument("--ratchet", type=Path, default=None)
    parser.add_argument("--base-ratchet", type=Path, default=None)
    parser.add_argument(
        "--diagnostics",
        type=Path,
        default=None,
        help="Read cargo JSON messages from this file instead of running Clippy.",
    )
    parser.add_argument(
        "--base-only",
        action="store_true",
        help="With --base-ratchet: compare the ratchet files only, without Clippy.",
    )
    parser.add_argument("--tighten", action="store_true")
    parser.add_argument(
        "--bootstrap",
        action="store_true",
        help="Record every current warning; only for a lint just added to RATCHET_FLAGS.",
    )
    parser.add_argument(
        "--summary", action="store_true", help="Print remaining warnings per lint."
    )
    args = parser.parse_args()

    root = args.root.resolve()
    ratchet_path = args.ratchet or (root / ".config/lint-ratchet.txt")
    ratchet, parse_errors = load_ratchet(ratchet_path)
    if parse_errors:
        for err in parse_errors:
            emit_error(None, None, err)
        return 1

    if args.base_ratchet is not None:
        base, base_errors = load_ratchet(args.base_ratchet)
        problems = base_errors + check_base(ratchet, base)
        if problems:
            for err in problems:
                emit_error(None, None, err)
            return 1
        if args.base_only:
            print("Lint ratchet only shrinks compared with the base branch.")
            return 0

    lines = (
        args.diagnostics.read_text().splitlines()
        if args.diagnostics
        else run_clippy(root)
    )
    sites = parse_sites(lines)
    counts = count_sites(sites)

    if args.bootstrap:
        ratchet = bootstrap(ratchet, counts)
        write_ratchet(ratchet_path, HEADER, ratchet)
    elif args.tighten:
        ratchet = tighten(ratchet, counts)
        write_ratchet(ratchet_path, HEADER, ratchet)

    if args.summary:
        per_lint: Dict[str, int] = defaultdict(int)
        for (lint, _rel), count in ratchet.items():
            per_lint[lint] += count
        for lint, count in sorted(per_lint.items(), key=lambda kv: -kv[1]):
            print(f"{count:6d} {lint}")

    errors = check(counts, ratchet, sites, SCRIPT)
    if errors:
        return report(errors)

    total = sum(ratchet.values())
    print(f"Lint ratchet holds: {total} legacy warnings in {len(ratchet)} (lint, file) pairs.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
