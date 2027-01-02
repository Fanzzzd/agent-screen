#!/usr/bin/env python3
"""The same model does the same task through each engine's own MCP tools.

    agent.py serve ENGINE              in the VM: get the engine ready, answer on port 9900
    agent.py run ENGINE OUT --ssh CMD  outside it: one try with claude -p; CMD runs a VM command

Opensky has no MCP server, so it can't take part.
"""

import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

import bench

PORT = 9900
# The app starts closed for everyone; each engine is told how it opens one.
TASK = """Use the {name} tools to work in the Mac app SpeedTarget (/Applications/SpeedTarget.app). It isn't open yet. {hint}
Do each of these once, in this order:
1. Click the text field and type Ada.
2. Click INSTANT two times, as two single clicks.
3. Scroll the list of rows down until Row 30 is visible.
4. Click SLOW one time.
5. Click LATE one time.
Then reply with the caption shown under the buttons ('saving' and a number; it stays), and nothing else. \
Work as fast as you can without mistakes: send steps together when you already know where they go."""
HINT = {
    "agent-screen": "",
    "deskdive": 'desktop_act opens an app with update {"semantic_action": {"intent": "launch_app", "target": "SpeedTarget", '
    '"expected_effect": "its window shows"}}.',
    "freefall": 'freefall_act takes lines such as: open "SpeedTarget" | click 120 80 | type "some text" | '
    "scroll 300 200 0 400 (x y dx dy, positive dy scrolls down).",
}


def serve(name):
    bench.EVENTS.write_text("")
    command, env, running = None, None, []
    if name == "agent-screen":
        command = ["/Applications/Agent Screen.app/Contents/MacOS/AgentScreen", "mcp"]
    else:
        engine = bench.ENGINES[name]()  # starts its helpers; its own MCP process shows how to start another
        engine.mcp.process.terminate()
        engine.mcp.process.wait()
        command, env = engine.mcp.command, engine.mcp.env
        running += [p for p in (getattr(engine, "client", None), getattr(engine, "brain", None)) if p]
    listener = socket.create_server(("127.0.0.1", PORT))
    print("ready", flush=True)
    link, _ = listener.accept()
    process = subprocess.Popen(
        command, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(bench.HOME / "engine.log", "a")
    )

    def answers():
        while data := process.stdout.read1(1 << 16):
            link.sendall(data)

    threading.Thread(target=answers, daemon=True).start()
    while data := link.recv(1 << 16):
        process.stdin.write(data)
        process.stdin.flush()
    process.stdin.close()
    time.sleep(1)
    for p in [process, *running]:
        p.terminate()
    subprocess.run(["pkill", "-x", "SpeedTarget"], check=False)


def run(name, out, ssh):
    config = {"mcpServers": {"e": {"command": ssh, "args": [f"nc 127.0.0.1 {PORT}"]}}}
    prompt = TASK.format(name=name, hint=HINT[name])
    with tempfile.TemporaryDirectory() as room:
        process = subprocess.Popen(
            ["claude", "-p", prompt, "--model", os.environ.get("MODEL", "sonnet"), "--tools", "",
             "--strict-mcp-config", "--mcp-config", json.dumps(config), "--setting-sources", "",
             "--allowedTools", "mcp__e", "--no-session-persistence", "--output-format", "stream-json", "--verbose"],
            cwd=room, stdout=subprocess.PIPE, stdin=subprocess.DEVNULL, text=True,
        )
        guard = threading.Timer(300, process.kill)
        guard.start()
        lines = []
        for line in process.stdout:
            lines.append([time.time(), json.loads(line)])
        guard.cancel()
    seen = subprocess.run([ssh, "cat ~/speed/events.jsonl"], capture_output=True, text=True).stdout
    events = [json.loads(line) for line in seen.splitlines()]
    Path(out).write_text(json.dumps({"engine": name, "lines": lines, "events": events}))
    print(json.dumps(judge(name, lines, events)))


def judge(name, lines, events):
    begin = next(t for t, m in lines if m["type"] == "system" and m["subtype"] == "init")
    end, result = next(((t, m) for t, m in lines if m["type"] == "result"), (lines[-1][0], {}))
    replies = {m["message"]["id"] for _, m in lines if m["type"] == "assistant"}
    calls = [c for _, m in lines if m["type"] == "assistant" for c in m["message"]["content"] if c["type"] == "tool_use"]
    values = lambda kind: [e["v"] for e in events if e["e"] == kind]
    right = {
        "text": (values("text") or [""])[-1] == "Ada",
        "instant": len(values("count0")) == 2,
        "rows": max(values("scroll") or [0]) >= 320,  # Row 30 ends 620 points down, in a view of 300
        "slow": len(values("count2")) == 1,
        "late": len(values("count1")) == 1,
        "answer": (result.get("result") or "").strip(" .'\"`*\n").lower() == "saving 1",
    }
    return {
        "engine": name, "seconds": round(end - begin, 1), "model_replies": len(replies), "tool_calls": len(calls),
        "right": all(right.values()), "wrong": [k for k, v in right.items() if not v],
        "answer": (result.get("result") or "")[:120],
    }


if __name__ == "__main__":
    if sys.argv[1] == "serve":
        serve(sys.argv[2])
    else:
        run(sys.argv[2], sys.argv[3], sys.argv[5])
