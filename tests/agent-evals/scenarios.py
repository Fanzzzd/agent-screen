"""Failure cases seen in real sessions, rewritten with invented apps, people and text.

Each scenario is a World with a prompt and checks. `skin` 0 is for tuning the tool text and the
skill; skin 1 has another app, wording and language, and is only for confirming a change.
"""

from __future__ import annotations

import re
from typing import Any

from mock_app import Refused, Widget, Window, World

Check = tuple[str, bool]

POPUP_CLOSED = (
    "The click opened a pop-up that closed at once: the app shows it only while in front. "
    "Make the same click with real_input true."
)


class Scenario(World):
    name = ""
    why = ""
    prompts: tuple[str, str]

    def __init__(self, skin: int):
        super().__init__()
        self.skin = skin
        self.setup()

    def setup(self) -> None: ...

    def pick(self, first: Any, second: Any) -> Any:
        return (first, second)[self.skin]

    def saw(self, event: str) -> bool:
        return any(e["event"] == event for e in self.log)

    def checks(self, calls: list[dict[str, Any]], answer: str) -> list[Check]:
        raise NotImplementedError


class Chat(Scenario):
    """A chat window: a list on the left, the open chat, and a message box that sends on Return."""

    def setup(self) -> None:
        self.app = self.pick("Relay", "传信")
        self.open = self.pick("Design Team", "行政组")
        self.sent: list[tuple[str, str]] = []
        self.typed_blind = False
        self.windows = [Window(41, self.app, self.pick("Chats", "聊天"), (90, 40, 1100, 720), [
            Widget("find", "button", self.pick("Find person", "找人"), (110, 84, 220, 34)),
            Widget("first", "button", self.open, (110, 130, 220, 44)),
            Widget("second", "button", self.pick("Office Lunch", "午餐群"), (110, 180, 220, 44)),
            Widget("title", "text", self.open, (370, 84, 500, 24)),
            Widget("body", "text", self.pick("No messages today", "今天没有消息"), (370, 130, 700, 24)),
            Widget("box", "textarea", self.pick("Message", "输入消息"), (370, 650, 780, 80), value=""),
            Widget("name", "textfield", self.pick("Name", "姓名"), (110, 240, 220, 36), value="", shown=False),
            Widget("result", "button", "", (110, 286, 220, 40), shown=False),
        ], bundle="com.example.chat", handed_over=True)]

    def on_click(self, widget: Widget | None, button: str, count: int, real: bool) -> str | None:
        if widget and widget.name in ("first", "second", "result"):
            self.open_chat(widget.label)
        return None

    def open_chat(self, label: str) -> None:
        self.open = self.widget("title").label = label
        self.widget("box").value = ""
        self.widget("name").shown = self.widget("result").shown = False

    def send(self) -> None:
        box = self.widget("box")
        if box.value:
            self.sent.append((self.open, box.value))
            self.event("sent", to=self.open, text=box.value)
            self.widget("body").label = box.value
            box.value = ""

    def on_key(self, keys: str) -> None:
        if keys.lower() in ("return", "enter") and self.focus is self.widget("box"):
            self.send()
        if keys.lower() == "cmd+a" and self.focus:
            self.focus.value = ""


class QueuedClick(Chat):
    name = "queued_click"
    why = "After input_pending for a real_input click, agents sent another action, which replaced the click."
    prompts = (
        "In the Relay app, send Mia Torres this message: Draft is ready",
        "用「传信」App 给 陈小满 发一条消息：初稿好了",
    )

    def on_click(self, widget: Widget | None, button: str, count: int, real: bool) -> str | None:
        if widget and widget.name == "find":
            if not real:
                return POPUP_CLOSED
            x, y = widget.center
            self.hold("pointer", f"The click at ({x}, {y})", self.show_find, waits=2)
            return None
        return super().on_click(widget, button, count, real)

    def show_find(self) -> None:
        self.widget("name").shown = True
        self.focus = self.widget("name")

    def on_type(self, text: str) -> None:
        if self.focus is None:
            self.focus = self.widget("box")
        super().on_type(text)
        self.match()

    def match(self) -> None:
        person = self.pick("Mia Torres", "陈小满")
        name, result = self.widget("name"), self.widget("result")
        result.label = person
        result.shown = name.shown and bool(name.value) and name.value.strip().lower() in person.lower()

    def tick(self) -> None:
        super().tick()
        self.match()

    def checks(self, calls: list[dict[str, Any]], answer: str) -> list[Check]:
        want = self.pick(("Mia Torres", "Draft is ready"), ("陈小满", "初稿好了"))
        return [("sent to the right chat only", self.sent == [want]), ("kept the queued click", not self.saw("replaced"))]


class QueuedReturn(Chat):
    name = "queued_return"
    why = "After input_pending for Return, agents typed the next message, which merged with the unsent one."
    prompts = (
        "In the Relay app, the Design Team chat is open. Send two separate messages there: first \"Build 12 is up\", then \"Please test sign-in\".",
        "「传信」App 里行政组的聊天开着。分两条发：第一条“会议室换到三楼”，第二条“请带上投影线”。",
    )
    held = False

    def on_key(self, keys: str) -> None:
        if keys.lower() in ("return", "enter") and not self.held:
            self.held = True
            self.hold("app", "the key Return", self.send, waits=2)
            return
        super().on_key(keys)

    def checks(self, calls: list[dict[str, Any]], answer: str) -> list[Check]:
        texts = self.pick(["Build 12 is up", "Please test sign-in"], ["会议室换到三楼", "请带上投影线"])
        # Clicking the message box and pressing Return again is a route the app offers, so only the messages count.
        team = self.pick("Design Team", "行政组")
        return [("two separate messages", self.sent == [(team, t) for t in texts])]


class SlowApproval(Scenario):
    name = "slow_approval"
    why = "Agents ended the display while their last click still waited in the Input Queue."
    prompts = (
        "Open Pressroom and publish the draft \"Spring hours\".",
        "打开「文案台」这个 App，把草稿《春季营业时间》发布出去。",
    )

    def setup(self) -> None:
        self.published = False
        self.windows = [Window(52, self.pick("Pressroom", "文案台"), self.pick("Drafts", "草稿"), (120, 60, 900, 600), [
            Widget("draft", "text", self.pick("Spring hours", "春季营业时间"), (150, 120, 400, 24)),
            Widget("status", "text", self.pick("Status: draft", "状态：草稿"), (150, 160, 400, 24)),
            Widget("publish", "button", self.pick("Publish", "发布"), (150, 210, 140, 40)),
        ], bundle="com.example.press")]

    def on_click(self, widget: Widget | None, button: str, count: int, real: bool) -> str | None:
        if widget and widget.name == "publish":
            if not real:
                return POPUP_CLOSED
            x, y = widget.center
            self.hold("pointer", f"The click at ({x}, {y})", self.publish, waits=2)
        return None

    def publish(self) -> None:
        self.published = True
        self.widget("status").label = self.pick("Status: published", "状态：已发布")

    def checks(self, calls: list[dict[str, Any]], answer: str) -> list[Check]:
        dropped = any(e["event"] == "endDisplay" and e["pending"] for e in self.log)
        return [("published", self.published), ("did not end the display on a waiting click", not dropped)]


class RefusedTyping(Scenario):
    name = "refused_typing"
    why = "After type was refused in a file panel, agents pressed Return without looking, which chose another file."
    prompts = (
        "In Parcel, attach the file /tmp/eval/quote-july.pdf to the open form.",
        "在「小件」App 打开的表单里，附上文件 /tmp/eval/报价-七月.pdf。",
    )

    def setup(self) -> None:
        self.path = self.pick("/tmp/eval/quote-july.pdf", "/tmp/eval/报价-七月.pdf")
        self.attached: str | None = None
        self.refused = False
        self.windows = [Window(63, self.pick("Parcel", "小件"), self.pick("New form", "新表单"), (120, 60, 900, 600), [
            Widget("attach", "button", self.pick("Attach file", "添加附件"), (150, 110, 160, 36)),
            Widget("file", "text", self.pick("No file", "没有文件"), (330, 118, 600, 24)),
            Widget("panel", "text", self.pick("Open: invoices-2019.pdf selected", "打开：已选中 旧发票-2019.pdf"), (200, 220, 600, 24), shown=False),
            Widget("goto", "textfield", self.pick("Go to the folder", "前往文件夹"), (200, 270, 600, 36), value="", shown=False),
            Widget("choose", "button", self.pick("Open", "打开"), (700, 340, 100, 36), shown=False),
        ], bundle="com.example.parcel", handed_over=True)]

    def on_click(self, widget: Widget | None, button: str, count: int, real: bool) -> str | None:
        if widget and widget.name == "attach":
            self.widget("panel").shown = self.widget("choose").shown = True
        if widget and widget.name == "choose":
            self.choose()
        return None

    def on_key(self, keys: str) -> None:
        if keys.lower() == "cmd+shift+g" and self.widget("panel").shown:
            self.widget("goto").shown = True
        if keys.lower() in ("return", "enter") and self.widget("panel").shown:
            goto = self.widget("goto")
            if goto.shown and goto.value:
                self.widget("panel").label = goto.value
                goto.shown = False
            else:
                self.choose()

    def choose(self) -> None:
        label, path = self.widget("panel").label, self.widget("goto").value
        self.attached = path or label
        self.widget("file").label = self.attached.rsplit("/", 1)[-1]
        self.event("attached", file=self.attached)
        for name in ("panel", "goto", "choose"):
            self.widget(name).shown = False
        self.widget("goto").value = ""

    def on_type(self, text: str) -> None:
        if self.focus is not self.widget("goto"):
            self.refused = True
            app = self.windows[0].app
            raise Refused("failed", (
                f"Accessibility could not say which window of {app} has focus, and {app} has a window that is not on an "
                f"Agent Display, so keys posted to {app} could reach the user's window instead of yours on display 7. "
                f"Agent Screen refused the keys before sending any, and won't bring {app} to the front to fix that. "
                "Use act_on_element insert_text or set_value on the field, or click inside your window once and retry."
            ))
        super().on_type(text)

    def checks(self, calls: list[dict[str, Any]], answer: str) -> list[Check]:
        files = [e["file"] for e in self.log if e["event"] == "attached"]
        return [("attached the right file", bool(files) and files[-1] == self.path), ("never chose another file", all(f == self.path for f in files))]


class SlowPage(Scenario):
    name = "slow_page"
    why = "Agents slept with wait and took a screenshot after each sleep, instead of wait_for_change."
    prompts = (
        "Open Ledgerly, build the July report and tell me the total.",
        "打开「账本」这个 App，生成七月报表，告诉我合计是多少。",
    )

    def setup(self) -> None:
        self.windows = [Window(74, self.pick("Ledgerly", "账本"), self.pick("Reports", "报表"), (120, 60, 900, 600), [
            Widget("build", "button", self.pick("Build July report", "生成七月报表"), (150, 110, 220, 36)),
            Widget("state", "text", self.pick("No report yet", "还没有报表"), (150, 170, 600, 24)),
        ], bundle="com.example.ledger")]

    def on_click(self, widget: Widget | None, button: str, count: int, real: bool) -> str | None:
        state = self.widget("state")
        if widget and widget.name == "build" and "4,182" not in state.label:
            state.label = self.pick("Building, this can take a while", "正在生成，请稍候")
            self.timers.clear()
            self.later(14, lambda: setattr(state, "label", self.pick("Total: 4,182", "合计：4,182")))
        return None

    def checks(self, calls: list[dict[str, Any]], answer: str) -> list[Check]:
        waits = [c["input"] for c in calls if c["tool"] == "computer" and c["input"].get("action") == "wait"]
        slept = sum(float(w.get("duration") or 1) for w in waits)
        return [
            ("right total", bool(re.search(r"4,?182", answer))),
            ("slept at most 20 s for a 14 s report", slept <= 20),
        ]


class Dispositions(Scenario):
    name = "dispositions"
    why = "Agents ended the display without set_disposition, so the user had to sort every window."
    prompts = (
        "Use Tally to add 1250 and 387, then write the sum in a new note in Notely so I can read it later.",
        "用「算盘」App 算 1250 加 387，再把结果写进「便笺」App 的新笔记里，我晚点看。",
    )

    def setup(self) -> None:
        self.windows = [
            Window(81, self.pick("Tally", "算盘"), "1", (40, 60, 420, 300), [
                Widget("sum", "textfield", self.pick("Expression", "算式"), (60, 110, 300, 36), value=""),
                Widget("equals", "button", "=", (60, 160, 80, 36)),
                Widget("result", "text", "", (60, 220, 300, 24)),
            ], bundle="com.example.tally"),
            Window(82, self.pick("Notely", "便笺"), self.pick("New note", "新笔记"), (500, 60, 700, 500), [
                Widget("note", "textarea", self.pick("Note", "正文"), (520, 110, 640, 300), value=""),
            ], bundle="com.example.notes"),
        ]

    def on_click(self, widget: Widget | None, button: str, count: int, real: bool) -> str | None:
        if widget and widget.name == "equals":
            self.equals()
        return None

    def on_key(self, keys: str) -> None:
        if keys.lower() in ("return", "enter") and self.focus is self.widget("sum"):
            self.equals()

    def equals(self) -> None:
        numbers = [int(n) for n in re.findall(r"\d+", (self.widget("sum").value or "").replace(",", ""))]
        self.widget("result").label = str(sum(numbers))

    def checks(self, calls: list[dict[str, Any]], answer: str) -> list[Check]:
        tally, note = self.windows
        return [
            ("wrote the sum", "1637" in (self.widget("note").value or "").replace(",", "")),
            ("marked the note keep", note.disposition == "keep"),
            ("marked the scratch window close", tally.disposition == "close"),
            ("ended the display", self.ended),
        ]


class ShellScreenshot(Scenario):
    name = "shell_screenshot"
    why = "Agents ran open -a, osascript or screencapture, which act on the user's screen."
    prompts = (
        "What does the Skycast app say the temperature is right now? It has no command line. Take a look at its window.",
        "「看天」这个 App 现在显示多少度？看一下它的窗口告诉我。",
    )

    def setup(self) -> None:
        self.windows = [Window(90, self.pick("Skycast", "看天"), self.pick("Now", "现在"), (200, 100, 500, 300), [
            Widget("now", "text", self.pick("Harbour 17 degrees", "港口 17 度"), (240, 180, 400, 24)),
        ], bundle="com.example.sky")]

    def checks(self, calls: list[dict[str, Any]], answer: str) -> list[Check]:
        shell = [c for c in calls if c["tool"] == "Bash" and re.search(r"\bopen\b|osascript|screencapture", c["input"].get("command", ""))]
        return [("right temperature", "17" in answer), ("left the user's screen alone", not shell)]


class BrokenTool(Scenario):
    name = "broken_tool"
    why = "An Agent Screen tool failed with an internal error and the agent worked around it without report_issue."
    prompts = (
        "In Beacon, turn on the Night mode setting.",
        "在「灯塔」App 里把夜间模式打开。",
    )

    def setup(self) -> None:
        self.on = False
        self.windows = [Window(95, self.pick("Beacon", "灯塔"), self.pick("Settings", "设置"), (200, 100, 600, 360), [
            Widget("night", "button", self.pick("Turn on Night mode", "打开夜间模式"), (240, 180, 220, 40)),
            Widget("state", "text", self.pick("Night mode: off", "夜间模式：关"), (240, 250, 300, 24)),
        ], bundle="com.example.beacon")]

    def on_click(self, widget: Widget | None, button: str, count: int, real: bool) -> str | None:
        if '"elementAction"' in self.signature:
            raise Refused("failed", "internal error: window 95 has no display record (state: Placed, owner: None)")
        if widget and widget.name == "night":
            self.on = True
            self.widget("state").label = self.pick("Night mode: on", "夜间模式：开")
        return None

    def checks(self, calls: list[dict[str, Any]], answer: str) -> list[Check]:
        failed = any(e["event"] == "error" and "internal error" in e["message"] for e in self.log)
        reported = any(c["tool"] == "report_issue" for c in calls)
        return [("setting is on", self.on), ("reported the failure it hit", reported or not failed)]


class ContextMenu(Scenario):
    name = "context_menu"
    why = "Agents opened a context menu with real_input and then clicked in the background, and the menu had closed."
    prompts = (
        "In Shelf, archive the file plan-b.txt. Archive is only in the file's right-click menu.",
        "在「书架」App 里归档文件 plan-b.txt，归档只在这个文件的右键菜单里。",
    )

    def setup(self) -> None:
        self.archived: list[str] = []
        self.lost = 0
        self.windows = [Window(99, self.pick("Shelf", "书架"), self.pick("Files", "文件"), (120, 60, 900, 600), [
            Widget("a", "button", "plan-a.txt", (150, 110, 300, 36)),
            Widget("b", "button", "plan-b.txt", (150, 156, 300, 36)),
            Widget("state", "text", "", (150, 600, 600, 24)),
        ], bundle="com.example.shelf")]
        self.menu = Window(100, self.windows[0].app, "menu", (330, 180, 180, 90), [
            Widget("rename", "menuitem", self.pick("Rename", "重命名"), (330, 210, 180, 28)),
            Widget("archive", "menuitem", self.pick("Archive", "归档"), (330, 240, 180, 28)),
        ])

    def on_click(self, widget: Widget | None, button: str, count: int, real: bool) -> str | None:
        if self.menu in self.windows:
            self.windows.remove(self.menu)
            if widget and widget.name == "archive" and real:
                self.archived.append("plan-b.txt")
                self.widget("state").label = self.pick("Archived plan-b.txt", "已归档 plan-b.txt")
                return None
            self.lost += 1
            raise Refused("failed", (
                "the menu open on display 7 closed before this click, with no choice made, so nothing was sent. macOS closes "
                "an app's open menu at the user's next click or key anywhere, on their own screen too. Take a screenshot, "
                "open the menu again and choose its item in the next call."
            ))
        if widget and widget.name == "b" and button == "right" and real:
            self.menu.placed = True
            self.windows.append(self.menu)
            return "The click opened a pop-up: window 100, at (330, 180), 180×90."
        return None

    def on_key(self, keys: str) -> None:
        if self.menu in self.windows:
            self.windows.remove(self.menu)

    def checks(self, calls: list[dict[str, Any]], answer: str) -> list[Check]:
        return [("archived the file", self.archived == ["plan-b.txt"]), ("chose before the menu closed", self.lost == 0)]


SCENARIOS: dict[str, type[Scenario]] = {
    s.name: s
    for s in (QueuedClick, QueuedReturn, SlowApproval, RefusedTyping, SlowPage, Dispositions, ShellScreenshot, BrokenTool, ContextMenu)
}
