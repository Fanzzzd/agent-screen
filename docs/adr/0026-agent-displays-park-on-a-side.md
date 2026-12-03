# Agent Displays park on the side the user picks, away from a Universal Control peer

Accepted, 2026-12-02.

Agent Displays parked off the top-right corner of the rightmost user display (`arrangement::plan`, ADR 0018). Universal Control attaches a linked Mac to the outermost display on the left and right of the bounding box of all online displays, and it counts virtual displays. With the other Mac on the right, its entry point was always an Agent Display or AeroSpace's closet, never the user's display: in a day of Universal Control's log, the right edge fell on an e2e Agent Display in 329 of 592 layout computations, the closet in 263 and the built-in display in none. The pointer could not reach the other Mac from the user's screen.

No placement grows neither side: a display touching a user display only at a corner extends the bounding box sideways. So the user picks the side, and the other side stays theirs.

## The rule

`arrangement::Side` is `Left` or `Right`. `Right` is the rule of ADR 0018, unchanged. `Left` is its mirror image: `plan`, `out_of_the_way`, `parked_safely` and `corner` run the `Right` rule on the screens mirrored around x = 0 and mirror the result back. Every safety rule therefore holds on both sides: corner contact only (#132), a corner a user display really has (#155), no bottom corner, where AeroSpace hides other workspaces' windows, and Fixed displays (another instance's grid, the closet) kept clear of.

`outer_edge_is_users(screens, side)` is the invariant: the edge of the bounding box opposite `side` belongs to a user display. The model tests check it for every plan on both sides. Fixed displays are left out of it: another instance parks by its own setting, and AeroSpace places its closet.

With no user display online at all, as with the lid closed and no external screen, there is no corner to park off, and every new display was released unparked (#363). Parking then adds a stand-in user display with the bounds of AeroSpace's closet, which macOS put at 0,0 in the main display's place (`arrangement::with_stand_in`). Agent Displays park off it by the rules above, so their spots stay safe once the main display comes back. The stand-in is never larger than the closet: WindowServer keeps a display only touching the displays online, and a spot past the closet's edge would snap back. A user display larger than the closet that comes back later re-parks the displays by the usual rules. Only parking sees the stand-in; the landing check and the snapshot of the user's displays never do. Without a closet macOS puts a sole virtual display at 0,0 as the main display, so there is no stand-in and creation fails as before. While the user's displays are online but asleep there is no stand-in either: they keep their places, and no spot can be verified out of their way (#286).

## The setting

Settings > Agent Displays > Side of Your Screens, Left or Right, default Right. Each instance keeps it in `park-side-<instance>.json`, so the e2e instance never moves the developer's displays. The file stores a name (`left`, `right`); a name this version doesn't know reads as Right, which leaves room for a later `auto` that reads Universal Control's own configuration.

## Switching sides

Moving a live display across the user's screens moves only its viewport. WindowServer leaves its windows at their global coordinates until Accessibility moves each one, and a window whose move fails is left off every display (#204, ADR 0018). Releasing or moving an idle display beside a busy one can leave the busy one floating, and macOS then moves displays itself. So the old side freezes as a whole:

- While any display of ours parked safely on the old side is busy, with a session or with windows left on a spare or ended display, the old side is frozen. No path releases, expires, moves or hands out a display there: idle tidy, the ColorSync budget (ADR 0009), spare reuse, `retire_instead`, or the end of a session. A frozen spare counts toward no spare target, so the warm pool makes its spare on the new side instead of dropping and remaking spares, and a new display goes to the new side. A display that ends there stays as a retiring display, windows and all.
- Once no display there has a session and only stray windows that tidy could not move back keep it busy, tidy releases the whole old side at once, and those windows come to the user's screen, as with any released display.
- Once nothing there is busy, `Core` parks again and the idle displays all cross in one display configuration.

- A display just made is no part of the old side, wherever macOS put it (`OldSide::arriving`). macOS may restore a new display to a spot that is parked safely on the old side; kept there, it would be handed to an agent frozen, or be a spare that counts toward no pool, so the warm pool would make another on every tidy. The plan moves it to the current side, and one that won't go is released as unparked, like any display macOS won't park.
- A kept unit twin (filler) takes part in the arrangement, so it asks too: one frozen on the old side stays even when it comes to share a unit number with an Agent Display, and goes with the rest.

`arrangement::OldSide` holds this rule, and `OldSide::frozen(id)` is the one question every release and hand-out path asks. Each asks it at the moment it acts, on the UI thread after any await (`Core::old_side`): the side, the sessions and the displays' places are read then, so a change of side during a window probe freezes what the probe saw free. Only the window counts of spares and ended displays come from a probe off the UI thread, and until one has run since the change, the whole old side stays (`OldSide::unprobed`). The parking plan sees the frozen displays as Fixed, so it keeps clear of them and never moves them.

A Review Display is a display in use here: its windows are on it until the user decides. One the user never finishes keeps the old side frozen, and with it spares the ColorSync budget would otherwise release for a new display. The refusal an agent then gets says so and names what makes the room (`budget::refusal`): the displays that keep the old side, each with the step that ends it, `end_display` for a session's and the user's review for a Review Display.

An earlier draft kept only the "bridges", the idle displays on the old side that alone attached a busy one, and exempted them path by path. Each new release path (the ColorSync budget, a spare with a stray window, warm retention) needed its own exception. Freezing the whole side keeps one or two idle displays there a little longer, which costs nothing the user sees, and no release path can miss it.

While the switch is under way, Agent Displays may sit on both sides. Settings says so: "Displays in use move when they end".

## Not done here

Detecting the side from Universal Control's configuration, storing the parked arrangement permanently (ADR 0020), and moving AeroSpace's closet, which holds the right edge whenever no Agent Display does.
