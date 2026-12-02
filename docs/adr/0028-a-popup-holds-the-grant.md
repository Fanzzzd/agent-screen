# A pop-up a real click opened holds the grant until the agent's next action

Accepted, 2026-12-02. Amends ADR 0025.

Some apps draw their own pop-ups and show them only while the app is in front. WeChat's profile card, its "more" menu and its search results are borderless windows of the app, not AppKit menus. In issue #348 an agent worked in a handed-over WeChat window in Auto. A background click opened no menu, so it made the click with `real_input`. The menu opened. ADR 0025 ends a grant the mode opened "as soon as nothing waits or runs" and always puts the user's front app back, so the menu closed a moment after the reply's screenshot showed it. The agent's next click, aimed at a menu item, selected text in the chat under the menu. It could have pressed a destructive control.

Three rules follow. Their decisions are in `agent_screen_model::popup_hold` and `agent_screen_model::open_menu`.

## A held grant

When a real click in a grant the mode opened opens a pop-up, the grant does not end with the loan. It is held: the agent's app stays in front, the pointer stays on the Agent Display, and the Red Glow, the Input Bar and the armed hold stay on. The reply names the pop-up (`popup: {windowId, frame}`) and says the front is held.

A pop-up is a window of the clicked app on the display that was not on screen before the click and is either at the pop-up menu level (101) or lies over a larger window of its own app, at most 60 % of its area (`viewer_press`'s list shape). The loan looks for one for up to 400 ms after the click. An app that keeps one panel and orders it in and out counts: before the click the panel was not on screen.

The hold ends at the first of:

- The session's next input on that display has run: a click, a key, typed text, a scroll, a drag or an element action. A pointer move and a press still held end nothing, since a hover opens a submenu and the release follows. An input that was refused sent nothing and ends nothing. A `real_input` click runs as a new loan in the same grant, and the grant is held again if that click opens a pop-up.
- The pop-up closes.
- The user touches the mouse or keyboard. Auto's rule is unchanged: the first event ends the grant and the armed hold delivers it. In YOLO the Stop chord and the 1.5 s after the first held event end it, as for a loan.
- 20 s pass (`POPUP_HOLD_CAP_MS`).
- The session calls `input_queue done`, its display ends or is taken over, or it disconnects.

Then the grant ends and restores the pointer, the front app and its focused window, as ADR 0025 says. Nothing else in ADR 0025 changes.

Only a grant the mode opened is held. A grant the user opened with Allow still ends with the click, once its session has nothing more waiting (ADR 0013): the user allowed one click, and a hold would keep their pointer and front app for longer than they agreed to. The reply names the pop-up there too and says it may have closed. In Ask an agent can't yet choose in such a pop-up.

## A click meant for a pop-up that closed is refused

`open_menu` refused an input meant for a menu that closed since the agent's last call (#48, #79, #276). It knew only windows at level 101 and read the window list after the call returned, which for a mode's grant was after the restore.

A menu is now a level 101 window or a pop-up of the shape above. The windows a screenshot shows are read as the screenshot is taken. A click whose point lies in a pop-up the last screenshot showed, and that has since closed, is refused with the closed-menu message and nothing is sent. Keys and clicks elsewhere go out: a status bubble or a tooltip that left by itself must not stop the agent. The agent's own input forgets the pop-ups it saw, since that input may have closed them.

## The background route says why no pop-up shows

Background input never brings an app to the front (ADR 0001), so such an app closes its pop-up as it opens, or shows none. After a background click on the plain route Agent Screen watches the clicked app's windows for 600 ms. When a pop-up appeared and went with the app in the background, the reply to that click says the app shows pop-ups only while in front and to make the click that opens one with `real_input`. The app is remembered until Agent Screen quits. On a display that has not heard it yet, the first background click in that app that opens nothing gets a shorter note, once. A hold whose pop-up was open until the restore and gone after teaches the same. A pop-up that opened off the display, as a menu the app places at the real pointer, is reported too.

## Considered options

- A second argument on the same call, for the item to choose. The agent learns where the item is only from the screenshot of the open pop-up, so the pop-up has to live across two calls.
- Holding until the cap whatever the agent does next. The user's front app would stay away for 20 s after a choice that took one.
- No cap, until the pop-up closes. An agent that stops calling would keep the user's front app away.
- Holding a grant the user opened. The user allowed one click, and the card would have to say that the app then stays in front for up to 20 s. Left for a later decision.
- Leaving the handed-over app in front for the session. The user's keys would go to a window they cannot see.

## Consequences

- In Auto and YOLO the agent's app can stay in front for up to 20 s after a real click, with the Red Glow on. The user's first touch still ends it in Auto.
- A session that scrolls or types in the held pop-up ends the hold, and the app may close the pop-up. The next click aimed at it is then refused, and the agent opens it again.
- A real click that opens nothing takes up to 400 ms longer to give the pointer back, in every mode: the look runs in a grant the user opened too, so the reply can name the pop-up.
- The Input Bar and the queue's card count a held grant toward 20 s where an idle grant counts toward 30 s.
- A background click costs one more read of the window list, and a watch of 600 ms on a background thread.
