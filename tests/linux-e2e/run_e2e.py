#!/usr/bin/env python3
"""Automated Linux Beta end-to-end verification suite.

Tiers:
- `--tier ci`: Runs headless Sway + MCP + GTK4 + AT-SPI2 + Takeover + double-SIGKILL
  recovery + zero-interference checks (suitable for Ubuntu 24.04/26.04 GitHub Actions).
- `--tier full`: Runs everything in `--tier ci`, plus optional multi-toolkit desktop apps
  (Qt6 `kwrite`, Electron `code`, Gecko `firefox`) and the live GPUI `lavapipe` UI smoke.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.parse import urlparse

from harness import (
    McpClient,
    UserDesktopSim,
    control_rpc,
    extract_image,
    extract_text,
    fail,
    http_req,
    log,
    mcp_list_windows,
    pid_alive,
    png_dimensions,
    resolve_binary,
    wait_for_socket,
)
from run_ui_smoke import run_ui_smoke

INSTANCE = "linux-e2e"


def verify_takeover_and_concurrency(sock_path: Path) -> None:
    """Verify concurrent createDisplay serialization, Takeover precedence, and mid-flight cancel."""
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        f1 = pool.submit(
            control_rpc,
            sock_path,
            "createDisplay",
            {"sessionKey": "concurrent-sess", "client": "e2e", "title": "Race", "new": False},
        )
        f2 = pool.submit(
            control_rpc,
            sock_path,
            "createDisplay",
            {"sessionKey": "concurrent-sess", "client": "e2e", "title": "Race", "new": False},
        )
        r1, r2 = f1.result(), f2.result()
    if "error" in r1 or "error" in r2:
        fail(f"concurrent createDisplay failed: r1={r1} r2={r2}")
    cid1 = int(r1["result"]["displayId"])
    cid2 = int(r2["result"]["displayId"])
    if cid1 != cid2 or not (r1["result"]["reused"] ^ r2["result"]["reused"]):
        fail(f"concurrent createDisplay(new=false) created duplicate displays: r1={r1} r2={r2}")

    control_rpc(
        sock_path,
        "requestHelp",
        {"displayId": cid1, "sessionKey": "concurrent-sess", "reason": "mixed rc test"},
    )
    mixed_rc = control_rpc(
        sock_path,
        "requestControl",
        {
            "displayId": cid1,
            "sessionKey": "concurrent-sess",
            "userInstruction": "go ahead",
            "control": "agent",
            "resume": "user_done",
            "signalId": 1,
        },
    )
    if "error" not in mixed_rc or "done signal" not in json.dumps(mixed_rc).lower():
        fail(f"expected mixed requestControl to fail with Done Signal error, got: {mixed_rc}")
    still_takeover = control_rpc(
        sock_path,
        "click",
        {"displayId": cid1, "sessionKey": "concurrent-sess", "x": 10, "y": 10},
    )
    if "error" not in still_takeover or "takeover" not in json.dumps(still_takeover).lower():
        fail(f"expected rejected requestControl to preserve Takeover, got: {still_takeover}")

    control_rpc(
        sock_path,
        "requestControl",
        {
            "displayId": cid1,
            "sessionKey": "concurrent-sess",
            "userInstruction": "let me take over",
            "control": "user",
        },
    )
    control_rpc(
        sock_path, "withdrawHelp", {"displayId": cid1, "sessionKey": "concurrent-sess"}
    )
    still_user = control_rpc(
        sock_path,
        "click",
        {"displayId": cid1, "sessionKey": "concurrent-sess", "x": 10, "y": 10},
    )
    if "error" not in still_user or "takeover" not in json.dumps(still_user).lower():
        fail(f"expected withdrawHelp after explicit Takeover to preserve Takeover: {still_user}")

    no_help = control_rpc(
        sock_path,
        "answerHelp",
        {"displayId": cid1, "sessionKey": "concurrent-sess", "userInstruction": "go on"},
    )
    if "error" not in no_help:
        fail(f"expected answerHelp with no open Help Request to fail, got: {no_help}")

    control_rpc(
        sock_path,
        "requestControl",
        {
            "displayId": cid1,
            "sessionKey": "concurrent-sess",
            "userInstruction": "continue",
            "control": "agent",
        },
    )
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        t_hold = time.monotonic()
        fut_hold = pool.submit(
            control_rpc,
            sock_path,
            "holdKey",
            {"displayId": cid1, "sessionKey": "concurrent-sess", "keys": "a", "seconds": 8.0},
        )
        time.sleep(0.15)
        control_rpc(
            sock_path,
            "requestControl",
            {
                "displayId": cid1,
                "sessionKey": "concurrent-sess",
                "userInstruction": "stop now",
                "control": "user",
            },
        )
        hold_res = fut_hold.result(timeout=5)
        hold_elapsed = time.monotonic() - t_hold
    if "error" not in hold_res or hold_elapsed > 2.0:
        fail(f"expected Takeover to cancel 8s holdKey promptly (elapsed={hold_elapsed:.2f}s): {hold_res}")

    control_rpc(sock_path, "endDisplay", {"displayId": cid1, "sessionKey": "concurrent-sess"})
    log(
        f"Concurrent createDisplay, Takeover precedence, and mid-flight cancellation OK "
        f"(holdKey cancelled in {hold_elapsed:.2f}s)"
    )


def verify_optional_apps(
    mcp: McpClient, display_id: int, require_all: bool
) -> int:
    """Launch Qt6 (`kwrite`), Electron (`code`), and Gecko (`firefox`) when installed."""
    launched = 0
    for app_name, wait_s in [("kwrite", 12), ("code", 20), ("firefox", 20)]:
        if not shutil.which(app_name):
            if require_all:
                fail(f"required desktop app not installed: {app_name}")
            log(f"Skipping optional app {app_name} (not installed)")
            continue
        log(f"Testing app launch: {app_name}...")
        before_ids = {int(w["windowId"]) for w in mcp_list_windows(mcp, display_id)}
        mcp.call_tool("launch_app", {"app": app_name, "display_id": display_id})
        new_win = None
        deadline = time.time() + wait_s
        while time.time() < deadline:
            for w in mcp_list_windows(mcp, display_id):
                if int(w["windowId"]) not in before_ids:
                    new_win = w
                    break
            if new_win:
                break
            time.sleep(0.5)
        if not new_win:
            fail(f"{app_name} did not map a window within {wait_s}s")
        nwid = int(new_win["windowId"])
        st = mcp.call_tool("get_window_state", {"display_id": display_id, "window_id": nwid})
        if not extract_image(st):
            fail(f"{app_name} get_window_state returned no image")
        log(f"{app_name} verified: window_id={nwid} app={new_win.get('app')!r}")
        launched += 1
    return launched


def text_element(tree: str) -> int:
    """The number of the first text field in a window's tree."""
    for line in tree.splitlines():
        m = re.match(r"^\s*\[(\d+)\]\s+(textfield|text|text_area|document|edit)\b", line)
        if m:
            return int(m.group(1))
    fail(f"no textfield found in GTK4 AT-SPI2 tree:\n{tree}")
    raise AssertionError("unreachable")


def verify_keys_reach_the_named_window(mcp, display_id: int, win_id: int) -> None:
    """`operate` goes on in the editor's own window, and its keys go there
    while another window has the focus."""

    def focused() -> int | None:
        return next((int(w["windowId"]) for w in mcp_list_windows(mcp, display_id) if w["focused"]), None)

    def until(what: str, done) -> None:
        deadline = time.monotonic() + 10.0
        while not done():
            if time.monotonic() > deadline:
                fail(f"{what}: {mcp_list_windows(mcp, display_id)}")
            time.sleep(0.1)

    def written() -> str:
        """The whole text, as the tree shows only its start."""
        at = {"display_id": display_id, "window_id": win_id}
        element = text_element(extract_text(mcp.call_tool("get_window_state", at)))
        read = {**at, "element": element, "action": "read_text"}
        # The editor may rename its window in between, which ends the number.
        return extract_text(mcp.call_tool("act_on_element", read, allow_error=True))

    mcp.call_tool(
        "launch_app", {"display_id": display_id, "app": "gnome-text-editor", "arguments": ["--new-window"]}
    )
    until("no second editor window took the focus", lambda: focused() not in (None, win_id))
    second = focused()
    marker = "reached the first window"
    said = extract_text(mcp.call_tool("operate", {"window": win_id, "steps": [{"do": "type", "text": marker}]}))
    if focused() != win_id:
        fail(f"keys for window {win_id} left window {focused()} focused:\n{said}")
    until(f"text for window {win_id} did not reach it", lambda: marker in written())
    further = ", and went on there"
    said = extract_text(mcp.call_tool("operate", {"steps": [{"do": "type", "text": further}]}))
    if focused() != win_id:
        fail(f"the step after it left window {win_id}:\n{said}")
    until(f"the step after it did not reach window {win_id}", lambda: marker + further in written())
    missing = mcp.call_tool("operate", {"window": 999999}, allow_error=True)
    if not missing.get("isError"):
        fail(f"a window number the session doesn't have was taken: {missing}")
    mcp.call_tool("operate", {"window": second, "steps": [{"do": "key", "text": "ctrl+w"}]}, allow_error=True)
    until("the second editor window did not close", lambda: len(mcp_list_windows(mcp, display_id)) == 1)
    log("operate finds its own window and its keys reach it OK")


def run_headless_suite(binary: Path, tier: str, require_all_apps: bool) -> None:
    tmp_root = Path(tempfile.mkdtemp(prefix="as-linux-e2e-"))
    xdg_state = tmp_root / "state"
    xdg_state.mkdir(mode=0o700)
    daemon_log_path = tmp_root / "daemon.log"

    user_sim = UserDesktopSim()
    daemon: subprocess.Popen[bytes] | None = None
    mcp: McpClient | None = None
    daemon_log_file = daemon_log_path.open("wb")

    try:
        user_sim.start()
        # Run the headless daemon inside the simulated user's live desktop
        # environment so any leaked host Wayland/Sway/D-Bus/clipboard access
        # would actually disturb `user_sim` and fail `assert_untouched()`.
        xdg_rt = user_sim.rt
        state_dir = xdg_rt / "agent-screen"
        sock_path = state_dir / f"control-{INSTANCE}.sock"
        daemon_env = user_sim.env()
        daemon_env["XDG_STATE_HOME"] = str(xdg_state)
        daemon_env["XDG_DATA_HOME"] = str(xdg_state)
        daemon_env["AGENTSCREEN_INSTANCE"] = INSTANCE
        daemon_env["RUST_LOG"] = "info,agent_screen_linux=debug"
        daemon_env.pop("DISPLAY", None)

        log(f"Starting headless daemon ({binary})...")
        daemon = subprocess.Popen(
            [str(binary), "--headless"],
            env=daemon_env,
            stdout=daemon_log_file,
            stderr=subprocess.STDOUT,
        )
        wait_for_socket(sock_path)
        mode = stat.S_IMODE(sock_path.stat().st_mode)
        if mode != 0o600:
            fail(f"expected socket mode 0600, got {oct(mode)}")
        log(f"Daemon ready on {sock_path} (mode 0600, pid={daemon.pid})")

        mcp = McpClient(binary, daemon_env)
        mcp.initialize()
        tool_names = {t["name"] for t in mcp.request("tools/list")["tools"]}
        for required in (
            "create_display",
            "end_display",
            "computer",
            "launch_app",
            "list_windows",
            "place_window",
            "get_window_state",
            "act_on_element",
            "wait_for_change",
            "app_notes",
            "get_diagnostics",
        ):
            if required not in tool_names:
                fail(f"missing MCP tool: {required}")
        log(f"MCP tools/list OK ({len(tool_names)} tools)")

        diag = extract_text(mcp.call_tool("get_diagnostics"))
        if not diag.strip():
            fail("get_diagnostics returned empty output")

        create_text = extract_text(
            mcp.call_tool("create_display", {"width": 1280, "height": 800, "title": "Linux E2E"})
        )
        m_id = re.search(r"(?:displayId|display_id|Display)\D*(\d+)", create_text)
        m_url = re.search(r"(http://127\.0\.0\.1:\d+/d/[A-Za-z0-9_-]+)", create_text)
        if not m_id or not m_url:
            fail(f"could not parse display_id/preview_url from: {create_text}")
        display_id = int(m_id.group(1))
        preview_url = m_url.group(1)

        code, headers, body = http_req("GET", preview_url)
        if code != 200 or b"<html" not in body.lower() or "content-security-policy" not in headers:
            fail(f"Web Preview HTML/CSP check failed: status={code}")
        code, _, jpg = http_req("GET", f"{preview_url}/frame.jpg")
        if code != 200 or not jpg.startswith(b"\xff\xd8\xff"):
            fail(f"Web Preview /frame.jpg failed: status={code}")
        base_origin = f"{urlparse(preview_url).scheme}://{urlparse(preview_url).netloc}"
        if http_req("GET", f"{base_origin}/d/invalidtoken000000")[0] != 404:
            fail("expected 404 on invalid Web Preview token")
        if http_req("POST", preview_url)[0] != 405:
            fail("expected 405 on POST to Web Preview")
        log(f"Display {display_id} & Web Preview OK ({len(jpg)}B JPEG)")

        # Duplicate daemon lock & foreign session ownership guards
        dup = subprocess.Popen(
            [str(binary), "--headless"],
            env=daemon_env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        if dup.wait(timeout=5) == 0:
            fail("duplicate daemon exited 0 instead of refusing to start")
        if "error" not in control_rpc(
            sock_path, "listWindows", {"displayId": display_id, "sessionKey": "foreign-session"}
        ):
            fail("foreign session allowed to listWindows")
        if "error" not in control_rpc(
            sock_path, "endDisplay", {"displayId": display_id, "sessionKey": "foreign-session"}
        ):
            fail("foreign session allowed to endDisplay")

        # High-resolution display scaling check
        hires = control_rpc(
            sock_path,
            "createDisplay",
            {"sessionKey": "hires-scale", "width": 2560, "height": 1440, "new": True},
        )
        if "error" in hires or not (0.4 < float(hires["result"].get("scale", 1.0)) < 1.0):
            fail(f"unexpected 2560x1440 scale response: {hires}")
        control_rpc(
            sock_path,
            "endDisplay",
            {"displayId": int(hires["result"]["displayId"]), "sessionKey": "hires-scale"},
        )

        # Screenshot
        png = extract_image(
            mcp.call_tool("computer", {"action": "screenshot", "display_id": display_id})
        )
        if not png:
            fail("screenshot returned no PNG")
        sw, sh = png_dimensions(png)
        log(f"Screenshot OK: {sw}x{sh} ({len(png)}B)")

        # GTK4 gnome-text-editor closed loop (launch, place, AT-SPI2, UTF-8 typing, read_text)
        mcp.call_tool("launch_app", {"app": "gnome-text-editor", "display_id": display_id})
        win_id = None
        for _ in range(40):
            wins = mcp_list_windows(mcp, display_id)
            if wins:
                win_id = int(wins[0]["windowId"])
                break
            time.sleep(0.25)
        if win_id is None:
            fail("gnome-text-editor window did not appear in list_windows")

        mcp.call_tool(
            "place_window",
            {"display_id": display_id, "window_id": win_id, "x": 40, "y": 40, "width": 900, "height": 600},
        )
        time.sleep(0.4)
        w0 = mcp_list_windows(mcp, display_id)[0]

        mcp.call_tool(
            "set_disposition", {"display_id": display_id, "window_id": win_id, "disposition": "close"}
        )
        time.sleep(0.2)
        if not any(int(w["windowId"]) == win_id for w in mcp_list_windows(mcp, display_id)):
            fail("set_disposition('close') closed window immediately")
        mcp.call_tool(
            "set_disposition", {"display_id": display_id, "window_id": win_id, "disposition": "keep"}
        )

        ws_res = mcp.call_tool("get_window_state", {"display_id": display_id, "window_id": win_id})
        ws_text = extract_text(ws_res)
        if not ws_text.strip() or "[" not in ws_text or not extract_image(ws_res):
            fail(f"GTK4 get_window_state missing tree or image:\n{ws_text}")
        text_elem_num = text_element(ws_text)

        cx = int(w0["x"] + w0["width"] / 2)
        cy = int(w0["y"] + w0["height"] / 2)
        mcp.call_tool("computer", {"action": "left_click", "display_id": display_id, "coordinate": [cx, cy]})
        time.sleep(0.2)
        sample_text = "Hello Agent Screen 你好世界 42"
        mcp.call_tool("computer", {"action": "type", "display_id": display_id, "text": sample_text})
        # The editor names the window after its text, so the number read before
        # it is of another view, until the window is read again.
        deadline = time.monotonic() + 5.0
        while "Hello Agent Screen" not in str(mcp_list_windows(mcp, display_id)[0].get("title")):
            if time.monotonic() > deadline:
                fail("gnome-text-editor did not name its window after the typed text")
            time.sleep(0.1)
        read = {"display_id": display_id, "window_id": win_id, "element": text_elem_num, "action": "read_text"}
        stale = mcp.call_tool("act_on_element", read, allow_error=True)
        if not stale.get("isError") or "stale_element" not in extract_text(stale):
            fail(f"an element number from before the window was renamed still worked: {stale}")
        ws_text = extract_text(mcp.call_tool("get_window_state", {"display_id": display_id, "window_id": win_id}))
        read["element"] = text_element(ws_text)
        rt = extract_text(mcp.call_tool("act_on_element", read))
        if sample_text not in rt:
            fail(f"act_on_element(read_text) missing typed UTF-8 text: {rt!r}")
        log("GTK4 ASCII + Chinese UTF-8 typing, stale number & AT-SPI2 read_text OK")

        for key in ("ctrl+a", "ctrl+c", "Right", "Return", "ctrl+v"):
            mcp.call_tool("computer", {"action": "key", "display_id": display_id, "text": key})
        time.sleep(0.3)
        user_sim.assert_untouched()

        mcp.call_tool(
            "wait_for_change",
            {"display_id": display_id, "window_id": win_id, "until_text": "你好世界", "timeout_seconds": 3},
        )
        mcp.call_tool(
            "wait_for_change",
            {"display_id": display_id, "window_id": win_id, "until_text": "NEVER_PRESENT_XYZ", "timeout_seconds": 1.0},
        )
        mcp.call_tool(
            "computer",
            {"action": "left_click_drag", "display_id": display_id, "start_coordinate": [cx - 40, cy], "coordinate": [cx + 40, cy]},
        )
        mcp.call_tool(
            "computer",
            {"action": "scroll", "display_id": display_id, "coordinate": [cx, cy], "scroll_direction": "down", "scroll_amount": 3},
        )
        if not extract_image(
            mcp.call_tool("computer", {"action": "zoom", "display_id": display_id, "region": [40, 40, 340, 240]})
        ):
            fail("zoom action returned no image")
        mcp.call_tool("computer", {"action": "cursor_position", "display_id": display_id})

        mcp.call_tool("app_notes", {"action": "set", "bundle_id": "org.gnome.TextEditor", "note": "Linux E2E note"})
        if "Linux E2E note" not in extract_text(
            mcp.call_tool("app_notes", {"action": "get", "bundle_id": "org.gnome.TextEditor"})
        ):
            fail("app_notes round-trip mismatch")
        mcp.call_tool("app_notes", {"action": "delete", "bundle_id": "org.gnome.TextEditor"})

        verify_keys_reach_the_named_window(mcp, display_id, win_id)

        extra_windows = 0
        if tier == "full":
            extra_windows = verify_optional_apps(mcp, display_id, require_all_apps)

        bad_open = mcp.call_tool(
            "launch_app",
            {"display_id": display_id, "app": "gnome-text-editor", "open": "--user-data-dir=/tmp/evil"},
            allow_error=True,
        )
        if not bad_open.get("isError"):
            fail(f"flag-shaped open target was not rejected: {bad_open}")

        verify_takeover_and_concurrency(sock_path)

        # Hold display in Takeover across double SIGKILL + daemon restart
        t0 = time.monotonic()
        mcp.call_tool(
            "request_help",
            {"display_id": display_id, "reason": "persist across restart", "timeout_seconds": 1.0},
        )
        if time.monotonic() - t0 < 0.85:
            fail("request_help returned earlier than timeout_seconds")
        resume_err = mcp.call_tool(
            "request_control", {"display_id": display_id, "resume": "user_done", "signal_id": 1}, allow_error=True
        )
        if not resume_err.get("isError"):
            fail(f"expected request_control(resume) rejection on Linux, got: {resume_err}")

        display_dir = xdg_rt / f"agent-screen-{INSTANCE}" / "displays" / str(display_id)
        if not display_dir.exists():
            display_dir = state_dir / f"displays-{INSTANCE}" / str(display_id)
        sway_pid = int((display_dir / "sway.pid").read_text().strip().split(":")[0])

        for crash_num in (1, 2):
            daemon.kill()
            daemon.wait(timeout=5)
            time.sleep(0.5)
            if not pid_alive(sway_pid):
                fail(f"headless Sway (pid={sway_pid}) died on daemon SIGKILL #{crash_num}")
            daemon = subprocess.Popen(
                [str(binary), "--headless"],
                env=daemon_env,
                stdout=daemon_log_file,
                stderr=subprocess.STDOUT,
            )
            wait_for_socket(sock_path)
            time.sleep(0.4)
        log(f"Headless Sway (pid={sway_pid}) survived double daemon SIGKILL!")

        forged = control_rpc(
            sock_path,
            "createDisplay",
            {
                "sessionKey": "foreign-hijack",
                "client": "attacker",
                "adoptGroups": [{"display": display_id, "pids": [int(w0["pid"]), 1]}],
            },
        )
        if int(forged["result"]["displayId"]) == display_id or forged["result"].get("reused"):
            fail(f"foreign session hijacked surviving display {display_id}: {forged}")
        control_rpc(
            sock_path,
            "endDisplay",
            {"displayId": int(forged["result"]["displayId"]), "sessionKey": "foreign-hijack"},
        )

        adopt_res = json.loads(
            extract_text(mcp.call_tool("create_display", {"title": "Linux E2E Reconnect"}))
        )
        if not adopt_res.get("reused") or int(adopt_res["display_id"]) != display_id:
            fail(f"expected adopted display {display_id}, got: {adopt_res}")
        if http_req("GET", f"{adopt_res['preview_url']}/frame.jpg")[0] != 200:
            fail("adopted display Web Preview failed")
        rec_wins = mcp_list_windows(mcp, display_id)
        if len(rec_wins) < 1 + extra_windows:
            fail(f"expected >={1 + extra_windows} surviving windows, got {len(rec_wins)}")

        blocked = mcp.call_tool(
            "computer",
            {"display_id": display_id, "action": "mouse_move", "coordinate": [100, 100]},
            allow_error=True,
        )
        if not blocked.get("isError") or "takeover" not in extract_text(blocked).lower():
            fail(f"Takeover lost across double SIGKILL: {blocked}")
        mcp.call_tool("request_help", {"display_id": display_id, "withdraw": True})
        if "agent" not in extract_text(mcp.call_tool("wait_for_control", {"display_id": display_id})):
            fail("agent control did not resume after withdraw_help")
        log("Double-SIGKILL recovery, hijack defense, and Takeover persistence OK!")

        user_sim.assert_untouched()

        mcp.call_tool("end_display", {"display_id": display_id})
        mcp.close()
        mcp = None
        time.sleep(0.8)
        if pid_alive(sway_pid):
            fail(f"headless Sway (pid={sway_pid}) still alive after end_display")
        if display_dir.exists():
            fail(f"display runtime dir {display_dir} still exists after end_display")
        ps_out = subprocess.check_output(["ps", "-ef"], text=True)
        leaked = [line for line in ps_out.splitlines() if str(display_dir) in line]
        if leaked:
            fail("leaked processes after end_display:\n" + "\n".join(leaked))
        log("ALL HEADLESS LINUX E2E CHECKS PASSED 100%!")
    except Exception:
        daemon_log_file.flush()
        if daemon_log_path.exists():
            tail = daemon_log_path.read_text(errors="replace")[-4000:]
            print(f"--- daemon.log tail ---\n{tail}", file=sys.stderr)
        raise
    finally:
        if mcp is not None:
            mcp.close()
        if daemon is not None and daemon.poll() is None:
            daemon.send_signal(signal.SIGTERM)
            try:
                daemon.wait(timeout=5)
            except subprocess.TimeoutExpired:
                daemon.kill()
        daemon_log_file.close()
        user_sim.stop()
        shutil.rmtree(tmp_root, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser(description="Run Agent Screen Linux Beta E2E suite.")
    parser.add_argument("--bin", dest="binary", help="Path to agent-screen-linux binary.")
    parser.add_argument(
        "--tier",
        choices=("ci", "full"),
        default="full",
        help="ci: headless CI smoke; full: headless + optional desktop apps + GPUI lavapipe UI smoke.",
    )
    parser.add_argument(
        "--require-all-apps",
        action="store_true",
        help="Fail instead of skipping if kwrite/code/firefox are not installed (full tier).",
    )
    parser.add_argument(
        "--with-ui-smoke",
        action="store_true",
        help="Also run GPUI lavapipe UI smoke in ci tier.",
    )
    args = parser.parse_args()
    binary = resolve_binary(args.binary)
    run_headless_suite(binary, args.tier, args.require_all_apps)
    if args.tier == "full" or args.with_ui_smoke:
        run_ui_smoke(binary)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
