#!/usr/bin/env python3
"""Time one engine on SpeedTarget. Run it inside the VM: every engine but
Agent Screen moves the real pointer. Standard library only.

    bench.py ENGINE OUT_DIR [--reps 10]

Writes OUT_DIR/ENGINE.json (raw times and answers) and the pictures it was
given; score.py reads those. Nothing is judged while the clock runs.

A step's clock starts when the call that carries it is sent and stops when a
picture is in hand. After each step the engine is asked for more pictures for
a while, so score.py can find the first one that shows the result.
"""

import argparse
import base64
import http.server
import json
import os
import queue
import struct
import subprocess
import tempfile
import threading
import time
from pathlib import Path

HOME = Path.home() / "speed"
EVENTS = HOME / "events.jsonl"
TARGET = HOME / "SpeedTarget.app"
WIDTH, HEIGHT = 840, 560
# Centers in the window's content, in points (target.swift).
INSTANT, LATE, SLOW, INERT = (120, 60), (320, 60), (520, 60), (720, 60)
FIELD, ROWS = (220, 154), (600, 300)
TEXT = "The quick brown fox jumps over the dog 42"


def events():
    return [json.loads(line) for line in EVENTS.read_text().splitlines() if line.strip()]


def pixels(picture):
    """(width, height, get(x, y) -> (r, g, b)) of a JPEG or PNG, through sips."""
    with tempfile.TemporaryDirectory() as room:
        source, out = Path(room) / "decode.img", Path(room) / "decode.bmp"
        source.write_bytes(picture)
        subprocess.run(["sips", "-s", "format", "bmp", source, "--out", out], check=True, capture_output=True)
        data = out.read_bytes()
    start, (width, height), bits = (
        struct.unpack_from("<I", data, 10)[0],
        struct.unpack_from("<ii", data, 18),
        struct.unpack_from("<H", data, 28)[0],
    )
    size = bits // 8
    stride = (width * size + 3) // 4 * 4
    rows = abs(height)

    def get(x, y):
        at = start + (rows - 1 - y if height > 0 else y) * stride + x * size
        return data[at + 2], data[at + 1], data[at]

    return width, rows, get


def find_window(picture):
    """(x, y, scale) of the target's content, from its magenta cell."""
    width, height, get = pixels(picture)
    magenta = lambda x, y: (lambda c: c[0] > 200 and c[1] < 90 and c[2] > 200)(get(x, y))
    hits = [(x, y) for y in range(0, height, 4) for x in range(0, width, 4) if magenta(x, y)]
    if len(hits) < 20:
        raise RuntimeError("the target is not in the picture")
    x, y = sorted(h[0] for h in hits)[len(hits) // 2], sorted(h[1] for h in hits)[len(hits) // 2]
    left, right, top = x, x, y
    while magenta(left - 1, y):
        left -= 1
    while magenta(right + 1, y):
        right += 1
    while magenta(x, top - 1):
        top -= 1
    scale = (right - left + 1) / 100
    return left - 500 * scale, top - (HEIGHT - 60) * scale, scale


class Mcp:
    def __init__(self, command, env=None):
        self.command, self.env = command, env
        self.process = subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            stderr=open(HOME / "engine.log", "a"), env={**os.environ, **(env or {})},
        )
        self.id = 0
        self.rpc("initialize", {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "speed-bench", "version": "1"},
        })
        self.write({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def write(self, message):
        self.process.stdin.write(json.dumps(message).encode() + b"\n")
        self.process.stdin.flush()

    def send(self, method, params):
        self.id += 1
        self.write({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params})
        return self.id

    def receive(self, wanted):
        for line in self.process.stdout:
            message = json.loads(line)
            if message.get("id") == wanted and "method" not in message:
                if "error" in message:
                    raise RuntimeError(json.dumps(message["error"])[:600])
                return message["result"]
        raise RuntimeError("the engine closed its connection")

    def rpc(self, method, params):
        return self.receive(self.send(method, params))

    def tool(self, name, **arguments):
        result = self.rpc("tools/call", {"name": name, "arguments": arguments})
        if result.get("isError"):
            raise RuntimeError(json.dumps(result["content"])[:600])
        return result

    def close(self):
        self.process.terminate()


def picture_in(result):
    for part in result.get("content", []):
        if part.get("type") == "image":
            return base64.b64decode(part["data"])
    return None


def words_in(result):
    return " ".join(p.get("text", "") for p in result.get("content", []))


class AgentScreen:
    """The window lives on an Agent Display, off the user's screen."""

    def __init__(self):
        self.mcp = Mcp(["/Applications/Agent Screen.app/Contents/MacOS/AgentScreen", "mcp"])
        made = self.mcp.tool("create_display", title="Speed", width=1280, height=800)
        self.display = json.loads(words_in(made))["display_id"]
        self.mcp.tool("launch_app", display_id=self.display, app=str(TARGET))

    def look(self):
        return picture_in(self.mcp.tool("computer", display_id=self.display, action="screenshot"))

    def action(self, step, at):
        kind, value = step
        if kind == "click":
            return {"action": "left_click", "coordinate": [round(v) for v in at(value)]}
        if kind == "type":
            return {"action": "type", "text": value}
        return {
            "action": "scroll", "coordinate": [round(v) for v in at(ROWS)],
            "scroll_direction": "down", "scroll_amount": value,
        }

    def run(self, steps, at):
        first, *then = [self.action(step, at) for step in steps]
        if then:
            first["then"] = then
        return picture_in(self.mcp.tool("computer", display_id=self.display, **first))

    def close(self):
        self.mcp.tool("end_display", display_id=self.display)
        self.mcp.close()


class DeskDive:
    """Its fastest documented settings: pacing fast and a warm capture stream."""

    def __init__(self):
        config = HOME / "deskdive.toml"
        config.write_text('version = 1\n[control]\npacing = "fast"\n[screenshots]\nmacos_stream_idle_secs = 600\n')
        self.mcp = Mcp(
            [str(HOME / "bin/deskdive"), "--config", str(config), "mcp", "--headless", "--review-policy", "unattended"]
        )
        self.request = 0

    def look(self):
        picture = picture_in(self.mcp.tool("desktop_observe"))
        self.size = self.size if hasattr(self, "size") else pixels(picture)[:2]
        return picture

    def step(self, step, at):
        kind, value = step
        point = lambda p: {"point": {"x": at(p)[0] / self.size[0], "y": at(p)[1] / self.size[1]}}
        if kind == "click":
            return {"click": {"target": point(value), "button": "left", "count": 1}}
        if kind == "type":
            return {"text": value}
        return {"scroll": {"target": point(ROWS), "delta": -value}}

    def run(self, steps, at):
        # client_managed skips its own check of the picture. A workflow can't
        # skip it, and stops when a click changes pixels away from its target.
        # Every action needs a picture newer than the last one's input.
        for step in steps:
            self.request += 1
            pointer = {"post_action": "client_managed"} if step[0] != "type" else {}
            result = self.mcp.tool(
                "desktop_act", request_id=str(self.request), action=self.step(step, at),
                return_observation=True, **pointer,
            )
        return picture_in(result)

    def close(self):
        self.mcp.close()


class Freefall:
    """Its brain and headless client, with the model and the decider answering
    at once, so only its own work is timed. freefall_act returns no picture:
    an MCP client asks for one next, as here."""

    mode = "drive"

    def __init__(self):
        config = Path.home() / ".config/freefall/config.toml"
        config.parent.mkdir(parents=True, exist_ok=True)
        config.write_text("drive_allowed = true\n")
        python = str(HOME / "Freefall.app/Contents/Resources/brain/python/bin/python3")
        env = {
            **os.environ, "FREEFALL_FAKE_DECIDE_MS": "0", "FREEFALL_FAKE_TTFT_MS": "0", "FREEFALL_PORT": "8765",
            "PYTHONPATH": str(HOME / "freefall/src"),  # the same commit as the client
        }
        log = open(HOME / "engine.log", "a")
        self.brain = subprocess.Popen(
            [python, "-m", "freefall", "serve", "--provider", "fake", "--decider", "fake"],
            env=env, stdout=log, stderr=log,
        )
        time.sleep(4)
        self.client = subprocess.Popen(
            [str(HOME / "bin/freefall-client"), "connect", "--brain", "ws://127.0.0.1:8765", "--mode", self.mode,
             "--drive-consent", "--full-display", "--confirmations", "off", "--confirm", "yes", "--fps", "30"],
            stdout=log, stderr=log,
        )
        time.sleep(4)
        self.mcp = Mcp([python, "-m", "freefall", "mcp"], env=env)

    def look(self):
        return picture_in(self.mcp.tool("freefall_observe"))

    def line(self, step, at):
        kind, value = step
        if kind == "click":
            return "click %d %d" % at(value)
        if kind == "type":
            return "type " + json.dumps(value)
        return "scroll %d %d 0 %d" % (*at(ROWS), value * 20)

    def run(self, steps, at):
        said = words_in(self.mcp.tool("freefall_act", lines=[self.line(s, at) for s in steps]))
        if "simulated" in said or "(ok" not in said:
            raise RuntimeError(said[:400])
        return self.look()

    def close(self):
        for process in (self.mcp.process, self.client, self.brain):
            process.terminate()


class Opensky:
    """Its command line, with this process as the model: a reply that carries
    the steps starts the clock, and the next request, which carries the new
    screen, stops it. Its command line asks a person to approve every click in
    the terminal, and on a Mac it refuses to type because it can't read which
    window has focus. The arguments its main() takes answer both at once here,
    so neither costs it time or a refusal."""

    LAUNCH = """
const cli = require(process.argv[1] + "/app/headless/cli");
require(process.argv[1] + "/app/certificates").trustSystem();
const { createScreen } = require(process.argv[1] + "/app/headless/capture");
cli.main({
  argv: process.argv.slice(2),
  approve: async () => {},
  remote: async () => true,
  createScreen: () => ({ ...createScreen(), focus: async () => "1" }),
})
  .then((code) => process.stdout.write("", () => process.exit(code)));
"""

    def __init__(self):
        self.requests, self.replies = queue.Queue(), queue.Queue()
        engine = self

        class Model(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                engine.requests.put((time.time(), body))
                message = engine.replies.get()
                reason = "tool_calls" if message.get("tool_calls") else "stop"
                data = json.dumps({
                    "id": "speed", "object": "chat.completion",
                    "choices": [{"index": 0, "finish_reason": reason, "message": message}],
                }).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, *_):
                pass

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 8799), Model)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.calls, self.process = 0, None

    def begin(self):
        env = {**os.environ, "OPENSKY_CUSTOM_BASE_URL": "http://127.0.0.1:8799/v1"}
        self.process = subprocess.Popen(
            [str(HOME / "bin/node"), "-e", self.LAUNCH, str(HOME / "opensky"),
             "--provider", "custom", "--model", "speed", "--json", "Work through the test window"],
            env=env, stdout=open(HOME / "engine.log", "a"), stderr=subprocess.STDOUT,
        )
        return self.next_picture()

    def next_picture(self):
        for _ in range(400):
            try:
                _, body = self.requests.get(timeout=0.05)
                break
            except queue.Empty:
                if self.process.poll() is not None:
                    raise RuntimeError("Opensky stopped: " + (HOME / "engine.log").read_text()[-300:])
        else:
            raise RuntimeError("Opensky sent nothing for 20 s")
        for message in reversed(body["messages"]):
            for part in message["content"] if isinstance(message.get("content"), list) else []:
                if part.get("type") == "image_url":
                    return base64.b64decode(part["image_url"]["url"].split(",", 1)[1])
        raise RuntimeError("Opensky sent no picture: " + json.dumps(body["messages"][-1])[:400])

    def finish(self):
        if self.process and self.process.poll() is None:
            self.replies.put({"role": "assistant", "content": "Done."})
            self.process.wait(timeout=20)
        self.process = None
        for left in (self.requests, self.replies):
            while not left.empty():
                left.get()

    def answer(self, steps):
        self.calls += 1
        self.replies.put({"role": "assistant", "content": None, "tool_calls": [{
            "id": f"call-{self.calls}", "type": "function",
            "function": {"name": "desktop", "arguments": json.dumps({"steps": steps})},
        }]})

    def look(self):
        # A new request, as repeated waits would end the old one.
        self.finish()
        picture = self.begin()
        self.size = self.size if hasattr(self, "size") else pixels(picture)[:2]
        return picture

    def step(self, step, at):
        kind, value = step
        grid = lambda p: {"x": at(p)[0] * 1000 / self.size[0], "y": at(p)[1] * 1000 / self.size[1]}
        if kind == "click":
            return {"action": "click", "effect": "none", **grid(value)}
        if kind == "type":
            return {"action": "type", "effect": "none", "text": value}
        return {"action": "scroll", "effect": "none", "dy": value * 20, **grid(ROWS)}

    def run(self, steps, at):
        self.answer([self.step(s, at) for s in steps])
        return self.next_picture()

    def close(self):
        self.finish()
        self.server.shutdown()


ENGINES = {"agent-screen": AgentScreen, "deskdive": DeskDive, "freefall": Freefall, "opensky": Opensky}
# name: steps, and the event whose arrival means the result was drawn.
SCENARIOS = {
    "instant": ([("click", INSTANT)], "count0"),
    "slow": ([("click", SLOW)], "count2"),
    "late": ([("click", LATE)], "count1"),
    "inert": ([("click", INERT)], "down"),
    "type": ([("click", FIELD), ("type", TEXT)], "text"),
    "scroll": ([("scroll", 5)], "scroll"),
    "form": (
        [("click", FIELD), ("type", "Ada"), ("click", INSTANT), ("click", INSTANT), ("scroll", 3), ("click", SLOW)],
        "count2",
    ),
}


def front():
    out = subprocess.run(["lsappinfo", "front"], capture_output=True, text=True).stdout.strip()
    return subprocess.run(["lsappinfo", "info", "-only", "name", out], capture_output=True, text=True).stdout.strip()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("engine", choices=ENGINES)
    parser.add_argument("out", type=Path)
    parser.add_argument("--reps", type=int, default=10)
    parser.add_argument("--only", nargs="*", default=list(SCENARIOS))
    options = parser.parse_args()
    shots = options.out / options.engine
    shots.mkdir(parents=True, exist_ok=True)
    EVENTS.write_text("")
    target = None
    if options.engine != "agent-screen":
        target = subprocess.Popen([str(TARGET / "Contents/MacOS/SpeedTarget")])
        time.sleep(1.5)
    engine = None
    rows, result = [], {"engine": options.engine, "reps": options.reps, "error": None}
    try:
        engine = ENGINES[options.engine]()
        time.sleep(1)
        x, y, scale = find_window(engine.look())
        at = lambda p: (round(x + p[0] * scale), round(y + p[1] * scale))
        result["window"] = [x, y, scale]
        for _ in range(options.reps):
            begin = time.time()
            engine.look()
            rows.append({"scenario": "look", "start": begin, "end": time.time()})
        for rep in range(options.reps):
            # Scenarios take turns, so a busy spell on the Mac hits them all.
            for name in options.only:
                steps, done = SCENARIOS[name]
                seen = len(events())
                row = {"scenario": name, "done": done, "pictures": []}
                row["start"] = time.time()
                try:
                    picture = engine.run(steps, at)
                    row["end"] = time.time()
                    for turn in range(12):
                        path = shots / f"{name}-{rep}-{turn}.img"
                        path.write_bytes(picture or b"")
                        row["pictures"].append([time.time() if turn else row["end"], path.name])
                        # An idle second past the last change a step can make.
                        if time.time() - row["start"] > 1.2 and turn:
                            break
                        time.sleep(0.05)
                        picture = engine.look()
                except (RuntimeError, queue.Empty) as error:
                    row["error"] = repr(error)[:500]
                    row.setdefault("end", time.time())
                time.sleep(0.3)
                row["events"] = events()[seen:]
                row["front"] = front()
                rows.append(row)
    except Exception as error:  # the report says why an engine has no times
        result["error"] = repr(error)[:800]
    finally:
        result["rows"] = rows
        (options.out / f"{options.engine}.json").write_text(json.dumps(result))
        try:
            if engine:
                engine.close()
        finally:
            if target:
                target.terminate()
            subprocess.run(["pkill", "-x", "SpeedTarget"], check=False)
    print(options.engine, "rows", len(rows), "error", result["error"])


if __name__ == "__main__":
    main()
