# Returned windows wait on a Transit Display

Accepted, 2026-12-03, as an experimental setting, off by default. Amends [ADR 0004](0004-display-lifecycle.md)'s 2026-11-10 note: with the setting on, a Handover whose Agent Session stops goes to the Transit Display instead of home. [ADR 0030](0030-sessions-take-turns-at-a-window.md) wins over it: a window that goes on by turn never goes to transit. The rules are in `agent_screen_model::transit`.

Since ADR 0004's note, a Handover goes back to where it came from the moment its session stops, by `end_display` or a closed connection. The window then lands in the user's workspace unasked, often in the middle of other work: what the user handed over for a task comes back when the agent is done, not when the user wants it.

## Rule

With Settings > Agent Displays > Returned Windows Wait in Transit on, a Handover that returns because its session stopped using the display goes to the Transit Display (中转区): one hidden Agent Display that belongs to no Agent Session. A window there is the user's own window, out of sight.

- The user gets it back by activating its app: a click in the Dock or a key in a launcher, within 1.5 s before macOS names the app frontmost. Agent Screen hears that activation (`NSWorkspaceDidActivateApplicationNotification`) and sends the app's windows home with one Accessibility move, as Take Back does. It activates nothing, raises nothing and warps nothing: the user's click made the app active. A click on another window of the app on the user's screen is no gesture for this, since the user asked for that window; nor is typing in an app, which an app that activates itself would otherwise ride on. Command-Tab doesn't bring the windows home: the launch-time input observer, a listen-only HID event tap, sees Command go down and up but never the Tab of Command-Tab (checked by hand on 2026-12-03), so the app switcher can't be told from a Command tap. Peek and the menu bar bring them back instead. A Command shortcut such as Command-C is typing to the app. The most recent press decides: a click on the app's own window after a Dock click keeps its windows in transit. Agent Screen's own activations are none either: an Input Loan, a front hold, a Keyboard Borrow, their give-backs, an agent's launch, and for 2 s any app Agent Screen brought forward, as macOS reports activations late.
- Peek shows it as the last tile, "Transit (n)", and the menu bar lists it with its count while it has windows. Its Viewer has Take Back.
- A return the user asked for goes home: Take Back, dismissing a display, `window_access` `return` with their words. A Handover the user had minimized goes back to the Dock: it draws nothing on their screen.
- The record keeps the return location from before the first Handover. A session that takes the window from the Transit Display gets a Handover with that location, never the Transit Display's frame.
- For `place_window` a window in transit is one of the user's windows: Ask asks, Auto and YOLO take it, a Window Authorization covers it, a Protected App and a Kept Window take the Ask path. It is In Use only for 2 minutes after the user's input on the Transit Display in the Viewer, since nothing else reaches it.
- There is one: a second return reuses it. It is a free Spare of the default size first, or a new display within the display budget (ADR 0009). When the budget refuses one, the window goes home as before. When the last window leaves, it closes as an empty Agent Display does and becomes a Spare. A window its app closed has left too.
- Turning the setting off, or quitting Agent Screen from its menu, sends every window home first.
- It is in the claim file as every Agent Display is (ADR 0006), and each window on it stays claimed, so AeroSpace doesn't pull it into the user's workspace. Going home goes through `dismissal::give_back`, which files it back in its AeroSpace workspace.
- While it has windows it is busy for ADR 0026's old-side freeze, as every display with windows in the list is.

Known gaps: a Dock click on an app that is already frontmost sends no activation, and Command-Tab is no gesture. Peek and the menu bar cover both.

## Why not the Review Display or the closet

A Review Display holds one ended session's windows for the user's decision on each. A Handover is not a result to review, and with the setting on a Review Display never keeps one. AeroSpace's closet belongs to AeroSpace, which files other workspaces' windows there; Agent Screen ignores it everywhere and never puts a window on it.

## Considered options

- Leaving the window on the ended Agent Display. It kept the display alive, one per session, and the same session's next display couldn't take the window again (#161).
- A card asking where each window goes. It asks the user exactly when they are busy with something else.
- Raising the window on the user's screen after the activation, to make sure it shows. Nothing in Agent Screen raises a window on the user's screen; the move alone has to do, and `transitdock` checks that it does.

## Consequences

- A window in transit is outside its AeroSpace workspace until it returns.
- The user has to know where the window went. The setting is off by default, its row says how to get a window back, and Peek and the menu bar name the Transit Display.
- Moving a window to the Transit Display and back can change its size and scroll position, as any move between displays can.
