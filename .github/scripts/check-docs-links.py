#!/usr/bin/env python3
"""Check the repository's docs for dead links and retired ADRs.

1. `docs/adr/` must not exist.
2. Every relative Markdown link or image in a `*.md` file (outside
   `vendor/`, `node_modules/`, `target/` and `CHANGELOG.md`) must name a
   file or directory that exists. Links with a scheme, bare `#anchor`s,
   fenced code blocks and inline code are skipped.
3. No page or text file under `apps/website/public/` may link into
   `docs/adr/`.

Usage:
    .github/scripts/check-docs-links.py [<repo root>]
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Iterator, List
from urllib.parse import unquote

ADR_DIR = "docs/adr"
ADR_MESSAGE = (
    "Do not add docs/adr/; put external-platform constraints in code "
    "comments and high-level trade-offs in ARCHITECTURE.md."
)
SKIP_DIRS = {"vendor", "node_modules", "target", ".git"}
SKIP_FILES = {"CHANGELOG.md"}
WEBSITE = "apps/website/public"

FENCE = re.compile(r"^ {0,3}(`{3,}|~{3,})(.*)$")
INLINE_CODE = re.compile(r"(?<!`)(`+)(?!`)(?:(?!(?<!`)\1(?!`)).)+?(?<!`)\1(?!`)")
LINK_OPEN = re.compile(r"!?\[(?:[^\[\]]|\[[^\[\]]*\])*\]\(")
TITLE_TAIL = re.compile(
    r"""\s*(?:\s(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|\((?:\\.|[^()\\])*\))\s*)?\)"""
)
ADR_REF = re.compile(r"""(?<![A-Za-z0-9_-])docs/adr(?=$|[/#?"'\s>)])""")
REF_LINK = re.compile(r"^\s{0,3}\[[^\]]+\]:\s*<?(\S+?)>?(?:\s+.*)?$")
SCHEME = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*:")


def skipped(rel: str) -> bool:
    parts = rel.split("/")
    return any(p in SKIP_DIRS for p in parts[:-1]) or parts[-1] in SKIP_FILES


def repo_files(root: Path) -> List[str]:
    try:
        out = subprocess.run(
            ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
            cwd=root,
            check=True,
            capture_output=True,
        ).stdout.decode("utf-8", errors="surrogateescape")
        files = [f for f in out.split("\0") if f and (root / f).is_file()]
    except (OSError, subprocess.CalledProcessError):
        files = []
        for dirpath, dirnames, filenames in os.walk(root):
            dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS]
            for name in filenames:
                files.append(os.path.relpath(os.path.join(dirpath, name), root))
    return sorted(f.replace(os.sep, "/") for f in files)


def destination(line: str, start: int) -> str | None:
    """Return the link destination whose `(` ends just before `start`."""
    n = len(line)
    i = start
    while i < n and line[i] in " \t":
        i += 1
    if i < n and line[i] == "<":
        end = line.find(">", i + 1)
        if end < 0:
            return None
        return line[i + 1 : end] if TITLE_TAIL.match(line, end + 1) else None
    depth = 0
    j = i
    while j < n:
        c = line[j]
        if c == "\\" and j + 1 < n:
            j += 2
            continue
        if c == "(":
            depth += 1
        elif c == ")":
            if depth == 0:
                break
            depth -= 1
        elif c in " \t" and depth == 0:
            break
        j += 1
    else:
        return None
    return line[i:j] if TITLE_TAIL.match(line, j) else None


def links(text: str) -> Iterator[tuple[int, str]]:
    fence = None  # (character, length) of the open fence
    for number, line in enumerate(text.splitlines(), 1):
        m = FENCE.match(line)
        if fence:
            if m and m.group(1)[0] == fence[0] and len(m.group(1)) >= fence[1] and not m.group(2).strip():
                fence = None
            continue
        if m and not (m.group(1)[0] == "`" and "`" in m.group(2)):
            fence = (m.group(1)[0], len(m.group(1)))
            continue
        line = INLINE_CODE.sub("", line)
        for match in LINK_OPEN.finditer(line):
            target = destination(line, match.end())
            if target:
                yield number, target
        ref = REF_LINK.match(line)
        if ref:
            yield number, ref.group(1)


def dead(root: Path, source: str, target: str) -> bool:
    if target.startswith("#") or SCHEME.match(target) or target.startswith("//"):
        return False
    path = unquote(target.split("#", 1)[0].split("?", 1)[0])
    if not path:
        return False
    base = root if path.startswith("/") else (root / source).parent
    return not (base / path.lstrip("/")).exists()


def main() -> int:
    root = Path(sys.argv[1] if len(sys.argv) > 1 else ".").resolve()
    errors: List[str] = []

    if (root / ADR_DIR).exists():
        errors.append(f"{ADR_DIR}/: {ADR_MESSAGE}")

    files = repo_files(root)
    for rel in files:
        if not rel.endswith(".md") or skipped(rel):
            continue
        text = (root / rel).read_text(encoding="utf-8", errors="replace")
        for number, target in links(text):
            if dead(root, rel, target):
                errors.append(f"{rel}:{number}: dead link {target}")

    for rel in files:
        if not rel.startswith(WEBSITE + "/") or not rel.endswith((".html", ".txt")):
            continue
        text = (root / rel).read_text(encoding="utf-8", errors="replace")
        for number, line in enumerate(text.splitlines(), 1):
            if ADR_REF.search(line):
                errors.append(f"{rel}:{number}: links into {ADR_DIR}/. {ADR_MESSAGE}")

    for error in errors:
        print(error, file=sys.stderr)
    if errors:
        print(f"check-docs-links: {len(errors)} problem(s)", file=sys.stderr)
        return 1
    print("check-docs-links: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
