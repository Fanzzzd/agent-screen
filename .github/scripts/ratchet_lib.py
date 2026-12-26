"""Shared engine for the decreasing ratchets (lint and architecture).

A ratchet file holds lines `<count> <rule> <repo_relative_path>`. A check
compares the counts found now with it: a count above its budget fails, a
count below it fails until `--tighten` lowers it, and compared with the base
branch's copy no entry may be added or raised.
"""

from __future__ import annotations

import os
import sys
from pathlib import Path
from typing import Dict, Iterable, List, Optional, Set, Tuple

Key = Tuple[str, str]  # (rule, repo-relative path)
Site = Tuple[str, str, int, int, str]  # (rule, path, line, column, message)
Error = Tuple[Optional[str], Optional[int], str]


def count_sites(sites: Iterable[Site]) -> Dict[Key, int]:
    counts: Dict[Key, int] = {}
    for rule, path, _line, _col, _msg in sites:
        counts[(rule, path)] = counts.get((rule, path), 0) + 1
    return counts


def load_ratchet(path: Path) -> Tuple[Dict[Key, int], List[str]]:
    ratchet: Dict[Key, int] = {}
    errors: List[str] = []
    if not path.exists():
        return ratchet, errors
    for n, raw in enumerate(path.read_text().splitlines(), start=1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split()
        if len(parts) != 3 or not parts[0].isdigit():
            errors.append(f"{path}:{n}: expected '<count> <rule> <path>', got {raw!r}")
            continue
        key = (parts[1], parts[2])
        if key in ratchet:
            errors.append(f"{path}:{n}: duplicate entry for {parts[1]} {parts[2]}")
        ratchet[key] = int(parts[0])
    return ratchet, errors


def write_ratchet(path: Path, header: str, ratchet: Dict[Key, int]) -> None:
    body = "".join(
        f"{count} {rule} {rel}\n"
        for (rule, rel), count in sorted(ratchet.items())
        if count > 0
    )
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(header + body)


def tighten(ratchet: Dict[Key, int], counts: Dict[Key, int]) -> Dict[Key, int]:
    return {k: min(v, counts.get(k, 0)) for k, v in ratchet.items() if counts.get(k, 0) > 0}


def bootstrap(ratchet: Dict[Key, int], counts: Dict[Key, int]) -> Dict[Key, int]:
    return {k: max(v, ratchet.get(k, 0)) for k, v in counts.items()}


def emit_error(rel: Optional[str], line: Optional[int], msg: str) -> None:
    if os.environ.get("GITHUB_ACTIONS") == "true":
        where = ""
        if rel:
            where = f" file={rel}" + (f",line={line}" if line else "")
        print(f"::error{where}::{msg}")
    print(f"error: {msg}", file=sys.stderr)


def check(
    counts: Dict[Key, int],
    ratchet: Dict[Key, int],
    sites: Set[Site],
    script: str,
) -> List[Error]:
    errors: List[Error] = []
    for key in sorted(set(counts) | set(ratchet)):
        rule, rel = key
        actual = counts.get(key, 0)
        budget = ratchet.get(key, 0)
        if actual > budget:
            what = (
                f"{actual} {rule} findings, budget {budget}"
                if budget
                else f"new {rule} findings ({actual}); new code must pass every ratcheted rule"
            )
            errors.append((rel, None, f"{rel}: {what}"))
            for s_rule, s_rel, s_line, _col, s_msg in sorted(sites):
                if s_rule == rule and s_rel == rel:
                    errors.append((rel, s_line, f"{rule}: {s_msg}"))
        elif actual < budget:
            errors.append(
                (
                    rel,
                    None,
                    f"{rel}: {rule} fell from {budget} to {actual}; lock it in with {script} --tighten",
                )
            )
    return errors


def check_base(
    current: Dict[Key, int], base: Dict[Key, int], known_rules: Iterable[str] = ()
) -> List[str]:
    """Entries may only shrink. A rule new to the base may come in with all its
    entries: adding a rule makes the set stricter. `known_rules` are the rules
    the base checks with no entry left to show for them."""
    errors = []
    base_rules = {rule for rule, _rel in base} | set(known_rules)
    for (rule, rel), count in sorted(current.items()):
        if rule not in base_rules:
            continue
        if (rule, rel) not in base:
            errors.append(f"{rel}: cannot add {rule} to the ratchet")
        elif count > base[(rule, rel)]:
            errors.append(f"{rel}: {rule} budget raised from {base[(rule, rel)]} to {count}")
    return errors


def report(errors: List[Error]) -> int:
    for rel, line, msg in errors:
        emit_error(rel, line, msg)
    print(f"Ratchet failed with {len(errors)} message(s).", file=sys.stderr)
    return 1
