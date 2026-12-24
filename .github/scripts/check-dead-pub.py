#!/usr/bin/env python3
"""Refuses public items that no shipped code uses.

rustc reports unused private items, but not `pub` ones of a library crate,
so deleted features leave their helpers and tests behind. An item counts as
used when its name appears anywhere else in non-test code or in tests/. A
name that something unrelated shares hides a dead item, so this finds some
of them, and never reports a used one.

TEST_ONLY lists the items unit tests need to drive or observe production
state. Prefer testing through what the app calls; an entry whose item is
gone or in use again fails.

Usage: .github/scripts/check-dead-pub.py [--root DIR]
"""

from __future__ import annotations

import argparse
import re
import sys
from collections import Counter
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from ratchet_lib import emit_error  # noqa: E402

TEST_ONLY = {
    "ASK",
    "allow_input_queue",
    "allows_sweep",
    "any_down",
    "authorize_window",
    "connection_disconnected",
    "input_queue_approval",
    "is_degraded",
    "is_portal",
    "lost_release",
    "nightly_version",
    "record_tree",
    "return_point",
    "server_process_id",
    "start_moving_to",
    "with_var",
}

ITEM = re.compile(
    r"^ *pub (?:async |const |unsafe )*(?:fn|struct|enum|const|static|type|trait) (\w+)", re.M
)
TEST_MOD = re.compile(
    r"^#\[cfg\(test\)\]\n(?:pub(?:\([^)]*\))? )?mod \w+ \{\n.*?^\}", re.M | re.S
)
COMMENT = re.compile(r"(?<!:)//[^\n]*")  # not the one in a URL


def is_test_file(rel: str) -> bool:
    return "/tests/" in rel or "/benches/" in rel or rel.endswith("tests.rs") or "mock" in rel


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[2])
    root = parser.parse_args().root

    uses: Counter[str] = Counter()
    items: list[tuple[str, int, str]] = []
    for top in ("apps", "crates", "tests"):
        for path in sorted((root / top).rglob("*.rs")):
            rel = path.relative_to(root).as_posix()
            text = path.read_text()
            if top != "tests":
                if is_test_file(rel):
                    continue
                text = TEST_MOD.sub(lambda m: "\n" * m.group().count("\n"), text)
            text = COMMENT.sub("", text)
            uses.update(re.findall(r"\w+", text))
            if top != "tests":
                for found in ITEM.finditer(text):
                    items.append((rel, text.count("\n", 0, found.start()) + 1, found.group(1)))

    dead = {name: (rel, line) for rel, line, name in items if uses[name] == 1}
    for name in sorted(dead.keys() - TEST_ONLY):
        rel, line = dead[name]
        emit_error(rel, line, f"{rel}:{line}: nothing uses `{name}`; delete it with its tests")
    stale = sorted(TEST_ONLY - dead.keys()) if (root / "Cargo.toml").exists() else []
    for name in stale:
        emit_error(None, None, f"`{name}` in TEST_ONLY is gone or in use; delete the entry")
    return 1 if dead.keys() - TEST_ONLY or stale else 0


if __name__ == "__main__":
    sys.exit(main())
