# Sessions take turns at a window

Accepted, 2026-12-03. Amends [ADR 0017](0017-another-sessions-window.md): it stays for a Review Display's window, a Protected App's window and the user's words, and no longer covers a live holder's window. Amends [ADR 0025](0025-autonomy-modes.md)'s held-window line. The rules are in `agent_screen_model::window_turn`. Amended 2026-12-03 with the App Turn, in `agent_screen_model::app_turn`.

ADR 0017 sent every request for a window another live Agent Session holds to the user, on a card. Two agents that share WeCom, one watching it for hours and one sending a report, then needed the user for every hand-off, in every Autonomy Mode. The user was the arbiter of something the two sessions knew better: whether each was in the middle of a step.

## Rule

A window a live session holds moves to another session with no card, in every Autonomy Mode. What moves it is the state the holder reports and its own calls, not the user's activity.

The holder says one of three states with `turn`, a parameter on calls it already makes (`set_disposition`, `act_on_element`, `get_window_state`, `wait_for_change`, `place_window`, `computer`). It takes effect when the call ends. On `computer` it covers every window on the display. `end_display` is `done` for every window on the display. Only the display that has the window, or the one it is away from (rule 12), says its turn: `set_disposition` naming a window from another display changes nothing, so it fails and names the display that has it (#542).

- `use` (正在占用), the default. A taker waits while a read runs, during the first 30 s of a wait, and for 30 s after the holder's last call on the window.
- `free` (暂时不用，可以拿走). A taker may take it between the holder's input steps: only 30 s after an input blocks, and not once a later call said `free`. Reads and waits never block. Input does not clear `free`.
- `done` (用完了). A taker takes it now, for good. Input to a `done` window brings it back to `use`.

A call that sends input is never cut short, in any state. A Takeover of the holder's display makes the asker wait; it reads `pst: "user"`. A holder in its 2 s Disconnect Grace keeps the window.

A session asks with `place_window`. It waits in line, first come first served, one place per session, up to `timeout_seconds`, and then answers `window_pending`. When the session asks again from another of its displays, that display takes the place, and the earlier call ends at once naming it. The timeout bounds the call, not the move. The call answers at its timeout or right after a window check running then, and succeeds if the move committed by the deadline. A later arrival seen at that check answers `window_pending` with its `window_id` for a repeat. A move already running at the timeout finishes after the call returns. So when the window is moving to the asking display at the timeout, `window_pending` says it is arriving and gives its `window_id`, also when the session asked by app name. The session repeats `place_window` a few seconds later with that `window_id` and its other arguments (`display_id`, `x`, `y`, `width`, `height`). If the move still runs, the repeat answers `window_pending` again. Once the move commits, a repeat applies the frame. If the move failed, the repeat puts the session back in line. The timed-out call applies no frame. A failed move to a call still waiting ends that call with the error, a move back to the session the window was taken from included. A move that fails after its call returned reaches no call; the repeat finds the session back in line. When the window's app becomes a Protected App while the call waits, the Window Request card waits only for the time the call has left, and none opens after the timeout. Only a call that names the window by id sets the frame of a window already on the display. The window moves only to a session whose call is in flight, so nothing arrives unasked. A place is kept for 120 s after its call returns.

A window taken from a session that was not `done` goes back to that session by itself when the taker says `done`, stops using it for 30 s, or ends its display. If another session waits with a call in flight, it goes there first and still comes back after. It carries the record its first session had. A `done` window nobody waits for stays on the agent's display; nothing moves a window onto the user's screen for being done. A Handover stays a Handover through every move and still returns to the user (ADR 0017).

Each move is one `Displays::transfer`, one at a time per window, undone when the window does not arrive. The move checks again, in the same step, that the holder sends no input and the move is still due. A window that leaves the agents ends its turn and its return: Take Back, a close, or a window that left on its own. Dismissing a display neither closes nor sends home a window that goes on by turn as it ends: one it took on a visit goes back.

Replies carry the state in a `turns` array, one entry per window that another session wants, has, or just took or returned. The keys are fixed and short (`w`, `app`, `st`, `n`, `peer`, `pst`, `s`, `purpose`, `eta`, `want`, `from`, `ev`, `why`), so an entry stays compact and omits optional negotiation fields when unused. The state rides on every reply about the window, and a change (`ev`) once per session, so an agent needs no status call and loses nothing when its context is compacted. Object replies carry `turns` as a key; text replies carry one `turns: [...]` line, for every MCP client the same. The holder's states, declared `purpose` and the session each window goes back to are saved in the `ledger` record (ADR 0021, ADR 0035); places in line are not. After a restart a state comes back on the session's display that adopted the window's app, and the holder counts as having just used it. A visit to an app another session started went back with that app, so its state is dropped. The session a window goes back to waits by session key until it has a display again; until then the window stays with its holder.

### Structured negotiation (2026-12-07)

Sessions can also attach structured, bounded negotiation metadata instead of relying on blind 30 s idle timeouts alone:

- **Declared intent (`purpose`, `expect_seconds`)**: A holder or waiter can pass `purpose` (at most 40 characters) and `expect_seconds` (1..=3600) on `place_window`, `set_disposition`, `computer`, `get_window_state`, `act_on_element`, `wait_for_change` and `input_queue`. Waiting sessions read the holder's `purpose` and `eta` in `turns`; the holder reads the next waiter's `want: {peer, purpose?, s?}`.
- **Yield promises (`in_seconds`, `at_step_end`)**: Alongside `turn: "free"`, a holder can pass `in_seconds` (promising to yield within that many seconds, shown as `eta` to waiters) or `at_step_end: true` (yielding as soon as its in-flight input calls finish). An unclaimed matured promise clears once the holder starts fresh input with no waiters.
- **Short-visit priority**: A waiter declaring `expect_seconds <= 30` may jump ahead of longer waiters when a window becomes available (`why: "short_visit"`), with a 60 s anti-starvation ceiling so an earlier long waiter that has already waited 60 s keeps its front-of-line position. When a short visit ends, the window returns to the original holder before any other waiter.
- **Shared Input Queue summary and deferral**: `input_queue` replies and `input_pending` errors include a compact `queue` array (`[{peer, purpose?, s, expectS?, state}]`, where `s` is elapsed seconds and `expectS` is optional declared `expect_seconds`) across all sessions without exposing raw `reason` or `operation` tokens. A session can call `input_queue` with `action: "defer"` and `after: "<peer>"` to place its queued request behind a peer's queued requests.

What stays on the card: a Protected App's window, and a Review Display's (YOLO moves the latter, ADR 0025). The user's words naming the app still move a window at once, after an input call in flight ends, and it does not come back.

## App Turn

Sessions that each have their own window of one app still share its process. The app sends every key to its key window, and a click makes the window it lands on key. Two sessions typing at once into their own windows each moved the key focus, and the rest of one's text landed in the other's window. Input to a process had a 2 s hold per display, after which the second display went ahead anyway.

One Agent Display at a time delivers input to a process, for one call: a `type` with its read-back, a `key` call, a click, a drag, a menu press, or a `launch_app` from its New Window press until its window is caught. Another display's call waits up to 15 s, then fails with `app_busy`, naming the holder's session, and sends nothing: "Claude Code · Book flights is typing into WeCom (9 s). Nothing was sent. Repeat the call." No call goes ahead after the wait. A display's own calls share its turn, as a launch shares it with its own wake click.

A Takeover cancels an agent's wait for an App Turn. The input worker checks the stop flag during the wait and before posting a press, including after focus and accessibility calls. The Viewer's own presses still work. A button already pressed gets its matching release.

Under the turn, keys whose app's key window is on another Agent Display make the target main first, as for a user's window (ADR 0001). When the key window is still the other session's, as behind its dialog, the call fails with `app_busy` naming that session.

A real-input loan (ADR 0013) takes the same turn, and shares it with nobody, its own display's background input included. Accessibility actions and DevTools input from outside a display's input thread wait out a loan.

Not built: a new window that shows during a display's turn is not yet counted as that display's, so `catch` still leaves one on the user's screen when both sessions acted within 3 s.

## Why the holder's own calls answer ADR 0017

ADR 0017 refused to let an agent decide for another agent because nothing told Agent Screen whether the holder was mid-step. Its calls do: a call in flight, or one within 30 s, is a step under way, and `turn` is the holder's own word for the time between calls. ADR 0025 refused an idle rule because "an agent thinking between two steps is quiet too". A taken window comes back by itself, so a holder that thought for 40 s finds its window back after the taker's turn, and its next reply says so.

## Considered options

- A mailbox between sessions. Two agents would negotiate in prose, and a compacted context forgets the deal.
- One app instance per session. WeCom, WeChat and most chat apps allow one instance and one main window.
- Letting a session act on another session's display. The Agent Display is the unit of ownership (ADR 0002), and the holder would see its window change under it.
- A card after 5 minutes of waiting. A holder that keeps using a window keeps it, reads `n` on every reply, and the user still has their words, Take Back and the Viewer.
- A fourth state that survives the idle rule, for a half-typed draft. A window taken while idle comes back by itself; add the state only if real use loses drafts.

## Consequences

- A holder that thinks for more than 30 s without `free` or `done` can find its window away. It comes back by itself, and its next reply says where it is; the taker reads "look before you act".
- A session that polls every 20 s without `turn` keeps a window for as long as it likes. It reads `n`; the user's words override it.
- A visit is two moves, which can change a window's size and scroll position.
- The clipboard is still one pasteboard for every session and the user.
- A `type` longer than about 15 s holds the app that long. Another session's call into the app fails with `app_busy` and repeats; it never lands in the middle.
