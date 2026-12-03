# ADR 0029: Connected phone screens

## Context

Agents working on mobile apps or phone-only flows (testing Android/iOS builds, mobile webviews, or phone apps) previously had no way to operate a connected phone through Agent Screen. Users want agents to see and drive connected phones with the same model they already trust for Mac displays: background input that never steals the Mac's cursor or keyboard, live tiles in Peek, interactive viewing and Takeover in the Viewer, and approval through the menu bar Help Card governed by Autonomy Mode.

## Decision

### 1. Parallel domain model, unified UI

Virtual macOS displays remain exclusively in `Core.displays` (`DisplayId`, ColorSync serials, AeroSpace guard, Spares). Connected phones live in a parallel registry `Core.phones: agent_screen_model::phone::Phones` keyed by a stable string `PhoneId` (`android:<serial>`, `ios-usb:<udid>`, `ios-mirroring:<id>`, `ios-sim:<udid>`). Peek, the Viewer, and the Help Card render phones beside Agent Displays using a shared live `CVPixelBuffer` (420f NV12 IOSurface) pipeline (`phone::stream::PhoneStreams`).

### 2. Four phone backends, all background

| Backend | Platform | Discovery | Capture | Input | UI Tree |
| --- | --- | --- | --- | --- | --- |
| ADB | Android (USB, wireless TCP/IP, Emulator) | `adb devices -l` | `adb exec-out screencap -p` | `adb shell input ...`, `am`/`monkey` | `uiautomator dump` |
| WebDriverAgent (WDA) | Physical iOS over USB | `idevice_id -l` + `ideviceinfo` | WDA `/screenshot` over managed `iproxy` | WDA touch/swipe/keys/apps HTTP API | WDA `/source` XML |
| iPhone Mirroring | iPhone via macOS Continuity | `com.apple.ScreenContinuity` window | ScreenCaptureKit window capture | SkyLight `SLEventPostToPid` (ADR 0001) | Vision/screenshot fallback |
| Xcode iOS Simulator | Booted iOS Simulators | `xcrun simctl list devices booted -j` | `xcrun simctl io screenshot` | SkyLight `SLEventPostToPid` to `Simulator.app` | Vision/screenshot fallback |

None of the backends warps the user's cursor, activates an app, or raises a window on the user's Mac screen. ADB and USB WDA work without macOS Screen Recording or Accessibility grants, so phone control socket methods bypass `needs_permissions`.

### 3. Access control and Takeover

Attaching an agent session to a phone runs `agent_screen_model::phone::decide_access`:

- A phone another Agent Session holds, or a Kept phone the user previously disconnected or declined, always asks via the menu bar Help Card unless the user gave an explicit `user_instruction` in chat.
- A physical phone asks on first attachment in `Ask` mode and in `Auto` mode (unless the user's hands are At Rest or `user_instruction` is provided). Simulators and emulators attach immediately in `Auto` and `YOLO`.
- Clicking, dragging, scrolling, typing, pressing a hardware button, or clicking **Take Over** in the phone Viewer starts a **Takeover**: every agent input call fails with `TAKEOVER_ACTIVE` until the user clicks **Let … Continue** or relays an explicit `user_instruction` through `phone_control`.

### 4. Dedicated MCP tools

Seven tools expose phone control over the existing NDJSON control socket without overloading macOS display tools:

- `list_phones` (upfront)
- `connect_phone` (upfront)
- `disconnect_phone`
- `phone_action` (screenshot, tap, double_tap, long_press, swipe, scroll, type, key, launch_app, terminate_app, open_url, list_apps, wait)
- `phone_ui_tree` (numbered accessibility tree normalized from Android `uiautomator` or iOS WDA XML)
- `phone_act_on_element` (tap, double_tap, long_press, set_text, read_text by element number)
- `phone_control` (wait for Takeover hand-back, request_help, request_control, or relay explicit user_instruction)

## Consequences

- Virtual display invariants (ColorSync budgets, parking, AeroSpace isolation, Spare reuse) are untouched.
- Pure rules (access decisions, Viewer coordinate mapping, tap/long-press/swipe gesture classification, scroll-to-swipe translation, XML UI tree normalization) live in `crates/model/src/phone.rs` and `crates/model/src/phone_tree.rs` and run in headless unit tests on Linux and macOS.
- Phone Viewer frames decode PNG screenshots to IOSurface-backed 420f `CVPixelBuffer` off the main thread and reuse GPUI's native `surface` path, polling only while Peek or the Viewer subscribes.
