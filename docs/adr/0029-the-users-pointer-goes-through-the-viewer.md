# The user's pointer goes through the Viewer

Accepted, 2026-12-03. Shipped on by default, 2026-12-15. Supersedes [ADR 0014](0014-viewer-presses-are-private.md) for the user's input. Amends [ADR 0001](0001-background-input-through-skylight.md) and [ADR 0008](0008-keys-through-the-input-method.md). The rules are in `agent_screen_model::passthrough` and the macOS side in `mac/passthrough`. `AGENTSCREEN_NO_PASSTHROUGH=1` at launch turns it off. Where Passthrough can't enter (a sheet over the picture, the Viewer's Give menu, an Input Grant, a Keyboard Borrow, a locked screen, another button held), the Viewer still forwards input as ADR 0014 and ADR 0008 describe; that code goes in a later step.

The Viewer forwards the user's input to the target process as synthetic events, while the real pointer stays on the user's screen (ADR 0014). Apps that read global pointer state then disagree with the event they get. WeCom's sidebar acts on `NSEvent.mouseLocation` at mouse up and did nothing on a Viewer click, 15 of 15 times, until the pointer really was there. Hover and tracking areas, the cursor's shape, a menu placed at the pointer (#348) and drags fail the same way. Each fix so far patched one place where an app reads the pointer, and the next app reads it somewhere else.

## Rule

While the user's pointer is over the Viewer's picture of a display they may operate, the real pointer is on that Agent Display at the matching point. The user's clicks, keys, scrolls, drags and input method are native HID input, as on any monitor. This is Viewer Passthrough.

Passing over the picture of a live agent display does not start a Takeover, and the user's real pointer does not sit on a display while an agent works on it: its apps would see hover and real pointer state mid-task. On a display the user already operates (made from Peek, a Review Display, or one in Takeover), Passthrough starts on hover. On a live agent display the Viewer shows the picture until the user's first press or scroll in it; that input starts the Takeover, Passthrough starts at that point, and the press or scroll reaches the app natively at the matching point.

Agents are unchanged. ADR 0001's rule binds Agent Sessions: their input reaches the target process in the background, and ADR 0013, ADR 0008's Keyboard Borrow and ADR 0025 stay their only exceptions. The user's own input through the Viewer is not agent input.

The owner decided:

- The app the user clicks becomes active and its menu bar shows, as on any monitor.
- System gestures act on the Agent Display while Passthrough is on.
- The user must not feel a difference, and the pointer never jumps. Entering and leaving keep the cursor at the same spot, and the pointer moves at the user's own speed at any picture scale.
- The Viewer draws the cursor at input rate with the system cursor's own image and hot spot. It is not in the stream, which still captures without the cursor.

## Mechanism

One state: `Off`, or `On` with the display and `drawn`, the cursor in user-screen points. `drawn` is the only source of position.

- **Enter.** The pointer moves onto the picture of a display the user operates (made by the user, taken over, or a Review Display), or the user presses or scrolls on the picture of a live agent display; there is no sheet over the picture; no Input Grant runs and no Keyboard Borrow; no other button is held; the screen is unlocked. Agent Screen disassociates the system cursor from the mouse (`CGAssociateMouseAndMouseCursorPosition(false)`), draws its own cursor at the pointer, hides the system cursor and warps it to the display point. Entering a live agent display starts the Takeover, then posts the press or scroll at the display point at the HID level as the user's own input. The event tap swallows the original on the user's screen, so the input arrives once.
- **Motion.** Agent Screen waits for the private press tap to register or fail, then inserts a separate Passthrough tap at the head of the HID chain. It sees input first. Each mouse event moves `drawn` by its delta, which carries the user's speed and acceleration. The event's location becomes the display point and the hidden cursor is warped there. The Viewer keeps its drawn menu strip for `MenuBarClick`. Passthrough trims that strip from both rectangles, preserving the picture-to-display ratio, and clamps the hidden cursor 1 pt inside the remaining display area.
- **Leave.** `drawn` leaves the picture with no button held; a held button keeps it on the picture until release. Or a forced end: the display ends or becomes blocked, the Takeover ends (handed back, relayed from the conversation, or ended by the Agent Session under ADR 0027), the Viewer collapses or switches display, an Input Grant or Keyboard Borrow starts, the screen locks. Every leave takes one path: warp the system cursor, reassociate, show it, then stop drawing. An exit warps to `drawn` set 1 pt outside each edge it crossed, and the move that exits carries that point to the user's screen. A forced end warps to `drawn` as it is, even if the picture collapsed or moved. So the pointer is never lost.

The decisions return their effects as data, and the macOS side interprets them: the tap callback, the warp and associate calls, and the cursor layer. The cursor guard skips the display while Passthrough is on it.

## Consequences

- Keys, the input method, scrolls, double-clicks and drags need no forwarding. ADR 0014's private presses, its press handshake and list hold, and ADR 0008's routing of the Viewer's keys through its input context go away with the code that does them (`mac/viewer_input.rs`), except the injection agents and debug methods call.
- A Takeover of a live display still starts with the user's first press or scroll in its picture, never with hover. Its end is unchanged (ADR 0027).
- The app the user clicks takes the front, which ADR 0001 rules out for agents. It is the user's own click, as on a monitor.
- The Takeover watch reads idle from the user's own HID input while Passthrough is on, instead of from each forwarded event.
- If the spike on the e2e instance fails its measures (cursor offset at enter and leave, latency of the drawn cursor, speed ratio at three scales, the exit point after a forced end, display edges with AeroSpace and Universal Control), the fallback is the release-pointer patch, and ADR 0014 stays.
