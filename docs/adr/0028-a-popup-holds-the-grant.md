# A pop-up a real click opened holds the grant until the agent's next action

Accepted, 2026-12-02. Amends ADR 0025. Amended 2026-12-11: typing keeps the hold. Amended 2026-12-15: no fixed time bounds the front or the queue. One hold ends by the earlier of 20 s after its opening click or the session's last typing (`POPUP_HOLD_CAP_MS`) and 60 s after its opening click (`POPUP_HOLD_MAX_MS`), as `popup_hold::renewed` computes. A `real_input` click that opens a further pop-up begins a new hold with its own deadlines, so the agent's app can stay in front, and another session's loan can wait, across several holds. The queue's card, and the Input Bar outside YOLO, show the time since the hold's last start or renewal against its 20 s, so the limit they show ends at the current hold's deadline. In YOLO the Input Bar shows the Stop chord instead of a time.

Some apps draw their own pop-ups and show them only while the app is in front. WeChat's profile card, its "more" menu and its search results are borderless windows of the app, not AppKit menus. In issue #348 an agent worked in a handed-over WeChat window in Auto. A background click opened no menu, so it made the click with `real_input`. The menu opened. ADR 0025 ends a grant the mode opened "as soon as nothing waits or runs" and always puts the user's front app back, so the menu closed a moment after the reply's screenshot showed it. The agent's next click, aimed at a menu item, selected text in the chat under the menu. It could have pressed a destructive control.

Three rules follow. Their decisions are in `agent_screen_model::popup_hold` and `agent_screen_model::open_menu`.

## A held grant

When a real click in a grant the mode opened opens a pop-up, the grant does not end with the loan. It is held: the agent's app stays in front, the pointer stays on the Agent Display, and the Red Glow, the Input Bar and the armed hold stay on. The reply names the pop-up (`popup: {windowId, frame}`) and says the front is held.

A pop-up is a window of the clicked app on the display that was not on screen before the click and is either at the pop-up menu level (101) or lies over a larger window of its own app, at most 60 % of its area (`viewer_press`'s list shape). The loan looks for one for up to 400 ms after the click. An app that keeps one panel and orders it in and out counts: before the click the panel was not on screen.

The hold ends at the first of:

- The session's next input on that display has run: a click, a scroll, a drag or an element action, or Return, Enter, Escape or Tab with no pop-up of the app open after them. Other keys and typed text keep the hold ("Typing keeps the hold" below). A pointer move and a press still held end nothing, since a hover opens a submenu and the release follows. An input that was refused sent nothing and ends nothing. A `real_input` click runs as a new loan in the same grant, and the hold stays on while that loan runs. Its outcome decides (`popup_hold::after_next_input`): a click that opened a pop-up begins a new hold; one that pressed and opened none ends the hold; a loan refused before it pressed sent nothing, and the hold stays until another of these ends it.
- The pop-up closes.
- The user touches the mouse or keyboard. Auto's rule is unchanged: the first event ends the grant and the armed hold delivers it. In YOLO the Stop chord and the 1.5 s after the first held event end it, as for a loan.
- Its deadline passes: 20 s after its opening click or the session's last typing (`POPUP_HOLD_CAP_MS`), or 60 s after its opening click (`POPUP_HOLD_MAX_MS`), whichever comes first (`popup_hold::renewed`).
- The session calls `input_queue done`, its display ends or is taken over, or it disconnects.

Then the grant ends and restores the pointer, the front app and its focused window, as ADR 0025 says. Nothing else in ADR 0025 changes.

A held grant runs only what the holding session asks next on that display. Another session's loan, or one on another display, would move the pointer and bring another app forward, which closes the pop-up, so it waits. The end of the hold ends the grant even with such a loan waiting: the front is put back first, and the mode then opens a new grant for what waited. That holds from the click that opened the pop-up to the restore: a grant that was held runs no other session's loan after the holding session's next one either, and a hold that ends while a loan runs ends the grant as that loan finishes. `input_queue::Queue` decides every one of these with the loan's outcome known. The cap ends the grant the same way, whatever waits. Allow on the card makes a held grant the user's and ends the hold.

Only a grant the mode opened is held. A grant the user opened with Allow still ends with the click, once its session has nothing more waiting (ADR 0013): the user allowed one click, and a hold would keep their pointer and front app for longer than they agreed to. The reply names the pop-up there too and says it may have closed. In Ask an agent can't yet choose in such a pop-up.

## Context menus (2026-12-16)

A posted right click already uses the same focus handshake as a left click. Neither brings the app to the front or moves the real pointer. An app may ignore the click while inactive, dismiss its menu immediately or place it at the real pointer on another display. A message bubble missing from the accessibility tree has no element for `show_menu`.

After a background attempt fails, an agent can retry a single `right_click` with `real_input: true` on an Agent Display. Both `computer` and `act_on_element` use the click loan in ADR 0013. For an element the click must hit its own window at its center. The queue refuses the retry in Ask, for a target that requires explicit approval, or during a manual Allow. It checks the grant again when the loan starts and while it runs. Only Auto and YOLO can keep the app in front for the next call.

The agent checks the display screenshot and chooses a visible item immediately with `computer` `left_click` and `real_input: true`. The second loan runs under the existing hold and checks the menu shown at that point. No new hold or exception to containment is needed.

## A click meant for a pop-up that closed is refused

`open_menu` refused an input meant for a menu that closed since the agent's last call (#48, #79, #276). It knew only windows at level 101 and read the window list after the call returned, which for a mode's grant was after the restore.

A menu is now a level 101 window or a pop-up of the shape above. The windows a screenshot shows are read as the screenshot is taken. A click is aimed at the front-most visible window at its point in that list. When that window is a pop-up of the shape above, the click goes out only while the same window is still the front-most one at the point, no fainter than it was shown. Otherwise it is refused with the closed-menu message and nothing is sent. The window is told by its number, and its shape is not judged again: a pop-up whose larger window moved is still the pop-up. A pop-up that a sheet or a document covered in the screenshot stops no click on what covers it.

The same holds for a press (`left_mouse_down`) and for a drag's press. The point is resolved once when the call arrives: its coordinates, a drag's start, or the Agent Pointer for a press without coordinates. The pop-up found there goes with the call.

The check runs when the call arrives and again as the press goes out, on every route a press can take. A posted press is checked in the input worker, after the waits for focus and for another display's input. An accessibility press, a title-bar grab, a press or drag through the DevTools pipe and a slider's drag pass one gate just before they press (`aimed_at`), with the hit test and the rule the input worker uses (`open_menu::press_reaches`). A title-bar grab takes only the pop-up's own window. A click or drag that waits for the user's pointer passes the gate before it waits, carries the pop-up's window number in its plan, and the loan checks it again before each event that presses. A click replayed from the Input Queue is checked the same way when it runs. A pop-up that closed in between, as when the hold ended, gets nothing, and neither does the window under it.

Keys and clicks elsewhere go out: a status bubble or a tooltip that left by itself must not stop the agent. The agent's own input forgets the windows it saw, since that input may have closed them.

## The background route says why no pop-up shows

Background input never brings an app to the front (ADR 0001), so such an app closes its pop-up as it opens, or shows none. After a background click on the plain route Agent Screen watches the clicked app's windows for 600 ms. One thread watches for every click and sleeps while there is none. It looks every 5 ms for a pop-up to open, and every 25 ms once one is open, since a window that left the screen stays gone. A look reads only which windows are on screen, and a window's description only when the window is new. When a pop-up appeared and went with the app in the background, the reply to that click says the app shows pop-ups only while in front and to make the click that opens one with `real_input`. The app is remembered until Agent Screen quits. On a display that has not heard it yet, the first background click in that app that opens nothing gets a shorter note, once. A pop-up that opened off the display, as a menu the app places at the real pointer, is reported too.

Each click has its own watch. A reply takes a watch's result only once the watch is finished: it saw a pop-up come and go, it saw one off the display, its 600 ms passed, or the session's next input on the display cut it short, since that input may close a pop-up itself. Until then the watch says nothing and its result stays for a later reply, so a pop-up that closes after the click's own screenshot is still told, and one that opens late is not told as one that never opened. A watch cut short never says that nothing opened. Whether the app was in front is read with the look that saw the pop-up gone, and with the last look, not when the reply is written.

The watch looks at intervals, so it cannot see a pop-up that opens and closes between two looks. A pop-up on screen for less than the longest gap between two looks can be missed. Measured in the test app with the Mac at load 25 to 50, the looks for a pop-up to open came 7 ms apart on average and 42 ms apart at worst, where a look waited for WindowServer. The watcher runs at the user-interactive priority so that a build delays it less.

A hold teaches the same only when all of this is seen (`popup_hold::learned_from_hold`): the pop-up was open, with its app in front, as the hold ended; the grant's end restored the user's front app, the restore was confirmed, and that app is known, is another than the pop-up's and is still in front after the wait; the pop-up was gone after; and the session sent no input since the click that opened it. A grant whose end only checked the user's front app, a restore that failed or was not confirmed, a front app that could not be read, or a choice the agent made in the pop-up teaches nothing.

## Typing keeps the hold (2026-12-11)

A search box is the common case where the pop-up a real click opens needs keys before a choice. In WeChat 4.x an agent in YOLO made a `real_input` click on the search box. Its results pop-up opened and the grant was held. The agent then sent `cmd+a` and typed a name. The first key ended the hold, the user's front app came back, and WeChat hid its results: no result ever showed, and Return did nothing. Under the first rule an agent could not search and pick in such an app.

Keys and typed text the holding session sends to the held display now keep the hold (`popup_hold::Next`). They go where keys on that display go, which after the click is the field it focused, and they run with the app in front, so its results show. Each renews the cap: 20 s from the last typing, and never more than 60 s after the click, so an agent that types without end still gives the front back.

Return, keypad Enter, Escape and Tab, alone or among other keys or in typed text, choose, cancel or leave the field. After one has run, the hold ends unless a pop-up of the app is still open on the display (`popup_hold::after_next_input`): the one the hold is for, or one the app opened since the click. Return that chose a result closes the results, and the front comes back. Tab that moved to the results' list leaves them open, and the agent chooses next. The look comes after the wait for a closing menu to fade, 300 ms at most.

An app may draw the results for new text in a new window. Once the session has typed, a hold whose pop-up left the screen follows another pop-up of the same app on the display that was not on screen before the click (`popup_hold::follows`). Before any typing the first rule stands: the pop-up closed, and the hold ends.

A click, a scroll, a drag and an element action end the hold as before. The other ends are unchanged: the user's first touch, the pop-up closing, `input_queue done`, the display's end or Takeover, the session's disconnect. No other session's loan runs while the agent types, and only a grant the mode opened is held.

The reply to the click that opened the pop-up says the agent may type into the field first, and a key or typed text that kept the hold says so in its reply. Text typed under a hold no longer gets the note that it went to an open menu: the field the click focused takes it.

## Considered options

- A second argument on the same call, for the item to choose. The agent learns where the item is only from the screenshot of the open pop-up, so the pop-up has to live across two calls.
- Holding until the cap whatever the agent does next. The user's front app would stay away for 20 s after a choice that took one.
- No cap, until the pop-up closes. An agent that stops calling would keep the user's front app away.
- Holding a grant the user opened. The user allowed one click, and the card would have to say that the app then stays in front for up to 20 s. Left for a later decision.
- Leaving the handed-over app in front for the session. The user's keys would go to a window they cannot see.
- Ending the hold at every key, as at first (2026-12-02). A search box's results never show, so the agent can't choose one.
- Keeping the hold through Return, Escape and Tab as through other keys. A Return that chose a result would leave the user's front app away until the cap.
- Typing that renews the cap with no upper bound. An agent typing in a loop would keep the user's front app away.

## Consequences

- In Auto and YOLO the agent's app can stay in front for 20 s after a real click, up to 60 s while the agent types, and longer across holds that further real clicks open, with the Red Glow on. The user's first touch still ends it in Auto.
- A session that scrolls in the held pop-up ends the hold, and the app may close the pop-up. The next click aimed at it is then refused, and the agent opens it again. Typing keeps the hold, for 60 s after the click at most.
- A real click that opens nothing takes up to 400 ms longer to give the pointer back, in every mode: the look runs in a grant the user opened too, so the reply can name the pop-up.
- The queue's card, and the Input Bar outside YOLO, show a held grant's time since its last start or renewal against 20 s, where an idle grant counts toward 30 s. In YOLO the Input Bar shows the Stop chord instead.
- A background click costs one more read of the window list and a watch on the shared thread. Measured 2026-12-02 in the test app at load 25 to 50: 25 ms of processor time when nothing opens (94 looks in 690 ms), 16 ms when a pop-up opens and stays (28 looks), and 5 ms or less when a pop-up came and went or opened off the display, where the watch stops early.
- Another session's loan waits out the hold, and every further hold the holding session's real clicks open, then runs in a new grant after the front is back. No fixed time bounds that wait.
- A click, press or drag aimed at a pop-up costs one read of the window list when the call arrives and one hit test as the press goes out.
- A `real_input` click the queue refused before it pressed leaves the hold on, so the agent's app stays in front until the cap or another end.
