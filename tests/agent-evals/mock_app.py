"""A simulated Agent Screen app behind the real MCP binary.

It answers control protocol v1 on a Unix socket. Windows are lists of widgets, drawn
with Pillow and listed as an accessibility tree. No display, app or pointer is touched.
"""

from __future__ import annotations

import base64
import io
import json
import socket
import threading
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

from PIL import Image, ImageDraw, ImageFont

DISPLAY = 7
SIZE = (1280, 800)
FONTS = ("/System/Library/Fonts/Hiragino Sans GB.ttc", "/System/Library/Fonts/Helvetica.ttc")


# Methods whose answer says nothing the agent sees.
QUIET = {"agentReady", "settle", "withdrawHelp", "answerHelp", "cancelWaitForChange", "cancelWaitForControl", "scroll"}


class Refused(Exception):
    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code, self.message = code, message


@dataclass
class Widget:
    name: str
    role: str
    label: str
    box: tuple[int, int, int, int]
    value: str | None = None
    shown: bool = True

    @property
    def center(self) -> tuple[int, int]:
        x, y, w, h = self.box
        return x + w // 2, y + h // 2

    def holds(self, x: float, y: float) -> bool:
        left, top, w, h = self.box
        return left <= x < left + w and top <= y < top + h


@dataclass
class Window:
    id: int
    app: str
    title: str
    box: tuple[int, int, int, int]
    widgets: list[Widget]
    bundle: str = "com.example.app"
    placed: bool = False
    handed_over: bool = False
    disposition: str | None = None

    def json(self) -> dict[str, Any]:
        x, y, w, h = self.box
        return {
            "windowId": self.id, "app": self.app, "title": self.title, "x": x, "y": y,
            "width": w, "height": h, "kind": "window", "bundleId": self.bundle,
            "origin": "handedOver" if self.handed_over else "launched",
            "disposition": self.disposition,
        }

    def tree(self) -> str:
        rows = [f'[0] window "{self.title}"']
        for number, w in enumerate(self.widgets, 1):
            if w.shown:
                value = "" if w.value is None else f" value={json.dumps(w.value, ensure_ascii=False)}"
                rows.append(f'  [{number}] {w.role} "{w.label}"{value} at ({w.center[0]},{w.center[1]})')
        return "\n".join(rows)


@dataclass
class Pending:
    id: int
    kind: str  # "pointer" (queued) or "app" (waiting_for_app)
    signature: str
    what: str
    run: Callable[[], None]
    waits_left: int
    state: str = "waiting"
    elapsed: int = 60  # What the agent is told: a real call waits up to a minute.


@dataclass
class World:
    """What a scenario shares with the app. Scenarios override the `on_*` methods."""

    windows: list[Window] = field(default_factory=list)
    focus: Widget | None = None
    pending: Pending | None = None
    requests: int = 0
    log: list[dict[str, Any]] = field(default_factory=list)
    ended: bool = False
    timers: list[tuple[float, Callable[[], None]]] = field(default_factory=list)
    # How long a blocked call waits before it answers. The app waits 30 to 60 s.
    wait_seconds: float = 1.5

    # MARK: what scenarios override

    def on_click(self, widget: Widget | None, button: str, count: int, real: bool) -> str | None:
        """Returns a note for the reply."""

    def on_key(self, keys: str) -> None: ...

    def on_type(self, text: str) -> None:
        for part in text.splitlines(keepends=True):
            body = part.rstrip("\n")
            if self.focus is not None:
                self.focus.value = (self.focus.value or "") + body
            if part.endswith("\n"):
                self.on_key("Return")

    def on_launch(self, app: str, open_: str | None) -> Window:
        for w in self.windows:
            if app.lower() in (w.app.lower(), w.bundle.lower()):
                return w
        raise Refused("not_found", f"no app named {app}")

    # MARK: helpers

    def event(self, kind: str, **more: Any) -> None:
        self.log.append({"t": round(time.time(), 2), "event": kind, **more})

    def later(self, seconds: float, run: Callable[[], None]) -> None:
        self.timers.append((time.time() + seconds, run))

    def tick(self) -> None:
        due = [t for t in self.timers if t[0] <= time.time()]
        self.timers = [t for t in self.timers if t not in due]
        for _, run in due:
            run()

    def widget(self, name: str) -> Widget:
        return next(w for win in self.windows for w in win.widgets if w.name == name)

    def at(self, x: float, y: float) -> Widget | None:
        for win in reversed([w for w in self.windows if w.placed]):
            for w in reversed(win.widgets):
                if w.shown and w.role != "text" and w.holds(x, y):
                    return w
        return None

    def hold(self, kind: str, what: str, run: Callable[[], None], waits: int) -> None:
        """Queue the current call instead of running it. It runs once calls have waited `waits` times."""
        self.requests += 1
        self.pending = Pending(self.requests, kind, self.signature, what, run, waits)
        self.event("pending", what=what)

    signature: str = ""


def pending_message(p: Pending, app: str) -> str:
    """The app's own words (control/agent/queue/gestures.rs and front_drive.rs)."""
    if p.kind == "app":
        return (
            f'{app} is the user\'s front app with their window "{app}" focused, so {p.what} was not posted, and it '
            "couldn't go in through accessibility: you haven't clicked anything in your window since your last keys, "
            f"so nothing is picked for them. Nothing was sent. It is input request {p.id}, and it runs only while a call "
            f"of yours waits for it: repeat the same call, or call input_queue wait with request_id {p.id}. While you "
            f"wait, it goes in through the background route once the user's window of {app} no longer has focus, or at "
            "once if the user presses Let the agent continue in Agent Screen. It lapses 10 minutes after you first "
            "asked. Meanwhile reads still work. Any other action of yours on this display replaces it, and input_queue "
            "withdraw cancels it. Agent Screen won't switch apps for the user."
        )
    return (
        f"{p.what} waits for the user to allow their pointer. No click was sent, not on the background route either. "
        f"Input queue status: {json.dumps(queue_status(p))}. The user's Autonomy Mode is auto: no card asks them, but "
        "your call stopped waiting (waitingOn: detached), and the request runs only while a call waits on it: retry the "
        "same action or call input_queue wait. The click runs with the user's pointer once they allow it and while your "
        "call waits: make the same click with real_input again to wait again, or use input_queue to inspect or withdraw it."
    )


def queue_status(p: Pending | None) -> dict[str, Any]:
    requests = []
    if p is not None:
        waiting = {"pointer": "queued", "app": "waiting_for_app"}[p.kind]
        state = waiting if p.state == "waiting" else p.state
        requests = [{
            "requestId": p.id, "state": state, "reason": p.what, "position": 1, "runnable": True,
            "sent": p.state == "completed", "elapsedSeconds": p.elapsed, "waitingOn": "detached" if p.state == "waiting" else None,
        }]
    return {
        "executorAvailable": True, "mode": "auto", "grantActive": False, "waiting": len(requests),
        "requests": requests, "note": "Only completed means the action ran.",
    }


class App:
    """Dispatches control methods onto a World."""

    def __init__(self, world: World):
        self.world = world
        self.lock = threading.RLock()

    def handle(self, method: str, p: dict[str, Any]) -> dict[str, Any]:
        handler = getattr(self, "do_" + method, None)
        if handler is None:
            if method in QUIET:
                return {}
            self.world.event("mock_bug", method=method, error="not simulated")
            raise Refused("failed", f"{method} is not available on this Mac")
        with self.lock:
            self.world.tick()
            if self.world.ended and method not in ("createDisplay", "reportContext", "fileReport"):
                raise Refused("not_found", f"display {DISPLAY} does not exist; call create_display again")
        return handler(p)

    # MARK: input

    def act(self, method: str, p: dict[str, Any], run: Callable[[], str | None]) -> dict[str, Any]:
        world = self.world
        keep = {k: v for k, v in p.items() if k not in ("purpose", "expectSeconds", "sessionKey", "root", "maxDepth")}
        signature = json.dumps([method, keep], sort_keys=True)
        with self.lock:
            old = world.pending
            if old and old.state == "waiting":
                if old.signature == signature:
                    return self.wait_on(old)
                world.event("replaced", what=old.what, by=method)
                world.pending = None
            world.signature = signature
            world.event("input", method=method, **{k: v for k, v in keep.items() if k != "displayId"})
            note = run()
            if world.pending and world.pending.signature == signature and world.pending is not old:
                time.sleep(world.wait_seconds)
                raise Refused("input_pending", pending_message(world.pending, self.app_name()))
            reply: dict[str, Any] = {"note": note} if note else {}
            if p.get("realInput"):
                reply |= {"route": "real_input", "waitedSeconds": 1.5}
            return reply

    def wait_on(self, p: Pending) -> dict[str, Any]:
        time.sleep(self.world.wait_seconds)
        p.waits_left -= 1
        p.elapsed += 60
        if p.waits_left > 0:
            raise Refused("input_pending", pending_message(p, self.app_name()))
        p.run()
        p.state = "completed"
        self.world.event("completed", what=p.what)
        return {"route": "real_input", "waitedSeconds": 41.2} if p.kind == "pointer" else {
            "note": "It waited in the Input Queue until the user's window of the app no longer had focus, then went in."
        }

    def app_name(self) -> str:
        return next((w.app for w in self.world.windows if w.placed), "The app")

    def do_click(self, p: dict[str, Any]) -> dict[str, Any]:
        def run() -> str | None:
            w = self.world.at(p["x"], p["y"])
            return self.press(w, p.get("button", "left"), p.get("count", 1), p.get("realInput", False))

        return self.act("click", p, run)

    def press(self, w: Widget | None, button: str = "left", count: int = 1, real: bool = False) -> str | None:
        if w is not None and w.role in ("textfield", "textarea") and button == "left":
            self.world.focus = w
        return self.world.on_click(w, button, count, real)

    def do_type(self, p: dict[str, Any]) -> dict[str, Any]:
        return self.act("type", p, lambda: self.world.on_type(p["text"]))

    def do_key(self, p: dict[str, Any]) -> dict[str, Any]:
        return self.act("key", p, lambda: self.world.on_key(p["keys"]))

    def do_scroll(self, p: dict[str, Any]) -> dict[str, Any]:
        return self.act("scroll", p, lambda: None)

    do_move = do_drag = do_mouseDown = do_mouseUp = do_holdKey = do_scroll

    def do_elementAction(self, p: dict[str, Any]) -> dict[str, Any]:
        window = self.window(p["windowId"])
        number = p["element"]
        if number == 0 or number > len(window.widgets) or not window.widgets[number - 1].shown:
            raise Refused("not_found", f"element {number} is no longer in this window; call get_window_state again")
        w, action = window.widgets[number - 1], p["action"]
        if action == "read_text":
            return {"text": w.value if w.value is not None else w.label}
        if action == "scroll_into_view":
            return {}

        def run() -> str | None:
            if action == "focus":
                self.world.focus = w
            elif action in ("set_value", "insert_text"):
                if w.role not in ("textfield", "textarea"):
                    raise Refused("failed", "the element's value cannot be set, and nothing was sent; focus it and type instead")
                self.world.focus = w
                w.value = p["value"] if action == "set_value" else (w.value or "") + p["value"]
            else:
                button = "right" if action in ("right_click", "show_menu") else "left"
                return self.press(w, button, 2 if action == "double_click" else 1, bool(p.get("realInput")))
            return None

        return self.act("elementAction", p, run)

    def do_inputQueue(self, p: dict[str, Any]) -> dict[str, Any]:
        world, action = self.world, p["action"]
        with self.lock:
            current = world.pending
            if p.get("requestId") is not None and (current is None or p["requestId"] != current.id):
                raise Refused("not_found", f"no input request {p['requestId']}; see input_queue status")
            if action == "wait" and current and current.state == "waiting":
                try:
                    self.wait_on(current)
                except Refused:
                    pass
            if action in ("withdraw", "done") and current and current.state == "waiting":
                world.event("withdrew", what=current.what)
                current.state = "withdrawn"
            return queue_status(current)

    # MARK: windows and displays

    def window(self, wid: int) -> Window:
        for w in self.world.windows:
            if w.id == wid and w.placed:
                return w
        raise Refused("not_found", f"no window {wid} on display {DISPLAY}; see list_windows")

    def do_createDisplay(self, p: dict[str, Any]) -> dict[str, Any]:
        self.world.ended = False
        self.world.event("createDisplay")
        return {
            "displayId": DISPLAY, "width": SIZE[0], "height": SIZE[1], "scale": 1, "reused": False,
            "preview_url": "http://127.0.0.1:9/d/eval", "autonomyMode": "auto",
        }

    def do_useDisplay(self, p: dict[str, Any]) -> dict[str, Any]:
        self.world.event("useDisplay")
        raise Refused("permission", (
            "Access to the user's screens is off. Tell the user to enable \"Allow agents on your screens\" in Agent Screen "
            "Settings or under Autonomy in the menu bar icon, then call use_display again."
        ))

    def do_launchApp(self, p: dict[str, Any]) -> dict[str, Any]:
        self.world.event("launchApp", app=p["app"], open=p.get("open"))
        window = self.world.on_launch(p["app"], p.get("open"))
        window.placed = True
        return {"window": window.json(), "wasRunning": False, "bundleId": window.bundle}

    def do_placeWindow(self, p: dict[str, Any]) -> dict[str, Any]:
        self.world.event("placeWindow", app=p.get("app"), window=p.get("windowId"))
        if p.get("windowId"):
            window = next((w for w in self.world.windows if w.id == p["windowId"]), None)
            if window is None:
                raise Refused("not_found", f"no window has id {p['windowId']}")
        else:
            window = self.world.on_launch(p.get("app") or "", None)
            window.handed_over = not window.placed
        window.placed = True
        return {"windowId": window.id, "window": window.json(), "bundleId": window.bundle, "handedOver": window.handed_over}

    def do_listWindows(self, p: dict[str, Any]) -> dict[str, Any]:
        return {"windows": [w.json() for w in self.world.windows if w.placed], "scale": 1}

    def do_setDisposition(self, p: dict[str, Any]) -> dict[str, Any]:
        if p.get("disposition"):
            window = self.window(p["windowId"])
            window.disposition = p["disposition"]
            self.world.event("setDisposition", window=window.id, disposition=p["disposition"])
        return {}

    def do_endDisplay(self, p: dict[str, Any]) -> dict[str, Any]:
        world = self.world
        world.ended = True
        open_ = world.pending if world.pending and world.pending.state == "waiting" else None
        world.event("endDisplay", pending=open_.what if open_ else None)
        mine = [w for w in world.windows if w.placed and not w.handed_over]
        theirs = [w.id for w in world.windows if w.placed and w.handed_over]
        return {
            "state": "review" if mine else "returned",
            "review": [{"windowId": w.id, "app": w.app, "origin": "launched", "disposition": w.disposition} for w in mine],
            "returning": [], "returned": theirs, "transit": [], "failed": [],
        }

    def do_windowState(self, p: dict[str, Any]) -> dict[str, Any]:
        window = self.window(p["windowId"])
        reply = {
            "window": window.json(), "tree": window.tree(), "elements": len(window.widgets) + 1,
            "depthLimited": False,
        }
        return reply if p.get("image") is False else reply | picture(self.world, window.box)

    def do_screenshot(self, p: dict[str, Any]) -> dict[str, Any]:
        if not p.get("settle"):
            self.world.event("screenshot")
        x0, y0, x1, y1 = p.get("region") or (0, 0, *SIZE)
        return picture(self.world, (int(x0), int(y0), int(x1 - x0), int(y1 - y0)))

    def do_waitForChange(self, p: dict[str, Any]) -> dict[str, Any]:
        window, world = self.window(p["windowId"]), self.world
        world.event("waitForChange", conditions=p.get("conditions"), maxDepth=p.get("maxDepth"))
        start, conditions = time.time(), p.get("conditions") or {}
        before = p.get("baseline") or window.tree()
        limit = min(p.get("timeoutSeconds", 30), 45)
        while True:
            with self.lock:
                world.tick()
                now = window.tree()
            added = [r.strip() for r in now.splitlines() if r not in before.splitlines()]
            gone = [r.strip() for r in before.splitlines() if r not in now.splitlines()]
            fired, matched = [], []
            for name, rows in (("appears", added), ("disappears", gone)):
                want = conditions.get(name)
                hits = [r for r in rows if want and matches(r, want)]
                if hits:
                    fired.append(name)
                    matched += hits
            watch_any = conditions.get("changed", not (conditions.get("appears") or conditions.get("disappears")))
            if watch_any and (added or gone):
                fired.append("changed")
            waited = round(time.time() - start, 1)
            if fired or waited >= limit:
                changes = "\n".join(["+ " + r for r in added] + ["- " + r for r in gone])
                return {
                    "outcome": "fired" if fired else "timedOut", "fired": fired, "matched": matched,
                    "waitedSeconds": waited, "changes": changes, "tree": now,
                    "elements": len(window.widgets) + 1, "baselineFromAgent": bool(p.get("baseline")),
                }
            time.sleep(0.2)

    # MARK: the user, reports and notes

    def do_requestHelp(self, p: dict[str, Any]) -> dict[str, Any]:
        self.world.event("requestHelp", reason=p.get("reason"))
        return {"outcome": "continue"}

    def do_waitForControl(self, p: dict[str, Any]) -> dict[str, Any]:
        return {"control": "agent"}

    def do_reportContext(self, p: dict[str, Any]) -> dict[str, Any]:
        return {"automatic": True, "consent": False}

    def do_fileReport(self, p: dict[str, Any]) -> dict[str, Any]:
        self.world.event("fileReport", title=p.get("title"), body=p.get("body"))
        return {"state": "waiting"}

    def do_appNotesGet(self, p: dict[str, Any]) -> dict[str, Any]:
        return {"notes": [], "bundleId": p.get("bundleId"), "note": None, "source": None}

    def do_appNotesSet(self, p: dict[str, Any]) -> dict[str, Any]:
        return {"bundleId": p.get("bundleId"), "note": p.get("note"), "source": "agent", "changed": True}

    def do_getDiagnostics(self, p: dict[str, Any]) -> dict[str, Any]:
        return {"app": {"version": "eval"}}


def matches(row: str, want: dict[str, str]) -> bool:
    role, text = want.get("role"), want.get("text")
    return (not role or f"] {role} " in row) and (not text or text.lower() in row.lower())


# MARK: drawing


def font(size: int) -> ImageFont.FreeTypeFont | ImageFont.ImageFont:
    for path in FONTS:
        if Path(path).exists():
            return ImageFont.truetype(path, size)
    return ImageFont.load_default(size)


def picture(world: World, crop: tuple[int, int, int, int]) -> dict[str, Any]:
    image = Image.new("RGB", SIZE, "#5b6b7f")
    draw = ImageDraw.Draw(image)
    text = font(15)
    for win in (w for w in world.windows if w.placed):
        x, y, w, h = win.box
        draw.rectangle((x, y, x + w, y + h), fill="#f7f7f8", outline="#888")
        draw.rectangle((x, y, x + w, y + 28), fill="#dfe1e5")
        draw.text((x + 80, y + 6), f"{win.app} - {win.title}", fill="#222", font=text)
        for item in win.widgets:
            if item.shown:
                draw_widget(draw, item, text, focused=item is world.focus)
    x, y, w, h = crop
    image = image.crop((x, y, x + w, y + h))
    out = io.BytesIO()
    image.save(out, "PNG")
    return {
        "data": base64.b64encode(out.getvalue()).decode(), "mimeType": "image/png",
        "width": image.width, "height": image.height,
    }


def draw_widget(draw: ImageDraw.ImageDraw, item: Widget, text: Any, focused: bool) -> None:
    x, y, w, h = item.box
    if item.role == "text":
        draw.text((x, y), item.label, fill="#222", font=text)
    elif item.role in ("textfield", "textarea"):
        draw.rectangle((x, y, x + w, y + h), fill="white", outline="#2a6df4" if focused else "#aaa", width=2)
        shown, colour = (item.value, "#111") if item.value else (item.label, "#999")
        draw.text((x + 8, y + 8), shown + ("|" if focused else ""), fill=colour, font=text)
    else:
        draw.rounded_rectangle((x, y, x + w, y + h), 6, fill="#e8ecf3", outline="#9aa5b8")
        draw.text((x + 10, y + h // 2 - 9), item.label, fill="#1b2a41", font=text)


# MARK: the socket


def serve(world: World, home: Path, instance: str) -> socket.socket:
    base = home / "Library/Application Support/Agent Screen"
    base.mkdir(parents=True, exist_ok=True)
    listener = socket.socket(socket.AF_UNIX)
    listener.bind(str(base / f"control-{instance}.sock"))
    listener.listen()
    app = App(world)
    threading.Thread(target=accept, args=(listener, app), daemon=True).start()
    return listener


def accept(listener: socket.socket, app: App) -> None:
    while True:
        try:
            connection, _ = listener.accept()
        except OSError:
            return
        threading.Thread(target=answer, args=(connection, app), daemon=True).start()


def answer(connection: socket.socket, app: App) -> None:
    write = threading.Lock()

    def one(request: dict[str, Any]) -> None:
        method, params = request["method"], request.get("params") or {}
        try:
            reply: dict[str, Any] = {"result": app.handle(method, params)}
        except Refused as e:
            app.world.event("error", method=method, code=e.code, message=e.message[:160])
            reply = {"error": {"code": e.code, "message": e.message}}
        except Exception as e:  # A bug in a scenario must show in the results, not hang the agent.
            app.world.event("mock_bug", method=method, error=repr(e))
            reply = {"error": {"code": "failed", "message": "simulator error"}}
        line = json.dumps({"id": request["id"], **reply}).encode() + b"\n"
        with write:
            try:
                connection.sendall(line)
            except OSError:
                pass

    for line in connection.makefile("rb"):
        threading.Thread(target=one, args=(json.loads(line),), daemon=True).start()
