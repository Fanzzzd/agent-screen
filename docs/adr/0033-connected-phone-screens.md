# Connected Phone Screens

Accepted, 2026-12-03. Amends [ADR 0032](0032-user-displays-and-unrestricted-mode.md). Builds on [ADR 0001](0001-background-input-through-skylight.md), [ADR 0002](0002-display-handles-not-sessions.md) and [ADR 0025](0025-autonomy-modes.md).

Agents that build or test mobile apps, or finish a task only a phone app offers, had no way to see or operate a phone through Agent Screen. Users want the model they already trust for Mac displays: input that never takes the Mac's pointer or keyboard, a live tile in Peek, the Viewer with Takeover, and approval on the menu bar card under their Autonomy Mode.

## Decision

### One display API, a third Display kind

A phone is a display an agent attaches to, as a User Display is. `DisplayKind` gains `Phone` beside `Virtual` and `User`. An agent calls `use_display` with `phone` (`"any"`, a phone id, part of the phone's name, or a platform) and gets a `display_id` of kind `phone`, a first screenshot, and `phones`, every connected phone with its `display_id`. The tools agents already use take that `display_id`:

| Tool | On a phone |
| --- | --- |
| `computer` | `left_click` taps, `double_click` double-taps, `right_click` long-presses, `left_click_drag` swipes, `scroll` swipes the content, `type` enters text, `key` presses one phone key (home, back, recents, power, lock, volume_up, volume_down, mute, enter, backspace, tab, escape, arrows), `screenshot` |
| `list_windows` | The screen as window 1, and `apps`, the package or bundle ids |
| `get_window_state` | Window 1's numbered element tree, normalized from Android UI Automator or WebDriverAgent XML |
| `act_on_element` | `press`, `click`, `focus` tap; `double_click`; `right_click` and `show_menu` long-press; `set_value` and `insert_text` tap and type; `read_text` |
| `launch_app` | `app` is a package or bundle id; `open` opens a URL |
| `request_help`, `request_control`, `wait_for_control` | The phone's Help Request, Control Request and Takeover, on the Help Card and in the Viewer as for a display |
| `end_display` | Detaches; nothing on the phone closes |

`display_policy::admit(DisplayKind::Phone, op)` is the one table that says which control methods a phone takes; the rest (`mouse_move`, split presses, `hold_key`, `wait_for_change`, `place_window`, `set_disposition`, `window_access`, `record_display`, the Input Queue) are refused with the alternative to use. There are no phone-only tools. Remote screens later fit the same way: a kind, a row in the table, and `use_display`.

### Handles and registry

Phones live in their own registry, `Core.phones` (`agent_screen_model::phone::Phones`), keyed by a stable `PhoneId` (`android:<serial>`, `ios-usb:<udid>`, `ios-mirroring:<id>`, `ios-sim:<udid>`). They never enter `Displays`, so ColorSync serials, parking, Spares, AeroSpace isolation, Review and window ownership never see them. Each phone gets a display handle from `PHONE_HANDLE_BASE` (`0x7E00_0000`) on first use, stable for the app's run, so a phone unplugged and plugged back keeps its `display_id`. The control seam routes a `displayId` to the phone when it is a phone handle and no real display has that id, before any window, menu or pop-up handling.

An iPhone on USB and in iPhone Mirroring is two entries in the registry, one physical phone (#378). iPhone Mirroring names no device, so `phone::mirrored_usb` pairs them by the name in the Mirroring window's title when it carries one, and otherwise when exactly one iPhone is on USB (iPads, reported as iPadOS, never pair). Peek and the Viewer's phone list use `Phones::shown`, which hides one of a pair (`phone::hidden_duplicates`): the one an Agent Session uses shows, then USB while WebDriverAgent answers, then iPhone Mirroring while its window is open, then USB. Agents keep both: `use_display` with `phone` counts the pair once for `"any"`, a name or several matches, either is reachable by its id or platform, and the `phones` list names the other entry in `samePhoneAs`.

### Four backends, all in the background

| Backend | Phones | Discovery | Capture | Input | Element tree |
| --- | --- | --- | --- | --- | --- |
| ADB | Android devices (USB, wireless) and emulators | `adb devices -l` | `adb exec-out screencap -p` | `adb shell input`, `am`, `monkey` | `uiautomator dump` |
| WebDriverAgent | iPhones and iPads over USB | `idevice_id -l`, `ideviceinfo` | WDA `/screenshot` over a managed `iproxy` | WDA touch, keys and apps | WDA `/source` |
| iPhone Mirroring | An iPhone through macOS Continuity | the `com.apple.ScreenContinuity` window | ScreenCaptureKit window capture | SkyLight events posted to its process (ADR 0001) | none |
| Xcode Simulator | Booted iOS Simulators | `xcrun simctl list devices booted -j` | `xcrun simctl io screenshot` | SkyLight events posted to `Simulator.app`; `simctl` for apps and URLs | none |

None of them warps the pointer, activates an app or raises a window on the user's screen. ADB and WebDriverAgent need neither Screen Recording nor Accessibility, so `use_display` with `phone` skips the permission check, and it needs no "Allow agents on your screens": that switch covers the Mac's own screens (ADR 0032).

### Access and Takeover

Attaching runs `phone::decide_access`:

- A phone another Agent Session holds always asks on the Phone Access Request card, in every mode.
- Otherwise the user's explicit instruction in chat, relayed by the agent as `user_instruction`, replaces the confirmation click in every mode, as it does for windows and Takeovers (ADR 0011, ADR 0025). Agent Screen checks it with `access::user_instruction` (non-empty, at most 300 characters), logs it, and the phone's Viewer and Peek tile show it on hover. It allows a Kept phone too.
- Without an instruction, a phone the user declined or disconnected (Kept) asks. Ask shows the Phone Access Request card for every phone. Auto attaches a simulator or emulator at once, and a physical phone at once only while the user's hands are At Rest. YOLO attaches at once.

Clicking, dragging, scrolling, typing or pressing a key in the phone's Viewer, or Take Over there, starts a Takeover: agent input fails with a `takeover` error until the user presses Let … Continue or the agent relays their words through `request_control`. A phone's Takeover has no Done Signals (ADR 0027): `request_control` with `resume` is refused with `noSignal`.

iPhone Mirroring and Simulator windows sit on the user's screen, so an agent's input to one is refused while its app is the user's front app (ADR 0001). The user's own input in the phone's Viewer is not: it goes to the phone's window even with its app in front (`window_input::as_user`), since the user had iPhone Mirroring in front after opening it and every Viewer button did nothing. It is still refused when another window of the app has key focus. Input the phone refuses is logged, and the Viewer's header says why for a few seconds. The Viewer draws only the side keys the phone's connection can press (`PhoneKey::side_keys`): iPhone Mirroring shows none.

A phone's Help Request and Control Request reach the user as a display's do. `request_help` opens a Help Request without a Takeover. The Help Card shows it with the phone's picture, which opens the Viewer, and Take Over (the Viewer, in a Takeover), Continue (the agent goes on) or Later (the card steps aside until the agent asks again). The card steps aside while the Viewer shows that phone, whose Take Over then stands out, and during a Takeover, which answers the request when the user hands back. `request_control` during a Takeover shows the Control Request card, beside the Viewer too, with Let It Continue or Keep Control. Phone Access Requests come first, then Control, then Help, after any display's card. Phones carry no Reply or Give a Window answers.

### Tunnels

A USB iPhone's `iproxy` tunnels start on demand: when an agent uses the phone, or Peek, the Viewer or the Help Card shows it. They stop when the phone goes away, when Agent Screen quits, or when no Agent Session uses the phone and nothing shows it: an agent's session ending while the user watches the phone leaves the tunnel to the Viewer, and closing the Viewer stops it a moment later. Each instance lists the tunnels it started in `iproxy[-<instance>].pids` under its support folder, and a launch stops the listed ones a run left orphaned when it ended without quitting (killed, crashed or replaced by an install).

## Considered options

- Seven phone tools (`list_phones`, `connect_phone`, `phone_action`, …). The first version shipped this way to the owner's own build. Rejected: agents had two vocabularies for the same acts, and each new kind of screen would add another set.
- Phones as entries in `Displays`. Rejected: every rule there assumes a macOS display with windows, and each would need a phone exception.

## Consequences

- An agent that knows `computer` and `get_window_state` can operate a phone with no new tools; the `use_display` reply's note says what each action does there.
- Pure rules (access, phone selection, handles, Viewer coordinate mapping, gesture classification, scroll-to-swipe, tree normalization, the admission table) live in `crates/model` and run without macOS.
- Phone frames decode off the main thread into IOSurface-backed `CVPixelBuffer`s and reuse the Viewer's surface path, polling only while Peek, the Viewer or the Help Card shows the phone. The window lookups and capture locks for iPhone Mirroring and Simulator windows run off the main thread too, and a simulator's screen size is measured once, not every discovery tick.
