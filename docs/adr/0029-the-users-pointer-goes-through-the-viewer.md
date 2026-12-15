# The user's pointer goes through the Viewer

Accepted, 2026-12-03. Amended, 2026-12-15: the Viewer keeps the synthetic path of [ADR 0014](0014-viewer-presses-are-private.md) and the key routing of [ADR 0008](0008-keys-through-the-input-method.md), and this ADR supersedes neither. Native HID input through the Viewer and its unshipped model are withdrawn. The Viewer will place the user's real pointer on the Agent Display only while a click or a drag needs it (Mechanism). Amends [ADR 0001](0001-background-input-through-skylight.md) for that placement only.

The Viewer forwards the user's input to the target process as synthetic events, while the real pointer stays on the user's screen (ADR 0014). Apps that read global pointer state then disagree with the event they get. WeCom's sidebar acts on `NSEvent.mouseLocation` at mouse up and did nothing on a Viewer click, 15 of 15 times, until the pointer really was there. Hover and tracking areas, the cursor's shape, a menu placed at the pointer (#348) and drags fail the same way. Each fix so far patched one place where an app reads the pointer, and the next app reads it somewhere else.

## Rule

When the user clicks or drags in the Viewer's picture of a display they may operate, the real pointer is at the matching Agent Display point while the app may read it: at a click's up, and at each event of a drag. The input itself stays synthetic (ADR 0014, ADR 0008). The rest of the time the pointer is on the user's screen.

Hover places nothing, so the user's real pointer never sits on a display while an agent works on it. On a live agent display the user's first press or scroll still starts the Takeover.

Agents are unchanged. ADR 0001's rule binds Agent Sessions: their input reaches the target process in the background, and ADR 0013, ADR 0008's Keyboard Borrow and ADR 0025 stay their only exceptions. The user's own input through the Viewer is not agent input.

The owner decided:

- The user must not feel a difference, and the pointer never jumps. Entering and leaving keep the cursor at the same spot, and the pointer moves at the user's own speed at any picture scale.
- The Viewer draws the cursor at input rate with the system cursor's own image and hot spot. It is not in the stream, which still captures without the cursor.

## Mechanism

Amended 2026-12-15. The Viewer forwards the user's input as ADR 0014 and ADR 0008 describe. The system cursor stays attached to the mouse and is never hidden. Release Pointer comes first. Held requires separate drag measurements before it ships.

- **Release Pointer.** A private left press that stayed within the click slop. Just before the Viewer posts its up, Agent Screen saves the pointer, warps it to the up's display point and posts the up. A refused warp posts the plain up, as before.
- **Held.** A private left press that went past the click slop, and stays a drag if it comes back. Before each synthetic drag event and the up, the pointer is warped to that event's own point. The user's physical deltas move the Viewer point, never the warp, and the Viewer draws the cursor there.
- **Return.** After the up the pointer waits at the display point for a short hold, then goes back to the Viewer point where the user released. Measure both the delay to the app's `mouseUp:` under load and the gap to a double-click's second down. Publish a best-effort cap between them. If no such interval is measurable, skip placement. Fresh motion, another press or scroll, the tap's loss, a display switch, a hand-back, a lock, an Input Grant or a Keyboard Borrow return it at once, before that input goes on. One serial-checked function does every return, and the cursor guard skips the display only until then.

Amended 2026-12-15. One Pointer Turn covers all displays. Reserve it before a placement, a grant snapshot or a Keyboard Borrow. Keep it through restoration. A grant or borrow preempts a placement, notifies its holder and returns the pointer before proceeding. The grant saves the user's return point even if the cursor was on the Agent Display.

Before enabling placement, bind each return to the picture generation and press serial so late timers do nothing. If entry fails, post the ordinary synthetic up. If return fails, retain the turn for recovery and block new placements until the pointer is safe. Agent Screen holds no lock while it waits and adds no event, click count or key of its own.

## Consequences

- WeCom's sidebar and other apps that read `NSEvent.mouseLocation` at mouse up get the click. The point is the one the handler already mapped, so there is one geometry.
- The user's pointer leaves their screen for one short hold per click, and for the length of a drag. It stays attached throughout, so nothing has to reattach it.
- Viewer drags keep their protections: AX placement for a recognized title bar, and the switch to placement on a detected escape (`viewerdrag`).
- A control that reads the pointer at mouse down, a right click's menu, and a drag session into another app are not covered.
- A Takeover of a live display still starts with the user's first press or scroll in its picture, never with hover. Its end is unchanged (ADR 0027).
