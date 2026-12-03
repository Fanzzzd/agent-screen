# User Displays and Unrestricted Autonomy

Accepted, 2026-12-03. Amends [ADR 0001](0001-background-input-through-skylight.md), [ADR 0004](0004-display-lifecycle.md), [ADR 0013](0013-user-approved-input-queue.md) and [ADR 0025](0025-autonomy-modes.md).

Agent Screen gives each Agent Session its own virtual Agent Display so the user's screens, cursor and keyboard stay untouched (ADR 0001). Some tasks, however, happen only on the user's own physical screens: clicking macOS permission dialogs, inspecting or operating a secondary monitor, or acting on windows that cannot move to a virtual display. Users also asked for an explicit opt-in way to turn off Agent Screen's own guardrails on Protected Apps, System Prompts, Secure Input and Kept Windows when they want agents to act unobstructed.

## User Displays (`use_display`)

A **User Display** is an Agent Session's handle to one of the user's active physical screens (the main display or any connected external display). Physical screens are listed by `cg::physical_displays()`, which excludes virtual Agent Displays (`is_agent_screen`) and AeroSpace's closet (`is_closet`).

- Separate, single-purpose entry point: agents call `use_display` (`{ screen?, screen_id?, title? }`), defaulting to `"main"`, or selecting another physical screen by name substring (`screen`) or numeric `screen_id` (passing both is rejected). Every reply includes `screens` (all active physical displays with `screen_id`, `name`, `is_main`, `width`, `height`, `attached`), and selector errors list available screens. `use_display` is not marked `alwaysLoad`; `create_display` remains the sole upfront display entry point and default for isolated GUI work.
- Master opt-in switch: **Allow agents on your screens** (允许 agent 使用你的屏幕) lives in Settings under Autonomy and in the menu bar's Autonomy submenu. It defaults to `false` and persists in `autonomy-default.json` (`autonomy-e2e.json` for the e2e instance) as `"allowUserDisplays"` (reading legacy `"userDisplays"` on load and failing closed across all fields on malformed JSON, unknown `mode`, or malformed `yoloEnded`). Turning it off immediately detaches every live User Display, and calls fail with code `"disabled"` (separate from macOS TCC `"permission"`).
- Policy seam (`display_policy`): `DisplayKind::capabilities()` and `display_policy::admit(kind, op)` define what a User Display supports in one pure `crates/model` table. A User Display does not create a virtual display, does not count toward `MAX_LIVE`, never enters Review or Peek thumbnails, never enters restart orphan adoption, and never triggers `keep_inside`, parking or relabeling.
- Lifecycle: `end_display` or session disconnect detaches the handle without closing or moving any window, and returns `{ ended: true, display_kind: "user", note }` without listing or reviewing the user's windows. The user can also detach a live User Display from the menu bar menu.
- Live geometry and capture: coordinate mapping reads live `cg::display_bounds(id)` on every call so resolution or arrangement changes do not drift. `cursor_position` reports the live pointer mapped to that screen (or `onDisplay: false` when on another screen). Screenshots capture the live desktop, menu bar, Dock and system dialogs on that screen without blanking to a solid background.
- Input routing and pre-fire verification: all state-changing input on a User Display runs as `Plan::Direct` through the shared Input Queue under the active Autonomy Mode (Ask shows the approval card without a recursive screen thumbnail and without displaying typed plaintext; Auto runs At Rest and stops on user touch; YOLO runs immediately). This covers `computer` actions (`click`, `double_click`, `triple_click`, `right_click`, `middle_click`, `mouse_move`, `left_click_drag`, `scroll`, `type`, `key`, `hold_key` capped at 10 s; IME flags `via_input_method`/`input_source` are rejected) AND all mutating `act_on_element` actions (`press`, `show_menu`, `set_value`, `insert_text`, `focus`, `increment`, `decrement`, `scroll_into_view`) via `DirectAction::Element`. Only read-only accessibility queries (`get_window_state`, `wait_for_change`, and `act_on_element` `read_text`) bypass the queue, and all three reject Protected Apps (`code: "blocked"`) unless `unrestricted` is on. Immediately before a queued `DirectAction` fires (and per step during keyboard/drag/scroll sequences), `direct_input::verify_execution` re-checks live lock state, Agent Screen self-UI hit/focus (always refused, backed by a local NSEvent monitor that drops synthetic tagged events), display bounds, target PID, drag destination, Protected App, System Prompt, and Secure Input state so TOCTOU swaps fail closed. Red Glow, Input Bar and the Stop chord (`⌃⌥⌘.`, registered during Ask-mode grants as well as Auto/YOLO) apply in every mode. When a grant ran only direct User Display actions, was not interrupted by the user, and captured no held YOLO keys, `autonomy::grant_close_for_grant` leaves focus and pointer where the action landed so newly clicked dialogs stay active.
- Help Requests on a User Display: `request_help` is supported, but the Help Card and notification show only **Continue** and **Reply** (plus **Later** on the card; no Take Over and no Give a Window).
- Rules from other ADRs that a User Display skips: Window Turns ([ADR 0030](0030-sessions-take-turns-at-a-window.md)) and the Transit Display ([ADR 0031](0031-returned-windows-wait-on-a-transit-display.md)) apply only to windows on Agent Displays, and a User Display holds none. A macOS prompt on a User Display is already on the user's screen, so an action on it is not refused and sent home as on an Agent Display (#356); `direct_input::verify_execution` checks it before the action fires instead.
- Unsupported operations (v1): `launch_app`, `place_window`, `set_disposition`, `request_control`, `window_access`, `record_display`, and split `left_mouse_down` / `left_mouse_up` are rejected at the control admission seam with an explicit error pointing to alternatives.

## Unrestricted option

**No restrictions** (不拦截任何弹窗与 app) is a separate opt-in toggle under Autonomy in Settings and the menu bar, defaulting to `false` and persisted as `"unrestricted"` in `autonomy-default.json` (fail-closed). Unlike YOLO mode (which resets to Ask on lock, sleep, user switch or app restart because YOLO authorizes unprompted HID execution), `"unrestricted"` is a standing policy preference that persists across restarts while still being gated by the active Autonomy Mode.

When enabled, Agent Screen disables its own blocks on:

- Protected Apps (`autonomy::protected_pid` / `protected`),
- System Prompts (`Busy::SystemPrompt`),
- Secure Input (`Busy::SecureInput` and `ime::secure_input()`),
- Kept Windows (`autonomy::decide`).

It still respects `Ask` mode (approval is still required unless Auto or YOLO is chosen) and `Busy::Locked` (a locked screen never accepts autonomous input).

macOS itself enforces TCC and WindowServer restrictions on certain privileged prompts (such as Screen Recording, Accessibility, FileVault or Gatekeeper dialogs). Disabling Agent Screen's own blocks removes software-level refusals inside Agent Screen, but macOS can still ignore synthetic HID events on protected system sheets.

## Considered options

- Extending `create_display` with a `physical: true` flag. Rejected because `create_display` carries virtual display semantics (isolation, parking, spares, Review Displays, window adoption). A dedicated `use_display` tool keeps the contract clear for agents and users.
- Allowing direct HID input on physical screens to bypass the Input Queue. Rejected because routing through the Input Queue preserves serialization across sessions, Red Glow visibility, Stop chord cancellation, and Ask/Auto/YOLO semantics.
- Removing all restrictions automatically when YOLO is enabled. Rejected because many users want YOLO on virtual displays while still keeping password managers and system settings protected; an independent toggle lets users opt in explicitly.

## Consequences

- Agents can view and operate both the main screen and external monitors once the user enables "Allow agents on your screens".
- Approval cards for a User Display omit the live display thumbnail so the card on the user's screen does not capture itself recursively.
- Turning off "Allow agents on your screens" detaches active User Displays immediately without disturbing user windows.
- Enabling "No restrictions" removes Agent Screen's own safety blocks on Protected Apps, System Prompts, Secure Input and Kept Windows; users bear responsibility for what agents click or type while it is on.
