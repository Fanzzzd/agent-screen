#!/usr/bin/env python3
"""Live GPUI 0.3 + Mesa lavapipe smoke verification for Agent Screen Linux UI.

Verifies on a real simulated host Sway compositor:
1. `zwlr_layer_shell_v1` Peek overlay maps on display creation / Help Request
   with zero focus theft from the user's active host window.
2. `StatusNotifierItem` (`ksni`) degrades cleanly without panicking when no
   tray watcher is present (vanilla GNOME fallback).
3. GPUI 0.3 Desktop Viewer (`--open-viewer`) renders live display frames under
   Mesa `lavapipe` software Vulkan and tears down cleanly (`rc=0`).
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

from harness import (
    control_rpc,
    fail,
    find_focused_app,
    find_lavapipe_icd,
    find_windows_by_app_id,
    log,
    resolve_binary,
    run_swaymsg,
    wait_for_socket,
)
from virtual_pointer import VirtualPointer


def wait_for_viewer_count(sock: Path, expected: int) -> None:
    deadline = time.monotonic() + 6.0
    while time.monotonic() < deadline:
        tree = run_swaymsg(sock, "-t", "get_tree")
        if len(find_windows_by_app_id(tree, "agent-screen")) == expected:
            return
        time.sleep(0.1)
    fail(f"expected {expected} Viewer window(s) after desktop launch or close")


def wait_for_peek(daemon_log: Path) -> None:
    deadline = time.monotonic() + 15.0
    while time.monotonic() < deadline:
        if "zwlr_layer_shell_v1 Peek overlay opened" in daemon_log.read_text(errors="replace"):
            return
        time.sleep(0.1)
    fail(f"Peek did not open within 15 s:\n{daemon_log.read_text(errors='replace')}")


def run_ui_smoke(binary: Path) -> None:
    lavapipe = find_lavapipe_icd()
    if not lavapipe:
        fail("Mesa lavapipe Vulkan ICD not found under /usr/share/vulkan/icd.d/")

    tmp = Path(tempfile.mkdtemp(prefix="as-ui-smoke-"))
    host_dir = tmp / "host"
    host_dir.mkdir(mode=0o700)
    daemon_state = tmp / "state"
    daemon_state.mkdir(mode=0o700)
    procs: list[subprocess.Popen[bytes]] = []

    try:
        log("1. Starting simulated host Sway compositor + host D-Bus...")
        dbus_sock = host_dir / "bus"
        host_dbus = f"unix:path={dbus_sock}"
        procs.append(
            subprocess.Popen(
                ["dbus-daemon", "--session", f"--address={host_dbus}", "--nofork"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
        )
        deadline = time.time() + 10
        while time.time() < deadline and not dbus_sock.exists():
            time.sleep(0.05)

        host_sway_sock = host_dir / "sway-ipc.sock"
        host_sway_log = tmp / "host-sway.log"
        sway_cfg = tmp / "host-sway.conf"
        sway_cfg.write_text("xwayland disable\noutput HEADLESS-1 resolution 1280x800\n")
        sway_env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(tmp / "host-home"),
            "XDG_RUNTIME_DIR": str(host_dir),
            "DBUS_SESSION_BUS_ADDRESS": host_dbus,
            "WLR_BACKENDS": "headless",
            "WLR_LIBINPUT_NO_DEVICES": "1",
            "WLR_RENDERER": "pixman",
            "SWAYSOCK": str(host_sway_sock),
        }
        Path(sway_env["HOME"]).mkdir(parents=True, exist_ok=True)
        with host_sway_log.open("wb") as sway_log_fh:
            host_sway = subprocess.Popen(
                ["sway", "-d", "-c", str(sway_cfg)],
                env=sway_env,
                stdout=sway_log_fh,
                stderr=subprocess.STDOUT,
            )
            procs.append(host_sway)
        deadline = time.monotonic() + 10.0
        while time.monotonic() < deadline and not host_sway_sock.exists():
            if host_sway.poll() is not None:
                fail(
                    f"simulated host Sway exited early (rc={host_sway.returncode}):\n"
                    + host_sway_log.read_text(errors="replace")[-4000:]
                )
            time.sleep(0.05)
        host_wl = None
        for _ in range(50):
            if host_sway.poll() is not None:
                fail(
                    f"simulated host Sway exited early (rc={host_sway.returncode}):\n"
                    + host_sway_log.read_text(errors="replace")[-4000:]
                )
            wl_files = [p.name for p in host_dir.glob("wayland-*") if not p.name.endswith(".lock")]
            if wl_files:
                host_wl = wl_files[0]
                break
            time.sleep(0.05)
        if not host_wl:
            fail("simulated host Sway wayland socket did not appear")

        log("2. Launching host user window (gnome-text-editor) on host Sway...")
        host_app_env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": sway_env["HOME"],
            "XDG_RUNTIME_DIR": str(host_dir),
            "WAYLAND_DISPLAY": host_wl,
            "DBUS_SESSION_BUS_ADDRESS": host_dbus,
            "GSK_RENDERER": "cairo",
        }
        host_app = subprocess.Popen(
            ["gnome-text-editor", "--new-window"],
            env=host_app_env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        procs.append(host_app)

        focused = None
        last_sway_err: str | None = None
        deadline = time.monotonic() + 10.0
        while True:
            if host_sway.poll() is not None:
                fail(
                    f"simulated host Sway exited while waiting for host app focus "
                    f"(rc={host_sway.returncode}):\n"
                    + host_sway_log.read_text(errors="replace")[-4000:]
                )
            if host_app.poll() is not None:
                fail(f"host user app (gnome-text-editor) exited early (rc={host_app.returncode})")
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            try:
                focused = find_focused_app(
                    run_swaymsg(host_sway_sock, "-t", "get_tree", timeout=min(5.0, remaining))
                )
            except (
                subprocess.CalledProcessError,
                subprocess.TimeoutExpired,
                json.JSONDecodeError,
            ) as err:
                last_sway_err = str(err)
                time.sleep(0.1)
                continue
            if focused and "TextEditor" in focused:
                break
            time.sleep(0.1)
        if not focused or "TextEditor" not in focused:
            fail(f"host user app did not focus: {focused} (last swaymsg error: {last_sway_err})")
        log(f"   Host focused app before Agent Screen: {focused}")

        log(f"3. Starting agent-screen-linux desktop shell (Vulkan ICD: {lavapipe})...")
        daemon_log = tmp / "daemon.log"
        daemon_env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(tmp / "home"),
            "XDG_RUNTIME_DIR": str(host_dir),
            "XDG_STATE_HOME": str(daemon_state),
            "XDG_DATA_HOME": str(daemon_state),
            "XDG_CONFIG_HOME": str(tmp / "config"),
            "AGENTSCREEN_INSTANCE": "ui-smoke",
            "WAYLAND_DISPLAY": host_wl,
            "DBUS_SESSION_BUS_ADDRESS": host_dbus,
            "VK_ICD_FILENAMES": lavapipe,
            "VK_DRIVER_FILES": lavapipe,
            "LIBGL_ALWAYS_SOFTWARE": "1",
            "RUST_LOG": "info",
        }
        Path(daemon_env["HOME"]).mkdir(parents=True, exist_ok=True)
        Path(daemon_env["XDG_CONFIG_HOME"]).mkdir(parents=True, exist_ok=True)
        with daemon_log.open("wb") as log_fh:
            daemon = subprocess.Popen(
                [str(binary)],
                env=daemon_env,
                stdout=log_fh,
                stderr=subprocess.STDOUT,
            )
        procs.append(daemon)

        control_sock = host_dir / "agent-screen" / "control-ui-smoke.sock"
        try:
            wait_for_socket(control_sock, 15.0)
        except AssertionError:
            print(daemon_log.read_text(errors="replace"), file=sys.stderr)
            raise

        log("4. Creating Agent Display & opening Help Request (verifying zero focus steal)...")
        resp = control_rpc(
            control_sock,
            "createDisplay",
            {"sessionKey": "ui-smoke-sess", "client": "smoke", "title": "Smoke Display"},
        )
        if "result" not in resp:
            fail(f"createDisplay failed: {resp}")
        disp_id = resp["result"]["displayId"]

        help_resp = control_rpc(
            control_sock,
            "requestHelp",
            {
                "displayId": disp_id,
                "sessionKey": "ui-smoke-sess",
                "reason": "Verify Linux GPUI LayerShell Peek overlay",
            },
        )
        if "result" not in help_resp:
            fail(f"requestHelp failed: {help_resp}")

        wait_for_peek(daemon_log)
        time.sleep(1.5)
        focused_after = find_focused_app(run_swaymsg(host_sway_sock, "-t", "get_tree"))
        if focused_after != focused:
            fail(f"LayerShell Peek stole focus! before={focused} after={focused_after}")
        if daemon.poll() is not None:
            fail(f"daemon crashed during Peek overlay:\n{daemon_log.read_text(errors='replace')}")
        log(f"   PASS: Host focus stayed on {focused_after} (zero focus theft)")

        end_resp = control_rpc(
            control_sock,
            "endDisplay",
            {"displayId": disp_id, "sessionKey": "ui-smoke-sess"},
        )
        if "result" not in end_resp:
            fail(f"endDisplay failed: {end_resp}")
        for attempt in range(2):
            launch = subprocess.run(
                [str(binary), "--open-viewer"], env=daemon_env,
                capture_output=True, text=True, timeout=5,
            )
            if launch.returncode:
                fail(f"desktop launch failed while daemon was running: {launch.stderr}")
            wait_for_viewer_count(host_sway_sock, 1)
            if attempt == 0:
                run_swaymsg(host_sway_sock, '[app_id="agent-screen"] kill')
                wait_for_viewer_count(host_sway_sock, 0)
        log("   PASS: Desktop launcher reopened the Viewer without a tray or active display")
        daemon.send_signal(signal.SIGTERM)
        rc = daemon.wait(timeout=10)
        log1 = daemon_log.read_text(errors="replace")
        if rc != 0:
            fail(f"daemon exited with {rc}:\n{log1}")
        if "continuing without system tray" not in log1:
            fail(f"expected graceful tray fallback log:\n{log1}")
        if "zwlr_layer_shell_v1 unavailable" in log1:
            fail(f"LayerShell Peek failed on Sway:\n{log1}")
        if "zwlr_layer_shell_v1 Peek overlay opened" not in log1:
            fail(f"missing positive LayerShell Peek open log:\n{log1}")
        sway_log_text = host_sway_log.read_text(errors="replace")
        if "agent-screen-peek" not in sway_log_text:
            fail(
                "host Sway did not observe agent-screen-peek layer surface mapping!\n"
                + sway_log_text[-4000:]
            )
        log("   PASS: LayerShell Peek mapped on host Sway, graceful tray fallback, & clean SIGTERM exit")

        log("5. Opening GPUI 0.3 Desktop Viewer under Mesa lavapipe...")
        viewer_log = tmp / "viewer.log"
        with viewer_log.open("wb") as vlog_fh:
            viewer_proc = subprocess.Popen(
                [str(binary), "--open-viewer", "--smoke-exit-ms", "6000"],
                env=daemon_env,
                stdout=vlog_fh,
                stderr=subprocess.STDOUT,
            )
        procs.append(viewer_proc)
        wait_for_socket(control_sock, 15.0)

        resp2 = control_rpc(
            control_sock,
            "createDisplay",
            {"sessionKey": "ui-smoke-sess-2", "client": "smoke", "title": "Viewer Live"},
        )
        if "result" not in resp2:
            fail(f"createDisplay #2 failed: {resp2}")

        viewer_win = None
        last_viewer_sway_err: str | None = None
        deadline = time.monotonic() + 6.0
        while True:
            if host_sway.poll() is not None:
                fail(
                    f"simulated host Sway exited while waiting for viewer "
                    f"(rc={host_sway.returncode}):\n"
                    + host_sway_log.read_text(errors="replace")[-4000:]
                )
            if viewer_proc.poll() is not None:
                fail(
                    f"viewer daemon exited early (rc={viewer_proc.returncode}) before mapping:\n"
                    + viewer_log.read_text(errors="replace")
                )
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            try:
                wins = find_windows_by_app_id(
                    run_swaymsg(host_sway_sock, "-t", "get_tree", timeout=min(5.0, remaining)),
                    "agent-screen",
                )
            except (
                subprocess.CalledProcessError,
                subprocess.TimeoutExpired,
                json.JSONDecodeError,
            ) as err:
                last_viewer_sway_err = str(err)
                time.sleep(0.1)
                continue
            if wins:
                viewer_win = wins[0]
                break
            time.sleep(0.1)
        if viewer_win is None:
            fail(
                "GPUI Desktop Viewer window (app_id=agent-screen) did not appear "
                f"(last swaymsg error: {last_viewer_sway_err})!\n"
                + viewer_log.read_text(errors="replace")
            )
        rect = viewer_win.get("rect", {})
        if rect.get("width", 0) < 400 or rect.get("height", 0) < 300:
            fail(f"unexpected viewer rect: {rect}")
        log(f"   PASS: GPUI Desktop Viewer mapped on host Sway at {rect}")

        log("6. Scrolling in the Viewer during a Help Request takes control...")
        params = {"displayId": resp2["result"]["displayId"], "sessionKey": "ui-smoke-sess-2"}
        help_resp = control_rpc(control_sock, "requestHelp", {**params, "reason": "Scroll test"})
        if "result" not in help_resp:
            fail(f"requestHelp failed: {help_resp}")
        time.sleep(1.0)
        x = rect["x"] + rect["width"] // 2
        y = rect["y"] + rect["height"] // 2
        pointer = VirtualPointer(daemon_env)
        time.sleep(0.5)
        pointer.move(x, y, 1280, 800)
        time.sleep(0.2)
        pointer.scroll_down()
        time.sleep(0.5)
        pointer.close()
        withdrawn = control_rpc(control_sock, "withdrawHelp", params)
        if "result" not in withdrawn:
            fail(f"withdrawHelp failed: {withdrawn}")
        refused = control_rpc(control_sock, "click", {**params, "x": 10, "y": 10})
        if refused.get("error", {}).get("code") != "takeover":
            fail(f"agent got control back after the user scrolled: {refused}")
        log("   PASS: The user kept control after the Help Request was withdrawn")

        rc2 = viewer_proc.wait(timeout=15)
        log2 = viewer_log.read_text(errors="replace")
        if rc2 != 0:
            fail(f"viewer daemon exited with {rc2}:\n{log2}")
        if (
            "Desktop Viewer received live frame" not in log2
            or "width=1280" not in log2
            or "height=800" not in log2
        ):
            fail(f"GPUI Viewer never logged a live 1280x800 frame:\n{log2}")
        log("   PASS: GPUI Viewer streamed live 1280x800 frames and exited cleanly (rc=0)")
        log("ALL LINUX UI SMOKE CHECKS PASSED!")
    finally:
        for p in reversed(procs):
            if p.poll() is None:
                try:
                    p.terminate()
                    p.wait(timeout=3)
                except Exception:
                    p.kill()
            try:
                p.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pass
        shutil.rmtree(tmp, ignore_errors=True)


def main() -> int:
    parser = argparse.ArgumentParser(description="Run Agent Screen Linux GPUI smoke verification.")
    parser.add_argument("--bin", dest="binary", help="Path to agent-screen-linux binary.")
    args = parser.parse_args()
    run_ui_smoke(resolve_binary(args.binary))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
