# Agent Displays park on the side the user picks, away from a Universal Control peer

Accepted, 2026-12-02.

Agent Displays parked off the top-right corner of the rightmost user display (`arrangement::plan`, ADR 0018). Universal Control attaches a linked Mac to the outermost display on the left and right of the bounding box of all online displays, and it counts virtual displays. With the other Mac on the right, its entry point was always an Agent Display or AeroSpace's closet, never the user's display: in a day of Universal Control's log, the right edge fell on an e2e Agent Display in 329 of 592 layout computations, the closet in 263 and the built-in display in none. The pointer could not reach the other Mac from the user's screen.

No placement grows neither side: a display touching a user display only at a corner extends the bounding box sideways. So the user picks the side, and the other side stays theirs.

## The rule

`arrangement::Side` is `Left` or `Right`. `Right` is the rule of ADR 0018, unchanged. `Left` is its mirror image: `plan`, `out_of_the_way`, `parked_safely` and `corner` run the `Right` rule on the screens mirrored around x = 0 and mirror the result back. Every safety rule therefore holds on both sides: corner contact only (#132), a corner a user display really has (#155), no bottom corner, where AeroSpace hides other workspaces' windows, and Fixed displays (another instance's grid, the closet) kept clear of.

`outer_edge_is_users(screens, side)` is the invariant: the edge of the bounding box opposite `side` belongs to a user display. The model tests check it for every plan on both sides. Fixed displays are left out of it: another instance parks by its own setting, and AeroSpace places its closet.

## The setting

Settings > Agent Displays > Side of Your Screens, Left or Right, default Right. Each instance keeps it in `park-side-<instance>.json`, so the e2e instance never moves the developer's displays. The file stores a name (`left`, `right`); a name this version doesn't know reads as Right, which leaves room for a later `auto` that reads Universal Control's own configuration.

## Switching sides

Moving a live display across the user's screens moves only its viewport. WindowServer leaves its windows at their global coordinates until Accessibility moves each one, and a window whose move fails is left off every display (#204, ADR 0018). Releasing or moving an idle display beside a busy one can leave the busy one floating, and macOS then moves displays itself. So the old side freezes as a whole:

- While any display of ours parked safely on the old side is busy, with a session or with windows left on a spare or ended display, the old side is frozen. No path releases, expires, moves or hands out a display there: idle tidy, the ColorSync budget (ADR 0009), spare reuse, `retire_instead`, or the end of a session. A frozen spare counts toward no spare target, so the warm pool makes its spare on the new side instead of dropping and remaking spares, and a new display goes to the new side. A display that ends there stays as a retiring display, windows and all.
- Once no display there has a session and only stray windows that tidy could not move back keep it busy, tidy releases the whole old side at once, and those windows come to the user's screen, as with any released display.
- Once nothing there is busy, `Core` parks again and the idle displays all cross in one display configuration.

`arrangement::OldSide` holds this rule, and `OldSide::frozen(id)` is the one question every release and hand-out path asks. `Core` works it out off the UI thread with the window counts of spares and ended displays, and the parking plan sees the frozen displays as Fixed, so it keeps clear of them and never moves them.

An earlier draft kept only the "bridges", the idle displays on the old side that alone attached a busy one, and exempted them path by path. Each new release path (the ColorSync budget, a spare with a stray window, warm retention) needed its own exception. Freezing the whole side keeps one or two idle displays there a little longer, which costs nothing the user sees, and no release path can miss it.

While the switch is under way, Agent Displays may sit on both sides. Settings says so: "Displays in use move when they end".

## Not done here

Detecting the side from Universal Control's configuration, storing the parked arrangement permanently (ADR 0020), and moving AeroSpace's closet, which holds the right edge whenever no Agent Display does.
