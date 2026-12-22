"""A pointer device for a wlroots compositor, over zwlr_virtual_pointer_v1."""

from __future__ import annotations

import os
import socket
import struct
from pathlib import Path

DISPLAY, REGISTRY, CALLBACK, MANAGER, POINTER = 1, 2, 3, 4, 5
WHEEL_STEP = 15


def _string(value: str) -> bytes:
    data = value.encode() + b"\0"
    return struct.pack("=I", len(data)) + data + b"\0" * (-len(data) % 4)


class VirtualPointer:
    """The pointer exists until `close`; clients need a moment to bind it."""

    def __init__(self, env: dict[str, str]) -> None:
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(5)
        self.sock.connect(str(Path(env["XDG_RUNTIME_DIR"]) / env["WAYLAND_DISPLAY"]))
        self._send(DISPLAY, 1, struct.pack("=I", REGISTRY))
        self._send(DISPLAY, 0, struct.pack("=I", CALLBACK))
        name = self._find_global("zwlr_virtual_pointer_manager_v1")
        interface = _string("zwlr_virtual_pointer_manager_v1")
        self._send(
            REGISTRY, 0, struct.pack("=I", name) + interface + struct.pack("=II", 1, MANAGER)
        )
        self._send(MANAGER, 0, struct.pack("=II", 0, POINTER))

    def _send(self, target: int, opcode: int, body: bytes = b"") -> None:
        self.sock.sendall(struct.pack("=II", target, (8 + len(body)) << 16 | opcode) + body)

    def _read(self, size: int) -> bytes:
        data = b""
        while len(data) < size:
            chunk = self.sock.recv(size - len(data))
            if not chunk:
                raise ConnectionError("compositor closed the connection")
            data += chunk
        return data

    def _find_global(self, wanted: str) -> int:
        found = None
        while True:
            target, head = struct.unpack("=II", self._read(8))
            body = self._read((head >> 16) - 8)
            if target == CALLBACK:
                break
            if target == REGISTRY and head & 0xFFFF == 0:
                name, length = struct.unpack_from("=II", body)
                if body[8 : 8 + length - 1].decode() == wanted:
                    found = name
        if found is None:
            raise RuntimeError(f"compositor does not offer {wanted}")
        return found

    def move(self, x: int, y: int, width: int, height: int) -> None:
        self._send(POINTER, 1, struct.pack("=IIIII", self._now(), x, y, width, height))
        self._send(POINTER, 4)

    def scroll_down(self) -> None:
        self._send(POINTER, 5, struct.pack("=I", 0))
        self._send(POINTER, 7, struct.pack("=IIii", self._now(), 0, WHEEL_STEP * 256, 1))
        self._send(POINTER, 4)

    def close(self) -> None:
        self.sock.close()

    @staticmethod
    def _now() -> int:
        return int(os.times().elapsed * 1000) & 0xFFFFFFFF
