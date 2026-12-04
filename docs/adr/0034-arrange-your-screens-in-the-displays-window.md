# Arrange your screens in the Displays window

Accepted, 2026-12-04. Amends [ADR 0026](0026-agent-displays-park-on-a-side.md). Builds on [ADR 0018](0018-pinned-arrangement-and-recorded-ownership.md) and [ADR 0020](0020-unmirror-and-store-the-arrangement.md).

The Displays window drew the user's screens read-only and sent them to System Settings to move one. There, Agent Displays and AeroSpace's closet show as screens of their own, a drag beside the user's screens lands next to an Agent Display as easily as next to a real monitor, and Agent Screen then parks its displays again in a second display change. The owner called the window half done (2026-12-04).

## The editor

With two or more user screens the window is an arrangement editor; with one it says "1 display connected" and keeps the side selector and Universal Control status. Only user screens take part: one tile per mirror set, awake ones only. Agent Displays and the closet stay off the map, as before.

`display_drag` in `crates/model` holds the rules, with no OS call:

- A dragged screen goes to the flush spot against another screen nearest to where the pointer would put it: left, right, above or below, never overlapping and never floating. A shared edge is at least `MIN_SHARED` (40 pt) long, since a corner alone attaches nothing in System Settings.
- Along the shared edge, its start, end or center catches the start, end or center of any other screen within `MAGNET` (24 pt).
- A spot that would leave another screen unattached, as moving the middle of three away from the third, is skipped for the next nearest.
- Spots are whole points, as CoreGraphics origins are.
- The main display is the one at 0,0. Dragging the menu bar to another screen, or Set as Main on a selected one, picks it; Apply moves all screens by the same amount so it sits at 0,0.
- `Draft` keeps the live arrangement and the user's. A fresh read replaces an unchanged draft, keeps a changed one, and starts over when the set of screens changes. Reset goes back to the live one.

The canvas keeps its scale while a drag is under way, shows the start spot as a dashed outline, and draws the dragged screen over the others. Nothing moves until Apply.

## Apply

Apply is one display configuration on the display worker (`display::arrange`): every moved user screen at its new origin, and this instance's Agent Displays at `arrangement::plan`'s spots off the new arrangement, computed from the user screens at their new origins, on the current side, the frozen old side kept as Fixed (ADR 0026). macOS never sees a moved screen beside an Agent Display along an edge, and there is no second change for parking. The configuration completes permanently, as System Settings stores the user's arrangement; the Agent Displays' spots in it are ones `plan` chose, so the stored set is a safe one (the RCA's fix 4).

The window then waits up to 3 s for each user screen to report its new origin. A refused configuration, a screen gone meanwhile, or a screen macOS put elsewhere is a bilingual line in the window, and the map shows what macOS has. Windows on a moved Agent Display follow it through the usual repark shifts.

Other instances' displays and the closet are left to their owners, which park again on the display change. An Agent Screen script never applies a real arrangement: `debugDisplaysArrange` drags, selects, sets the main display and resets on any window, and applies only a preview's made-up screens (`displays-multi`).

## Consequences

- The user arranges their own screens without seeing Agent Displays, and Agent Displays never take an edge of a moved screen, even for a moment.
- The rule for where a screen may go is tested without macOS; the window only maps points.
- Apply writes the user's display preferences, as System Settings would, and only on the user's click.
