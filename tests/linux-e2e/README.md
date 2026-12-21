# Linux Beta End-to-End Suite

Automated verification for `apps/linux` (`agent-screen-linux`) running against real headless Sway compositors, private D-Bus/AT-SPI2 buses, isolated Wayland clipboards, and Mesa `lavapipe` software Vulkan.

## Prerequisites

Ubuntu 24.04 / 26.04 runtime packages:

```sh
sudo apt-get install -y --no-install-recommends \
  sway xwayland dbus-daemon wl-clipboard at-spi2-core \
  gnome-text-editor mesa-vulkan-drivers fonts-dejavu-core x11-utils
```

Build the Linux binary first:

```sh
cargo build -p agent-screen-linux --locked
```

## Running

```sh
# Headless CI tier (isolated user desktop, MCP, Web Preview, GTK4 + AT-SPI2,
# UTF-8 typing, Takeover cancellation, double-SIGKILL crash recovery):
python3 tests/linux-e2e/run_e2e.py --tier ci

# Headless CI tier + GPUI 0.3 / Mesa lavapipe UI smoke (LayerShell Peek zero
# focus theft + Viewer live frame streaming):
python3 tests/linux-e2e/run_e2e.py --tier ci --with-ui-smoke

# Full local tier (includes kwrite, code, firefox when installed + UI smoke):
python3 tests/linux-e2e/run_e2e.py --tier full

# Standalone GPUI desktop shell smoke:
python3 tests/linux-e2e/run_ui_smoke.py
```

Pass `--bin /path/to/agent-screen-linux` (or set `AGENT_SCREEN_LINUX_BIN`) if you built into a custom `CARGO_TARGET_DIR`.
