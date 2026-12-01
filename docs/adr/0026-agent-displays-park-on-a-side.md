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

Moving a live display across the user's screens moves only its viewport. WindowServer leaves its windows at their global coordinates until Accessibility moves each one, and a window whose move fails is left off every display (#204, ADR 0018). So `arrangement::kept_on_other_side` decides:

- A display of ours with a session or windows that is parked safely on the old side stays where it is until it ends. `arrangement::busy` counts a spare or ended display with a stray window as held too, since no window move follows it.
- A spare or ended display on the old side stays too while a held display there would float without it, since macOS would then move displays itself. Spares are dropped from the far end first. Such a bridge (`arrangement::bridges`) is never released while idle and never handed to a new session, which would hold the old edge longer; the session gets a display on the new side instead.
- Every other display of ours, spares, retiring ones and new ones, goes to the new side at once, in the parking configuration the setting change starts.

The kept displays enter `plan` as Fixed, so the plan keeps clear of them and never moves them. While the switch is under way, Agent Displays may sit on both sides. When a held display ends, `Core` parks again and it crosses. Settings says so: "Displays in use move when they end".

## Not done here

Detecting the side from Universal Control's configuration, storing the parked arrangement permanently (ADR 0020), and moving AeroSpace's closet, which holds the right edge whenever no Agent Display does.
