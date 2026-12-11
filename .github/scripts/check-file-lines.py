#!/usr/bin/env python3
"""Enforce the repository-wide <= 800-line limit on source files.

Every source file under apps/, crates/, and tests/ (excluding vendor, target,
node_modules, and static website public/ assets) must be <= 800 lines unless
grandfathered in .github/scripts/file-lines-ratchet.txt.

The ratchet is strictly decreasing:
- Files not listed must be <= 800 lines.
- Listed files cannot grow past their recorded budget.
- Listed files that shrink must lower their budget (`--tighten`).
- Listed files that reach <= 800 lines or are removed must leave the ratchet.
"""

from __future__ import annotations

import argparse
import os
import sys
from pathlib import Path

DEFAULT_MAX_LINES = 800
SOURCE_ROOTS = ("apps", "crates", "tests")
SKIP_DIRS = {".git", "node_modules", "public", "target", "vendor"}
SOURCE_EXTS = {".c", ".cjs", ".h", ".js", ".m", ".mjs", ".rs", ".swift", ".ts", ".tsx"}

RATCHET_HEADER = """\
# Decreasing line-count ratchet for legacy files > 800 lines.
# Format: <max_lines> <repo_relative_path>
#
# Rules:
# - Never add new entries or increase any number here.
# - New and unratcheted source files must stay <= 800 lines.
# - After splitting or shrinking a listed file, run:
#     .github/scripts/check-file-lines.py --tighten
"""


def count_lines(path: Path) -> int:
    with path.open("rb") as fh:
        return sum(1 for _ in fh)


def scan_sources(root: Path) -> dict[str, int]:
    found: dict[str, int] = {}
    for top in SOURCE_ROOTS:
        start = root / top
        if not start.is_dir():
            continue
        for dirpath, dirnames, filenames in os.walk(start):
            dirnames[:] = sorted(
                d for d in dirnames if not d.startswith(".") and d not in SKIP_DIRS
            )
            for name in sorted(filenames):
                if name.startswith("."):
                    continue
                path = Path(dirpath) / name
                if path.suffix not in SOURCE_EXTS:
                    continue
                rel = path.relative_to(root).as_posix()
                found[rel] = count_lines(path)
    return found


def load_ratchet(path: Path, max_lines: int) -> tuple[dict[str, int], list[str]]:
    ratchet: dict[str, int] = {}
    errors: list[str] = []
    if not path.exists():
        return ratchet, errors
    for lineno, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 1)
        if len(parts) != 2 or not parts[0].isdigit():
            errors.append(f"{path}:{lineno}: malformed ratchet entry: {raw!r}")
            continue
        budget = int(parts[0])
        rel = parts[1].strip()
        if budget <= max_lines:
            errors.append(
                f"{path}:{lineno}: budget for {rel} is {budget} (<= {max_lines}); remove it"
            )
        if rel in ratchet:
            errors.append(f"{path}:{lineno}: duplicate ratchet entry for {rel}")
        ratchet[rel] = budget
    return ratchet, errors


def write_ratchet(path: Path, ratchet: dict[str, int]) -> None:
    lines = [RATCHET_HEADER.rstrip("\n")]
    for rel in sorted(ratchet):
        lines.append(f"{ratchet[rel]} {rel}")
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def emit_error(rel: str | None, msg: str) -> None:
    if os.environ.get("GITHUB_ACTIONS") == "true":
        if rel:
            print(f"::error file={rel}::{msg}")
        else:
            print(f"::error::{msg}")
    print(f"error: {msg}", file=sys.stderr)


def check_base_ratchet(
    current: dict[str, int], base: dict[str, int]
) -> list[tuple[str | None, str]]:
    errors: list[tuple[str | None, str]] = []
    for rel, budget in sorted(current.items()):
        if rel not in base:
            errors.append((rel, f"{rel}: cannot add a new file to the line-count ratchet"))
        elif budget > base[rel]:
            errors.append(
                (
                    rel,
                    f"{rel}: ratchet budget increased from {base[rel]} to {budget}",
                )
            )
    return errors


def main() -> int:
    default_root = Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser(description="Check source file line-count limit.")
    parser.add_argument("--root", type=Path, default=default_root)
    parser.add_argument("--ratchet", type=Path, default=None)
    parser.add_argument("--base-ratchet", type=Path, default=None)
    parser.add_argument("--max-lines", type=int, default=DEFAULT_MAX_LINES)
    parser.add_argument(
        "--tighten",
        action="store_true",
        help="Lower budgets for shrunk files and remove files now <= max-lines or deleted.",
    )
    args = parser.parse_args()

    root = args.root.resolve()
    ratchet_path = args.ratchet or (root / ".github/scripts/file-lines-ratchet.txt")
    max_lines = args.max_lines

    sources = scan_sources(root)
    ratchet, parse_errors = load_ratchet(ratchet_path, max_lines)
    if parse_errors:
        for err in parse_errors:
            emit_error(None, err)
        return 1

    if args.tighten:
        tightened: dict[str, int] = {}
        for rel, budget in sorted(ratchet.items()):
            actual = sources.get(rel)
            if actual is None or actual <= max_lines:
                continue
            tightened[rel] = min(budget, actual)
        write_ratchet(ratchet_path, tightened)
        ratchet = tightened

    violations: list[tuple[str | None, str]] = []

    if args.base_ratchet is not None:
        base, base_errors = load_ratchet(args.base_ratchet, max_lines)
        for err in base_errors:
            violations.append((None, err))
        violations.extend(check_base_ratchet(ratchet, base))

    for rel in sorted(ratchet):
        if rel not in sources:
            violations.append(
                (
                    rel,
                    f"{rel}: listed in ratchet but no longer exists; "
                    f"run .github/scripts/check-file-lines.py --tighten",
                )
            )

    for rel, actual in sorted(sources.items()):
        budget = ratchet.get(rel)
        if budget is None:
            if actual > max_lines:
                violations.append(
                    (
                        rel,
                        f"{rel}: {actual} lines exceeds the {max_lines}-line limit. "
                        f"Split into focused domain modules <= {max_lines} lines.",
                    )
                )
        else:
            if actual > budget:
                violations.append(
                    (
                        rel,
                        f"{rel}: {actual} lines exceeds its ratchet budget of {budget} lines.",
                    )
                )
            elif actual <= max_lines:
                violations.append(
                    (
                        rel,
                        f"{rel}: {actual} lines is now <= {max_lines}; "
                        f"remove it from the ratchet (--tighten).",
                    )
                )
            elif actual < budget:
                violations.append(
                    (
                        rel,
                        f"{rel}: shrank from {budget} to {actual} lines; "
                        f"lock in the lower budget (--tighten).",
                    )
                )

    if violations:
        for rel, msg in violations:
            emit_error(rel, msg)
        print(
            f"Found {len(violations)} source file line-limit violation(s).",
            file=sys.stderr,
        )
        return 1

    print(
        f"Checked {len(sources)} source files "
        f"(limit: {max_lines} lines, ratcheted: {len(ratchet)})."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
