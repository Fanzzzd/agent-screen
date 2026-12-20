---
default: minor
---

Agent Screen now includes Linux Beta (`agent-screen-linux`). Each Agent Display runs inside an isolated headless Wayland compositor (`sway`) with private D-Bus and AT-SPI2 buses, keeping your pointer, keyboard focus, and clipboard untouched on GNOME, KDE Plasma, Sway, Hyprland, and X11.

- **Daemon, MCP, and Web Preview:** Run `agent-screen-linux` (or `--headless`) alongside `agent-screen-linux mcp` to create displays, launch native Wayland/XWayland apps in isolated profiles, capture screenshots, send virtual input, inspect and act on AT-SPI2 elements, wait for UI changes, and view displays read-only in a browser.
- **Desktop shell:** The GPUI Desktop Viewer streams live frames and supports Takeover with serialized pointer/keyboard forwarding and bidirectional clipboard sync. On Wayland compositors with `zwlr_layer_shell_v1`, a non-focusing Peek overlay surfaces active displays and Help Requests; tray icons integrate via `StatusNotifierItem` with graceful fallback when unavailable.
- **Automated Linux E2E and documentation:** Added `tests/linux-e2e/` (also run headlessly with Mesa `lavapipe` in Linux CI) and setup/limits documentation in `docs/linux.md`.
