# The user's pointer goes through the Viewer

Accepted, 2026-12-03. Amended, 2026-12-15: the Viewer keeps the synthetic path of [ADR 0014](0014-viewer-presses-are-private.md) and the key routing of [ADR 0008](0008-keys-through-the-input-method.md), and this ADR supersedes neither. Native HID input through the Viewer and its unshipped model are withdrawn. The Viewer places the user's real pointer on the Agent Display only while a click or a drag needs it (Mechanism). Amends [ADR 0001](0001-background-input-through-skylight.md) for that placement only.

Before Release Pointer the Viewer forwarded synthetic events while the real pointer stayed on the user's screen (ADR 0014). Apps that read global pointer state then disagree with the event they get. WeCom's sidebar acts on `NSEvent.mouseLocation` at mouse up and did nothing on a Viewer click, 15 of 15 times, until the pointer really was there. Hover and tracking areas, the cursor's shape, a menu placed at the pointer (#348) and drags fail the same way. Each fix so far patched one place where an app reads the pointer, and the next app reads it somewhere else.

## Rule

When the user clicks or drags in the Viewer's picture of a display they may operate, the real pointer is at the matching Agent Display point while the app may read it: at a click's up, and at each event of a drag. The input itself stays synthetic (ADR 0014, ADR 0008). The rest of the time the pointer is on the user's screen.

Hover places nothing, so the user's real pointer never sits on a display while an agent works on it. On a live agent display the user's first press or scroll still starts the Takeover.

Agents are unchanged. ADR 0001's rule binds Agent Sessions: their input reaches the target process in the background, and ADR 0013, ADR 0008's Keyboard Borrow and ADR 0025 stay their only exceptions. The user's own input through the Viewer is not agent input.

The owner decided:

- The user must not feel a difference, and the pointer never jumps. Entering and leaving keep the cursor at the same spot, and the pointer moves at the user's own speed at any picture scale.
- The Viewer draws the cursor at input rate with the system cursor's own image and hot spot. It is not in the stream, which still captures without the cursor.

## Mechanism

Amended 2026-12-15. The Viewer forwards the user's input as ADR 0014 and ADR 0008 describe. The system cursor stays attached to the mouse and is never hidden. The automatic click measurement below sets a provisional cap. Native click counts and physical drags still need separate checks before release.

- **Release Pointer.** A private left press that stayed within the click slop. Just before the Viewer posts its up, Agent Screen saves the pointer, warps it to the up's display point and posts the up. A refused warp posts the plain up, as before.
- **Held.** The first drag sample at least three display points from the down latches a drag even if the pointer comes back. Only a private left press with a posted down can enter. The worker checks the gesture, picture, display and target before placement. AX title bars, menu actions and escape recovery keep their existing routes. Each eligible drag post, including an interpolated step, places the attached pointer at its own global point. Physical deltas advance the drawn Viewer cursor and the return point once. The up uses the same hold as a stationary click.
- **Stale work.** The tap assigns each sample a monotonically increasing ID, even when HID timestamps repeat. A newer sample disqualifies earlier queued placements without changing synthetic delivery. If up overtakes the worker only that up can place. A sample expires at 500 ms, longer than the first drag's 228 ms of easing and settling. A separate timer returns the pointer after 500 ms without a fresh drag post. The drag cannot reenter after this return. Neither easing nor a timer holds Pointer Turn while it waits.
- **Visible screens.** Keep the saved pointer position and accumulate physical motion even while the layout is unavailable. Project their sum onto the nearest User Display. During reconfiguration, drag and release events use the last valid layout. Drawing and return require a current layout. An edge or a rejected layout never changes the saved position or accumulated motion. Return checks the active displays again and keeps the turn until the layout is stable and the warp succeeds.
- **Return.** The hold starts when the up post finishes. Fresh motion, another press or scroll, a lost tap, a changed picture, handback, session pause, an Input Grant or a Keyboard Borrow returns the pointer early. An event already on a User Display keeps its coordinates even when it interrupts the hold. A queued event captured on the Agent Display during a completed placement still gets its Viewer coordinates, including both halves of a second click. It causes no second warp. The cursor guard exempts only the active placement's display.

Amended 2026-12-15. One Pointer Turn covers all displays. Reserve it before a placement, a grant snapshot or a Keyboard Borrow. Keep it through restoration. A grant or borrow preempts a placement, notifies its holder and returns the pointer before proceeding. The grant saves the user's return point even if the cursor was on the Agent Display.

A session pause blocks placement, cancels tracking and starts the return under the same locks, Viewer Gesture first and Pointer Turn second. A deferred handback can only cancel the display it names. The picture generation and press token guard the worker. The placement serial guards the return. A refused entry leaves the synthetic event intact. A failed return keeps ownership and one pending retry while new motion updates the destination. Agent Screen holds no lock while it waits and adds no event, click count or key of its own.

## Provisional hold cap, 2026-12-16

Use **120 ms**. In `viewerchatlist -- sweep` at `28f632f6`, each cap got 40 clicks idle and 40 with a 40 ms delay before each left down and up. The table counts selections with the pointer inside the requested row. Delay runs from posting the up to the fixture reading the pointer.

| Cap (ms) | Idle hits | Idle max (ms) | Loaded hits | Loaded p95 (ms) | Loaded max (ms) |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 0 | 5 | 19.32 | 0 | 67.23 | 80.71 |
| 8 | 40 | 10.20 | 0 | 72.87 | 1472.42 |
| 16 | 40 | 12.22 | 1 | 90.44 | 97.28 |
| 32 | 40 | 48.43 | 9 | 64.30 | 82.34 |
| 48 | 40 | 20.10 | 36 | 60.25 | 74.94 |
| 64 | 40 | 42.25 | 40 | 46.82 | 48.11 |
| 80 | 40 | 12.65 | 39 | 76.15 | 96.55 |
| 120 | 40 | 8.16 | 40 | 47.82 | 54.49 |

64 ms was the first cap to pass both sets. Its loaded sample never exceeded 48.11 ms. The 80 ms set missed a 96.55 ms read, so the default allows 120 ms. Even that cannot cover every stall. At 8 ms under load one click took 1017.17 ms between posts and another 1472.42 ms to read the pointer. Timer scheduling can also extend a hold.

The first `viewerchatlist -- hand 120` run at `2a4b4a30` preserved AppKit counts but placed none of 34 releases. The raw timestamps were consistent with Mach ticks. The tap treated them as uptime nanoseconds. All 34 appeared older than 500 ms. Applying the test Mac's 125/3 timebase puts those releases 1.97 to 145.41 ms before their posts. Both taps compare the raw nanosecond interpretation and the value converted with `mach_timebase_info` against uptime at capture. Exactly one distinct value must fall between 10 seconds before capture and 1 ms after it. This preserves ordering for delayed events. Placement still requires an age of 0 to less than 500 ms at the worker. Missing, ambiguous, future or expired timestamps leave delivery on the plain route. AppKit events, return mapping, button ordering and replay share the decoded time. Replay never resets the age. The cap remains provisional pending a hand test with placement active.

## Consequences

- Apps that read `NSEvent.mouseLocation` during the hold see the mapped click. A slow drag handler may see a later point.
- The user's pointer leaves their screen for one short hold per click, and for the length of a drag. It stays attached throughout, so nothing has to reattach it.
- Viewer drags keep their protections: AX placement for a recognized title bar, and the switch to placement on a detected escape (`viewerdrag`).
- A control that reads the pointer at mouse down, a right click's menu, and a drag session into another app are not covered.
- A Takeover of a live display still starts with the user's first press or scroll in its picture, never with hover. Its end is unchanged (ADR 0027).
