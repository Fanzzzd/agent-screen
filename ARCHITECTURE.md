# Architecture & Feature Map

Agent Screen splits cleanly into four workspace layers:

- `crates/model/` — OS-free domain rules and state machines (displays, windows, Input Queue coordinator, Window Turn, Autonomy Mode, Takeover, Peek, arrangement, reports). Always put pure rules and unit tests here.
- `crates/store/` — SQLite persistence and HMAC-sealed records (`db`/`part`, `dump`, `seal`, `records`, ADR 0035 / ADR 0036).
- `crates/mcp/` — Stdio pipe (`AgentScreen mcp`), MCP host, tool schemas/dispatch (`src/tools/`), and client installer (`src/install/`).
- `apps/macos/` — macOS GPUI app:
  - `src/core/` — shared `Core` entity (display handles, spares, reparking, handover returns, phones).
  - `src/mac/` — macOS OS bridges (SkyLight, CoreGraphics, Accessibility, AppKit, ScreenCaptureKit, VideoToolbox, DevTools).
  - `src/control/` — NDJSON control socket server (`server/`), agent tool dispatch (`agent/`), debug hooks (`debug/`), and shared-app/turn helpers.
  - `src/ui/` — GPUI UI surfaces (`kit/`, `cards/`, `displays/`, `peek/`, `setup/`, `stream/`, `shell/`, `viewer.rs`).
  - `src/web/` — Read-only loopback Web Preview server (ADR 0019).
  - `src/phone/` — Connected Phone Screens (Android ADB/scrcpy, iOS USB/WDA/Mirroring/Simulator, ADR 0033).

## Layer Rules

`.github/scripts/check-architecture.py` enforces these in CI.

- Crates: `model` <- `store` <- `mcp` <- `apps/macos`; `colorsync` stands alone; `tests/e2e` uses `model` and `store` only. `model` takes no OS, I/O, database, or async-runtime crate (`MODEL_FORBIDDEN_CRATES`). `model`, `store` and `mcp` take no macOS binding crate (`objc2*`, `gpui*`, `core-*`, …).
- App modules, lowest first: OS bridges (`mac/`, `phone/`) <- services (`web/`, `loan/`, root files such as `state.rs`, `lifecycle.rs`, `autonomy.rs`) <- runtime (`core/` <- production `control/`, plus `transit.rs`) <- `ui/` <- `control/debug/` (ADR 0036 test-only UI inspection and preview hooks). Lower layers notify higher layers through callbacks registered in `main.rs` (`core/hooks.rs`, `control/ui_bridge.rs`). Zero legacy upward references remain (`.config/architecture-ratchet.txt` is empty).

## Feature-to-Folder Map

Use `CONTEXT.md` for domain terminology and this table to jump straight to the right folders for a task:

| Feature (`CONTEXT.md`) | Pure model (`crates/model/src/`) | macOS bridge (`apps/macos/src/mac/`) | Control & runtime (`apps/macos/src/`) | UI surface (`apps/macos/src/ui/`) |
| --- | --- | --- | --- | --- |
| **Agent Display, Spare, Arrangement** | `model/`, `arrangement/`, `landing/`, `spares.rs`, `budget.rs`, `connect_policy.rs`, `ended.rs` | `display/`, `cg/`, `colorsync.rs`, `cursor_guard.rs`, `spaces.rs` | `core/{mod,lifecycle,spares,repark}.rs`, `control/agent/displays/`, `park_side.rs`, `lifecycle.rs` | `displays/`, `shell/{events,spaces,regather}.rs` |
| **User Display (ADR 0032)** | `physical_display.rs`, `direct_input/` | `cg/windows.rs`, `real_input/direct.rs` | `control/agent/user_display.rs`, `loan/direct.rs` | `shell/autonomy.rs` |
| **Windows, Placement, Recovery, Transit** | `placement.rs`, `launch/`, `new_window/`, `held/`, `regather/`, `bring_out.rs`, `transit.rs`, `claims.rs`, `alerts.rs` | `windows/`, `app/`, `catch/`, `aerospace/`, `alerts.rs`, `claims.rs` | `control/agent/{windows,launch}/`, `core/handover.rs`, `transit.rs`, `dismissal.rs` | `window_picker.rs`, `shell/{handover,transit,dismissal,regather,aerospace}.rs` |
| **Window Access & Window Turn** | `window_turn/`, `access.rs`, `returns.rs`, `session.rs` | `app_turn.rs` | `control/agent/access/`, `control/turn/` | `cards/help/`, `shell/requests.rs` |
| **Agent Input, Elements & Shared App** | `shared_app/`, `tree.rs`, `numbers.rs`, `watch.rs`, `keychord.rs`, `typing.rs`, `scroll.rs`, `menu_press.rs`, `open_menu.rs`, `substitute.rs` | `input/`, `ax/` (`guarded.rs` App Turn seam), `shared_app/`, `devtools/`, `popups.rs`, `key_hold.rs` | `control/agent/{input,elements}/`, `control/shared_app/`, `control/values/`, `control/front_{hold,queue}.rs` | `pointer.rs` |
| **Input Queue, Input Loan & Autonomy Mode** | `input_queue/` (`coordinator/` behind `Gate`), `autonomy/`, `glow.rs`, `screen_edge/`, `real_click/`, `real_drag.rs`, `popup_hold/`, `user_activity.rs`, `front_hold.rs` | `real_input/`, `armed_hold/`, `native/glow.rs`, `activity.rs`, `hotkey.rs` | `autonomy.rs`, `loan/`, `control/agent/queue/` | `cards/help/queue/`, `input_bar.rs`, `shell/{input_queue,input_grants,glow,autonomy}.rs` |
| **Input Method & Keyboard Borrow** | `ime.rs`, `viewer_keys.rs` | `ime/`, `viewer_input/ime_bridge.rs` | `control/agent/input/keyboard_borrow.rs` | `viewer.rs` |
| **Takeover, Done Signal & Cards** | `request/`, `takeover_end/`, `card.rs` | `notify.rs` | `control/agent/takeover.rs` | `kit/`, `cards/{help,crash,report,resumed,update}`, `reply_field.rs`, `shell/{cards,cards_status,requests}.rs` |
| **Peek, Viewer & Live Frames** | `peek.rs`, `viewer_press.rs`, `passthrough/`, `pointer_geometry.rs`, `display_picture.rs` | `viewer_input/`, `capture.rs`, `screenshot/`, `click_diagnostics.rs`, `menubar.rs` | `control/agent/screenshot.rs` | `peek/`, `stream/`, `viewer.rs`, `status.rs`, `shell/{peek,peek_state,viewer_ops}.rs` |
| **Web Preview (ADR 0019)** | `web_preview.rs` | `screenshot/` | `web/{mod,feed,encode,http}.rs` | — |
| **Recording** | `recording_playback.rs` | `recording/`, `mux.rs`, `playback.rs` | `control/agent/screenshot.rs` | `recordings.rs` |
| **Settings, Setup, Notes, Reports & Updates** | `settings.rs`, `app_notes.rs`, `report/`, `crash.rs`, `uc/`, `update.rs`, `assist.rs`, `location.rs`, `wallpaper.rs` | `permissions.rs`, `assist.rs`, `uc.rs`, `update.rs`, `relocate.rs`, `keychain.rs` | `state.rs`, `app_notes.rs`, `control/app_notes.rs`, `reports.rs`, `crash.rs`, `logger.rs` | `setup/`, `cards/{crash,report,update}.rs`, `shell/{setup,setup_clients,setup_permissions}.rs` |
| **Phone Screens (ADR 0033)** | `phone.rs`, `phone_tree.rs`, `scrcpy.rs`, `display_policy.rs` | `native/` (`ProcSocket.m`, `VideoDecoder.m`) | `phone/`, `control/phone/`, `core/phones.rs` | `device_card.rs`, `peek/phone_tile.rs`, `cards/help/phone.rs`, `shell/phone/` |
| **MCP Pipe & Tools** | `mcp_process.rs`, `diagnostics.rs` | — | `crates/mcp/src/{pipe,host,tools,install,ledger,report}/` | — |

## Module Conventions

- **800-line ceiling**: every source file outside `vendor/` must stay at or below 800 lines (`.github/scripts/check-file-lines.py`).
- **One feature, one folder**: group related state, logic, and tests inside a module directory (`mod.rs` as the narrow interface, private/crate-internal submodules, no `#[path]` test includes).
- **Explicit dependencies, no silent fallbacks**: pass OS/policy adapters explicitly (like `input_queue::Gate`), decode production control parameters through sealed `Args` in `control/agent/wire/` (and debug parameters with `DebugArgs::require_str` / `require_int`), and surface errors rather than mapping failures to empty defaults.
- **Keep `tests/e2e/src/select/paths.rs` in sync**: every source file or folder maps to its e2e test areas (`select::tests::every_source_file_is_mapped`).
