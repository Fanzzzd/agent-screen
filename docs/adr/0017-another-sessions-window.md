# Another session's window

Superseded in part, 2026-12-15, by [ADR 0030](0030-sessions-take-turns-at-a-window.md). A window a live Agent Session holds moves by Window Turn; where "The original decision" below sends it to the card, ADR 0030 rules instead. The old title, "A window another session holds goes to a new session only on the user's word", stated that rule. The record still rules a Review Display's window, a Protected App's window, a display no session holds and the user's words. "Which rule applies" says which rule covers a window.

Amended, 2026-12-11: a window on a live Agent Display no session holds, such as one the user made with Peek's +, is the user's window, as on their screen. `place_window` takes it by the Autonomy Mode or asks on the card, and never tells the agent to ask the user. See "A display no session holds" below.

Amended, 2026-12-03, by [ADR 0030](0030-sessions-take-turns-at-a-window.md): a window a live session holds now moves by Window Turn, with no card, in every Autonomy Mode. This record still covers a Review Display's window, a Protected App's window and the user's words naming the app. The holder hears of a move in `turns`, not in `given`.

## Which rule applies (2026-12-15)

`place_window` reads where the window is (`held::Place`, `take_held`). When the user answers a card, Agent Screen reads it again (`where_now`), and the fresh reading decides by the same rule:

- On a live session's display, or on the user's screen while a live display of that session records it or started its app: Window Turn, with no card, in every Autonomy Mode (ADR 0030). A Takeover of the holder's display or its Disconnect Grace makes the asker wait. A Protected App's window is the exception: the card names the holder, unless No restrictions is on ([ADR 0032](0032-user-displays-and-unrestricted-mode.md)), and then it goes by turn.
- On a Review Display: the Review rule of [ADR 0025](0025-autonomy-modes.md). Ask and Auto open the card, and YOLO moves it, unless it is a Protected App's or a Kept Window and No restrictions is off: then the card asks in YOLO too. No mode moves it while the screen is locked (`autonomy::decide`). Hand Over takes it out of review.
- On a live Agent Display no session holds: the user-window rule of ADR 0025, as on the user's screen. The take is a Handover whose home stays that display (below).
- The user's words naming the app move a held window at once, after an input call in flight ends, and it does not come back (ADR 0030).

Where a card applies, Hand Over still checks the holder again when the user answers, and a Takeover of the holder's display doesn't stop it.

## The original decision (2026-11-14)

`place_window` used to refuse a window on another Agent Session's display, saying other agent sessions held it. One session needed WeChat while another session's display had it. It could only message the other session and ask it to let go, and neither agent could tell whether the user wanted that. Moving the window without the user is ruled out: from the window alone, Agent Screen can't tell whether the holder is still working in it.

So a request for such a window goes to the user. `place_window` for a window held by another session opens a Window Request, the same card and notification as for the user's own windows (ADR 0007). The card names the asking agent, the window and the holder: "Codex asks for WeChat. Claude Code · task B is using it." Hand Over moves the window to the asker's display as a Placement. Keep, labelled with the holder ("Keep with Claude Code"), leaves it where it is, and the asker's call fails with a reply naming the holder. The call waits up to 120 s by default, and a request nobody answers is withdrawn, as before.

A window is held by another session when it sits on that session's live Agent Display, or when it sits on the user's screen and a live display of that session records it or started its app. A window on a Review Display goes through the same request, whichever session stopped using it, and Hand Over takes it out of review. A Review Display's records hold nothing on the user's screen: the card would say the window waits for review while it sits in front of the user. The card says where the window is: on the holder's display, on a Review Display, or on the user's screen.

The user consents to the holder the card names, so Agent Screen looks again when they answer. If that holder still has the window, it moves. If the holder let it go meanwhile, as when its display ended and sent a Handover home, the window is the user's again and goes over as their Handover, with its return location. If another session has it by then, as when a second asker's card was open while the first one got the window, a new card names that session; the window never leaves the first asker on the strength of a card that named someone else. A card for one of the user's own windows looks again too: if another session took the window while the card was open, Hand Over moves nothing, and a new card names that session. Only one move of a window runs at a time. A display no session uses, such as one the user made from Peek, holds nothing this way.

A Takeover of the holding display doesn't stop the request. The user is the one operating that display, so they can answer, and Hand Over moves the window even while the Takeover goes on.

A user's instruction in the conversation can stand for the card (ADR 0011), but only when it names the app. The session relays it as `user_instruction`. Agent Screen checks that the words contain the app's name, its owner name or its bundle id as whole words, ignoring case; a name in Chinese or Japanese, written without spaces, counts where it appears. "Check my email" doesn't name Mail, and "search" doesn't name Arc. Window titles don't count, since "open a new tab" would name a window titled New Tab. Words that name no app, such as "go ahead", open the card instead. A Window Authorization never covers another session's window: it is permission to take the user's windows, and this window is in another agent's work. Only the user's answer or their explicit words move it.

The holder learns what happened through the calls it already makes, without a push channel. Its display drops the window's record and remembers that the user gave it away. Every display of the holder's session remembers it, and an end_display that hands the session's apps to its next display hands the mark on too (ADR 0016), so no display of that session takes the window back as its stray. A drag the holder holds in the window lets go, and its queued Input Requests aimed at the window stop. A call that names the window on that display answers that the user gave the app to another agent session, rather than that no such window exists. The holder's next `list_windows`, screenshot or window state on that display says it once. The window no longer counts as the holder's stray, and its record no longer keeps it from the asker, even though the holder's session started the app.

A window the user handed over to the holder stays a Handover for the asker, with its original return location. When the asker's display ends, the window goes back to the user, never to the holder: the holder's claim on it was the user's gift, and the user now gave it elsewhere. Any other window becomes a Placement on the asker's display and stays for review when that display ends.

The same rule answers the reverse case. A holder that wants the window back calls `place_window` for it, which asks the user in the same way.

Window Turn moves a window a live session holds, in every mode ([ADR 0030](0030-sessions-take-turns-at-a-window.md)). YOLO moves a Review Display's window without the card ([ADR 0025](0025-autonomy-modes.md)).

## A display no session holds (2026-12-11)

The user made a display with Peek's + and kept WeChat on it. Agents that later needed WeChat got `not_found: ... isn't yours. Ask the user to bring one to their screen`, in YOLO too, and `launch_app` said the window was on the user's screen. One agent reported the window closed. The rule above sent the agent to the user for a window Agent Screen could move itself.

Such a display has no holder to negotiate with: no session's calls say whether it is mid-step, and the user put the window there. So its windows are the user's, as on their screen, and as one stuck on a spare or waiting on the Transit Display (ADR 0031). `place_window` offers them with the user's own windows: a Window Authorization or the user's words cover them, Auto takes one that is not In Use, YOLO takes it at once, and otherwise the call opens the card and waits (ADR 0025). The take is a Handover. When the taker's display ends, the window goes back to that display if it is still one no session holds, and else to the user's screen. The display forgets any record it had of the window, so dismissing it later doesn't pull the window back.

Every reply that names such a display says what `place_window` does, never "ask the user": `place_window`'s `not_found`, a call that names the display, and `launch_app`'s `windowsOn` when the app's windows are there and none is on the user's screen. A display of another Agent Screen instance is still out of reach; the reply says the user can drag the window to their screen.
