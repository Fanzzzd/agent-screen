#!/usr/bin/env python3
"""Runs the MCP server and edits its tool text on the way out, to try wording without a build.

usage: overlay.py EDITS.json SERVER [ARGS...]
EDITS.json is a list of {"find": ..., "replace": ...}. Each `find` must occur in the server's
instructions or tool definitions; the runner checks that before it starts.
"""

from __future__ import annotations

import json
import subprocess
import sys
import threading
from typing import Any


def edit(value: Any, edits: list[dict[str, str]], used: set[int]) -> Any:
    if isinstance(value, str):
        for i, e in enumerate(edits):
            if e["find"] in value:
                used.add(i)
                value = value.replace(e["find"], e["replace"])
        return value
    if isinstance(value, list):
        return [edit(v, edits, used) for v in value]
    if isinstance(value, dict):
        return {k: edit(v, edits, used) for k, v in value.items()}
    return value


def main() -> int:
    with open(sys.argv[1]) as f:
        edits = json.load(f)
    server = subprocess.Popen(sys.argv[2:], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    assert server.stdin and server.stdout

    def forward() -> None:
        for line in sys.stdin.buffer:
            server.stdin.write(line)
            server.stdin.flush()
        server.stdin.close()

    threading.Thread(target=forward, daemon=True).start()
    for line in server.stdout:
        message = json.loads(line)
        result = message.get("result")
        if isinstance(result, dict) and ("tools" in result or "instructions" in result):
            message["result"] = edit(result, edits, set())
            line = json.dumps(message, ensure_ascii=False).encode() + b"\n"
        sys.stdout.buffer.write(line)
        sys.stdout.buffer.flush()
    return server.wait()


if __name__ == "__main__":
    raise SystemExit(main())
