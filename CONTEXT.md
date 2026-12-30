# Agent Screen

Agent Screen gives each AI agent session its own virtual display on the user's Mac, so the agent can operate GUI apps without taking over the user's screen, cursor or keyboard. The user can watch any agent's display and step in.

## Language

### Displays

**Agent Display** (Agent 显示器):
A virtual display owned by one Agent Session (up to four per session). When the session stops using it, it closes if empty and otherwise becomes a Review Display. One the user creates from Peek has no session.
_Avoid_: Agent Screen (the app's name), virtual screen, screen, bay

**User Display** (用户屏幕):
An Agent Session's handle to one of the user's physical screens, attached with `use_display` when the user allows it. It moves no windows, never shows in Peek, and all its input goes through the Input Queue.
_Avoid_: host screen, real monitor, primary display

**Phone Screen** (手机屏幕):
A phone connected to this Mac (Android, iPhone over USB, iPhone Mirroring or an iOS Simulator), attached with `use_display` and `phone`. Input to it never moves the Mac's pointer or focus.
_Avoid_: mobile display, mirrored window, device bay

**Phone Route** (连接方式):
The driver used for a Phone Screen. USB control requires iOS 27 or later and uses CoreDevice. Earlier versions can use iPhone Mirroring on compatible devices. The route stays fixed until the device disconnects.

**Display Holder**:
The process of Agent Screen's that owns every virtual display. It ends with the app, except while an update restarts it: then it keeps the displays for the new version.
_Avoid_: display server, daemon, helper

**Spare**:
An Agent Display that closed while empty and stays connected, out of sight, for the next display of its size to reuse.
_Avoid_: pooled display, idle display

**Transit Display** (中转区):
The hidden display where a returning Handover waits while that experimental setting is on. Its windows are the user's; activating the app brings them back.
_Avoid_: parking display, closet (AeroSpace's), holding display, Review Display

**Hidden Display** (隐藏的显示器):
An online display that isn't one of the user's screens: an Agent Display, a Spare, the Transit Display, or AeroSpace's closet (AeroSpace 的隐藏屏 in UI copy).
_Avoid_: virtual display (a Sidecar iPad is virtual too), fake display

**Review Display** (待查看显示器):
An Agent Display whose session stopped using it while windows remain. It takes no agent input and waits for the user to decide where its windows go. It says nothing about whether the task succeeded.
_Avoid_: Ended Display, finished display, orphaned display, dead display

**Display Label**:
How the user tells Agent Displays apart: the client's name plus the agent's task title, or the project folder.
_Avoid_: display name, title

**Displays Window** (显示器窗口):
The window where the user arranges their screens to scale, loads the last layout they applied for those screens and chooses a Park Side. A marker represents the Park Side. Individual Agent Displays stay off the map.
_Avoid_: display settings, arrangement panel

**Park Side** (停放侧):
The side of the user's screens Agent Displays park on: Auto, Left or Right. Settings calls it Side of Your Screens.
_Avoid_: closet side, parking direction

**Stored Link** (已存的链接):
Where Universal Control stored another Mac's screen meeting this Mac's display. "Linked" means stored, not connected.
_Avoid_: connection, UC config, edge

### Sessions and viewing

**Agent Session**:
One run of one agent (a Claude Code or Codex conversation) connected to Agent Screen. It addresses its displays by handle; a short Disconnect Grace lets a reconnecting client keep them.
_Avoid_: agent, client, worker

**Pipe**:
The `AgentScreen mcp` process a client starts for one Agent Session, forwarding its MCP messages to the app, where the tools run.
_Avoid_: MCP server (the tools, in the app), proxy, bridge

**Viewer** (Viewer):
The floating panel that shows one display live and sends the user's input in its picture to the display's apps. Chinese copy keeps the English name.
_Avoid_: control panel, popup, window

**Viewer Pointer Portal** (Viewer 指针传送门):
When the user's pointer enters the Viewer's live picture below the menu bar strip with no button held and no window covering it, Agent Screen moves the real system cursor onto the Agent Display once while drawing a live surrogate cursor layer in the Viewer. Clicks, drags, scrolls, pop-ups and hover run natively on the Agent Display until the pointer leaves the picture or hits a covering window, when it returns to the matching User Display point. A window drag respects the edges of the Agent Display while the button is down.
_Avoid_: Viewer Passthrough, warp click

**Peek**:
The strip of live display thumbnails under the menu bar icon. Displays in use come first, Review Displays after.
_Avoid_: preview, hover panel

**Web Preview** (网页预览):
A read-only loopback browser page that shows one live Agent Display behind a random token. It sends no input and never starts a Takeover.
_Avoid_: remote desktop, screen share, web viewer

**Agent Pointer**:
The marker the Viewer and Peek draw where the Agent Session last pointed. It is never on the display, so agent screenshots don't contain it.
_Avoid_: agent cursor, ghost cursor

**Recording** (录制):
A video of a display its Agent Session asked for, with a timeline of actions and Takeovers. The window that lists them is Recordings (录制列表).
_Avoid_: capture, screencast

### Stepping in

**Takeover** (接手):
The user operating an Agent Display or Phone Screen while its session's input is refused. It begins with the user's first press or scroll in the Viewer, or Take Over (接手操作). It ends when the user hands control back, or, on an Agent Display, when the session ends it after a Done Signal.
_Avoid_: pause, lock, manual mode

**Dismissal**:
The user ending what an Agent Session may be using: closing an Agent Display, detaching a User Display, removing a Phone Screen or disconnecting its agent, or quitting or reopening the app. It asks first while a session would lose access. A Takeover, which the user hands back, is not one, nor is turning a permission off, which applies at once.
_Avoid_: close (for all of them), kill, revoke

**Done Signal**:
During a Takeover of an Agent Display, a sign the user may be done. The session may end the Takeover only when it sees its step done. Phone Screens have none.
_Avoid_: auto hand-back, timeout

**Control Request**:
During a Takeover, a request to hand the display or phone back. The user answers Let … Continue or Keep Control (保持接手).
_Avoid_: resume request, reclaim

**Help Request** (求助):
An Agent Session asking the user to step in on its Agent Display or Phone Screen, with a reason and steps. On an Agent Display the answers are a Takeover, Continue, Give or a Reply; phones and User Displays offer fewer.
_Avoid_: escalation, alert, ping

**Reply** (回复):
The user's own words for an Agent Session, typed on the Help Card and relayed exactly as typed.
_Avoid_: message, chat

**Phone Access Request** (手机控制请求):
An Agent Session asking on the Help Card to connect to a Phone Screen. The user answers Allow (允许) or Decline (拒绝); a declined phone stays Kept until the user allows it.
_Avoid_: device pairing, phone permission

### Cards

**Help Card** (求助卡片):
The card under the menu bar icon while a Help Request is open, with the display's picture, the reason, the answers and Later.
_Avoid_: alert, popup, banner

**Resumed Card** (已继续):
The card that says an Agent Session ended a Takeover itself after a Done Signal, with Take Over to take the display back.
_Avoid_: hand-back notice

**Bug Report Card** (问题报告卡片):
The card where an agent's bug report waits for the user's review: Open on GitHub, Not Now or Turn Off. It waits behind the Help Card, the Resumed Card and Peek.
_Avoid_: report dialog, consent popup

**Update Card**:
The card for an update of Agent Screen. It names a downloaded update once per version, with Restart to Update and Later. After Check for Updates… it shows each step, from the check to the restart, until the user closes it.
_Avoid_: update dialog, update banner

**Crash Card**:
The card at the launch after Agent Screen quit unexpectedly. Report… puts the crash, redacted, on the Bug Report Card.
_Avoid_: crash dialog

### Windows

**Placement**:
Moving an app window onto or off an Agent Display, by the Agent Session or the user.
_Avoid_: pull, move, send back

**Handover** (交给):
The user giving one of their windows to an Agent Display, or the Autonomy Mode taking it. It always returns to the user, who can also Take Back (取回) it. When the session stops using the display, a Hosted Panel attached to it, or one that stands alone and stops its app, returns with it.
_Avoid_: share, assign. Its buttons are Give (交给) in the Viewer, Give a Window (交给它一个窗口) on the Help Card and Hand Over (交给它) on a Window Request card.

**Hosted Panel** (打开或存储面板):
An Open or Save panel that another process draws at the frame of an empty window of the app that shows it. Accessibility can't move it, and the app takes no input until it closes. A sheet belongs to the window it is attached to and stays for review with one that does. When macOS doesn't show which window that is, it stays with any that may be it. If its app returns from an ended display and it can't, or macOS doesn't show that it did, the Viewer opens on the Review Display it is on, unless a Viewer is open.
_Avoid_: remote window, sheet (only some are), file dialog

**Window Request**:
An Agent Session asking the user for one of their windows: Hand Over or Keep. A window another live session holds moves by Window Turn instead.
_Avoid_: window permission, borrow

**Window Recovery** (找回窗口):
Bringing a window that isn't on the user's screen (minimized, hidden, on another Space or closed) onto an Agent Display with no request. A Kept Window still needs a Window Request, even when No restrictions is on.
_Avoid_: ask the user to open it, Dock click request

**Window Turn** (轮用):
Agent Sessions taking turns at one window with no card. The holder says `use` (正在占用), `free` (暂时不用，可以拿走) or `done` (用完了).
_Avoid_: lock, lease, mutex, queue, borrow

**App Turn** (轮流输入):
One display's exclusive delivery of input to an app's process for one call.
_Avoid_: app lock, focus lock

**Window Authorization** (窗口授权):
The user's explicit instruction letting one Agent Session take their windows without asking again, once or for the session. Revoke (撤销授权) ends it.
_Avoid_: full access, unattended mode, blanket permission

**Disposition**:
The Agent Session's verdict on one of its windows: keep for review, or close.
_Avoid_: cleanup flag, keep/delete mark

**Kept Window** (留下的窗口):
A user window the user took back or answered Keep for. No Autonomy Mode takes it unless No restrictions is on. Window Recovery still asks first, even when No restrictions is on.
_Avoid_: excluded window, pinned, locked

**Element Number**:
The number `get_window_state` gives an element, never used again for another in the same window. It is stale once the element, its window's title or later input says the element may show another view, as when a chat app reuses one text field for every conversation. An agent acts only on what it saw, so a stale number is refused.
_Avoid_: element id, index

**App Note** (应用笔记):
What agents learned about operating one Mac app, per bundle id: Built-in (内置) or Learned (已学习). Never messages, personal data or credentials.
_Avoid_: app memory, app tips, playbook

### Real input and autonomy

**Autonomy Mode** (自主模式):
The user's standing answer to how any Agent Session may take what they are using: Ask (询问) asks each time, Auto (自动) takes what is idle and stops at the user's touch, YOLO takes it at once. No mode covers a Protected App, a Kept Window, a Takeover or a Help Request. No restrictions lifts only the Protected App and Kept Window blocks, and never a Takeover or a Help Request (Window Recovery still asks for a Kept Window).
_Avoid_: approval mode, permission mode, trust level, full access, unattended mode

**No restrictions** (不拦截任何弹窗与 app):
The setting that lifts Agent Screen's blocks on Protected Apps, Kept Windows, macOS prompts, Secure Input and password fields. It never overrides a Takeover or a Help Request, and Window Recovery still asks for a Kept Window.
_Avoid_: unrestricted mode, god mode

**Protected App** (受保护的 app):
An app no Autonomy Mode acts on by itself, such as System Settings, password managers and the agent's client app.
_Avoid_: blocked app, sensitive app, denylist

**In Use** (在用):
A user window the user recently used, or whose app plays video or holds a call. Auto leaves it alone.
_Avoid_: active window, busy window, focused

**At Rest** (空闲):
The user's pointer and keyboard briefly untouched, with the screen unlocked. Auto uses them only then.
_Avoid_: idle, away

**Input Request** (申请指针和键盘):
An Agent Session asking to use the user's pointer and keyboard on its Agent Display or User Display, for an action background input can't do. UI copy calls it "your mouse" (你的鼠标).
_Avoid_: borrow, lease, takeover

**Input Queue**:
The Input Requests of every Agent Session, run one at a time in the order they came.
_Avoid_: pool, lock

**Input Grant** (放行期):
The permission for the Input Queue to run, opened by Allow or by Auto and YOLO. Stop (停止) ends it.
_Avoid_: blanket access, Takeover

**Popup Hold**:
An Input Grant kept open after a real click opens a pop-up, so the session's next action can choose from it before anything else runs.
_Avoid_: menu lock

**Input Loan** (借出):
One operation's exclusive use of the user's pointer and keyboard during an Input Grant, on an Agent Display or User Display.
_Avoid_: lease, borrow. Keyboard Borrow is a different thing.

**Keyboard Borrow** (借用键盘):
One `type` or `key` call that goes through the user's input method.
_Avoid_: focus steal, IME mode

**Red Glow** (红光):
The red light along the user's screens while an Agent Session has, or may take, their pointer or keyboard. With no screen of theirs connected, as with the lid closed, it shows on every Agent Display instead, for Input Loans only, and any display change ends what runs under it. Once it no longer covers what an Input Grant started under, or nothing proves that it does, the grant ends, whoever opened it, with its Input Loan, its Popup Hold and every request that waited to run in it; none of them runs once the glow is back. Without it, no real input is sent, and an Input Grant holds none of the user's back.
_Avoid_: red edge, border, indicator, halo

## Copy conventions

- One name per concept, in both languages, as the entries above give it.
- In Chinese copy, "agent" follows the English casing: lowercase inside a sentence, "Agent" at its start and in the term Agent 显示器. Apps are "app".
- Not Now (暂不) declines: the Input Request or bug report doesn't come back. Later (稍后) only puts something off: the Help Card, or Settings before setup is done.
- Chinese quotes are “” only.
- The Autonomy Mode's names are Ask (询问), Auto (自动) and YOLO, which Chinese copy keeps in English. The Stop chord is written ⌃⌥⌘. in both languages.
