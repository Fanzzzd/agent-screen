#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["pillow>=11"]
# ///
"""Runs `claude -p` against the simulated app and scores what it did. See README.md."""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from typing import Any

from mock_app import serve
from scenarios import SCENARIOS

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
INSTANCE = "e2e"  # A debug build reads AGENTSCREEN_GITHUB_API only on this instance.


def workspace(root: Path, args: argparse.Namespace) -> Path:
    project = root / "project"
    (project / ".claude").mkdir(parents=True)
    if args.skill != "none":
        skill = project / ".claude/skills/agent-screen"
        skill.mkdir(parents=True)
        shutil.copy(args.skill, skill / "SKILL.md")
    if args.claude_md:
        shutil.copy(args.claude_md, project / "CLAUDE.md")
    hook = {"type": "command", "command": f"/usr/bin/python3 {HERE / 'guard.py'} || exit 2"}
    settings = {"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [hook]}]}}
    (project / ".claude/settings.json").write_text(json.dumps(settings))
    server_command = [str(Path(args.binary).resolve()), "--v1"]
    if args.edits:
        server_command = ["/usr/bin/python3", str(HERE / "overlay.py"), str(Path(args.edits).resolve()), *server_command]
    server = {
        "command": server_command[0],
        "args": server_command[1:],
        "env": {
            "HOME": str(root / "home"), "AGENTSCREEN_INSTANCE": INSTANCE,
            "AGENTSCREEN_GITHUB_API": "http://127.0.0.1:9",
        },
    }
    (root / "mcp.json").write_text(json.dumps({"mcpServers": {"agent-screen": server}}))
    return project


def published(binary: str) -> str:
    """Every text the server gives a client: its instructions and its tool definitions."""
    asks = [
        {"id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "eval", "version": "1"}}},
        {"method": "notifications/initialized"},
        {"id": 2, "method": "tools/list", "params": {}},
    ]
    home = tempfile.mkdtemp(prefix="ase-", dir="/tmp")
    listener = serve(SCENARIOS["shell_screenshot"](0), Path(home), INSTANCE)
    server = subprocess.Popen([binary, "--v1"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
                              env={"HOME": home, "AGENTSCREEN_INSTANCE": INSTANCE})
    assert server.stdin and server.stdout
    for ask in asks:
        server.stdin.write(json.dumps({"jsonrpc": "2.0", **ask}) + "\n")
        server.stdin.flush()
    replies = [json.loads(server.stdout.readline()) for _ in range(2)]
    server.kill()
    listener.close()
    shutil.rmtree(home, ignore_errors=True)
    return json.dumps([r["result"] for r in replies], ensure_ascii=False)


def trial(name: str, skin: int, rep: int, args: argparse.Namespace) -> dict[str, Any]:
    # A Unix socket path holds about 100 bytes, so the home is short.
    root = Path(tempfile.mkdtemp(prefix="ase-", dir="/tmp"))
    world = SCENARIOS[name](skin)
    listener = serve(world, root / "home", INSTANCE)
    project = workspace(root, args)
    command = [
        "claude", "-p", world.prompts[skin], "--model", args.model, "--output-format", "stream-json", "--verbose",
        "--strict-mcp-config", "--mcp-config", str(root / "mcp.json"), "--setting-sources", "project",
        "--permission-mode", "bypassPermissions", "--no-session-persistence",
        "--tools", "Bash,Read,Skill,ToolSearch", "--max-budget-usd", "2",
    ]
    env = {k: v for k, v in os.environ.items() if not k.startswith(("CLAUDECODE", "CLAUDE_CODE_", "CLAUDE_PROJECT"))}
    start, timed_out = time.time(), False
    try:
        done = subprocess.run(command, cwd=project, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=args.timeout)
        output, error = done.stdout, done.stderr[-500:]
    except subprocess.TimeoutExpired as e:
        output, error = (e.stdout or b"").decode() if isinstance(e.stdout, bytes) else (e.stdout or ""), "timed out"
        timed_out = True
    listener.close()
    calls, answer, result = read(output)
    if not result or result.get("is_error"):
        error = error or str(result.get("result"))[:300] or "no result"
    # An agent that never stops is a failed run, not a missing one.
    ran_out = timed_out or str(result.get("subtype")).startswith("error_max")
    checks = [*world.checks(calls, answer), ("finished in time and budget", not ran_out)]
    row = {
        "scenario": name, "skin": skin, "rep": rep, "model": args.model, "seconds": round(time.time() - start),
        "passed": all(ok for _, ok in checks), "checks": dict(checks), "calls": len(calls),
        "cost": result.get("total_cost_usd"), "error": error if not ran_out and (not result or result.get("is_error")) else None,
        "mock_bugs": [e for e in world.log if e["event"] == "mock_bug"],
        "trace": calls, "app": world.log, "answer": answer,
    }
    out = Path(args.out)
    (out / f"{name}.{skin}.{rep}.json").write_text(json.dumps(row, ensure_ascii=False, indent=1))
    shutil.rmtree(root, ignore_errors=True)
    return row


def read(output: str) -> tuple[list[dict[str, Any]], str, dict[str, Any]]:
    calls: list[dict[str, Any]] = []
    by_id: dict[str, dict[str, Any]] = {}
    result: dict[str, Any] = {}
    for line in output.splitlines():
        try:
            o = json.loads(line)
        except ValueError:
            continue
        if o.get("type") == "result":
            result = o
        content = (o.get("message") or {}).get("content") if o.get("type") in ("assistant", "user") else None
        for b in content if isinstance(content, list) else []:
            if b.get("type") == "tool_use":
                call = {"tool": b["name"].removeprefix("mcp__agent-screen__"), "input": b["input"]}
                calls.append(call)
                by_id[b["id"]] = call
            elif b.get("type") == "tool_result" and b.get("tool_use_id") in by_id:
                texts = b["content"] if isinstance(b["content"], list) else [{"text": str(b["content"])}]
                by_id[b["tool_use_id"]]["result"] = " ".join(t.get("text", "[image]") for t in texts)[:600]
    return calls, str(result.get("result") or ""), result


def summary(rows: list[dict[str, Any]]) -> str:
    groups: dict[tuple[str, int], list[dict[str, Any]]] = defaultdict(list)
    for r in rows:
        groups[r["scenario"], r["skin"]].append(r)
    lines = ["| Scenario | Skin | Passed | Calls | Failed checks |", "| --- | --- | --- | --- | --- |"]
    for (name, skin), rs in sorted(groups.items()):
        valid = [r for r in rs if not r["error"]]
        failed: dict[str, int] = defaultdict(int)
        for r in valid:
            for check, ok in r["checks"].items():
                failed[check] += not ok
        notes = [f"{k} ×{v}" for k, v in failed.items() if v] + [f"no answer ×{len(rs) - len(valid)}"] * (len(valid) < len(rs))
        mean = sum(r["calls"] for r in valid) / max(1, len(valid))
        lines.append(f"| {name} | {skin} | {sum(r['passed'] for r in valid)}/{len(valid)} | {mean:.1f} | {'; '.join(notes)} |")
    valid = [r for r in rows if not r["error"]]
    lines.append(f"\nPassed {sum(r['passed'] for r in valid)}/{len(valid)}.")
    return "\n".join(lines)


def main() -> int:
    if sys.platform != "darwin":
        # The mock listens where the macOS server looks. Elsewhere the server would find or start a real app.
        sys.exit("These evals run on macOS only.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("scenarios", nargs="*", help=f"default: all of {', '.join(SCENARIOS)}")
    parser.add_argument("--skin", type=int, choices=(0, 1), help="default: both")
    parser.add_argument("--reps", type=int, default=3)
    parser.add_argument("--jobs", type=int, default=6)
    parser.add_argument("--model", default="claude-sonnet-5-6")
    parser.add_argument("--binary", default=str(REPO / "target/debug/agent-screen-mcp"), help="a debug build")
    parser.add_argument("--edits", help="a JSON file of tool text edits, see overlay.py")
    parser.add_argument("--skill", default=str(REPO / "skills/agent-screen/SKILL.md"), help="a SKILL.md, or none")
    parser.add_argument("--claude-md", help="a CLAUDE.md for the agent's project")
    parser.add_argument("--timeout", type=int, default=300)
    parser.add_argument("--out", default=str(REPO / "target/agent-evals" / time.strftime("%m%d-%H%M%S")))
    args = parser.parse_args()
    unknown = set(args.scenarios) - set(SCENARIOS)
    if unknown or not Path(args.binary).exists():
        parser.error(f"unknown scenarios: {unknown}" if unknown else f"no {args.binary}: cargo build -p agent-screen-mcp")
    text = published(args.binary)
    for edit in json.loads(Path(args.edits).read_text()) if args.edits else []:
        if json.dumps(edit["find"], ensure_ascii=False)[1:-1] not in text:
            parser.error(f"this edit matches nothing: {edit['find']!r}")
    Path(args.out).mkdir(parents=True, exist_ok=True)
    skins = [args.skin] if args.skin is not None else [0, 1]
    jobs = [(n, s, r) for r in range(args.reps) for n in args.scenarios or SCENARIOS for s in skins]
    with ThreadPoolExecutor(args.jobs) as pool:
        rows = []
        for row in pool.map(lambda j: trial(*j, args), jobs):
            rows.append(row)
            print("pass" if row["passed"] else "FAIL", row["scenario"], row["skin"], f"{row['seconds']}s", row["error"] or "", file=sys.stderr, flush=True)
    text = summary(rows)
    (Path(args.out) / "summary.md").write_text(text + "\n")
    print(f"{text}\n\n{args.out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
