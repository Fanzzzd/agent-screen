# Architecture

Agent Screen is a Cargo workspace:

- `crates/model/`: OS-free domain rules and state machines (displays, windows, Input Queue, Window Turn, Autonomy Mode, Takeover, Peek, arrangement, reports). Put pure rules and their unit tests here.
- `crates/store/`: SQLite persistence and sealed records (`part`, `records`, `dump`, `seal`, `migration`).
- `crates/mcp/`: the stdio pipe (`AgentScreen mcp`), MCP host, wire protocol (`src/protocol/`), the app's end of a control connection (`src/serve.rs`), Web Preview's HTTP (`src/preview_http.rs`), tool schemas and dispatch (`src/tools/`), and client installer (`src/install/`).
- `crates/ui/`: OS-agnostic GPUI 0.3 design system shared by macOS, Windows, and Linux (canonical SVG `Assets`, Light/Dark `Theme`, elevation shadows, AppKit-measured button metrics, keyboard-accessible buttons, floating card anatomy, and Settings/Shell widgets). `viewer.rs` and `peek.rs` own the Viewer page, primary action, controls and thumbnail strip across all three desktops. `desktop.rs` adapts CPU frames for Windows and Linux. `transfer.rs` supplies the Give and Take Back controls for window-capable hosts. macOS supplies CoreVideo surfaces and transitions. Platform shells own window placement and execute display actions.
- `crates/colorsync/`: the root helper that keeps ColorSync's display registry short.
- `crates/revision/`: the git commit a build comes from. Every edit rebuilds it, so only the apps depend on it.
- `vendor/gpui_renderer_metal/`: Agent Screen's patched copy of GPUI's Metal renderer (continuous superellipse corners).
- `apps/macos/`: the macOS GPUI app:
  - `src/core/`: the shared `Core` entity (display handles, spares, reparking, handover returns, phones).
  - `src/mac/`: macOS bridges (SkyLight, CoreGraphics, Accessibility, AppKit, ScreenCaptureKit, VideoToolbox, DevTools).
  - `src/control/`: NDJSON control socket server (`server/`), agent tool dispatch (`agent/`), debug hooks (`debug/`), shared-app and turn helpers.
  - `src/ui/`: GPUI surfaces (`kit/`, `cards/`, `displays/`, `peek/`, `setup/`, `stream/`, `shell/`, `viewer/`).
  - `src/web/`: the read-only loopback Web Preview server.
  - `src/phone/`: Phone Screens (Android ADB/scrcpy, iPhone USB via CoreDevice (iOS 27+), iPhone Mirroring, iOS Simulator).
  - `native/`: Objective-C shims (`SkyLight.m`, `ProcSocket.m`, `VideoDecoder.m`, `Playback.m`).
- `apps/linux/`: the Linux Beta daemon, MCP entrypoint (`agent-screen-linux mcp`), loopback Web Preview, and GPUI 0.3 desktop shell:
  - `src/core/`: `Core` display lifecycle, window tracking, Takeover state machine, crash recovery, and UI API.
  - `src/linux/`: headless `sway` compositor management, private D-Bus / AT-SPI2 buses (`zbus`), Wayland virtual input and screencopy capture, launcher with isolated profiles, clipboard bridge, and `StatusNotifierItem` (`ksni`) tray.
  - `src/control/`: Unix control socket server and `ControlMethod` dispatch.
  - `src/ui/`: GPUI Desktop Viewer (live frames, serialized Pointer/Keyboard Portal, Takeover clipboard sync) and Wayland-only `zwlr_layer_shell_v1` Peek overlay.
  - `src/web/`: the read-only loopback Web Preview server.
- `apps/windows/`: the Windows Beta daemon and GPUI 0.3 desktop app (see [docs/windows-beta.md](docs/windows-beta.md)):
  - `src/win/`: Windows OS bridges (`SudoVDA`, CCD, WGC, DPAPI, Named Pipe ACLs, UIA, Win32 input, `WH_MOUSE_LL` cursor guard, tray and non-activating popup helpers).
  - `src/core/`: shared `WindowsCore` registry, CCD isolation checks, watchdog, Takeover, Input Queue, and typed control dispatch.
  - `src/control/`: Windows Named Pipe v1/v2 control server.
  - `src/ui/`: GPUI 0.3 desktop shell (`Peek`, `Viewer`, `Approvals`, `Setup & Diagnostics`) and floating approval popup.
  - `src/cli.rs`: single-binary CLI (`ui`, `serve`, `mcp`, `diagnostics`, `state`).

## Layer rules

`.github/scripts/check-architecture.py` enforces these in CI; its messages name the fix.

- Crates: `model` <- `store` <- `mcp` <- `apps/{macos,linux,windows}`; `model` <- `ui` <- `apps/{macos,linux,windows}`; `colorsync` stands alone; `tests/e2e` uses `model` and `store` only. `model` takes no OS, I/O, database or async-runtime crate (`MODEL_TRANSITIVE_FORBIDDEN`). `model`, `store` and `mcp` take no macOS binding crate; `ui` takes no OS FFI or `gpui_platform*` crate (`UI_FORBIDDEN_CRATES`).
- App modules, lowest first:
  - `apps/macos`: OS bridges (`mac/`, `phone/`) <- services (`web/`, `loan/`, root files such as `state.rs`, `lifecycle.rs`, `autonomy.rs`) <- runtime (`core/` <- production `control/`, plus `transit.rs`) <- `ui/` <- `control/debug/`. Lower layers notify higher ones through callbacks registered in `main.rs` (`core/hooks.rs`, `control/ui_bridge.rs`).
  - `apps/windows`: OS bridges (`win/`) and `i18n.rs` <- `core/` <- `control/` <- `ui/` <- `cli.rs`.

## Core trade-offs

| Choice | Why | Rejected alternative |
| --- | --- | --- |
| Agent input goes to the target process through SkyLight | The user's pointer, keyboard and focus stay theirs while agents work | Driving the real cursor, or moving windows to the user's screen |
| One Rust binary; `AgentScreen mcp` is a pipe into the app | A client registers one path, and an update reaches every session at its next call | A separate MCP server process holding its own build and state |
| A window manager leaves Agent Displays alone through its own claims | Only the manager can stop filing windows and workspaces onto virtual displays. AeroSpace uses `ignored-monitors` or its claim file; OmniWM uses the generic `omniwm.external-claims` protocol, which Agent Screen produces and OmniWM acknowledges before dependent moves | Repairing moves after they happen, or hardcoding a tool name in the window manager |
| A root helper, run through sudo, trims ColorSync's display registry | Each display change otherwise parses every display identity macOS has seen and stalls WindowServer | Leaving the registry to grow, or asking for the password at every cleanup |
| Real input waits in a user-approved Input Queue; Autonomy Mode sets how far it runs alone | Some actions need the real pointer, and the user decides when it leaves their hands | Silent real input, or no real input at all |
| With no screen of the user's connected, the Red Glow shows on every Agent Display, and a grant ends when any display changes | A closed lid with an unlocked session is a working Mac, often watched over a remote desktop. macOS lists a sleeping screen as online, so a sleeping Mac still refuses. It also moves the user's windows onto Agent Displays, so real input needs proof that its window is the session's: `Record::proven`, for one it opened or the user handed over, or a menu its last real click opened from one (`loan::held`). Where a window is, its app, a placement, a recovery and a turn taken from another session prove nothing | Skipping the glow when there is no screen, or treating Agent Displays as the user's screens everywhere |
| A menu bar item is a `MenuPath` of titles among their siblings. The Input Loan resolves each step in the live menu bar right before it acts, and keeps no menu element between reads | Electron apps such as Figma replace their menus when a window takes focus, so an index or element read before the loan names another item or a closed menu. A title that is not unique counts only in an unchanged menu | Matching by index and title once, up front, or matching similar titles |
| Updates through Sparkle; a release ships only a commit that ran as a Nightly for 2 hours | Users get fixes without looking, and every release soaked first | Manual DMG or `brew upgrade` only |
| A separate process, the Display Holder, owns every virtual display, and keeps them only while an update restarts the app | macOS removes a display with the process that made it. Agents keep their displays, windows and browsers through an update, and a crash or a quit still removes every display | Ending and remaking the displays at each update, or a daemon that outlives the app |
| Agents' browser windows open in a separate Chrome instance on its own profile | The user's browser stays front and keeps its focus while agents click | Sharing the user's browser process, which posted clicks could not reach without taking focus |
| The Viewer Pointer Portal owns mouse input to the picture. The model associates window observations with the press that requested them. Only a settled frame within the display can change the grab offset. The macOS motion adapter reads pointer fields and writes the change between consecutive targets. The model prepares a delivery under the layout lock, then records a correction only if the system moves the pointer after that lock is released. `PointerTrail` keeps the places the hardware pointer can be, and one rule picks the place each packet left, so a correction never counts as the user's motion. A serial queue moves the cursor layer independently of Viewer frames. | A Quartz drag can include a correction newer than its timestamp. `PointerTrail` ranks the places by the device's direction, rest and reported delta, and uses the timestamp last. A delayed return must still own the same pointer turn and retry attempt. Relative HID vectors already exclude cursor warps. A window-local hit region excludes the shadow before the first event. The tap checks coverage at the input point. Workers sample other windows and look up background cursor roles after motion stops. AppKit maintains the cursor image and coordinate transform. Movement consumes only the latest position. A left press needs a real target window before delivery. | Scaling raw Quartz deltas across displays, probing every overlapping window on the tap thread, or moving the pointer on every click |
| A USB iPhone keeps one route per connection | macOS MobileDevice owns USB trust and the pairing identity. CoreDevice prepares on first use without Xcode on iOS 27 and later. Earlier versions stay unavailable over USB. Discovery, input and capture agree on the device and transport. | Probe and switch drivers on each request |
| Phone Screens are a third display kind behind `use_display` | Agents use one API, and the user keeps Peek, the Viewer and Takeover | A separate phone tool family |
| App state lives in one SQLite store; settings that grant agents more are sealed with a Keychain key | Writes are atomic, and a shell with `sqlite3` cannot raise the Autonomy Mode | About fifteen JSON files with ad hoc locking |
| Each Linux Agent Display runs its own headless `sway` compositor with private D-Bus/AT-SPI2 buses; the host GPUI shell gates `zwlr_layer_shell_v1` Peek to Wayland only | Agent input, focus, clipboard, and accessibility trees never touch the user's seat on GNOME, KDE, Sway, Hyprland, or X11, and X11 never opens a focus-stealing managed Peek window | Injecting single-seat EIS / RemoteDesktop input into the host Wayland compositor, which shares the user's pointer and focus |

## Claim providers

`apps/macos/src/mac/claims.rs` owns the desired displays and windows and their
move rules. It sends one `Claims` snapshot to every `ClaimProvider` registered
in `claims/providers.rs`. Each provider owns its transport and its optional
acknowledgement rule.

- `AeroSpaceClaims` in `mac/aerospace/claims.rs` writes the maintainer fork's
  per-process claim file. It needs no acknowledgement.
- `OmniWMClaims` in `mac/omniwm/provider.rs` publishes OmniWM's versioned
  external-claims protocol. OmniWM acknowledges a file as a whole, so displays
  and windows are two producers, and an unsettled window holds up no display.
  Owner reservations stay in the windows file with the claims that replace
  them. Its `requires_confirmation` is true only while OmniWM advertises its
  capability. OmniWM is therefore an optional provider, not a dependency of the
  shared claim path.
- Display creation uses the same interface. `reserve_display` runs before the
  display is created and returns a `DisplayClaim` the provider can later
  confirm. After creating the display, the shared code adds the display to its
  desired claims and confirms all returned tickets.
- A new window manager adds a module implementing `ClaimProvider`, adds its
  provider to `PROVIDERS`, and adds its setup row and documentation. No shared
  claim or move call names a window manager.

`publish` runs while the claims lock is held. It must stay synchronous and must
not call back into `claims`. A provider that waits for an acknowledgement does
that in `confirm_window` after publication, on the calling thread while the
claims lock is released.

## Feature-to-folder map

| Feature (`CONTEXT.md`) | Pure model (`crates/model/src/`) | macOS bridge (`apps/macos/src/mac/`) | Control & runtime (`apps/macos/src/`) | UI surface (`apps/macos/src/ui/`) |
| --- | --- | --- | --- | --- |
| **Agent Display, Spare, Arrangement** | `model/`, `arrangement/`, `landing/`, `spares.rs`, `budget.rs`, `connect_policy.rs`, `ended.rs` | `display/` (`display/holder/` owns the displays), `cg/`, `colorsync.rs`, `cursor_guard.rs`, `spaces.rs` | `core/{mod,lifecycle,spares,repark,kept}.rs`, `control/agent/displays/`, `park_side.rs`, `lifecycle.rs` | `displays/`, `shell/{events,spaces,regather}.rs` |
| **User Display** | `physical_display.rs`, `direct_input/` | `cg/windows.rs`, `real_input/direct.rs` | `control/agent/user_display.rs`, `loan/direct.rs` | `shell/autonomy.rs` |
| **Windows, Placement, Recovery, Transit** | `placement/`, `launch/`, `new_window/`, `held/`, `regather/`, `bring_out.rs`, `transit.rs`, `hosted_panel.rs`, `claims.rs`, `alerts.rs` | `windows/`, `app/`, `catch/`, `aerospace/`, `alerts.rs`, `claims.rs` | `control/agent/{windows,launch}/`, `core/handover.rs`, `transit.rs`, `dismissal.rs` | `window_picker.rs`, `shell/{handover,transit,dismissal,regather,aerospace}.rs` |
| **Window Access & Window Turn** | `window_turn/`, `access.rs`, `returns.rs`, `session.rs` | `app_turn.rs` | `control/agent/access/`, `control/turn/` | `cards/help/`, `shell/requests.rs` |
| **Agent Input, Elements & Shared App** | `shared_app/`, `tree.rs`, `numbers.rs`, `watch.rs`, `keychord.rs`, `typing.rs`, `scroll.rs`, `menu_press.rs`, `open_menu.rs`, `substitute.rs` | `input/`, `ax/` (`ax/guarded.rs` is the App Turn seam), `shared_app/`, `devtools/`, `popups.rs`, `key_hold.rs` | `control/agent/{input,elements}/`, `control/shared_app/`, `control/values/`, `control/front_{hold,queue}.rs` | `pointer.rs` |
| **Input Queue, Input Loan & Autonomy Mode** | `input_queue/` (`input_queue/coordinator/` behind `Gate`), `autonomy/`, `glow.rs`, `glow/`, `screen_edge/`, `real_click/`, `real_drag.rs`, `popup_hold/`, `user_activity.rs`, `front_hold.rs` | `real_input/`, `armed_hold/`, `native/glow.rs`, `glow_place.rs`, `activity.rs`, `hotkey.rs` | `autonomy.rs`, `loan/`, `control/agent/queue/` | `cards/help/queue/`, `input_bar.rs`, `shell/{input_queue,input_grants,glow,autonomy}.rs` |
| **Input Method & Keyboard Borrow** | `ime.rs`, `viewer_keys.rs` | `ime/`, `viewer_input/ime_bridge.rs` | `control/agent/input/keyboard_borrow.rs` | `viewer/` |
| **Takeover, Done Signal & Cards** | `request/`, `takeover_end/`, `card.rs` | `notify.rs` | `control/agent/takeover.rs` | `kit/`, `cards/{help/,crash.rs,report.rs,resumed.rs,update.rs}`, `reply_field.rs`, `shell/{cards,cards_status,requests,update_card}.rs` |
| **Peek, Viewer & Live Frames** | `peek.rs`, `viewer_press.rs`, `viewer_portal/`, `pointer_geometry.rs`, `display_picture.rs` | `viewer_input/` (`portal/`, `portal_cursor.rs`, `portal_focus.rs`), `capture.rs`, `clock.rs`, `screenshot/`, `menubar.rs` | `control/agent/screenshot.rs` | `peek/`, `stream/`, `viewer/`, `status.rs`, `shell/{peek,peek_state,viewer_ops}.rs` |
| **Web Preview** | `web_preview.rs` | `screenshot/` | `web/{mod,feed,encode,http}.rs` | none |
| **Recording** | `recording_playback.rs` | `recording/`, `mux.rs`, `playback.rs` | `control/agent/screenshot.rs` | `recordings.rs` |
| **Settings, Setup, Notes, Reports & Updates** | `settings.rs`, `app_notes.rs`, `report/`, `crash.rs`, `uc/`, `update.rs`, `update/`, `assist.rs`, `location.rs`, `wallpaper.rs` | `permissions.rs`, `assist.rs`, `uc.rs`, `update.rs`, `update/`, `relocate.rs`, `keychain.rs` | `state.rs`, `crates/store/src/app_notes.rs`, `crates/mcp/src/control/app_notes.rs`, `reports.rs`, `crash.rs`, `logger.rs` | `setup/`, `cards/{crash,report,update}.rs`, `shell/{setup,setup_clients,setup_permissions}.rs` |
| **Phone Screens** | `phone/`, `phone_tree/`, `scrcpy/`, `display_policy.rs` | none (`apps/macos/native/VideoDecoder.m`) | `phone/`, `control/phone/`, `core/phones.rs` | `device_card/`, `peek/phone_tile.rs`, `cards/help/phone.rs`, `shell/phone/` |
| **MCP Pipe & Tools** | `mcp_process.rs`, `diagnostics.rs` | none | `crates/mcp/src/{pipe/,host.rs,serve.rs,protocol/,tools/,install/,ledger/,report/}` | none |

## Module conventions

- **One feature, one folder**: group related state, logic and tests in a module directory, with `mod.rs` as the narrow interface and no `#[path]` test includes.
- **Explicit dependencies, no silent fallbacks**: pass OS and policy adapters explicitly (like `input_queue::Gate`), decode control parameters through sealed `Args` in `control/agent/wire/` (debug ones with `DebugArgs::require_str` / `require_int`), and surface errors rather than mapping failures to empty defaults.
- **Keep `tests/e2e/src/select/paths.rs` in sync**: every source file or folder maps to its e2e test areas (`select::tests::every_source_file_is_mapped` checks it).
