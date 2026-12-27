"""Shared helpers for automated Linux Beta end-to-end verification."""

from __future__ import annotations

import base64
import http.client
import json
import os
import selectors
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from urllib.parse import urlparse


def log(msg: str) -> None:
    print(f"[linux-e2e] {msg}", flush=True)


def fail(msg: str) -> None:
    print(f"[linux-e2e] FAIL: {msg}", file=sys.stderr, flush=True)
    raise AssertionError(msg)


def resolve_binary(explicit: str | None = None) -> Path:
    """Locate the compiled `agent-screen-linux` binary."""
    candidates: list[Path] = []
    if explicit:
        candidates.append(Path(explicit))
    env_bin = os.environ.get("AGENT_SCREEN_LINUX_BIN")
    if env_bin:
        candidates.append(Path(env_bin))
    cargo_target = os.environ.get("CARGO_TARGET_DIR")
    if cargo_target:
        candidates.append(Path(cargo_target) / "debug" / "agent-screen-linux")
        candidates.append(Path(cargo_target) / "release" / "agent-screen-linux")
    repo_root = Path(__file__).resolve().parents[2]
    candidates.append(repo_root / "target" / "debug" / "agent-screen-linux")
    candidates.append(repo_root / "target" / "release" / "agent-screen-linux")
    candidates.append(Path.home() / "cargo-target-agent-screen" / "debug" / "agent-screen-linux")

    for path in candidates:
        if path.is_file() and os.access(path, os.X_OK):
            return path
    tried = ", ".join(str(p) for p in candidates)
    fail(f"agent-screen-linux binary not found (tried: {tried})")
    raise AssertionError("unreachable")


def find_lavapipe_icd() -> str | None:
    """Locate Mesa's software Vulkan ICD (`lavapipe`) across x86_64 and arm64."""
    icd_dir = Path("/usr/share/vulkan/icd.d")
    if not icd_dir.is_dir():
        return None
    for name in ("lvp_icd.json", "lvp_icd.x86_64.json", "lvp_icd.aarch64.json"):
        p = icd_dir / name
        if p.is_file():
            return str(p)
    matches = sorted(icd_dir.glob("lvp_icd*.json"))
    return str(matches[0]) if matches else None


def png_dimensions(data: bytes) -> tuple[int, int]:
    if len(data) < 24 or data[:8] != b"\x89PNG\r\n\x1a\n":
        fail(f"invalid PNG header: {data[:16]!r}")
    w, h = struct.unpack(">II", data[16:24])
    return w, h


def http_req(method: str, url: str) -> tuple[int, dict[str, str], bytes]:
    parsed = urlparse(url)
    conn = http.client.HTTPConnection(parsed.hostname, parsed.port, timeout=10)
    path = parsed.path or "/"
    if parsed.query:
        path += "?" + parsed.query
    conn.request(method, path)
    resp = conn.getresponse()
    body = resp.read()
    headers = {k.lower(): v for k, v in resp.getheaders()}
    conn.close()
    return resp.status, headers, body


def control_rpc(sock_path: Path, method: str, params: dict | None = None) -> dict:
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    sock.settimeout(30)
    sock.connect(str(sock_path))
    req = {"id": 1, "method": method, "params": params or {}}
    sock.sendall((json.dumps(req) + "\n").encode("utf-8"))
    buf = b""
    while b"\n" not in buf:
        chunk = sock.recv(65536)
        if not chunk:
            break
        buf += chunk
    sock.close()
    line = buf.split(b"\n", 1)[0].decode("utf-8")
    return json.loads(line)


def wait_for_socket(sock_path: Path, timeout: float = 15.0) -> None:
    deadline = time.time() + timeout
    while time.time() < deadline:
        if sock_path.exists():
            try:
                sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                sock.connect(str(sock_path))
                sock.close()
                return
            except OSError:
                pass
        time.sleep(0.1)
    fail(f"control socket never became ready: {sock_path}")


def pid_alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True


def run_swaymsg(sock: Path, *args: str, timeout: float = 5.0) -> dict:
    out = subprocess.check_output(
        ["swaymsg", "-s", str(sock), *args],
        stderr=subprocess.STDOUT,
        timeout=timeout,
    )
    return json.loads(out.decode("utf-8"))


def find_focused_app(tree: dict) -> str | None:
    if tree.get("focused") and (tree.get("app_id") or tree.get("window_properties")):
        return tree.get("app_id") or tree.get("window_properties", {}).get("class")
    for key in ("nodes", "floating_nodes"):
        for child in tree.get(key, []):
            found = find_focused_app(child)
            if found:
                return found
    return None


def find_windows_by_app_id(tree: dict, app_id: str) -> list[dict]:
    found: list[dict] = []
    if tree.get("app_id") == app_id:
        found.append(tree)
    for key in ("nodes", "floating_nodes"):
        for child in tree.get(key, []):
            found.extend(find_windows_by_app_id(child, app_id))
    return found


class UserDesktopSim:
    """Simulated user Wayland desktop (isolated Sway + app + wl-copy sentinel)."""

    def __init__(self) -> None:
        self.rt = Path(tempfile.mkdtemp(prefix="as-user-sim-"))
        os.chmod(self.rt, 0o700)
        self.procs: list[subprocess.Popen[bytes]] = []
        self._temp_logs: list = []
        self.swaysock = self.rt / "sway-ipc.sock"
        self.wayland_display: str | None = None
        self.dbus_address: str | None = None
        self.focused_id: int | None = None
        self.sentinel = "USER_CLIPBOARD_SENTINEL_12345"

    def start(self) -> None:
        dbus_sock = self.rt / "bus"
        self.dbus_address = f"unix:path={dbus_sock}"
        dbus = subprocess.Popen(
            ["dbus-daemon", "--session", f"--address={self.dbus_address}", "--nofork"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        self.procs.append(dbus)
        deadline = time.time() + 10
        while time.time() < deadline and not dbus_sock.exists():
            time.sleep(0.05)

        cfg = self.rt / "sway.conf"
        cfg.write_text("xwayland disable\noutput HEADLESS-1 resolution 1280x800\n")
        env = os.environ.copy()
        env.update(
            {
                "XDG_RUNTIME_DIR": str(self.rt),
                "DBUS_SESSION_BUS_ADDRESS": self.dbus_address,
                "WLR_BACKENDS": "headless",
                "WLR_LIBINPUT_NO_DEVICES": "1",
                "WLR_RENDERER": "pixman",
                "SWAYSOCK": str(self.swaysock),
            }
        )
        sway = subprocess.Popen(
            ["sway", "-c", str(cfg)],
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        self.procs.append(sway)

        deadline = time.monotonic() + 10.0
        last_sway_err: str | None = None
        sway_ready = False
        while True:
            if sway.poll() is not None:
                fail(f"simulated user sway exited early (rc={sway.returncode})")
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            if self.swaysock.exists() and not self.wayland_display:
                for p in self.rt.iterdir():
                    if p.name.startswith("wayland-") and not p.name.endswith(".lock"):
                        self.wayland_display = p.name
                        break
            if self.wayland_display:
                try:
                    run_swaymsg(self.swaysock, "-t", "get_tree", timeout=min(5.0, remaining))
                    sway_ready = True
                    break
                except (
                    subprocess.CalledProcessError,
                    subprocess.TimeoutExpired,
                    json.JSONDecodeError,
                ) as err:
                    last_sway_err = str(err)
            time.sleep(0.1)
        if not self.wayland_display or not sway_ready:
            fail(f"simulated user sway failed to start (last error: {last_sway_err})")

        uenv = self.env()
        uenv["GSK_RENDERER"] = "cairo"
        host_cmd = ["foot"] if shutil.which("foot") else ["gnome-text-editor", "--new-window"]
        host_app = subprocess.Popen(
            host_cmd,
            env=uenv,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        self.procs.append(host_app)

        deadline = time.monotonic() + 15.0
        last_focus_err: str | None = None
        while True:
            if sway.poll() is not None:
                fail(f"simulated user sway exited while waiting for host window (rc={sway.returncode})")
            if host_app.poll() is not None:
                fail(f"simulated user host window ({host_cmd[0]}) exited early (rc={host_app.returncode})")
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                break
            try:
                fid = self.get_focused_window_id(timeout=min(5.0, remaining))
            except (
                subprocess.CalledProcessError,
                subprocess.TimeoutExpired,
                json.JSONDecodeError,
            ) as err:
                last_focus_err = str(err)
                time.sleep(0.15)
                continue
            if fid is not None:
                self.focused_id = fid
                break
            time.sleep(0.15)
        if self.focused_id is None:
            fail(
                f"simulated user host window ({host_cmd[0]}) never focused "
                f"(last swaymsg error: {last_focus_err})"
            )

        wl_copy_stderr = tempfile.TemporaryFile(mode="w+b")
        self._temp_logs.append(wl_copy_stderr)
        wl_copy = subprocess.Popen(
            ["wl-copy", "--foreground"],
            stdin=subprocess.PIPE,
            stdout=subprocess.DEVNULL,
            stderr=wl_copy_stderr,
            env=uenv,
        )
        assert wl_copy.stdin is not None
        wl_copy.stdin.write(self.sentinel.encode())
        wl_copy.stdin.close()
        self.procs.append(wl_copy)

        def read_wl_copy_stderr() -> str:
            wl_copy_stderr.flush()
            wl_copy_stderr.seek(0)
            return wl_copy_stderr.read().decode("utf-8", errors="replace").strip()

        got: str | None = None
        last_clip_err: str | None = None
        deadline = time.monotonic() + 10.0
        while True:
            if wl_copy.poll() is not None:
                err_out = read_wl_copy_stderr()
                fail(
                    f"wl-copy exited early (rc={wl_copy.returncode}) before user clipboard was ready"
                    + (f": {err_out}" if err_out else "")
                )
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                err_out = read_wl_copy_stderr()
                fail(
                    f"timed out waiting for user clipboard sentinel {self.sentinel!r} "
                    f"(last value={got!r}, last wl-paste error={last_clip_err!r}, "
                    f"wl-copy stderr={err_out!r})"
                )
            try:
                got = self.get_clipboard(timeout=min(5.0, remaining))
                if got == self.sentinel:
                    break
            except subprocess.CalledProcessError as err:
                stderr_txt = (err.stderr or b"").decode("utf-8", errors="replace").strip()
                last_clip_err = f"rc={err.returncode} stderr={stderr_txt!r}"
                if err.returncode != 1:
                    raise
            except subprocess.TimeoutExpired as err:
                last_clip_err = f"timeout after {err.timeout:.2f}s"
            time.sleep(0.05)
        log(
            f"Simulated user desktop ready: display={self.wayland_display} "
            f"app={host_cmd[0]} focused_window={self.focused_id} clipboard=OK"
        )

    def env(self) -> dict[str, str]:
        env = os.environ.copy()
        env["XDG_RUNTIME_DIR"] = str(self.rt)
        env["WAYLAND_DISPLAY"] = self.wayland_display or ""
        env["SWAYSOCK"] = str(self.swaysock)
        if self.dbus_address:
            env["DBUS_SESSION_BUS_ADDRESS"] = self.dbus_address
        return env

    def get_focused_window_id(self, timeout: float = 5.0) -> int | None:
        tree = run_swaymsg(self.swaysock, "-t", "get_tree", timeout=timeout)

        def walk(node: dict) -> int | None:
            if node.get("focused") and node.get("pid"):
                return int(node["id"])
            for child in node.get("nodes", []) + node.get("floating_nodes", []):
                found = walk(child)
                if found is not None:
                    return found
            return None

        return walk(tree)

    def get_clipboard(self, timeout: float = 5.0) -> str:
        out = subprocess.check_output(
            ["wl-paste", "--no-newline"],
            env=self.env(),
            stderr=subprocess.PIPE,
            timeout=timeout,
        )
        return out.decode("utf-8", errors="replace")

    def assert_untouched(self) -> None:
        fid = self.get_focused_window_id()
        if fid != self.focused_id:
            fail(f"user desktop focus changed! expected {self.focused_id}, got {fid}")
        clip = self.get_clipboard()
        if clip != self.sentinel:
            fail(f"user desktop clipboard modified! expected {self.sentinel!r}, got {clip!r}")
        log("Zero user-desktop interference verified (focus + clipboard untouched)")

    def stop(self) -> None:
        for p in reversed(self.procs):
            if p.poll() is None:
                p.terminate()
        deadline = time.monotonic() + 0.3
        for p in reversed(self.procs):
            if p.poll() is None:
                rem = max(0.0, deadline - time.monotonic())
                try:
                    p.wait(timeout=rem)
                except subprocess.TimeoutExpired:
                    pass
        for p in reversed(self.procs):
            if p.poll() is None:
                p.kill()
            try:
                p.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pass
        for fh in self._temp_logs:
            try:
                fh.close()
            except OSError:
                pass
        self._temp_logs.clear()
        shutil.rmtree(self.rt, ignore_errors=True)


class McpClient:
    """Real stdio JSON-RPC 2.0 MCP client talking to `agent-screen-linux mcp`."""

    def __init__(self, binary: Path, env: dict[str, str]) -> None:
        self._stderr_file = tempfile.TemporaryFile(mode="w+b")
        self.proc = subprocess.Popen(
            [str(binary), "mcp"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self._stderr_file,
            env=env,
        )
        self._buf = bytearray()
        self.next_id = 1

    def _read_stderr(self) -> str:
        self._stderr_file.flush()
        self._stderr_file.seek(0)
        return self._stderr_file.read().decode("utf-8", errors="replace")

    def _send(self, msg: dict) -> None:
        assert self.proc.stdin is not None
        line = json.dumps(msg) + "\n"
        self.proc.stdin.write(line.encode("utf-8"))
        self.proc.stdin.flush()

    def _readline_bounded(self, deadline: float) -> bytes | None:
        assert self.proc.stdout is not None
        fd = self.proc.stdout.fileno()
        with selectors.DefaultSelector() as sel:
            sel.register(fd, selectors.EVENT_READ)
            while True:
                nl = self._buf.find(b"\n")
                if nl != -1:
                    line = bytes(self._buf[: nl + 1])
                    del self._buf[: nl + 1]
                    return line
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    return None
                if not sel.select(remaining):
                    return None
                chunk = os.read(fd, 65536)
                if not chunk:
                    if self._buf:
                        line = bytes(self._buf)
                        self._buf.clear()
                        return line
                    return b""
                self._buf.extend(chunk)

    def _recv_id(self, req_id: int, timeout: float = 45.0) -> dict:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            line = self._readline_bounded(deadline)
            if line is None:
                fail(
                    f"MCP response timeout for id={req_id}; stderr:\n{self._read_stderr()}"
                )
            if not line:
                fail(
                    f"MCP process exited unexpectedly while waiting for id={req_id}; stderr:\n"
                    f"{self._read_stderr()}"
                )
            text = line.decode("utf-8", errors="replace").strip()
            if not text:
                continue
            msg = json.loads(text)
            if msg.get("id") == req_id:
                return msg
        fail(f"MCP response timeout for id={req_id}; stderr:\n{self._read_stderr()}")
        raise AssertionError("unreachable")

    def request(self, method: str, params: dict | None = None, timeout: float = 45.0) -> dict:
        rid = self.next_id
        self.next_id += 1
        payload: dict = {"jsonrpc": "2.0", "id": rid, "method": method}
        if params is not None:
            payload["params"] = params
        self._send(payload)
        resp = self._recv_id(rid, timeout=timeout)
        if "error" in resp:
            fail(f"MCP JSON-RPC error on {method}: {resp['error']}")
        return resp["result"]

    def notify(self, method: str, params: dict | None = None) -> None:
        payload: dict = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            payload["params"] = params
        self._send(payload)

    def initialize(self) -> None:
        res = self.request(
            "initialize",
            {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "linux-e2e-verifier", "version": "0.1.0"},
            },
        )
        self.notify("notifications/initialized")
        log(f"MCP initialized: server={res.get('serverInfo')}")

    def call_tool(
        self, name: str, arguments: dict | None = None, allow_error: bool = False
    ) -> dict:
        res = self.request("tools/call", {"name": name, "arguments": arguments or {}})
        if res.get("isError") and not allow_error:
            fail(f"MCP tool {name} returned isError=True: {res}")
        return res

    def close(self) -> None:
        if self.proc.stdin:
            try:
                self.proc.stdin.close()
            except OSError:
                pass
        try:
            self.proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.proc.kill()
        finally:
            self._stderr_file.close()


def extract_text(tool_result: dict) -> str:
    return "\n".join(
        item.get("text", "")
        for item in tool_result.get("content", [])
        if item.get("type") == "text"
    )


def extract_image(tool_result: dict) -> bytes | None:
    for item in tool_result.get("content", []):
        if item.get("type") == "image":
            return base64.b64decode(item["data"])
    return None


def mcp_list_windows(mcp: McpClient, display_id: int) -> list[dict]:
    res = mcp.call_tool("list_windows", {"display_id": display_id})
    data = json.loads(extract_text(res))
    return list(data.get("windows", []))
