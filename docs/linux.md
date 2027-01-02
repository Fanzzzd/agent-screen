# Agent Screen for Linux (Beta)

Agent Screen Linux Beta gives every agent its own isolated headless Wayland display (`sway`) on GNOME, KDE Plasma, Sway, Hyprland, or X11 desktops. Agents click, type, inspect accessibility trees, and launch GUI apps inside their display without moving your pointer, taking keyboard focus, or touching your clipboard.

## Supported environments

- **Wayland desktops:** Sway, Hyprland, KDE Plasma, and GNOME.
- **X11 desktops:** Supported for the daemon, Web Preview, and GPUI Desktop Viewer. The floating Peek overlay is disabled on X11 because X11 maps layer-shell surfaces as managed windows that can steal focus.
- **Headless servers / CI:** Pass `--headless` (or run with no host `WAYLAND_DISPLAY` / `DISPLAY`) to run the daemon, MCP server, and loopback Web Preview without opening desktop UI windows.

## Prerequisites

### Runtime packages

- `sway` (headless Wayland compositor per Agent Display)
- `dbus-daemon` (isolated per-display session and AT-SPI2 buses)
- `at-spi2-core` (`at-spi2-registryd` for `get_window_state` and `act_on_element`)
- `wl-clipboard` (`wl-copy` / `wl-paste` for Takeover clipboard sync and UTF-8 typing fallback)
- `xwayland` and `x11-utils` (`xprop`) for X11 apps and Electron apps running under XWayland

### Ubuntu / Debian

```sh
# Runtime dependencies
sudo apt-get install -y \
  sway xwayland dbus-daemon at-spi2-core wl-clipboard x11-utils

# Build dependencies (for compiling from source)
sudo apt-get install -y \
  pkg-config libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libxcb1-dev libxcb-xkb-dev libfontconfig1-dev libvulkan-dev
```

### Fedora

```sh
# Runtime dependencies
sudo dnf install -y \
  sway xorg-x11-server-Xwayland dbus-daemon at-spi2-core wl-clipboard xprop

# Build dependencies
sudo dnf install -y \
  pkgconf-pkg-config wayland-devel libxkbcommon-devel libxkbcommon-x11-devel \
  libxcb-devel fontconfig-devel vulkan-loader-devel
```

### Arch Linux

```sh
# Runtime dependencies
sudo pacman -S --needed \
  sway xorg-xwayland dbus at-spi2-core wl-clipboard xorg-xprop

# Build dependencies
sudo pacman -S --needed \
  pkgconf wayland libxkbcommon libxkbcommon-x11 libxcb fontconfig vulkan-headers
```

## Build and run

Build with the workspace Rust toolchain pinned in [rust-toolchain.toml](../rust-toolchain.toml):

```sh
cargo build -p agent-screen-linux --release
```

The binary is `target/release/agent-screen-linux`.

### Add Agent Screen to the applications menu

Run `apps/linux/scripts/install-desktop.sh` from the repository root after the release build. It requires Python 3 and installs the binary in `~/.local/bin`, plus a launcher and the macOS artwork under `$XDG_DATA_HOME` (default `~/.local/share`). You can pass the path to another build as the first argument. With the downloaded `.tar.gz`, run `./install-desktop.sh` from the extracted folder instead.

The launcher starts Agent Screen with the Viewer open. If you close the Viewer, launch Agent Screen again to reopen it in the same desktop session. This works without a tray through the host session D-Bus. A headless daemon has no Viewer to reopen. Drag the title to move the window and drag its edges to resize it. The compositor decides how tiled windows move and resize.

### Start the daemon

```sh
# Desktop mode (GPUI Desktop Viewer, Wayland Peek overlay, StatusNotifierItem tray, Web Preview)
./target/release/agent-screen-linux

# Open the Desktop Viewer window immediately on startup
./target/release/agent-screen-linux --open-viewer

# Headless mode (daemon + loopback Web Preview only; no desktop windows)
./target/release/agent-screen-linux --headless
```

To inspect runtime status and detected displays:

```sh
./target/release/agent-screen-linux diagnostics
```

### Connect an MCP client

Register `agent-screen-linux mcp` as a stdio MCP server in your client.

For JSON-configured clients (such as `~/.claude.json` or `.mcp.json`):

```json
{
  "mcpServers": {
    "agent-screen": {
      "command": "/path/to/target/release/agent-screen-linux",
      "args": ["mcp"]
    }
  }
}
```

For Codex (`~/.codex/config.toml`):

```toml
[mcp_servers.agent-screen]
command = "/path/to/target/release/agent-screen-linux"
args = ["mcp"]
```

Every MCP tool call connects over the user-owned Unix control socket (`$XDG_RUNTIME_DIR/agent-screen/control.sock`, mode `0600`) to the running `agent-screen-linux` daemon. Set `AGENTSCREEN_INSTANCE=<name>` on both the daemon and MCP client to isolate multiple instances.

## How it works

- **Per-display isolation:** Each `create_display` starts a dedicated headless `sway` compositor (`WLR_BACKENDS=headless`, `WLR_LIBINPUT_NO_DEVICES=1`) with its own `WAYLAND_DISPLAY`, optional XWayland `DISPLAY`, private D-Bus session bus, private AT-SPI2 bus, and isolated browser/Electron profile directories (`--user-data-dir` for Chromium/VS Code, `-profile` for Firefox).
- **Direct virtual input and capture:** Agent actions go straight to the display's Wayland compositor via `zwlr_virtual_pointer_manager_v1` and `zwp_virtual_keyboard_manager_v1`. Screenshots and live frames use `zwlr_screencopy_manager_v1` (with `ext-image-copy-capture-v1` support when available).
- **Accessibility:** `get_window_state`, `act_on_element`, and `wait_for_change` query the display's private AT-SPI2 bus (`zbus`) so agent trees never see or affect your host desktop windows.
- **Peek and Viewer.** Click the tray icon to see live display thumbnails. Select a thumbnail to open its Viewer. The up arrow returns to Peek without ending the display or handing back control. On Wayland compositors with layer-shell support, a small status panel also opens Peek. When an agent requests help, the panel opens that display directly.
- **Takeover.** Choose **Take Over** to pause agent input. A help request pauses the agent and shows **Needs your help**. Clicking the live picture takes over and sends that click. Once you take over, withdrawing the request leaves you in control. The Viewer ignores picture input while waiting for the first frame. The two clipboard buttons copy text between the display and your computer. Choose **Let … Continue** to return control. The close button asks for confirmation before ending the display.
- **Loopback Web Preview:** Every display is also viewable read-only in a browser through the authenticated loopback URL returned by `create_display` (with strict CSP and no third-party origins).
- **Crash recovery:** When systemd user scopes are available, displays launch inside `systemd-run --user --scope` and register in the live ledger so surviving displays can be recovered and re-adopted across daemon restarts without stranding orphan compositors.

## Beta known limits

- **No moving host windows (`window_access`):** Wayland does not let a running client move between compositors, so `window_access` returns an explicit refusal. Launch apps inside the Agent Display with `launch_app` instead.
- **No User Display or Phone Screens (`use_display`):** User Display control and USB/Mirroring Phone Screens remain macOS-only in Linux Beta.
- **No `input_queue`:** Every Linux Agent Display already receives isolated virtual input without touching your seat, so `input_queue` is not used.
- **No `record_display` or `file_report`:** Screen recording and automated GitHub issue filing are not yet implemented in Linux Beta (`report_context` and `get_diagnostics` work).
- **GNOME tray and Peek:** Vanilla GNOME does not provide `zwlr_layer_shell_v1` (Peek degrades gracefully without failing) and requires an AppIndicator extension for `StatusNotifierItem` tray icons. Use the GPUI Desktop Viewer (`--open-viewer`) or Web Preview on vanilla GNOME.
- **X11 Peek disabled:** On X11 hosts, the Peek overlay stays disabled to guarantee zero focus theft.
- **Not an OS security sandbox:** Agent Displays isolate input, focus, clipboard, accessibility trees, and browser profiles, but launched apps still run under your Linux user account with access to your filesystem and network.

## Automated verification

See [tests/linux-e2e/README.md](../tests/linux-e2e/README.md) for the automated headless and GPUI `lavapipe` E2E suite run on Linux machines and in GitHub Actions CI.
