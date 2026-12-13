# Agent Screen

Agent Screen gives each AI agent session its own virtual display on the user's Mac, so the agent can operate GUI apps without taking over the user's screen, cursor or keyboard. The user can watch any agent's display and step in.

## Language

**Agent Display**:
A virtual display owned by exactly one Agent Session. It is created the first time the session needs a screen; a session that needs another screen at once can ask for up to four (ADR 0016). When the session stops using it, it closes by itself if no window is left on it, and otherwise becomes a Review Display. The user can also create one from Peek; it then has no Agent Session.
_Avoid_: Agent Screen (the app's name), virtual screen, screen, bay

**User Display** (用户屏幕):
An Agent Session's handle to one of the user's active physical screens (main or external), attached with `use_display` when "Allow agents on your screens" is enabled (ADR 0032). It does not create a virtual display, never moves or adopts windows, never shows in Peek or Review, and routes all input through the Input Queue under the active Autonomy Mode. Detaching it leaves the user's screen and windows untouched.
_Avoid_: host screen, real monitor, primary display (external displays are User Displays too)

**Spare**:
An Agent Display that closed while empty and stays connected, out of sight, so the next display of its size reuses it instead of adding one: as long as displays were used within the last hour, and a few minutes past that. It belongs to no Agent Session and shows nowhere in the UI.
_Avoid_: pooled display, idle display

**Transit Display** (中转区):
The one hidden display where a Handover waits when it returns without the user asking for it, while that experimental setting is on (ADR 0031). It belongs to no Agent Session. A window on it is the user's own window, out of sight. It goes to its return location when the user activates its app from the Dock or a launcher, not Command-Tab, or takes it back, and an Agent Session takes it as it takes any user window. The display is made when the first window needs it and ends when it is empty, as a Spare.
_Avoid_: parking display (Agent Displays park on a side), closet (AeroSpace's), holding display, Review Display

**Displays Window** (显示器窗口):
The window, from the menu bar icon's menu or Settings, that draws the user's own screens to scale, lets the user arrange them (ADR 0034), holds the Park Side selector, and says what Universal Control's Stored Link means for the pointer. It draws no Hidden Display. The only display configuration it writes is the user's Apply; it writes no Universal Control preference. It re-reads when it opens, becomes key or the displays change.
_Avoid_: display settings, arrangement panel

**Park Side** (停放侧):
The side of the user's screens Agent Displays park on: Auto, which takes the side away from the other Mac a Stored Link names, or Left or Right as the user picks it (ADR 0026). Settings calls it Side of Your Screens.
_Avoid_: closet side (AeroSpace's closet follows it), parking direction

**Hidden Display** (隐藏的显示器):
An online display that isn't one of the user's screens: an Agent Display of any instance, a Spare or filler, the Transit Display, or AeroSpace's closet. UI copy calls the closet AeroSpace's hidden display (AeroSpace 的隐藏屏). Universal Control counts Hidden Displays like any other, so one can hold the outer edge where another Mac attaches.
_Avoid_: virtual display (the user's Sidecar iPad is virtual too), fake display

**Stored Link** (已存的链接):
What Universal Control has stored about where another Mac's screen meets a display of this Mac, as the user arranged it in System Settings. The Displays Window reads it and resolves its end against every online display, Hidden Displays included. "Linked" means stored: a Stored Link isn't a live connection. Only System Settings writes it.
_Avoid_: connection, UC config, edge

**Display Label**:
How the user tells Agent Displays apart: the client's name plus a task title the agent gives when creating the display, or the project folder when it gives none.
_Avoid_: display name, title

**Review Display** (待查看显示器):
An Agent Display whose Agent Session stopped using it, by `end_display` or after its disconnect grace expired, while windows remain on it. It accepts no agent input and waits for the user to decide where its windows go. Until then the user can keep using its windows in the Viewer: their clicks and keys reach the windows, and no Takeover starts, as there is no Agent Session to refuse. It says nothing about whether the task succeeded.
_Avoid_: Ended Display, finished display, orphaned display, dead display

**Agent Session**:
One run of one agent (a Claude Code or Codex conversation, for example) connected to Agent Screen. Most sessions have one Agent Display or none; one that asks gets up to four at once, and calls its displays by their handles. Its Window Authorization covers all of them, and a window on one of its displays is its own on the others (ADR 0016). When its last control connection closes without another open connection for the same session key, Agent Screen waits a 2-second Disconnect Grace for a reconnecting client to rebind its displays on any tool call before ending them.
_Avoid_: agent, client, worker

**Pipe**:
The `AgentScreen mcp` process an agent's client starts for one Agent Session. It tells the app who the client is and forwards the session's MCP messages; the tools run in the app, so an update reaches every session at its next call. It ends when its client closes it or exits (ADR 0021).
_Avoid_: MCP server (the tools, in the app), proxy, bridge

**Viewer** (Viewer):
The floating panel that shows one Agent Display live and lets the user operate it: their clicks, keys and scrolls in its picture are sent to the display's apps (ADR 0014, ADR 0008). Viewer Passthrough will replace that. Chinese copy keeps the English name.
_Avoid_: control panel, popup, window

**Viewer Passthrough** (直通):
Planned (ADR 0029); the rules are in `crates/model/src/passthrough.rs` and the macOS side has not shipped. While the user's pointer is over the Viewer's picture of a display they may operate, the real pointer is on that Agent Display at the matching point, and the user's clicks, keys, scrolls and input method reach its apps as native input. The app they click becomes active, and system gestures act on the Agent Display meanwhile. It starts when the pointer moves onto the picture of a display the user already operates (made from Peek, a Review Display, or one in Takeover), with no button held, no Input Grant or Keyboard Borrow running and the screen unlocked. Over a live agent display hover changes nothing, and the user's pointer stays off it while the agent works; the user's first press or scroll in the picture starts the Takeover and Passthrough, and that press or scroll reaches the app. It ends when the pointer leaves the picture with no button held, or when the display ends, the Takeover ends, the Viewer collapses or switches display, an Input Grant or Keyboard Borrow starts or the screen locks. The pointer then comes back where the Viewer drew it, so it never jumps and moves at the user's speed at any picture size. It covers only the user's input; Agent Sessions still work in the background (ADR 0029).
_Avoid_: forwarding, mirroring, remote control

**Peek**:
The strip of live thumbnails of every Agent Display that appears when the user hovers the menu bar icon, and stays up after a click on it. Displays in use come first, Review Displays after them.
_Avoid_: preview, hover panel

**Web Preview** (网页预览):
A read-only local browser page (`http://127.0.0.1:<port>/d/<token>`) that shows one live Agent Display over loopback without opening the Viewer. Each live Agent Display gets its own random token, which expires when the display ends; the page sends no input and never starts a Takeover (ADR 0019).
_Avoid_: remote desktop, screen share, web viewer

**Takeover** (接手):
A state of an Agent Display in which the user operates it and the owning Agent Session's input is refused. It begins with the user's first press or scroll in the Viewer's picture of the display, never with hover, or with Take Over (接手操作). It pauses any Window Authorization for that display. It ends when the user hands control back, through the interface or an explicit instruction in the conversation that the Agent Session relays, or when the Agent Session ends it itself after a Done Signal, having seen its step done (ADR 0027). Collapsing the Viewer or switching displays asks the user at once with a Control Request; it and waiting alone keep the Takeover. No Autonomy Mode ends, shortens or works around it.
_Avoid_: pause, lock, manual mode

**Done Signal**:
During a Takeover, a sign that the user may be done: they collapsed the Viewer or switched it to another display, or they used the display and then left it alone for 20 s. Reopening the Viewer, any input or Keep Control withdraws it. The app moving the Viewer itself is no Done Signal, though any way the Viewer leaves a display ends a press held there. It wakes the Agent Session's wait once, with a screenshot and its id, once 5 s have passed since the user's last input and only if it still stands after that screenshot. It never ends the Takeover by itself: the session looks, and only when it sees its step done may it end the Takeover, on the signal it heard, never within 5 s of the user's last input on the display. The user then sees the Resumed card (已继续) with Take Over (ADR 0027).
_Avoid_: auto hand-back, timeout

**Help Request** (求助):
An Agent Session asking the user to step in on its Agent Display, with a reason (a login, a captcha) and up to five steps. The user answers it in one of four ways: a Takeover, which answers it when they hand control back; Continue, which lets the session go on without a Takeover; a Handover of one of their windows to that display with Give; or a Reply. Only a session whose MCP server says it understands these answers is offered the last three. During a Takeover only the hand-back answers it. It also ends when the session withdraws it or the display ends (ADR 0015).
_Avoid_: escalation, alert, ping

**Reply** (回复):
The user's own words for an Agent Session, typed on the Help Card or the notification to answer a Help Request. Agent Screen relays them exactly as typed, up to 2000 characters, and marks them as the user's; it does not read or check them.
_Avoid_: message, chat

**Help Card** (求助卡片):
The card that drops from the menu bar icon while a Help Request is open: the display's picture, the agent's reason, and its answers: Take Over, Continue, Reply, Give a Window and Later, which puts it off. It stays until the Help Request ends or the user puts it off, and steps aside during a Takeover. A new Help Request brings it back, even with the same reason.
_Avoid_: alert, popup, banner

**Bug Report Card** (问题报告卡片):
The card that drops from the menu bar icon, in the Help Card's family, when an agent's bug report waits: the agent, the report's title, Show Report for the whole report, what Open on GitHub does, and Open on GitHub, Not Now and Turn Off. Every report waits here, and Open on GitHub opens that one report's form and no other. It waits while the Help Card shows (ADR 0024).
_Avoid_: report dialog, consent popup

**Recording** (录制):
A video of an Agent Display that its Agent Session asked for, with a timeline of the session's actions and the Takeovers. It ends when the session stops it, when the display ends, or after 30 minutes. The window that lists them is Recordings (录制列表).
_Avoid_: capture, screencast

**Keyboard Borrow** (借用键盘):
One `type` or `key` call that goes through the user's input method. For the call, the agent's app has keyboard focus and the user's keys reach it (ADR 0008). The Red Glow shows while it lasts. In Auto it waits for the keyboard to be At Rest; in YOLO it starts at once (ADR 0025).
_Avoid_: focus steal, IME mode

**Input Request** (申请指针和键盘):
An Agent Session asking to use the user's own pointer and keyboard on its Agent Display, for an action that background input can't do, such as a drag in a web page of the user's browser, choosing an Electron app's menu item while a text field has focus, or a click an app took only partway in the background. It waits in the Input Queue until the user allows it or the Autonomy Mode lets it run, and is declined when the user answers Not Now. UI copy calls what it asks for "your mouse" (你的鼠标).
_Avoid_: borrow, lease, takeover

**Input Queue**:
The Input Requests of every Agent Session waiting their turn, one at a time, in the order they came.
_Avoid_: pool, lock

**Input Grant** (放行期):
The permission for the Input Queue to run, including requests that arrive while it runs. The user opens it with Allow. In Auto and YOLO the Autonomy Mode opens it, with no card, and it ends as soon as nothing waits or runs. When a real click in such a grant opens a pop-up, the grant is held: it stays open, with the agent's app in front, until the session's next click, scroll, drag or element action on that display has run, the pop-up closes or 20 seconds pass, and runs nothing else meanwhile. Keys and typed text keep it, as a search box needs before its results can be chosen, and restart the 20 seconds, for 60 seconds after the click at most; Return, Escape or Tab end it unless a pop-up of the app is still open after them (ADR 0028). The user ends any grant early with Stop (停止), which in Auto and YOLO also returns the mode to Ask. It ends when the user touches the mouse or keyboard, when the queue has been idle for 30 seconds, or when no operation is waiting or running and every participating Agent Session has declared itself done. One session cannot end the others' permission. In YOLO a touch does not end it; the Stop chord does.
_Avoid_: blanket access, Takeover

**Input Loan** (借出):
One complete operation's exclusive use of the user's pointer and keyboard on its own Agent Display during an Input Grant. Other sessions wait until it has released its inputs. Completing a loan leaves the grant open for the next operation. Normal grant completion restores the user's pointer and front window; user-initiated revocation of a grant the user opened leaves the pointer and front window where the user took control, and of a grant the Autonomy Mode opened restores them, since the user never gave them up. Both release the agent's held keys and buttons.
_Avoid_: lease, borrow. Keyboard Borrow is a different thing: one input-method call that needs no permission.

**Agent Pointer**:
The marker the Viewer and Peek draw where the Agent Session last pointed or clicked. It is never part of the display itself, so the agent's screenshots do not contain it.
_Avoid_: agent cursor, ghost cursor

**Placement**:
Moving an app window onto or off an Agent Display. Either the Agent Session or the user can place a window. While a window sits on any virtual Agent Display, its active Placement or Handover record decides which Agent Display owns it across arrangement shifts (ADR 0018).
_Avoid_: pull, move, send back

**Handover** (交给):
The user giving one of their own windows to an Agent Display so the Agent Session can work in it, through the interface or a conversation instruction, or the Autonomy Mode taking it. A Window Authorization can allow the Agent Session to do the Placement without asking again. A handed-over window keeps its return location and always returns to the user: when the Agent Session stops using its display, or to the Transit Display then when that setting is on (ADR 0031), or when the display is dismissed. A Handover the user makes with Give, from the Viewer or the Help Card, to a display with an open Help Request answers it.
The user gets a window back with Take Back (取回); no other action is called Take Back or 取回.
_Avoid_: share, assign. Its buttons are Give (交给) in the Viewer, Give a Window (交给它一个窗口) on the Help Card and Hand Over (交给它) on a Window Request card; the concept is still Handover.

**Window Request**:
The Agent Session asking the user for one of their windows, by app or window. A window on an Agent Display no session holds, such as one the user made with Peek's +, is one of their windows, as on their screen (ADR 0017, 2026-12-11). The user answers Hand Over, which makes it a Handover, or Keep, and the window stays theirs. A window on a Review Display, or a Protected App's window another Agent Session holds, takes the same request, and the card names the holder. Hand Over then moves it as a Placement, and the holding session hears it in `turns`; a Handover the holder had from the user stays one and still returns to the user (ADR 0017). Any other window a live Agent Session holds moves by Window Turn, with no request (ADR 0030). In Auto a request for a window In Use waits as a line on the display's tile, with no card, and answers itself when the window is no longer In Use. A window that isn't on the user's screen takes no request: see Window Recovery.
_Avoid_: window permission, borrow

**Window Recovery** (找回窗口):
`place_window` or `launch_app` bringing a window that isn't on the user's screen onto an Agent Display by itself, in every Autonomy Mode, with no Window Request or Help Request (ADR 0007, #413). A minimized window comes out of the Dock unseen; a hidden app's window moves onto the display while the app stays hidden, and the app shows only when no other window of it would appear; a window on another macOS Space moves to the display's Space without switching the user's; a closed window reopens, as a click on the app's Dock icon would show it, through the Reopen Application event, `open -g`, then the app's Window menu. A Protected App's window, while No restrictions is off, a Kept Window and one the user took back keep the Window Request. The front app's minimized window and a hidden app with other windows stay where they are, since taking them would take the user's typing or show windows on their screen.
_Avoid_: ask the user to open it, Dock click request

**Window Turn** (轮用):
Agent Sessions taking turns at one window with no card, in every Autonomy Mode (ADR 0030). The session that has the window says what it needs of it with `turn` on a call it makes anyway: `use` (正在占用, the default: wait), `free` (暂时不用，可以拿走: take it between its steps, it comes back) or `done` (用完了: take it for good), optionally declaring a short `purpose` (<=40 chars) and yield promise (`in_seconds` or `at_step_end`). Its calls on the window count as use; 30 s without one ends `use`, and no call that sends input is cut short. A session that asks with `place_window` waits in line (short visits declaring `expect_seconds <= 30` may jump ahead of longer waiters unless the earlier waiter has waited 60 s) and gets the window when the holder is done, marks it free or has stopped using it. A window taken from a session that was not done goes back to it by itself when the taker is done or idle, or ends its display. A `done` window nobody waits for stays on the agent's display. Replies about such a window carry a short `turns` entry (`purpose`, `eta`, `want` included when set). A Protected App's window and a Review Display's still take a Window Request.
_Avoid_: lock, lease, mutex, queue, borrow

**App Turn** (轮流输入):
One Agent Display's exclusive delivery of input to an app's process, for one call: a `type` with its read-back, a key, click, drag, menu press, or a launch until its new window is caught. Another display's call waits up to 15 s, then fails with `app_busy`, naming the holder's session, with nothing sent. A real-input loan takes it too (ADR 0030).
_Avoid_: app lock, focus lock

**Control Request**:
During a Takeover, the Agent Session asking the user to hand its display back, with a reason. Agent Screen also opens one itself when the user collapses the Viewer or switches it away, unless they kept control; reopening the Viewer withdraws that one, and the session's own request takes its place (ADR 0027). The user answers Let … Continue, which ends the Takeover, or Keep Control (保持接手), and the Takeover goes on; Keep Control also withdraws any Done Signal, and leaving the Viewer asks nothing, until the user touches the display again. They can also explicitly hand control back in the conversation through the Agent Session. A request alone never ends the Takeover (ADR 0004).
_Avoid_: resume request, reclaim

**Window Authorization** (窗口授权):
The user's explicit instruction allowing an Agent Session to take a user window without another confirmation (ADR 0011). It can cover one Placement or persist for that Agent Session, on each of its displays, for all apps or named apps. A Takeover pauses a continuing authorization; handing control back resumes it. Revoking it (Revoke, 撤销授权) prevents future Placements without moving windows already handed over. It never covers a window another Agent Session holds, which moves by Window Turn, or on the user's answer or their words naming that window or app (ADR 0017, ADR 0030). Ending the session's last display or disconnecting the session clears it. A window the user takes back stays excluded until they explicitly authorize that window again. It is the user's word for one Agent Session; the Autonomy Mode is their standing answer for all of them. Either one is enough to take a user window.
_Avoid_: full access, unattended mode, blanket permission

**Autonomy Mode** (自主模式):
The user's standing answer to how an Agent Session may take what they are using: a window, their pointer and keyboard, or the front of their app. One mode covers every Agent Session. Ask (询问) asks each time, as a Window Request or an Input Request. Auto (自动) takes a window that is not In Use and uses the pointer and keyboard while they are At Rest, and stops at the user's touch. YOLO (YOLO) takes them at once. Only the user changes it, in Settings or the menu bar, and the seal enforces that (ADR 0036). Every mode is saved sealed (ADR 0036); YOLO stays on across lock, sleep and restart until the user picks another mode or presses Stop, and a locked screen sends no real input in any mode. No mode covers a Protected App, a Kept Window, a Takeover or a Help Request (ADR 0025), unless the user turns on **No restrictions** (不拦截任何弹窗与 app), which lifts Agent Screen's own blocks on Protected Apps, macOS prompts, Secure Input, password fields and Kept Windows after a warning the user confirms, and stays on until the user turns it off, through lock, sleep, restart and Stop (ADR 0032). On a User Display, the user's Allow on an Input Request's card lets that one action reach a Protected App or a macOS prompt. A window another live Agent Session holds moves by Window Turn in every mode (ADR 0030).
_Avoid_: approval mode, permission mode, trust level, full access, unattended mode

**In Use** (在用):
A user window the user clicked, typed into, scrolled or pointed at within the last 2 minutes, or whose app is playing video or holding a call. Auto leaves it with the user. A window on the Transit Display is In Use only for 2 minutes after the user's input there in the Viewer.
_Avoid_: active window, busy window, focused

**At Rest** (空闲):
The user's pointer and keyboard, untouched for 5 seconds, with no button held, no input-method composition, no password field focused and the screen unlocked. Auto uses them only then.
_Avoid_: idle (a Spare and a grant are also called idle), away

**Protected App** (受保护的 app):
An app no Autonomy Mode acts on by itself: System Settings, Keychain Access, Passwords, password managers, the app an agent's client runs in, and any app the user adds. Its windows and real input in them need the user's own answer in every mode.
_Avoid_: blocked app, sensitive app, denylist

**Kept Window** (留下的窗口):
A user window the user took back with Take Back or answered Keep for. No Autonomy Mode takes it for any Agent Session. It stops being kept when the user hands it over themselves or it closes.
_Avoid_: excluded window (the exclusion from one session's Window Authorization), pinned, locked

**Red Glow** (红光):
The red light along the edges of each of the user's screens while an Agent Session has, or may at any moment take, their pointer or keyboard: during an Input Grant, a Keyboard Borrow and a front hold. It is strongest while input goes out. It never shows on an Agent Display, so no agent screenshot contains it. Without it, no real input is sent.
_Avoid_: red edge, border, indicator, halo

**Disposition**:
The Agent Session's standing verdict on one of its windows: keep it for the user to review, or close it. The agent can revise it at any time; the user has the final say when dismissing the display.
_Avoid_: cleanup flag, keep/delete mark

**App Note** (应用笔记):
What agents learned about operating one Mac app, kept per bundle id: which controls answer background input, shortcuts, workarounds and the steps that worked (ADR 0037). Agent Screen ships Built-in notes (内置) for some apps; notes agents or the user write are Learned (已学习). An Agent Session sees an app's note once, with its first `launch_app`, `place_window` or `get_window_state` of the app, and records new ones with `app_notes`. Notes never hold messages, personal data or credentials.
_Avoid_: app memory, app tips, playbook

**Phone Screen** (手机屏幕):
A phone connected to this Mac: an Android device or emulator over ADB (USB or wireless), an iPhone on iOS 27 or later over USB through CoreDevice with no Xcode (ADR 0037), an older iPhone over USB through WebDriverAgent, an iPhone through macOS iPhone Mirroring, or a booted Xcode iOS Simulator (ADR 0033). Views iOS leaves out of the CoreDevice stream, such as the Lock Screen's passcode keys, are painted in the Viewer from a screenshot. An Agent Session attaches with `use_display` and `phone`, and gets a display handle of kind `phone` that `computer`, `get_window_state`, `act_on_element`, `launch_app` and the Takeover tools take; its screen is window 1. It shows as a live tile in Peek and opens in the Viewer, where the user's touch, scroll, keys and hardware buttons (Home and Back in the dock; mute, volume and power as side keys on the card's edge) start a Takeover. Input never moves the Mac's pointer or focus.
_Avoid_: mobile display, mirrored window, device bay

**Phone Route** (连接方式):
How Agent Screen reaches one Phone Screen: ADB, scrcpy, CoreDevice, WebDriverAgent over USB or the network, iPhone Mirroring or the Simulator. Each route has one driver behind `phone::hub`; capabilities, setup steps and stream tiers follow the route, never the phone's platform (ADR 0037). A USB iPhone on iOS 27 or later stays on CoreDevice until it is unplugged and never falls back to WebDriverAgent.
_Avoid_: backend, transport (for the whole route)

**Phone Access Request** (手机控制请求):
An Agent Session asking on the Help Card to connect to a Phone Screen. The user answers Allow (允许) or Decline (拒绝). A phone the user declined or disconnected stays Kept until the user allows it or explicitly instructs the agent in chat.
_Avoid_: device pairing, phone permission

## Copy conventions

- One name per concept, in both languages, as the entries above give it.
- In Chinese copy, "agent" follows the English casing: lowercase inside a sentence, "Agent" at its start and in the term Agent 显示器. Apps are "app".
- Not Now (暂不) declines: the Input Request or bug report doesn't come back. Later (稍后) only puts something off: the Help Card, or Settings before setup is done.
- Chinese quotes are “” only.
- The Autonomy Mode's names are Ask (询问), Auto (自动) and YOLO, which Chinese copy keeps in English. The Stop chord is written ⌃⌥⌘. in both languages.
