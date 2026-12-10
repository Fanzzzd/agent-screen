# App Notes: per-app memory of what works

Accepted, 2026-12-10. Builds on [ADR 0005](0005-rust-app-and-mcp.md), [ADR 0035](0035-one-sqlite-store-for-app-state.md) and [ADR 0036](0036-seal-autonomy-settings.md).

Every new Agent Session met each app cold. On WeChat 4.x an agent spent turns expanding an accessibility tree that has no inner controls. On WeCom it clicked chat rows that never switch chats in the background. The next session repeated the same blind clicks, because nothing it learned outlived it. Headless callers, such as a scheduled task or another agent's subagent, had no person to tell them the trick.

## The notes

`crates/model/src/app_notes.rs` keeps one note per app, keyed by its macOS bundle id:

- A bundle id is trimmed and must be 1 to 255 bytes of ASCII letters, digits, `.`, `-` and `_`. Its case is kept, and lookups ignore it, so `com.tencent.xinWeChat` and `com.tencent.xinwechat` are one app.
- A note is at most 2048 bytes of UTF-8, and at most 64 apps hold a learned note. An append that would pass the limit fails whole, and the error asks for a shorter note through `set`.
- Agent Screen ships built-in notes, checked by hand on each app: WeChat 4.x and WeCom today. A built-in note shows until a learned note replaces it. Deleting a note also deletes the built-in note, and it stays deleted until the user restores built-in notes or an agent calls `reset`. A learned note survives updates, and a new built-in note never overwrites it.
- Append adds only the lines the note doesn't already have, so two sessions recording the same finding leave one line.
- Notes are English, like all text sent to agents.

## Where they live

The `app-notes` record in the instance's store (ADR 0035): `{"v": 1, "notes": {<bundle id>: <text>}, "dismissed": [<built-in bundle id>]}`. The store has no shared scope for app records. `machine.sqlite3` holds what WindowServer and ColorSync keep for the whole Mac, and the e2e instance must never write the user's notes, so the record is per instance. Decoding drops entries that break the rules, so a hand edit can't add an oversized note or a credential.

The record is not sealed. ADR 0036 seals records that grant agents more. A note grants nothing: it can't change the Autonomy Mode, Protected Apps, User Displays or any block. The worst an edited note does is give an agent wrong UI tips, which it checks against the screen anyway.

The app keeps the notes in memory beside the record. Only the app process writes the record, so that copy stays current, and a window read adds its note without a database read.

## Privacy

Notes hold UI behavior, shortcuts, workarounds and the order of steps that worked. They never hold chat messages, document text, people's names or other personal data, or credentials. The `app_notes` tool's description says so, and the model refuses text that looks like a credential: GitHub, OpenAI-style, Slack and AWS keys, bearer tokens, private key blocks, and `password=` or `token:` followed by a value. That check catches mistakes, not intent: it is a guardrail, and the description carries the rule. Notes stay on this Mac. They are shown to every agent session of the instance, which is why they must hold nothing private. Settings' App Notes pane shows each note with where it came from, Built-in or Learned. There the user deletes one, clears every learned note, or restores the built-in notes.

## How agents get them

Control methods (ADR 0005): `appNotesGet` (`{bundleId?}`: one note, or every note), `appNotesSet` (`{bundleId, note, append?}`) and `appNotesDelete` (`{bundleId?, resetDefaults?}`: one app's note or its built-in note restored; without `bundleId`, every learned note, or with `resetDefaults` everything back to what ships).

The MCP tool `app_notes` takes `action` `get`, `list`, `set`, `append`, `delete` or `reset`, `bundle_id` and `note`. It checks the bundle id and note before it calls the app, so a credential never leaves the MCP process. Only `list` works without a bundle id, so no agent call wipes every note.

A note reaches the agent without a call. `launchApp`, `placeWindow` and `windowState` replies carry the window's `bundleId` and, when the app has a note, `appNote`. The MCP server shows it once per Agent Session and bundle id: as `appNote` in the result of `launch_app` and `place_window`, and as a first text block before the tree in `get_window_state`. It tracks a hash of each note it showed, by session key, so a note shows again only after it changed, and one the session read or wrote through `app_notes` doesn't show again. A headless caller that opens WeCom gets the verified UI caveats and message-send steps in the same answer, on its first turn.

## Considered options

- Notes in the MCP client's own memory, such as `CLAUDE.md` or a skill. Each client keeps its own, and a headless caller often has none.
- Notes in `machine.sqlite3`, shared by every instance. The e2e instance would then write the user's notes.
- Sealing the record. Notes grant nothing, and a seal would keep agents from writing them.
- Showing the note on every window read. A 2 KB note on each `get_window_state` costs more tokens than it saves.

## Consequences

- The first `launch_app`, `place_window` or `get_window_state` of an app in a session can be up to about 2 KB longer.
- An agent that learns a working path can record it for the next session in one call.
- A note can be wrong, or go stale after an app update. Agents are told to check notes against the screen and fix them with `set`, and users can delete them in Settings.
- Adding a built-in note is a code change, checked on the app, in `BUILT_IN`.
