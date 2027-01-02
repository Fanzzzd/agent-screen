# Agent Screen for Windows (Beta)

Agent Screen for Windows gives each MCP agent session a dedicated off-screen virtual display on Windows 10/11 x64 while leaving your pointer, keyboard, and foreground focus on your own desktop.

## Requirements

- Windows 10 (2004 or later) or Windows 11 on `x86_64`
- Direct3D 11 capable GPU (used by GPUI 0.3 and Windows Graphics Capture)
- `SudoVDA` Indirect Display Driver (IDD) installed for virtual displays
- Rust MSVC toolchain (`x86_64-pc-windows-msvc`) and Windows SDK (`fxc.exe`, `rc.exe`) if building from source

## Architecture

`apps/windows` shares `crates/model`, `crates/store`, and `crates/mcp` with the macOS app and layers Windows-specific subsystems strictly from bottom to top:

- `win/`: OS bridges (`SudoVDA` IOCTL, CCD `QueryDisplayConfig`/`SetDisplayConfig` parking, WGC + D3D11 capture, DPAPI sealing, Named Pipe DACL security, UI Automation, Win32 `PostMessageW`, guarded `SendInput`, `WH_MOUSE_LL` cursor guard, and non-activating popup + `Shell_NotifyIconW` tray helpers).
- `core/`: Display registry, live CCD isolation checks (rejects primary, cloned, or overlapping displays), `SudoVDA` watchdog heartbeat, Takeover enforcement, Input Queue, and sealed Autonomy Mode state.
- `control/`: Windows Named Pipe server (`\\.\pipe\agent-screen-control-<user>`) with `reject_remote_clients` and current-user DACL speaking both v2 MCP pipe and v1 NDJSON protocols.
- `ui/`: GPUI 0.3 desktop shell (`Peek`, `Viewer`, `Approvals`, `Setup & Diagnostics`) plus a floating non-activating Input Queue approval popup (`WS_EX_NOACTIVATE` and `WM_MOUSEACTIVATE -> MA_NOACTIVATE`).
- `cli/`: Single-binary CLI (`ui`, `serve`, `mcp`, `diagnostics`, `state`).

## Installing SudoVDA (Test Signing)

Unsigned or test-signed `SudoVDA` builds require Windows Test Signing until EV/WHQL signing is in place. Run the helper script from an elevated Administrator PowerShell prompt. In the downloaded zip, this script and `uninstall-sudovda.ps1` are in `.\scripts\` instead of `.\apps\windows\scripts\`:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\apps\windows\scripts\install-sudovda.ps1 `
    -DriverInf C:\path\to\SudoVDA\SudoVDA.inf `
    -Certificate C:\path\to\SudoVDA\SudoVDA.cer `
    -EnableTestSigning
```

Reboot Windows after enabling Test Signing, then verify driver and capture readiness:

```powershell
agent-screen-windows.exe diagnostics --json
```

Confirm `"sudovdaAvailable": true` and `"capture": { "wgc_supported": true }` in the JSON output.

## Running and Packaging

Build from source on Windows x64:

```powershell
cargo build --release --locked -p agent-screen-windows
```

Package a versioned zip archive and SHA-256 checksum into `dist/`:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\apps\windows\scripts\package-beta.ps1
```

The window, tray and executable properties show **Agent Screen**. The executable keeps its existing name for scripts and MCP clients. To add a Start menu entry, extract the archive into its permanent folder and run this command there. The shortcut uses the icon embedded in the executable. Launching it again brings back the existing panel, including after you hide it in the tray.

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\install-shortcut.ps1
```

Launch modes:

- `agent-screen-windows.exe` or `agent-screen-windows.exe ui [--tab peek|viewer|approvals|setup]`: starts the Named Pipe control daemon and opens the GPUI desktop shell and system tray icon.
- `agent-screen-windows.exe serve`: runs the headless Named Pipe control daemon without opening a window.
- `agent-screen-windows.exe mcp install`: registers `agent-screen-windows.exe mcp` with detected MCP clients.
- `agent-screen-windows.exe diagnostics --json`: inspects driver, WGC, pipe, and watchdog health without starting the daemon.
- `agent-screen-windows.exe state dump`: prints SQLite store state and seal health.

## Input Hierarchy and Security Boundaries

Windows agent actions follow a three-tier delivery order so background delivery runs first and foreground input always passes through explicit user policy:

1. **UI Automation (UIA)**: `get_window_state` and `act_on_element` read control trees and invoke patterns in the background. Classic Win32 and Windows Forms controls are clicked and filled with window messages, and focused with `SetFocus` from a thread that shares the app's input state for that moment, because UI Automation would bring their window to your front. Password fields are redacted and blocked unless unrestricted mode is enabled.
2. **Win32 `PostMessageW`**: Clicks, drags, scrolls, typing and shortcuts go to the control under the pointer or with keyboard focus, without moving the cursor. A few apps, such as Edge, bring themselves to the front when they get input. Agent Screen then puts your window back, usually within 30 ms, and keys you type in that moment go to the app. It keeps watching for a second after the input. If you click elsewhere or press Alt or the Windows key meanwhile, or Windows refuses, the app stays in front. Title bars, borders, window buttons and scroll bars work too. Two cases return an error instead: menu bars, which follow the real pointer (use `act_on_element` or `real_input`), and clicks or keys to an app while you work in another window that shares its thread. Moving or resizing stops at the edge of the Agent Display, and a button an agent holds is let go when you take over, take the window back or the display closes.
3. **Guarded `SendInput` (Input Loans)**: Actions marked `real_input` or requiring global modifiers wait in the Input Queue under your sealed Autonomy Mode (`Ask`, `Auto`, or `YOLO`). During a loan, foreground ownership is verified before injection, injected keys/buttons are tracked by an RAII release guard, and the `WH_MOUSE_LL` cursor guard pauses only for the loan window.

Additional boundaries enforced on Windows:

- **UIPI elevation boundary**: Elevated (Administrator) target windows are rejected fail-closed; agents cannot send input or inspect UIA across integrity levels and must ask the user via Takeover or `request_help`.
- **Protected Apps**: Built-in and user-configured protected processes (and windows whose process image cannot be resolved) fail closed for background semantic/pointer actions and require explicit user approval or unrestricted mode.
- **Peek and Viewer.** Open Peek from the tray and select a thumbnail. Drag the Viewer by its title. The up arrow returns to Peek. The Viewer’s close button asks before ending the display. The close button in Peek hides the panel while the tray and active sessions keep running. Approvals and Settings are beside the thumbnails.
- **Give and Take Back.** Choose **Give** and select a visible desktop window to move it onto the Agent Display. The agent can see and operate that window. Minimized, elevated and protected windows are excluded. Choose **Take Back** to return a window. After the move, Agent Screen clears pending foreground input requests for that display. Agents must request those actions again. Agent Screen remembers the original bounds of windows you give it and tries to restore them when the display ends or the session disconnects. If the original monitor is unavailable, it uses the primary monitor.
- **Takeover.** The Windows Viewer is read-only. Choose **Pause Input** to block agent input and element changes on this display. Live pictures and screenshots continue. Choose **Let … Continue** to resume. The agent must ask again for an input loan that was interrupted. In Ask that needs your approval; in Auto or YOLO Agent Screen may allow it under that mode's rules.
- **DPAPI sealed settings**: Autonomy Mode and opt-in switches are sealed in SQLite using Windows DPAPI (`CryptProtectData` / `CryptUnprotectData`), preventing scripts from elevating permissions directly in the database file.

## Known Beta Limits

- **Live Windows host soak**: `SudoVDA` IOCTL, CCD virtual display parking, WGC D3D11 frame capture, UIA live trees, DPAPI sealing, Named Pipe DACL isolation, GPUI 0.3 Direct3D11 rendering, and clean uninstall have been verified inside a live Windows 11 24H2 VM; multi-GPU and bare-metal Windows 10/11 hardware soak testing remains part of the Beta checklist.
- **Driver Test Signing**: Beta testing requires `SudoVDA` Test Signing (which conflicts with UEFI Secure Boot on most machines) until a WHQL-signed driver package is distributed.
- **Platform scope**: Phone Screens (Android/iOS), AeroSpace integration, Sparkle updates, and MP4 recording remain macOS-only in this Beta.

## Clean Uninstall

To remove `SudoVDA`, disable Test Signing, and clear `%LOCALAPPDATA%\Agent Screen`, run from an elevated Administrator PowerShell prompt:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\apps\windows\scripts\uninstall-sudovda.ps1 -DisableTestSigning -PurgeState
```

Reboot Windows after disabling Test Signing.
