# Changelog

## 0.1.65 (2027-01-02)

### Features

- Agents can hover in native Mac apps without your pointer. Buttons that appear only under the pointer now show and can be clicked, in apps started after Agent Screen. Before, `mouse_move` reached these apps but nothing appeared. Native tooltips still need your pointer.
- On Windows, background clicks, typing, shortcuts and scrolling now reach the buttons, text fields and lists inside a window. Before, many apps ignored them although the agent was told they had worked. Agents can also double-click, drag scroll bars, and move, resize, maximize or close windows, all without taking your pointer. An app that brings itself to your front when it gets input, such as Edge, is sent back, usually within 30 ms. If Windows refuses that, the app stays in front. Pressing or filling a control by its number no longer brings its window to your front. While you work in another window of the same app, the agent is asked to wait when its input could take your focus. When something only responds to the real pointer, such as a menu bar, the agent gets an error that says so.

#### Agents finish tasks in fewer calls. The new `operate` tool opens an app, runs the steps and returns the resulting window in one call, and the display ends by itself afterwards. Before, an agent made separate calls to open the app, look, act and close.

Placing a window on an agent's display no longer waits a fixed 1.5 seconds. It waits that long only when a window manager such as AeroSpace could pull the window back.

Filling in a field of a web page in Safari and in apps that show pages with WebKit now works at once. Before, the page dropped the text unless the field had focus, and the agent had to type it key by key.

Lists in native apps now work in the background. A click selects the row, `⌘Z` undoes, and a dragged row lands where it was dropped, in another window of the same app too. Before, the app ignored these, or the drag waited for your pointer. Agents can't press `⌘C` or `⌘X`, so your clipboard stays yours.

Choosing an item of a closed pop-up button in a background app now works. Before, the app ignored the keys, so the agent opened the menu instead, and the menu took your keyboard while it was open. Item titles with a space work too.

A window you gave the agent no longer lands on top of the window you are working in when it comes back to your screen. Filling in a field or pressing a button no longer moves the window above yours either.

#### Phones used to appear in Peek and agent lists as soon as Agent Screen found them. Now choose **Add Device** in Peek or **Add & Allow** on a phone request. Until you add a phone, Agent Screen skips background discovery. Add previously detected phones once after upgrading.

Manage one connection at a time per device. Choose USB, LAN, Tailscale or EraMesh for Android, or link an iPhone Mirroring window to its USB phone. Switching ends agent control.

### Fixes

- Agent Screen now bundles scrcpy-server 5.2 and Google's adb 37.0.3, up from 5.0.1 and 37.0.0. When an Android phone can't send any video data for 10 seconds, its server now ends the stream instead of waiting forever. Once Agent Screen sees that the stream ended, it shows screenshots and tries to reconnect. A picture that freezes for another reason may take longer to recover.
- When a dialog comes up over a web page just as an agent presses a button behind it, the press is now refused, and the agent is told why and sees the dialog. Before, the press counted as done: it could work the covered button behind the dialog, or do nothing and leave the agent waiting.
- Agent Screen uses current versions of the libraries it is built on, with their security and memory-safety fixes. Saved settings, permissions and connected agents carry over.
- Agents type faster on a Mac with many windows open. Each key used to ask macOS to describe every window. Now Agent Screen asks again only when a window opened or closed. With OmniWM running, the same change cuts the work Agent Screen causes while idle.
- Scrolling an iPhone in the Viewer with the pointer near an edge of its screen no longer taps what is under the pointer.
- On Linux, text and keys an agent sends to a window now go to that window. Before, they went to whichever window had the keyboard focus, so text could land in another app on the agent's display.
- Clicks and typing reach background apps the first time. In an app with several windows, the first click on another window was often lost, and some Electron apps ignored clicks after you switched apps. Agent Screen now prepares every app the same way, without the extra click on the window's title bar it sent before.
- Agents finish tasks across several apps sooner. `operate` now goes on in a window the agent already has, on any of its displays and whichever tool put it there. Before, it said the app had no window, and the agent went on with slower single clicks. When the window an agent needs is open on your screen, the reply now says how to go on with `operate`; you are asked as before unless you told the agent to take it.
- Agents lose fewer steps when a task spans several apps. When an agent goes back to an earlier window, its steps no longer stop because that window comes to the front of the agent's display. A field or button is found by its name even when a heading or group has the same name. When a list row and something else hold the same name, a drag is refused instead of guessing which is meant. When an agent tries to open an app this Mac doesn't have, the reply names the running apps that show in the Dock.
- An agent that works in two apps on its display no longer gets stuck on the one behind. Once it had clicked in one app, macOS ignored Agent Screen's request to bring the other app's window forward, so choosing from a pop-up menu there failed, and clicks were refused because another window covered them. The window now comes forward every time, and the app you are using stays in front.
- Agents can use what comes after a long list in a window. Reading a window stops after 400 elements, and a sidebar with hundreds of rows used all of them, so the toolbar after it was missing and agents could not press its buttons. A read now leaves the list there, says how many rows it left, and reads up to 100 elements after it.
- In Auto or YOLO with the lid closed and no other screen on, an agent's `real_input` click waited 60 seconds and then reported only that nothing waited on it. Meanwhile Agent Screen kept trying to take your mouse about once a second. It still never uses your mouse without a screen to show the red glow on, but now it doesn't try, and it tells the agent the reason at once. When a real click times out for another reason, the agent now sees that reason too.
- Text an agent types into a busy web page keeps its spaces. macOS could take two spaces with a short word between them for a double space, so "Avenue Apartment 56" became "Avenue. Apartment56" and the call still reported success.
- An agent's first task after a quiet hour, or after Agent Screen started, often added a new virtual display while you worked, and every window on the Mac stopped drawing for a moment. Agent Screen now makes one display ready while you are away from the Mac, and keeps one for about a day after the last use.
- Agent Screen now updates itself with Sparkle 2.11.2, which includes that framework's latest security fixes. If you replace the app while a downloaded update waits, for example with a newer DMG, quitting keeps the copy you put there. Before, the waiting update was installed over it.
- Agents finish hover menus and list reordering in fewer calls: a step in `operate` can name the button or row it means. Before, a button that shows on hover, or a row that had just moved, needed another look at the window for its new number first.
- Agents can tell icon buttons apart when only a tooltip names them. The tooltip's text now shows beside the button in what the agent reads. Before, such a button had no name, and the agent had to guess from the picture or wait for a tooltip that never opened.
- An agent that waits a moment on its display now gets the screenshot with the answer. It used to need a second call to see what changed.
- Agent displays no longer fill your disk with desktop pictures. Since 0.1.61, every new agent display got a picture of its own: Agent Screen kept the picture it drew, and macOS kept a 16 MB copy for its wallpaper, and neither was ever deleted. Displays with the same number and size now share one picture, so macOS stops adding a copy per display. Agent Screen also removes the pictures it drew once no display has used them for a week, or for a month when a later display could use them again. It checks a minute after it starts and then once a day. It never removes a picture you chose, and it keeps those that check finds in use on a connected screen. The copies macOS already made are not removed.

#### Agents lost steps when windows of several apps lay over each other on their display: a click went to the window on top, and a covered Chrome or Electron window took no keys or text. Now the window a step is for comes in front of the other apps' windows on that display first. Your own front app and your screen stay as they are.

When you told an agent to take a window you have open and it asked for it without passing on your words, a card waited for your answer. The reply now tells the agent how to pass them on, so the window moves right away.

#### Agents reach buttons that show only under the pointer in fewer calls: `operate` takes a `hover` step. Before, they had to find the display and hover with a separate tool.

When an agent presses an element by its number, its pointer now goes there too. Before, an app the agent had hovered in still saw the pointer at the old place.

#### After a menu opened by a real click closed by itself, the agent could not click its button again: every try was refused as "different pop-ups", even after new screenshots, until it clicked somewhere else. Now one new screenshot of the display that no longer shows the menu is enough to open it again.

A click aimed at a menu that moved or changed size after the screenshot could choose another item. Agent Screen now refuses it and asks for a new screenshot, also when the menu moves while the click waits to go out. A screenshot that was cancelled or failed no longer counts as seen, so a click aimed at a menu in the picture before it is still refused if the menu closed. Each action is now checked against the screenshots the agent had when it asked for it. A new screenshot taken meanwhile does not let a click based on an older one through, and repeating a refused click stays refused until the agent takes a new screenshot. Zooming in on a part of the display does not replace the screenshot before it. If a menu opened by a real click moves, a zoom alone no longer lets the next real click through at the old place. A click, a key press, a held key or typing is also refused after a screenshot for which macOS did not say which windows were open.

## 0.1.64 (2026-12-29)

### Features

- Agents finish work on screen sooner. `launch_app` now makes the agent's display when it has none and returns a screenshot, where agents used to make three calls before they saw the app. `computer` takes a list of next actions in `then`, so an agent can fill in a form in one call. An action without a screenshot no longer waits half a second: Agent Screen goes on as soon as the app has reacted and the display is still.
- Agents answer sooner at the end of a task on screen. They used to make extra calls to mark each window and close their display before they replied. Now an agent can say with its last action whether to keep or close the windows, and the display ends by itself a minute later unless the agent goes on.
- Removing a phone, disconnecting its agent, detaching one of your screens and quitting or reopening Agent Screen used to cut off a working agent at once. Each now asks first and names the agents still using it; Cancel leaves them working. With no agent using it, nothing asks.
- The Viewer's × sat in the corner of the whole panel, so with several Agent Displays open you couldn't tell which one it would close. Now every display in the sidebar and in Peek has its own ×, always in view and named for its display. A new button folds the sidebar away for a bigger picture; while it is folded, or with one display open, the header shows Close for the display you are looking at. After you close a display, the Viewer moves to the one beside it instead of the first in the list.
- Switching the macOS Viewer to another agent's display used to mean closing it and going back to Peek. With two or more Agent Displays open, the Viewer now lists them on its right, live, with each task's name and who controls it. Click one to switch. The Viewer keeps the size you dragged it to when the next display has the same shape.

#### On Mac, Agent Displays now stay through an update. Restart to Update used to end every display agents were using, move their windows to your screen and make agents start over. Now the displays, their windows and the agents' own browser stay as they are while the new version opens, which takes a few seconds, and agents go on where they were. Links to a display's web preview keep working too.

Restart to Update asks again only when an agent is using a phone or your own screen, as those disconnect.

This starts with the update after this one: the version you have now still ends its displays when it restarts. Quitting Agent Screen removes its displays as before.

### Fixes

- On Mac, with "Allow agents on your screens" and "No restrictions" both on, agents can now find their way to macOS's prompts. Before, a prompt on an agent's display only told the agent to ask you, and one your window manager had parked out of view stayed there. Now the agent is told to answer it on your screen, and a parked prompt comes back into view. In YOLO nothing asks you first.
- An agent's second page in Chrome no longer fails now and then with "Google Chrome quit as it started". Agent Screen sometimes missed that the agents' Chrome was already running and started another one, which quit at once. It now recognizes its own Chrome by its connection to it.
- Agents now read clearer rules about waiting and finishing. They used to sleep for a fixed time, leave windows for you to sort, or work around an Agent Screen error without telling you. The tool descriptions now tell them to wait for the window to change, to keep waiting when their input is still queued, to mark each window keep or close before they end the display, and to report internal errors.
- On Mac, a Chrome window an agent opens no longer stays behind another Chrome window on the agent's display after that other Chrome briefly takes the front. The agent then clicked and typed in the wrong window.
- App notes survive a failed read. If Agent Screen couldn't read the saved notes when it first needed them, the next note an agent or you changed replaced all of them. It now changes nothing and tells the agent to try again.
- An app that makes its window only once it is shown no longer stays hidden, with no window, when an agent opens it. Its window opens on the agent's display.
- `act_on_element` no longer refuses a call that says `real_input: false` for an action that never uses the real pointer.
- On Mac, ending a display could report that a window failed to return after its app had already closed it. Agent Screen now releases that window even when the app keeps it in memory. If a window really fails to return, Agent Screen looks up the app name even when the window is off screen.
- With the lid closed and no monitor connected, agents can make and keep Agent Displays. Before, every new one failed because there was no screen of yours to park it beside. When your screen comes back, their windows also stay where they were on them; some ended up partly off their display.
- A Help Card that closed while it was opening could leave a gray shadow below the menu bar. The card and its shadow now disappear together when the request ends.
- The message about an iPhone's missing developer services no longer says "iOS iOS 27+".
- When macOS refused to let Agent Screen hold your keys during an app launch once, Agent Screen never tried again until it restarted, and keys you typed could reach the launching app. It now tries again at the next launch.
- On Mac, a cancelled launch could still move a window, and an old launch task could stop watching an app after it moved to another display. Agent Screen now revokes permission on cancellation and ignores results from the old display. When an agent ends a display and its app moves to another display in the same session, late windows follow the app. Closing the display yourself still stops the watch.
- On Linux, one app that stopped responding could hold up reading and using every other app on the same Agent Display for up to 25 seconds per request. Agent Screen now leaves other apps out of it and gives up on the hung one within seconds. If it cannot tell which app a window belongs to, it says so instead of reading another app's window with the same name. Text that could not be read is now an error, where it used to look like an empty field. A button press the app did not confirm is no longer followed by a second click, and the agent is told to check first. Cancelling one click, key or typing call no longer stops the agent's other calls, and lets go only of what that call pressed: a mouse button held for a drag stays down.
- On Linux, `AGENTSCREEN_LANG=en` or `AGENTSCREEN_LANG=zh` now sets the language of Agent Screen's own windows. Before, only the system locale counted, so the variable that works on Mac and Windows did nothing. Without it, the system locale still decides.
- On Linux, listing or moving a window while the display's compositor is slow to answer no longer holds up the app's other work. Before, one slow window list or move could freeze other agents' calls and the control server for up to 3 seconds. Now only that call waits.
- On Linux, a screenshot zoom `region` that is backwards or reaches outside the screenshot, such as `[100, 100, 50, 50]` or `[0, 0, 9999, 9999]`, now fails with an error that names the screenshot size. Before, it returned a tiny or wrongly cropped image as if it had worked, so an agent could act on a picture that was not what it asked for. This matches Mac.
- On Mac, plugging in or waking a monitor no longer leaves an agent's windows on your screen. Before, some apps, such as Firefox, answered the display change by shrinking their windows onto your main screen, and those windows stayed there or came back at another place and size. Now they go back to the agent's display where they were. A window you took back, kept, or may have moved yourself in the meantime stays where it is.
- With OmniWM on a Mac, one window that OmniWM could not settle stopped agents from getting a new display, and the first display after Agent Screen started could time out while OmniWM was slow. Displays no longer wait for windows, and Agent Screen no longer uses up that time with an empty claim at startup. If OmniWM reports that a window has not settled yet, Agent Screen keeps waiting for it. It still never moves a window without OmniWM's confirmation. A timeout now says which claim OmniWM last confirmed.
- With OmniWM's External Claims on, a pop-up that an app had hidden, such as Outlook's search suggestions, stopped agents from opening or moving any other window: each try waited 5 seconds and failed. Agent Screen now sets such a pop-up aside, still claimed, so other windows open and move as usual.
- Now and then, opening an app for an agent stopped with "the user intervened" though nobody had touched it, or went on without telling OmniWM, as if OmniWM had quit. macOS had failed to find a running app for a moment. Agent Screen now recognizes the app by its process instead.
- With OmniWM running, Agent Screen's memory no longer grows while it sits idle. It gained about 30 MB an hour, day and night, until it was restarted.
- On Android, an old element number could tap a different control after a refresh or a change of session. Agent Screen now rejects stale numbers. If you take over between an agent's tap and typing, the agent stops before entering text, even if you already handed control back.
- On Mac, an agent that takes over a window of yours now hears whether it stayed on the agent's display. Before, it was told the window was there even when your window manager had already taken it back, or was given its old position. When it goes back to your screen, it is yours again and Agent Screen stops moving it. OmniWM 0.9.7 leaves agents' windows alone once you turn on External Claims in its settings.
- Agent Screen no longer runs Xcode's `simctl` every few seconds to look for iOS Simulators. It asks again when a simulator starts or stops, and at most once a minute while one runs.
- An app that quits as an agent opens it no longer makes Agent Screen tell the agent that you acted in the app. The agent now hears that the app is already running, when it allows only one copy, or that it quit.
- On Mac, a recording now has the sound of the Electron and Chromium apps an agent opened with `launch_app`. The picture was fine, but the sound of such an app was silent.
- With more than 2,000 recordings in the folder, the Recordings window now always lists the newest ones. Before, some of the newest could be missing.
- Some Mac apps open a menu by revealing a window they already keep on screen, fully transparent. A real right click that opened such a menu could fail with "another window of the same app covered the click point", or the menu could close before the agent's next click. Agent Screen now recognizes it as a newly opened menu.
- On Linux, when an agent asked to set a field and left out the value, Agent Screen cleared the field. It now changes nothing and tells the agent that a value is required.
- Restart to Update warned about an agent's display, the agent finished, and another agent then opened a display. The next click restarted without a warning. The card now warns again.
- On Mac, a click in the Viewer on a list the agent just opened now leaves that app in front, so what you type next goes there. Agent Screen took your click for the agent's doing and gave the keyboard back to your previous app.
- Clicking in the Viewer right after moving the pointer no longer makes it jump. Before, a click after a long move could throw the pointer further on by part of that distance, because Agent Screen counted its own cursor correction as your movement. Now only your movement counts.
- On Mac with separate Spaces per display, reopening the Viewer on a second monitor when it rested near the edge between monitors no longer leaves it invisible while blocking clicks on that monitor. Any portion of the Viewer clipped across a display boundary also stops intercepting the pointer.
- Fixed the Viewer ignoring your pointer while a notification covered its top right corner. The whole picture stopped taking clicks until the notification left; now only the notification itself is in the way.
- Choosing a wallpaper for Agent Displays that can't be copied, for example because the disk is full, now leaves your last one in place. Before, it was already deleted.
- A script that sends `expectSeconds` or `inSeconds` to the control socket as `30.0` is no longer refused.
- An agent's zoom into an empty part of its display answers right away. It took about 1.5 seconds before.

#### After an element action, agents see the picture and what changed since their own last read. Agents sharing an MCP connection could previously compare against another session's window. Each session now keeps its own bounded history. Agents can request just the picture or the full tree. When a window cannot provide controls, agents can still see its available image.

On macOS, reading text no longer cancels a pending click or releases a held popup. When a control opens a menu outside its window, the agent can see the menu in the display screenshot.

If you take over a display while an agent's action is still settling, the follow-up picture now stops instead of reaching the agent.

#### A macOS prompt you can't see no longer keeps Auto and YOLO waiting. A crash report left on another workspace of AeroSpace or OmniWM used to stop every click that needs your pointer, with nothing to say why. Now only a prompt that shows on a display does.

A click with your pointer now reaches the agent's window when another window of the same app had the keyboard last, such as your own browser window. Before, the app gave the keyboard back to your window as it came to the front, so the click only selected the agent's window, and the agent was told it had clicked.

#### The menu bar icon, Peek and the Viewer no longer freeze while Agent Screen removes a display or saves which session has which display. A display being removed could hold them up for more than a second, and a slow disk for almost five. Both now happen in the background, and an agent still gets its answer only once what it made is saved.

Reports of such freezes, in `~/Library/Logs/Agent Screen`, now name the instance and process they came from. Each instance keeps its own newest 20, so a development build no longer pushes out the installed app's. A Mac that is short of CPU no longer makes a freeze look longer than it was.

#### Two agents that use the same app no longer take each other's windows, and a window an app closed and shows again works with OmniWM.

Before, when one agent clicked in an app that another agent was launching, the window its click opened could go to the other agent's display, if the Mac was busy. Now the window goes to the agent that clicked. If either may have opened it, it stays where it is.

Before, with OmniWM running, `place_window` and `launch_app` could fail on an app whose window was closed and came back, or put the window on your screen for a few seconds. They could also wait until they timed out, because OmniWM looked at a window that was not ready yet only once. Now Agent Screen asks OmniWM again, and the window goes to the agent's display.

#### After you clicked Update in Check for Updates…, the only sign of the download was a small window that others could cover. The menu and Settings said nothing, and the downloaded update waited there without installing by itself. Now a card under the menu bar icon shows the whole update: the check, the offer, the download with its progress, and the restart.

- The card stays until you close it. Hide keeps the download going, and Cancel ends it.
- The menu and Settings show the progress too. Check for Updates… or Show Update… brings the card back.
- When the download is done, the card says the update is ready. Choose Restart to Update, or leave it: it installs by itself once no display is in use or waiting for your review.
- Check for Updates… during a background check or download did nothing. The card now shows that one.
- If an update fails, the card says why and offers Try Again.

## 0.1.63 (2026-12-23)

### Fixes

- Stopping a drag on a User Display could move your pointer to another screen. Agent Screen now skips the move and global mouse-up if it cannot find a safe spot on the target display.
- When an agent ended its display while an app you had handed over showed an Open or Save panel, the app's window came back to you and its panel stayed on the hidden display. The app then took no input, and nothing said why. Now the panel comes back with its app, also when you were taking the window back yourself as the display ended. A panel on a document of the agent's stays with that document for you to review. If macOS won't let the panel leave, the Viewer opens on it so you can close it, unless you already have a Viewer open, and `end_display` tells the agent which app waits on which panel. An app with such a panel also comes straight back to your screen instead of waiting on the Transit Display.
- Queued input could still run after you cancelled an MCP call. Cancelling `computer`, `act_on_element` or an Input Queue wait now stops the app from waiting on that call's behalf.
- On Mac, an out-of-process Open or Save panel left on a Review or unheld display could cause `place_window` to fail with `Accessibility refused: no such window` and `launch_app` to loop back to `place_window`. Agent Screen now skips hosted Open/Save panels when choosing movable windows, falls back cleanly to other windows or explains why a panel cannot be moved, and recognizes an Open/Save panel's Go-to-Folder sheet on an Agent Display so pressing `Return` or clicking it works even while the host app is in front with another window on the user's screen.
- After rolling back OmniWM or restarting it with External Claims off, creating a display, launching an app or placing a window could time out after five seconds. Agent Screen now ignores capability files that predate every running OmniWM instance.
- After an agent moved an app's window to its second Agent Display, the app's search results, drop-down lists and new windows could still open in the middle of the first one. They now open where the app puts them, on the display its window is on. A search or drop-down list that an app needs a moment to place, as Qt apps do, also stays under its field.
- On Mac, an approved real click could make an app resize or move its window onto your screen, as a chat app's search box can. The window stayed there, and the log did not say what had moved it. Agent Screen now watches the window for 3 seconds after a real click, menu choice or drag and puts it back on its Agent Display, at most twice. It stops as soon as you move the mouse, press a key or take over, and leaves the window where it is. Each escape is logged with where the window was and whether its app or the window manager most likely moved it, and never with its title.
- Calling `act_on_element` `set_value` on a search field (`AXSearchField` role or subrole, such as a macOS Open/Save panel search box) previously returned success without warning when the field updated its text visually without starting an incremental search. `set_value` now stays write-only (without pressing Return) and returns an actionable note on non-empty writes reminding agents to focus the field and type or press Return if results did not update, while the agent skill now advises using `cmd+shift+g` (Go to Folder) in macOS file pickers.
- On Linux and Windows, an agent could type into the wrong chat when an app reused a text field. Agent Screen now refuses stale element numbers and asks the agent to read the window again. Repeated edits in the same field still work.
- On Mac, an agent could read a window, open another chat, document or page in it, and then act on an element number from the first view. Chat apps show every conversation in the same text field, so the text could land in the wrong chat. Agent Screen now refuses such a number with `stale_element` and sends nothing, and the agent reads the window again. A number is refused when its element's role or label changed, when the window's title changed, when the window left the display, and when the agent's own click, drag, Return, Escape, Tab, up or down arrow or shortcut, or your takeover, came after the read. Typing into a field, moving the caret and pressing buttons with a name still work without another read.
- On Mac, some controls could not be used by their element number, however often the agent read the window again. TextEdit's text area and Calculator's Show Sidebar and Mode buttons were listed with a number, but each action on them failed with `stale_element` and "it appeared after your last read", the tree was reported as truncated, and reading with the text area as `root` said the app didn't answer. macOS answers such a control's description or subrole with an error on every read. Agent Screen now treats that part as missing, so these controls take actions and the tree is complete. A labelled element that has no role works too. An element the app didn't answer for in time no longer gets a number that can't be used: it is left out, and the tree says it is truncated. Numbers from another view are still refused.
- On Mac, the pointer could speed up or reverse direction as soon as you dragged a window by its title bar in the Viewer. It now keeps its usual speed when you drag, including in virtual machines. A delayed pointer return from an earlier drag can no longer move the pointer during a new one.
- On Mac, the Viewer ignored clicks and drags while another app kept a bar or panel at the pop-up menu window level anywhere on your screens, as OmniWM's workspace bar does by default. The pointer could flash back to your display and the app in the Viewer got nothing. Agent Screen now tells an open menu from a panel that stays there, so clicks and drags in the Viewer work beside such a bar. A bar that covers the pointer still gets the click, and an open menu still takes the click that closes it.

#### Choosing a menu item of an Electron app with a real click could stop with "the menu item is no longer where it was in the app's menu bar". Figma's Edit > Paste did this every time, because Figma rebuilds its menus when its window comes to the front. Agent Screen now finds the item in the menu that is on screen, even if it moved.

- An item that is off while the app is in the background can be chosen with `real_input: true` if the app turns it on in front. If it stays off, the agent hears that it is disabled.
- A menu that is already open on the Agent Display stays open for the click. If you have one of the app's menus open on your own screen, or the app doesn't say whether it has one, the click is refused before the app comes to the front.
- If the menu changes while the button is down, Agent Screen asks the app to close the menu and lets the button go away from it. The agent's reply says that it had clicked.
- An item that scrolled out of sight is refused with the reason.
- A request you declined stays declined after the app rebuilds its menus.
- When nothing was clicked, the agent's reply says so. A click that was withdrawn after it went out is no longer reported as not sent, and one the app doesn't confirm is reported as unconfirmed.
- While you work in another window of the same app, a menu command that Agent Screen can't identify is no longer sent.
- The status of a stopped input request says whether any of its input went out, as when typing stopped partway. A reply about input on your own screen says so too.
- Input that was withdrawn or replaced before its turn is reported as over. The agent used to hear that it still waits.
- A drag or click on an Agent Display that has to stop never lets go of the button on another display.

#### A key, click or text that waited for you to leave an app could still go in up to 10 minutes later, after the agent's call had stopped waiting. A Return the agent was about to cancel could be sent anyway. Such an action now runs only while a call of the agent waits for it. Auto and YOLO no longer bring it in once that call has answered.

- The agent repeats the action or calls `input_queue` with `wait` to wait again. An action asked for more than 10 minutes ago is not sent.
- Cancelling it with `input_queue` `withdraw` also stops one that is about to run or in the middle of its input, keys through your input method included. The answer comes once it is over and says whether it finished, or stopped after part of its input went out.
- If you take over the display just before it runs, nothing is sent.
- `input_queue` `wait` keeps to its `timeout_seconds` for these actions, 60 seconds by default. It used to stop at 30.
- "Let the agent continue" shows after 15 seconds instead of 30, while the agent still waits, and goes away when it stops waiting.
- When two calls wait for the same action, both hear how it ended.

#### An update that had downloaded and waited to be installed kept every newer version away. Restart to Update installed the older one, and the next restart asked again for the one after it. Agent Screen now looks for a newer version before it installs, and goes straight to the newest one.

- Restart to Update asks the update feed first. If a newer version is out, Agent Screen cancels the one that waited, downloads the newer one with Sparkle's progress window and restarts into it. Without a network, or when the feed doesn't answer within 2 seconds, it installs the version it has.
- An update that waits for your agents' displays to end is replaced in the background when a newer version comes out. The Update card then names the newer version.
- Restart Anyway, once you were told that agents' displays end, doesn't ask a second time after the newer version downloads. If an agent opens another display meanwhile, even in place of one that closed, the Update card asks again and nothing restarts.
- Switching from Nightly to Stable cancels a nightly that had downloaded. It used to install at the next quit. A Sparkle window that still offers a nightly closes. If the nightly is still downloading when you quit, Agent Screen ends the download first.
- Quitting while an older update is being cancelled waits until its installer is gone, and ends the installer after 3 seconds. The cancelled version doesn't install. If the installer can't be ended, Agent Screen stays open and your agents' displays stay as they are.

## 0.1.62 (2026-12-22)

### Features

- The Displays window now shows each screen's desktop alongside its name and size when Screen Recording is available. Drag the Agent Displays marker between the two top corners to change the parking side. Select a screen and click + to place it, or drag it to see where it will snap. The thumbnail follows your pointer and the map pans at the edges. Apply Arrangement saves the layout for that set of screens. Load Saved Layout lets you preview it before moving any screens.
- Lock keyboard and mouse input while Red Glow is live so stray input cannot dismiss open context menus, trigger busy-input failures, or interrupt an active Input Loan, Popup Hold, or Keyboard Borrow. Swallowed input is discarded (safely releasing pre-lock keys, buttons, and modifiers), Auto preserves its 400 ms advance-warning window before locking, Popup Hold tightens to a 5-second idle cap and 8-second max hold matching the mandatory 8-second dead-man watchdog, and `⌃⌥⌘.` unlocks and stops immediately. The Input Bar hides the unclickable Stop button while locked (including during post-grant restoration) and shows four interactive `⌃ + ⌥ + ⌘ + .` keycaps that highlight as you press them.
- The Mac Viewer opened at a fixed size. Drag any edge or corner to scale the desktop or phone picture proportionally. The controls stay the same size, and the agent can keep working.

### Fixes

- On Mac, `end_display` previously marked handed-over windows as returned before window restoration or Transit Display parking finished, even when a window failed to leave the ended display or stayed in transit. Agent Screen now tracks an explicit `end_display` transaction (`returning`, `returned`, `transit`, `failed`, `review`), waits for restoration or transit placement to settle (returning `returning` if still in flight and allowing idempotent retries), blocks premature display sweeps while returns run, and reports explicit failure reasons without collapsing failed or transit windows into `returned`.
- On Mac, the experimental Transit setting could create another display and move your windows when a session ended. When only your returning windows remain and no Transit Display exists, Agent Screen can now keep them in place on the same display until you bring them back.
- When an accessibility tree snapshot was truncated by node, depth, time, or partial-read limits, `get_window_state` and `wait_for_change` could report missing elements beyond the cut as `-` deletions and overwrite the stored diff baseline with the partial tree. Truncated snapshots now preserve the complete baseline, never emit deletion lines for omitted subtrees, and report structured truncation reasons.
- On Mac, a window in a scaled Viewer could race to the edge of the display or stay still during a slow drag. It now follows your pointer even when several drag events arrive together.
- On Mac, Agent Screen can now position several windows of a hidden app together at launch. It checks where each window landed and retries unconfirmed moves individually. When displays change, a temporary mask can cover a sliver of a misplaced window at the edge of your screen while Agent Screen moves it back.

#### Unify macOS app-launch tracking in an OS-free Launch Coordinator with typed outcomes (`launched`, `unsupported`, `requested_pending`, `timed_out`, `user_intervened`, and `failed`), request ownership, and bounded settled history.

Before, macOS launch state was split across separate bundle-launch sets and ad-hoc watchers, settle timeouts and user interventions collapsed into generic reasons, and late-arriving windows could bypass display lifetime, process-identity, or intervention boundaries. Now each macOS launch registers a typed request bound to its original display lifetime and live process identity, holds its bundle serialization slot until execution stops or drops, gates catches and exact-window late placement on ADR 0007 ownership and revocable coordinator authorization, and surfaces structured `outcome`, `launch_id`, `pending_late_window`, and `intervention` fields on `launch_app` (with typed `outcome` reporting on Linux and Phone launches as well) while keeping all existing fields intact.

#### `act_on_element` with `result: "none"` previously read the window's accessibility tree after acting and updated the cached change baseline, and `result: "changes"` still captured a window screenshot on every call. `result: "none"` now settles the display without reading the tree or altering change baselines, and `result: "changes"` returns accessibility diffs without forcing screenshots.

`wait_for_control` now carries the wait's remaining timeout budget into Done Signal display looks instead of resetting to a full 3-second look limit near expiry. `report_issue` also tracks GitHub issue search and latest-release lookups with distinct outcomes so a release lookup failure neither masks an open duplicate nor mislabels a closed issue as a regression.

#### Recordings previously kept capturing video and audio during Takeover and wrote typed text, Help reasons, chat instructions, and resume notes into `.timeline.jsonl`. Recordings now blank video and mute audio while you control a display (discarding the files if redaction fails), and `.timeline.jsonl` records only allowlisted metadata such as character counts.

Cancelling an MCP tool call previously left active waits running in the app, and non-queue errors returned only plain text. MCP cancellations now stop active calls and `wait_for_control` waits on macOS and Linux, and every control error returns structured `code` and `message` fields.

`launch_app` now resolves common short aliases and normalized installed app names (such as `Chrome` or `text edit`) while rejecting ambiguous names with candidate details. macOS virtual display management also preflights private CoreGraphics classes and selectors, treats invalid mirror-set queries safely, and retires closed displays on a single shared background thread.

#### Windows and Linux now use the macOS Peek thumbnails and Viewer controls. Select a thumbnail to open a display, then use the up arrow to return to Peek. Linux keeps the hand-back button visible in narrow windows and shows the steps in help requests. Windows now opens Peek near the tray and fits the Viewer to the picture without a second title bar. Use Give and Take Back to move windows and Pause Input to stop the agent while you watch.

The Windows executable and Linux tray now use the Agent Screen icon from macOS. You can add Agent Screen to the Windows Start menu or Linux applications menu without changing your MCP commands.

Launching Agent Screen again reopens a hidden panel on Windows and Linux. On Linux, withdrawing a help request leaves you in control if you have already taken over. On Windows, taking a window back clears stale input requests on that display.

## 0.1.61 (2026-12-21)

### Features

- Agent Screen now supports OmniWM through OmniWM's **External Claims** setting (**Advanced** settings), without a helper app or AeroSpace installation. Agent Screen reserves each Agent Display before creating it, claims windows before moving them, keeps cold-launched apps hidden until their windows are confirmed on the Agent Display (with deadline recovery and `list_windows` recovery instructions for unresponsive apps), and releases claims when windows return or a display ends. AeroSpace claims continue to work independently alongside OmniWM.

### Fixes

- Local rebuilds of Agent Screen Dev could switch signing identities and make macOS ask for permissions again. Debug builds now reuse the installed Dev identity. Run `apps/macos/scripts/install.sh debug` to upgrade Dev. The installer leaves the existing app in place if the new signature is incompatible.
- Agent Screen could hide a third-party display that shared its vendor ID. Displays with a different nonzero product ID now appear alongside your other screens.

#### When phone setup stalled, you had to retype the error to ask for help. The Viewer now shows the next step first. Choose **Copy for agent** to copy a troubleshooting request without device identifiers or raw errors. Open **Details** to inspect the running build and copy the original message.

If USB setup stops partway through preparing an iPhone, retrying now reuses every verified support file. Only missing or damaged files download again.

## 0.1.60 (2026-12-21)

### Features

- USB control now requires iOS or iPadOS 27 or later. For older iPhones, the Viewer explains the version requirement and offers iPhone Mirroring when the Mac has it. Agent Screen no longer installs or starts a test runner on the device. Remote iPhone sharing and iOS element trees are no longer available. Agents use screenshots and coordinates on iOS. Android still supports remote connections and element trees.

#### USB iPhones on iOS 27 and later now work with no Xcode or Camera permission. Agent Screen streams the phone's screen as 60 fps video and sends real touches and keys through the phone's own developer services. Connect the phone, trust the Mac, turn on Developer Mode, and open it in the Viewer. If the trust prompt does not appear, select the phone in Finder and click Trust.

- The first time, Agent Screen downloads a Developer Disk Image (about 20 MB, checked against a pinned hash) from GitHub or jsDelivr, or reuses one from Xcode 27 or later, and asks Apple's signing service to personalize it for your phone. The phone's chip identifiers and a nonce go to Apple. A failed download, hash check or signing step shows its own message with a **Reconnect** button.
- Typing sends letters, digits and symbols as key presses. Other text, such as Chinese, goes through the phone's pasteboard and stays there. With the phone and the Mac on one Apple ID, Universal Clipboard may show that text on the Mac.
- When the Viewer closes, the phone's display is released within seconds.
- A phone that is both on USB and in iPhone Mirroring shows once, over USB while it is available.
- Android phones use the `adb` bundled with the app when the Mac has none.
- When a USB iPhone's connection drops, `use_display` refuses it and lists it as unavailable with the reason, instead of attaching a phone whose taps and screenshots all fail.

#### Agent Screen now includes Linux Beta (`agent-screen-linux`). Each Agent Display runs inside an isolated headless Wayland compositor (`sway`) with private D-Bus and AT-SPI2 buses, keeping your pointer, keyboard focus, and clipboard untouched on GNOME, KDE Plasma, Sway, Hyprland, and X11.

- **Daemon, MCP, and Web Preview:** Run `agent-screen-linux` (or `--headless`) alongside `agent-screen-linux mcp` to create displays, launch native Wayland/XWayland apps in isolated profiles, capture screenshots, send virtual input, inspect and act on AT-SPI2 elements, wait for UI changes, and view displays read-only in a browser.
- **Desktop shell:** The GPUI Desktop Viewer streams live frames and supports Takeover with serialized pointer/keyboard forwarding and bidirectional clipboard sync. On Wayland compositors with `zwlr_layer_shell_v1`, a non-focusing Peek overlay surfaces active displays and Help Requests; tray icons integrate via `StatusNotifierItem` with graceful fallback when unavailable.
- **Automated Linux E2E and documentation:** Added `tests/linux-e2e/` (also run headlessly with Mesa `lavapipe` in Linux CI) and setup/limits documentation in `docs/linux.md`.

#### The Viewer batches keystrokes and combines trackpad gestures for connected phones. It skips extra screenshots during live video. You can reconnect a phone or open iPhone Mirroring from the Viewer.

- **Zero-setup Android, higher-quality `scrcpy`, and Unicode/Chinese typing:** `Agent Screen.app` bundles official `adb` (sharing any existing port-5037 daemon), upgrades `scrcpy` to 8 Mbps low-latency H.264 with zero-copy VideoToolbox decode, types Unicode and Chinese text directly over `scrcpy-server` clipboard paste with `ACK_CLIPBOARD` synchronization without `ADBKeyboard`, and adds one-click **Restart ADB** recovery.
- **Remote Android control over Tailscale and EraMesh.** Add Device detects Android peers and ADB forwards, shows whether they are online and saves remote ADB addresses. EraMesh System Proxy mode uses its local SOCKS5 proxy.

### Fixes

- While a USB iPhone is on a call, or another app is using its microphone or camera, the Viewer now says so. iOS does not stream the screen during that time. Before, the Viewer kept showing "Connecting to phone…" and reconnected over and over. Now it waits and shows the picture again when the call ends.
- The Viewer now shows a USB iPhone's passcode keypad on the Lock Screen. Before, iOS left the keypad out of the screen's stream, so the keys could be tapped but not seen. Now Agent Screen takes a screenshot while the phone is locked and paints the keys over the live picture. The first time the passcode page opens, the keys appear after one to two seconds. After that they appear at once.
- Unplugging a USB iPhone during a session could end the session before you plugged it back in. On iOS 27 and later, reconnect the same iPhone within three minutes to resume the session. Input and screenshots stay unavailable while the phone is disconnected.
- USB setup could wait indefinitely when an iPhone stopped responding during a developer image update. Agent Screen now checks that the phone is unlocked before removing the existing image and lets you retry if the phone stops responding.
- On Mac, small buttons looked almost as round as large actions, and the text on orange buttons was hard to read. Small and regular buttons now have tighter corners, large actions use capsule ends, and orange buttons use dark text and icons. Peek thumbnails and the window picker now follow the corners of their panels.
- The iPhone Mirroring connection screen could flicker in Peek and the Viewer while waiting for you to unlock your phone. Agent Screen now keeps its background steady when the phone picture fits on one display.
- If iPhone Mirroring closes while you use the Viewer, the prompt now explains how to reconnect in your selected language.
- Phone pictures in the Viewer and Peek now have the rounded corners of a real phone screen. Before, their corners were quarter circles. Now they follow Apple's continuous curve, the shape of an iPhone's display. A Viewer opened before the phone reports its screen size now opens in a phone's shape. Before, it opened as a wide square window and stayed that way.
- USB iPhone control no longer repeats a tap, gesture or text entry after a lost response. Check the next screenshot before trying again. Agent screenshots also leave the live picture in Peek, the Viewer and Help Cards alone.
- Phone pictures in the Viewer now show true colors. Before, a USB iPhone's picture looked oversaturated: its greens and reds came out too strong, because the stream was decoded with the wrong color matrix. Now each frame is decoded with the matrix it is tagged with.
- Upgraded GPUI to the standalone `zed-industries/gpui` renderer and macOS backend. Image and animation atlas memory leaks are fixed, display-link recovery after hiding or reconnecting windows is improved, Metal drawable acquisition now runs off the main thread upstream without an extra frame copy, and rounded card edges composite cleanly against transparent windows while keeping continuous corners.
- Agent Screen now skips video decoding while an agent uses screenshots to operate a USB iPhone with Peek and the Viewer closed. Opening either view resumes live video at a fresh keyframe.

#### Creating an Agent Display could trigger a macOS screen and audio reminder before anyone viewed it. Agent Screen now waits until a preview or an agent needs the picture. macOS can still ask about direct access when capture starts.

Turning off Screen Recording clears live previews. Restoring permission lets open views resume. If you turn a permission off again, Settings can guide you through the new request.

#### A click on a window button in the Viewer could miss or return the pointer to your desktop when macOS reported an old position on release. The Viewer now keeps the release at the press point until you start dragging.

Small movements in a scaled Viewer could be lost in apps that track relative mouse motion. The Viewer now carries fractional movement across events, including when you reverse a drag.

## 0.1.59 (2026-12-19)

### Fixes

- Dragging a window in the Viewer could carry it onto another screen. The Viewer now keeps the window inside the Agent Display as you drag. Clicks, scrolling and drags all use the native pointer. Dragged items also stay aligned with the cursor in a scaled Viewer.

## 0.1.58 (2026-12-19)

### Fixes

- The Viewer cursor could stutter with the picture or flicker between shapes over text and links. It now moves independently of the picture and keeps its shape within the same control. A slight movement under 3 points stays at the press point until a drag begins.
- In the Viewer, a contact or avatar could highlight without opening, especially when the mouse button was released before the pointer finished crossing screens. The system pointer now enters the Agent Display with you, so apps receive clicks and drags at the point you see. The pointer follows macOS acceleration across the Viewer edge and returns to the matching spot when you leave. A click that closes a menu no longer selects the item underneath or counts toward a double-click. Clicking empty wallpaper no longer reveals the desktop on every screen.
- When capture restarts, a late frame could make the Viewer jump back to an older picture. The Viewer now keeps the newest verified frame and clears it if capture repeatedly fails.

## 0.1.57 (2026-12-17)

### Fixes

- Cards, controls and display previews now curve smoothly into their straight edges. Live pictures and recording playback follow the same corners as their frames.
- In the Viewer, clicking a contact or avatar could highlight it without opening it when a transparent window covered the Viewer. These clicks now reach controls that check the pointer on release. Dragging keeps the pointer on your screen so it stays in sight.

## 0.1.56 (2026-12-17)

### Fixes

- In Ask, a search pop-up could close when your app came back to the front. A click meant for a result could then hit the window underneath. Agent Screen now stops the click and tells the agent how to reopen the pop-up.
- When macOS reported empty window bounds during a return, Agent Screen could let AeroSpace manage a window still on an Agent Display. Agent Screen now keeps the window claimed until valid bounds show it has left all Agent Displays or AeroSpace confirms it reached its workspace.
- Phone accessibility tree parsing now fails explicitly on malformed, truncated, or deeply nested XML dumps and invalid iOS display scales instead of returning an empty tree or silently assuming `1.0` scale, and recording timeline playback now marks empty or unrecognized `.timeline.jsonl` files as invalid instead of legacy.
- Agent Screen could move a context menu or search results to the middle of an Agent Display just after reporting where they opened. It now leaves these panels where the app opened them, so the next click can reach the item shown.
- Connecting a display could push an open Viewer past the edge of your screen and hide the review controls. Agent Screen now brings the Viewer back inside the visible area when the screen layout changes.
- When a window closed or left an Agent Display, the agent's next keystrokes could go to a different app. Agent Screen now stops those keys and tells the agent which window it lost. Opening a document as a tab could also pull your window or another agent's window onto the requesting display. Agent Screen now leaves that window in place and tries to close only the new tab.
- Kiro and LM Studio users can now click **Connect All Detected** in Settings or run `AgentScreen mcp install`. Previously, they had to edit their MCP config by hand.
- `mouse_move` could report success while a web page ignored the move. It now triggers hover on pages connected through DevTools without moving your pointer. It tells the agent when a background move may have no effect or when no window received it.
- An app could keep dragging when an agent timed out waiting to release the mouse button. Agent Screen now reports the busy app and keeps the press until a retry, Takeover or the next press releases it once.
- Phone `request_help` and `answer_help` now enforce the same parameter validation as desktop displays. Before, a phone `request_help` accepted arbitrary step lists without the 5-step / length checks and a phone `answer_help` accepted calls without `user_instruction`; now both run through the shared control wire decoders so malformed steps and missing or overlong user instructions fail cleanly with `invalid`.
- Your pointer could stay on a hidden display if macOS refused to move it back. Agent Screen now retries once when safe. If you unplug the original monitor, the pointer and held clicks return to the nearest point on a remaining screen.
- The Input Queue said a pop-up would close after 20 seconds. It now explains that typing resets the timer. The card and the agent's instructions both give the limit of 60 seconds from the click that opened the pop-up.
- AeroSpace could pull a window into your workspace while Agent Screen was still moving it. Agent Screen now keeps the window protected through the last move and ignores an old position check if an agent has claimed the window again.
- An approved click could stop before the press if Agent Screen rearranged displays while you were idle or AeroSpace moved the window as its app came forward. Agent Screen now waits for real input to finish before tidying displays. If AeroSpace moves the window, Agent Screen puts it back and checks the target again before pressing.
- Agents used to hear that approval or geometry changed when a pop-up covered a click. Stopped clicks, drags and menu selections now report which check failed. The WeCom App Note explains how to clear search results before clicking a chat.
- Some apps ignored background right clicks, leaving agents unable to open a context menu. In Auto and YOLO, agents can now retry with your pointer on an Agent Display. Agent Screen keeps the app in front for up to 20 seconds so the agent can choose an item.
- An agent chatting with you in another language could file an Agent Screen bug report in that language, which the English issue tracker could not match to earlier reports. `report_issue` now tells agents to write in English and rejects a report whose unquoted title, steps, expected or actual prose contains non-Latin letters (it cannot catch other Latin-script languages).
- Choosing Stop Sharing in the macOS menu bar used to restart the live picture immediately. It now stops live previews for that Agent Display and expires its Web Preview link. Close the display and create a new one to share again.
- After you closed the lid or unplugged a monitor, a window you handed over could return to an Agent Display that took its place. Agent Screen now remembers the original display and returns the window to an available screen of yours if that display is gone.
- When an agent opened a window, an app such as Finder could come to the front and receive your typing or clicks. Agent Screen now blocks stray clicks on new windows and holds your keys for up to two seconds. It discards the keys if you click or it cannot confirm that focus returned to your window.
- Fixed AeroSpace losing track of your windows after the Mac's display slept or the lid closed while Agent Screen had spare displays. Before, Agent Screen could move your windows onto an Agent Display that macOS had made the main display and claim them there. When your display came back, AeroSpace kept those windows out of every workspace until Agent Screen restarted. Now Agent Screen leaves your windows where they are until one of your displays is back, never claims a window it returns to you, and drops any claim on a window that sits on your screen within a few seconds of a display change.
- Agent Screen could treat a failed save as successful. If macOS mirrors a new Agent Display and Agent Screen cannot check the arrangement or save the mirror history, it now releases that display.
- An agent could end your Takeover right after you pressed, scrolled or typed in the Viewer: your input reached the display, but Agent Screen had not counted it yet when the agent asked to resume. It now counts every input the Viewer forwarded before it decides, so the agent waits as it does for any recent input. Input you made before answering Keep Control no longer undoes the Keep, and a press still on its way when you chose Let It Continue no longer takes the display back.
- Dragging an exposed title bar next to another resizable window of the same app could leave the window in place. Drags in the Viewer and drags by an agent now move the window you grabbed.
- `use_display` could report success when a USB iPhone lost its connection during attachment. It now reports the phone as unavailable and releases the new attachment if WebDriverAgent stops responding.
- Some chat rows flashed without opening when you clicked them in the Viewer. Controls that checked the pointer during a drag could also miss your movement. The Viewer now briefly places the pointer at the matching spot in the app while you click or drag, then returns it to the Viewer.
- If macOS refused to detach the mouse from the cursor, your mouse movements could interfere with a YOLO action. Agent Screen now skips the action and tells the agent why.

#### A continuing Window Authorization could take a Protected App's window or a window you chose to Keep without asking. Agent Screen now asks first unless you turn on No restrictions.

On a User Display, `act_on_element` now sends `click`, `double_click` and `right_click` through the Input Queue instead of reporting an unknown action.

#### Control requests and accessibility value checks now reject malformed inputs instead of falling back silently.

- Before: `drag` accepted an unknown `button` name by silently falling back to a left-button drag, `click` treated non-string `button` values as left-click, non-string `turn` arguments were ignored, and `set_value` on pop-up controls reported `""` when Accessibility returned no value or failed when a field stored `\r\n` line endings.
- Now: unknown or non-string `button` values on `click` and `drag` and non-string `turn` values fail with an `invalid` error, pop-up verification reports no readable value when Accessibility returns none, and text-field verification normalizes `\r\n` and `\r` line endings.

#### Hardened DevTools select handling, AeroSpace home-monitor resolution, and Accessibility focus/text readback against silent error fallbacks.

- Before: unexpected JSON from a Chromium DevTools `<select>` script fell back to keyboard type-ahead, a transient AeroSpace `monitor_id` timeout fell back to `"main"`, `FocusGuard` queried the focused AX element without a 0.1 s timeout, transient `AXValue` read failures were treated as empty strings `""`, and clearing the recordings library left stale scrub state.
- Now: only explicit cross-origin `unreachable` DevTools results fall back to keyboard typing while unexpected payloads stop safely, transient AeroSpace errors abort the guard pass instead of guessing `"main"`, focused AX element checks bound their timeout to 0.1 s, transient `AXValue` read errors are skipped or bounded to 5 s and reported explicitly (`Sent::Unverified` stops remaining typing runs) instead of fabricating `""`, `HideFirst` window recovery shares the post-unhide re-move guard with `WhileHidden`, and an empty recordings library resets scrub and seek state cleanly.

#### Remove dead pre-ADR-0021 legacy-app fallbacks and harden control-socket and store-lock handling:

- `act_on_element` with `root` no longer runs a preflight `windowState` dump before acting; macOS and phone `elementAction` now validate `root` directly before executing, avoiding double accessibility/phone tree reads and phone tree renumbering races.
- `AgentScreen mcp` now surfaces actual handshake refusal messages instead of reporting them as an older app, rejects malformed control replies instead of treating them as empty success, never emits null image blocks on missing screenshot payloads, and never falls through to `wait_for_control` on `request_control` with `resume`.
- `agent-screen-store` now shares a bounded 5 s lock wait across both recovery and seal key locks instead of blocking unboundedly on `seal.key.lock`, and `agent-screen-mcp` no longer bypasses pre-boot ledger staleness checks on bare-list payloads.

#### Harden SQLite store lock handling, phone `get_window_state` detachment reporting, and MCP pipe JSON-RPC framing:

- `agent-screen-store` now requires acquiring the shared recovery lock before opening SQLite on every ordinary open, secondary reader open, and state dump, falling back to volatile/unreadable mode instead of opening unguarded beside recovery.
- Phone `get_window_state` now propagates phone detachment, reattachment, and session-ownership errors that happen during its optional screenshot instead of returning stale tree output as success.
- `AgentScreen mcp` discards truncated non-newline EOF fragments from a crashing app before emitting a clean JSON-RPC error, and tracks synthetic `initialize` replay state per connection so valid client requests whose JSON-RPC id matches the replay id never lose their response.

#### Agents could lose their place in line when a shared window moved, was minimized or belonged to a hidden app. They now keep their place. A repeat request during a move and a request whose window arrives late both return `window_pending` without resizing the window. If another display takes the request's place or the window moves elsewhere, the reply explains what happened.

Agent Screen now skips a queued spare display if you start working again before it is created. This avoids a brief pause in drawing while you work.

## 0.1.55 (2026-12-15)

### Fixes

- When Agent Screen parked mixed-height Agent Displays across multiple rows and a narrower display wrapped above a shorter neighbor beside a taller one, the planned layout left an air gap under the wrapped display, causing macOS to treat it as floating and move displays on its own. Agent Screen now settles wrapped displays flush onto the display below them so every planned layout stays connected.
- In nightly builds after 0.1.54, the Hand Over card for a window an agent asked for and the Help Card showed nothing: their windows opened empty under the menu bar, so the request timed out and you couldn't hand over a window or answer a Help Request. The cards draw again, and the other floating cards and panels sit where they did in 0.1.54, with their softer shadow.
- `AgentScreen` CLI now uses `clap` for standardized `--version` output on the root command, `--help` on the root command and subcommands (`mcp`, `colorsync`, `permissions`, `state`, `diagnostics`), and structured argument error messages when flags or subcommands are misused.
- Settings, Updates: the Nightly channel's description said "Daily builds from main before the next release." Nightly builds now come a few hours after each change to main, and every release is promoted from one, so it says "Builds of main a few hours after each change. Releases come from these."
- The shadows around Peek, the Viewer, the Help Card and the other floating cards, the Give menu and the Input Bar stopped at a hard rectangular line a little way out from the card, most visibly on the left and right, because the card's window ended before the shadow had faded. Now each shadow fades out completely: the windows leave the shadow its whole width, and clicks in that clear margin still go to what is behind it. The shadows also match macOS more closely, a tight contact shadow under a soft wide one.
- When an agent session passed `set_disposition` with a `turn` and a `window_id` from one of its displays that didn't have the window, the call answered `{"turn":"done"}` and nothing changed: the window stayed with the session's other display, and the session it was taken from kept waiting for it. Now the call fails and names the display that has the window, so the agent repeats it with that `display_id`.

## 0.1.54 (2026-12-14)

### Fixes

- Collapse to Menu Bar on a phone's Viewer made the card vanish at once: the window shrank toward the menu bar icon with nothing drawn in it. Now the phone card shrinks and fades into the menu bar icon, as a display's Viewer does. A click or scroll on the card while it shrinks no longer reaches the phone.
- Agent Screen tidies spare displays only while you leave the mouse and keyboard alone. Before, a background thread asked WindowServer about the input observer four times a second, even with no display open. The tidy also checked your idle time only before it looked at windows, so a display could be added or removed just after you started working again. Now Agent Screen asks WindowServer once before each tidy, every 15 s, and once more before it changes a display, when it also checks your idle time again. While the input observer is down, your last input it saw still counts, so a click right after one of Agent Screen's own key presses no longer reads as idle time.
- A `place_window` call waiting in line for another session's window checks every 2 s that the window still exists. If that check ran while the window was moving between displays, it could miss the window, answer that it had closed, and erase the window's turn: every session's place in line, and a failed move could no longer give the window back. Now the check waits while the window moves, and a miss counts only if nothing moved the window during the check.
- When a window you lent for a short visit failed to come back, your waiting `place_window` call answered `window_pending` at its timeout and never said why. Now it answers the error at once. A move that failed while the call ran its last check, or a window that landed then, no longer turns into a plain `window_pending`. When a window's app became a Protected App right at the end of the wait, the Window Request card could start a second full `timeout_seconds`. Now the call answers `window_pending` at its timeout, and a card waits only for the time the call has left.
- When an agent session asked for another session's window from one display and then from a second display, the first `place_window` call kept waiting until its `timeout_seconds` ran out, although the window was going to the second display. Now the first call ends at once and names the display that took its place in line.

## 0.1.53 (2026-12-13)

### Fixes

- When the display limit refuses an agent a new display, the agent now hears what holds the room and what frees it. Before, it heard only to keep working on a display it had, though it had none, and agents gave up and asked you to turn on access to your own screens. Now the refusal says how many displays other agents are using or are being made, that a display frees its room when its agent ends it with no window left on it, names each Review Display waiting for you, and tells the agent to try again in a few minutes. When Smooth Display Changes is not set up, it says how many displays would fit with it, so the agent can tell you the one step that raises the limit.
- Agent Screen could freeze its menu bar, Viewer and cards for a fraction of a second while macOS was busy. Before, every few seconds the main thread asked WindowServer whether the input observer was still on, to tell whether you had left the mouse and keyboard alone long enough to tidy spare displays, and waited for the answer. Now a background thread asks a few times a second, and the tidy reads its last answer.
- The Viewer no longer shows a thin line above its card. On macOS 26 a 1-pt line ran across the Viewer's whole window, 8 points above the card's top edge: gray in Dark Mode, light gray in Light Mode. Now only the card, its outline and its shadow show.
- When `place_window`'s `timeout_seconds` ran out while the window was moving to your display, or had just arrived, the call answered `window_pending` as if the window were still with another session. Now it says the window is arriving, gives its `window_id`, and asks you to call `place_window` again with that `window_id` and your other arguments in a few seconds, also when you asked by app name. That call returns once the window is yours and applies any frame you asked for, or puts you back in line if the move failed.

## 0.1.52 (2026-12-13)

### Features

- Agents now remember how to operate each app. Before, every agent session met an app cold and spent turns on clicks an earlier session already knew fail, such as clicking WeCom's chat list in the background. Now an agent records what works with the new `app_notes` tool, by bundle id, and the next session gets that app's note with its first `launch_app`, `place_window` or `get_window_state` of it, once per session. Built-in notes cover WeChat and WeCom. Settings has a new App Notes pane, where you can read every note, see whether it is built in or learned, delete one, clear the learned notes or restore the built-in ones. Notes hold UI tips only: the tool refuses text that looks like a credential.

### Fixes

- An agent's key, click or menu action in an app you also run, such as Command-F in Finder, no longer leaves the app's new window on your screen and in front of your work. Before, Finder opened its search window on your screen and became the active app, and while you kept typing, your keys went to Finder, which then stayed in front for minutes. Now, when an app comes to the front within 3 s of an agent's input to it, with a window that input opened, or with its focused window on an agent's display, Agent Screen gives the front back to your app at once, and the new window moves to the agent's display. Keys you typed in that moment count as typing in your own app. An app you switch to yourself, with Command-Tab, the Dock, a launcher or a click on one of its windows, stays in front, even while an agent types into it.
- A menu an agent opens in an app on its display no longer takes what you type in your own app. Before, when an agent right-clicked in Finder, or pressed a pop-up button there, while you typed in another app, macOS sent your keys to Finder's open menu: your app lost them, and the letters and Return chose menu items, so windows such as Finder's Get Info or View Options opened on your screen and Finder could come to the front. Now Agent Screen holds your input while such a menu is open, closes the agents' menus at your first key, modifier tap or click, and then sends your input on to your app. A menu the agent closes itself ends this with nothing held. A menu the agent leaves open stays open while it thinks, also while you switch apps or visit the Viewer, and stays guarded until you type or 10 minutes pass. Two agents' menus open at once no longer close each other.
- An agent that keeps typing into an app right after its key opened a window, such as Command-F and then a search in Finder, no longer leaves that app in front of your work. Before, the agent's next key could hide the one that opened the window, and Finder stayed the active app and took your typing. Now Agent Screen weighs the first of the agent's keys in those 3 s, gives the front back to your app, and counts the keys you typed meanwhile as typing in your app.
- An agent's click or typing in a background app's text field no longer hands your keys to AutoFill. Before, macOS's AutoFill panel came up for the agent's field and became the active app for about a second, so what you typed in your own app went to it. Now, when AutoFill comes to the front within 3 s of an agent's action and you didn't click, press Tab or use a Command shortcut in those 3 s, Agent Screen gives the front back to your app at once. Your typing doesn't stop this. AutoFill you bring up yourself, by clicking, tabbing or pressing a shortcut such as Command-L into a field, stays, even when an agent acted at the same moment.
- When an agent's menu action or key makes a busy app, such as Finder opening a new window, take the front from your app, Agent Screen now gives the front back as soon as the new window shows. Before, it first waited for the busy app to say which of its windows was focused, which took up to a second while many agents worked, and the keys you typed in that second went to Finder.
- A running app's new window for an agent now moves to the agent's display sooner when many agents work at once. Before, one thread caught every session's new windows, so with 10 agents a new Finder window waited behind other apps' windows and showed on your screen for about 1.4 s. Now each app's new windows are caught on a thread of its own, so a busy app no longer delays another app's window.
- Several agents asking for a display at the same moment could each get one past the display limit, because a display still being made didn't count yet. A run of ten agents ended with ten Agent Displays plus the main screen, more than macOS's color lookups keep up with. Displays being made now count toward the limit from the moment they are asked for, and a display macOS fails to make frees its place right away.
- If another display kept an app busy during a drag, taking over could release the button at a point the agent never reached. Agent Screen now reports the blocked move and releases at the last point it sent.
- When an agent session asks again for a window another session holds, more than 120 seconds after its last wait for it ended, it now joins the line as a new arrival. Before, it could keep its old place and the time it had been away counted as waiting, so a long task could go ahead of another session's short visit to the window. Thanks to @timerring for the report.
- Agent Screen used to copy and resend fresh input for 300 ms after returning held keystrokes to your app. It now lets new input pass directly as soon as the last queued event comes through.
- Your editor could lose a letter just as an agent opened a Finder menu on another display. Agent Screen now protects your input before a right-click, Control-click, click on a menu button or accessibility action that opens a menu. If no menu appears, your input continues after a short check.
- The raised-hand icon on Help Cards, Peek help states, and Take Over buttons previously had uneven finger lengths and a missing gap between two fingers. It now uses balanced proportions matching the menu bar asking icon.
- When an agent's key or action made an app you also run, such as Finder, bring itself to the front for a moment, your keys could stop reaching your own app after Agent Screen gave the front back. Before, your app came back as the active app with no window in focus, so everything you typed went nowhere until you clicked into it again. Now your window gets the keyboard focus back with the front, and your typing goes on where it was.
- An agent that ended its display while one of its windows was minimized, hidden with its app or on another Space no longer loses that display. Before, Agent Screen took the display for empty within a second, removed it from review and could hand it to the next agent's session as a spare, with the minimized window still on it. Now the display waits for your review with that window, as end_display already told the agent, and goes once the window closes or its app quits. A display macOS briefly stopped listing, as while your screens sleep, is no longer taken for empty either.
- When an agent's input brought an app to the front while Agent Screen was busy, the app could keep the front and take the keys you typed, though its focused window was on an Agent Display. Agent Screen skipped the app's focused window when it got to the check half a second late. It now always reads that window once, and gives the front back to your app.
- `launch_app` of an app that was already running no longer takes your front app. Before, an app such as Finder, asked for a new window while it had none open, made itself the active app and stayed active after the window moved to the agent's display, so what you typed went to it: one person's typing renamed the agent's new folder. Now Agent Screen gives the front back to your app, with its window key, within about 100 ms of the launched app taking it, while the launch runs and for 5 seconds after. If you bring the app forward yourself, from the Dock, a launcher or a click on its window, it stays in front.
- Agent Screen now ships SQLite 3.54.1 through rusqlite 0.41, and newer rmcp, serde_json, tokio and url releases. The versions it shipped before had published security advisories (RUSTSEC-2026-0459, -0457, -0461, -0462, -0592, -0649); a weekly audit now flags new ones.
- When an agent opened a new Finder window, Peek could drop over your work and catch a click meant for your editor. Peek now stays closed when Agent Screen returns focus to your app. Clicking Finder in the Dock still shows where its windows are.
- Agents can now search and pick in apps that show their search results only while they are in front, such as WeChat. Before, in Auto and YOLO, an agent's `real_input` click on the search box kept the app in front, but the first key it typed sent the app back behind your front app, and the app hid its results: no result showed and Return did nothing. Now keys and typed text keep the app in front while its pop-up is open, for 20 seconds after the last key and 60 seconds after the click at most, so the results show and the agent can choose one. A click, a scroll, Return, Escape or Tab with no pop-up left open, or your first touch of the mouse or keyboard, gives your front app back as before.
- The installed app can now write a debug log for a bug report. Before, the installed app logged only warnings, to a stderr that an app opened from Finder discards, so a report had nothing on what Agent Screen did. Now, with `launchctl setenv AGENTSCREEN_LOG_DEBUG 1` and Agent Screen reopened, it writes its debug lines, each with the time, to `~/Library/Logs/Agent Screen/app.log`. The file moves to `app.old` past 32 MB. Without the variable nothing changes.
- Agent Screen no longer freezes for a moment when an agent acts on a display right after any display comes or goes. Each such change made the next agent request ask macOS again for the display's name on the main thread, which took up to 160 ms with ten agents at work. Agent Screen now keeps the name it gave each Agent Display when it made it.
- A second Agent Display no longer fails to start on a small main screen. Before, on a Mac whose main screen was narrower than the spot an earlier Agent Display had been given, every later `create_display` failed with "macOS could not create a virtual display at a verified safe position" while that display stayed online, and a retry could then hit the display rate limit. macOS had moved the earlier display to the main screen's corner when the new one arrived, and Agent Screen tried to put it back on a spot macOS won't keep. Now Agent Screen leaves it where macOS attached it, which is just as far out of the way, and only counts a new display as parked once it is attached to your screens.
- A busy app could take your keystrokes in an agent's menu while you typed in another app. Agent Screen now retries briefly when the menu does not answer. If the menu stays open past the deadline, Agent Screen drops the held key presses to keep them from choosing a menu command. Key releases and modifier changes still go through.
- An app an agent works in no longer stays the active app behind your window. Before, under load, Finder could stay the active app for minutes while the window you clicked showed in front, so your keys went to Finder. Three causes are fixed. Agent Screen sent Finder the "application activated" record on each agent action when Finder was too busy to name its key window; now it sends none until Finder answers. And a give-back of the front, after an app on an agent's display made itself active, could run seconds late and reactivate the app you had left; now it is dropped after 2 s, or as soon as another app, such as the one you clicked, comes to the front. Nor does Agent Screen hand the front from one agent's app to another agent's app any more.
- An agent's click, drag or scroll could start after you took over if it had been waiting for another display to finish using the same app. Takeover now cancels queued actions and tells the agent when scrolling stopped partway through. Your own Viewer clicks still work.
- Creating an Agent Display no longer freezes Agent Screen for seconds when its saved state is slow to write. Before, the app saved the new display's ColorSync identity and serial on its main thread, and when another instance held the database's lock or the disk stalled, the menu bar and every agent's calls stopped for up to 5 s (3.8 s seen with 10 agents). Now those saves run on a background thread, and display creation never waits for them.
- A window sent to the Transit Display no longer gets lost there when its move fails partway. Before, a move that failed after the window had already reached the Transit Display was logged as "went back to the user": the window stayed on the hidden display with no record, never came home on your Dock click, and the Transit Display never closed. Now Agent Screen checks where the window ended up. If it is on the Transit Display, it waits there like any other window, or goes home from there when you turned the setting off meanwhile.
- A window on an Agent Display you made yourself, such as one from Peek's +, was out of reach for agents. `place_window` told them the window wasn't theirs and to ask you to bring it to your screen, in YOLO too, and `launch_app` claimed the window was on your screen. Agents could conclude the window had closed. Now such a window counts as one of yours: in Ask the agent's `place_window` opens the Window Request card itself, Auto and YOLO take it as they take your other windows, and it goes back to that display when the agent's display ends. `launch_app` says which display the window is on and that `place_window` will take or request it.
- When you type while an agent has a menu open, Agent Screen now starts closing it on your first key instead of waiting for the next scheduled check.
- Agent Screen no longer freezes for a moment each time an Agent Display comes or goes while many are open. Before, every screen change asked macOS again which desktop picture each Agent Display showed, and with about ten displays each change froze the app for 165 ms to 1 s. Now Agent Screen remembers the picture it gave each display, asks macOS about a new display once, and asks in the background.

## 0.1.51 (2026-12-10)

### Fixes

#### Before: clicking Turn On… for Screen Recording or Accessibility popped both macOS's permission alert and System Settings at once, granting Screen Recording first could pull Agent Screen over System Settings' Quit & Reopen sheet, and Reset Permissions… always appeared during clean first-launch setup.

Now: Turn On… opens System Settings directly with a drag-to-authorize helper pinned beside it and no duplicate macOS alert. Setup guides Accessibility before Screen Recording and waits for System Settings' Quit & Reopen sheet before bringing Agent Screen back to front, while Reset Permissions… stays hidden on clean first installs and surfaces automatically when a duplicate, previously granted, or stuck entry needs clearing.

## 0.1.50 (2026-12-08)

### Features

- Android phones and emulators now stream live at up to 60 fps in Peek and the Viewer, instead of a new screenshot about every half second. Agent Screen bundles the scrcpy server, decodes the stream on your Mac's GPU, and sends taps, drags, scrolls, keys and plain text straight to the phone, so dragging and scrolling in the Viewer follow your pointer as you move. When the stream can't start, the picture falls back to screenshots and input to `adb`.
- The Displays window now arranges your screens. With two or more, drag a screen and it snaps flush against another, catching aligned edges; drag the menu bar or click Set as Main to change the main display. Apply Arrangement moves your screens in one display change and parks Agent Displays off the new arrangement in the same change, so none ever touches a moved screen; Reset goes back, and an arrangement macOS refuses is reported in the window. Side of Your Screens gains Auto, now the default: Agent Displays park on the side away from a Mac linked by Universal Control, and the setting file names that side so AeroSpace's hidden display can follow. Left and Right stay as you pick them, with a note when a linked Mac is on that side. While you use Agent Displays, idle spares no longer expire and get remade every few minutes, so the display changes that disturbed a linked Mac stop.
- Settings' Wallpaper row shows thumbnails to pick from: Agent Screen's own picture, which names each display, five built-in pictures (Indigo, Paper, Mist, Amber and Sky), and your own picture once you've chosen one. Switching to a built-in picture keeps yours under Yours, so you can switch back.
- When Agent Screen quits unexpectedly, the next launch tells you once, in a card under the menu bar icon. Report… puts the crash, with the version and where it happened, redacted, on the bug report card for you to review before anything is sent; Dismiss drops it. A normal quit, an update or a reinstall never shows it.
- Settings has a new Updates row with two channels. **Stable**, the default, installs releases as before. **Nightly** installs daily builds of `main`, so you get fixes before the next release, and moves to that release when it ships. Settings now shows the running version, and bug and crash reports name the channel.
- Split Peek's `+` button into two actions: New Display (virtual screen) and Add Device (iPhone, Android, or Simulator), with an Add Device card under the menu bar icon and in the menu. Phone tiles in Peek and the phone Viewer header now include a Remove Device action that detaches any active agent and hides the device until you add it back from Add Device.
- YOLO now stays on until you pick another mode or press Stop. Before, it turned itself off whenever your Mac locked or slept, you switched users or Agent Screen restarted, so you confirmed it again several times a day. It is saved in your sealed Autonomy setting, so only your click in Agent Screen turns it on; a setting changed outside Agent Screen still loads as Ask. While your screen is locked or asleep, agents still send no real input.
- Agents no longer ask you to open, show or move a window. Before, when an app's window was closed (as WeChat's main window after you close it), minimized, hidden or on another macOS Space, `place_window` told the agent to ask you to click the app's Dock icon or bring the window up, and agents opened a Help Request for it. Now `place_window` and `launch_app` bring the window onto the agent's display by themselves, in every Autonomy Mode and with no card: a closed window reopens in the background (it can show at its old place for a moment before it moves), a minimized or hidden one comes out without showing on your screen, and one on another Space moves over without switching your Space and goes back to that Space when the agent is done. A Protected App's window, a window you kept and one you took back still ask you first.
- Settings is redesigned. A sidebar holds six panes: Overview, Permissions, Autonomy, Agent, Agent Displays and Updates. Overview lists what needs you, each with its fix, and a click takes you to the setting. The first launch walks you through three steps: turn on permissions, connect an agent and try it. Risky switches, now including Allow agents on your screens, ask in place before they turn on and turn off at once. Command-1 to Command-6 pick a pane, and Escape closes an open question before the window. Updates can check for or install an update from Settings.
- Add structured multi-agent negotiation to Window Turn and the Input Queue: sessions can declare a short `purpose` (<=40 chars) and `expect_seconds` (with short-visit <=30 s priority and 60 s anti-starvation), holders can promise yield timing with `in_seconds` or `at_step_end` (surfaced as `eta` / `want` in `turns`), and `input_queue` exposes a compact cross-session `queue` summary plus `action: "defer"` to yield behind a peer.
- Agent Screen now tells you when an update is ready. It checks for a new version at launch and every 4 hours instead of once a day. Once the update is downloaded, a card drops from the menu bar icon, once per version, with Restart to Update and Later, and the icon's tooltip names the version until it installs. Restart to Update installs at once, or first says in one line how many displays agents are using that restarting ends. Otherwise the update installs by itself as soon as no agent is using a display, a phone included, and no display waits for your review.

### Fixes

- A new window opened by an app you handed over and moved onto that Agent Display now goes back to you when the display ends, instead of defaulting to Close.
- A click you make while Auto or YOLO lends your mouse no longer leaves the agent's own mouse button held down when the loan ends.
- Agent Screen writes its display log on a background thread, so logging a display change no longer waits on the disk.
- Select All no longer jumps to an unrelated text field when a list, table or button has focus: Agent Screen presses cmd+a there instead. set_value and insert_text now wait a moment for apps such as Chromium to show the new text before reporting a mismatch, and no longer fail on password fields, which read back masked. A control's later focus calls no longer time out after 0.1 s.
- Keep the cursor off Spare, retiring, and filler Agent Displays as well as active ones, react immediately through a background HID motion tap when Accessibility is enabled, and never pull the cursor back to a stale coordinate or AeroSpace's hidden display.
- DevTools drags now attempt to cancel any intercepted HTML5 drag, release the left mouse button, and turn off HTML5 drag interception when an intermediate press, move, drag, or drop step fails or the drag is dropped early, and surface an error if disabling interception fails on release.
- A display you detached or that ended while Agent Screen was running now reports its real error to the agent. After a restart, it was sometimes reported as ended when the app quit.
- Quitting Agent Screen while a display is being recorded now finishes and saves the video, with its timeline and sound. Ending a display while its recording is still starting no longer leaves a recording running in the background, and starting a recording twice at once no longer leaks the first.
- `launch_app`, `place_window`, and `get_diagnostics` now detect and report when macOS Accessibility is blocked by a locked screen or a stuck lock-screen shield after a WindowServer restart, and idle spare-display maintenance now pauses while the Mac is locked.
- `launch_app` now reopens the closed main window of a running app in the background when the app has no open windows and no New Window menu command, and `place_window` points agents to `launch_app` instead of advising them that `launch_app` cannot reopen it.
- YOLO now moves a Review Display window directly even when `user_instruction` is passed, respects the live `No restrictions` and screen-lock state, and reclaims windows still physically stranded on an ended Review Display instead of looping with "no longer has the window". Switching to Auto or YOLO while a Window Request card is open now resolves covered cards right away, cards and timeout errors state which rule still asked, and Settings > Autonomy lists what still asks across modes.
- Real input now waits until the Red Glow shows on every one of your screens, and Auto mode's short warning before it starts counts from the moment the glow is visible.
- Ending a display while an agent starts a click or drag on it no longer leaves a stale window grab or held drag that a later session's pointer move could pick up.
- A window brought out of the Dock now always records its Dock origin and minimizes before restoring its old frame when it goes back, so a slow Accessibility read or a failed hide does not drop it un-minimized onto your screen. If it cannot minimize back into the Dock during dismissal, the Agent Display stays open so you can take it back safely.
- When Auto or YOLO started acting, the queue card with its Stop button opened under the menu bar and stayed there for 30 seconds after the action ended. Now Auto and YOLO show only the Input Bar and the red glow. The card still opens when you must allow a request yourself, such as one for a Protected App.
- Typing through your input method (`via_input_method`) now stops at your first key, click, scroll, trackpad gesture, tablet event or pointer move, and refuses to run without the input observer (or without an active armed hold in Auto and YOLO). Before, in Ask mode and for a Protected App, it carried on for up to 10 s and your keys went into the agent's window. Focus checks now require the exact target window, switching Autonomy Mode or losing the armed hold stops the borrow immediately, an input-source switch timeout fails instead of typing under the wrong source, and hand-back confirms your front app, global keyboard focus and window (even in the same app) before replaying held keys. A call of 250 keys also finishes now, where it used to stop a few keys short. When typing stops early the agent is told the real reason and whether your previous app was confirmed back in front.
- Matching an iOS Simulator window now checks the runtime OS version suffix when present and refuses ambiguous multi-window matches instead of routing input or streaming to whichever simulator window sits in front.
- With two or more iPhones connected over USB, each phone now gets its own connection, so screenshots, taps and typing no longer land on the wrong phone. Typing a long text into an iPhone no longer times out partway and gets retyped.
- Fixing a stale Agent Screen command in a standard Goose or Codex config entry now keeps comments in that entry.
- When an action has already run and the read that follows it fails, such as the screenshot after a click or the window state after pressing an element, the tool now says the action ran instead of returning an error, so agents stop repeating it. A bad `screenshot` argument now fails before the click or keystroke happens. A request that arrives while the Agent Screen app is reconnecting and closes again now gets an answer instead of waiting for the client's timeout.
- Every floating window, the Viewer, Peek, the Help Card, the update, crash, Spaces and bug report cards, the Give menu and the Input Bar, now draws one clean outline and one soft shadow on macOS 26. macOS had drawn its own outline and shadow around the whole window, so cards showed a second rim, and the phone Viewer's rim stood off its card. The phone Viewer's Home, Switcher, Spotlight, screen clicks and side keys now work while iPhone Mirroring is the app in front, and when the phone refuses your input, the Viewer's header says why. A phone shows only the side keys its connection can press, so iPhone Mirroring shows none.
- The iPhone USB stream now sharpens to full size when you open the Viewer and shrinks back for Peek, recovers on its own after the USB stream drops, and no longer stalls the app while a stream stops.
- Releasing the mouse outside a phone's picture in the Viewer, or switching away mid-drag, now lifts the touch on the phone instead of leaving it held down.
- Real input targeting a Protected App now always requires its own Allow in Auto, YOLO, and open grants, and refuses to execute if a target, pop-up menu, hosted view, drag path, or front-hold window becomes protected before delivery. Dragging into a Protected App, clicking a pop-up menu or hosted view one owns, or retrying a request with a protected plan used to bypass approval, and an open mode grant could hide pending Protected App approval cards.
- Finding which windows are minimized or hidden is faster for apps with many windows, so placing a window and opening the Give menu wait less.
- With "Displays have separate Spaces" off, Agent Screen showed a card under the menu bar icon, a warning row in Settings and in Needs You, and a note in each `create_display` reply asking you to change the setting. Now it only records the setting in its log and in `get_diagnostics` (`shared_spaces`). It still moves the agents' windows to the desktop each display shows after a desktop switch, so nothing needs your attention.
- An agent's tap, swipe, long press, key or typed text on an Android phone no longer runs twice when the phone's live stream stops partway through it (for example when Peek or the Viewer closes). The agent now gets an error telling it to check the phone's screen before it retries.
- Your Autonomy Mode is now sealed with a key Agent Screen keeps in your login keychain. Before, any process running as you, an agent's shell included, could edit the saved setting and start the next launch in Auto with No restrictions on. Now a setting changed outside Agent Screen, or an older copy put back, loads as Ask with Allow agents on your screens and No restrictions off, and Settings says it was reset. Because settings saved by earlier versions carry no seal, Auto, Allow agents on your screens and No restrictions turn off once after this update; turn them on again in Settings. Release builds also stop answering the test control methods that stand in for your clicks, even with `AGENTSCREEN_DEBUG=1`, and an Input Queue click or drag never lands on Agent Screen's own windows.
- When an agent presses a button or sends a key in a window beside yours and the app moves focus to the agent's window, Agent Screen now gives your window back right away instead of after the effect check, so your next keystrokes don't land in the agent's window. A switch you make yourself to another of your windows is left alone, and if Agent Screen can't give focus back, it now says so.
- An agent's window that ends up on a desktop its Agent Display doesn't show now moves back to the desktop the display shows, so the agent keeps seeing and using it. This happens after a desktop switch while "Displays have separate Spaces" is off, and after a display change that leaves a window on a hidden desktop. Agent Screen never switches a desktop on your screen, never moves a window onto a fullscreen desktop, and leaves windows you or their app moved to your screen where they are.
- Agent Screen now keeps its settings and saved state in one SQLite database per instance instead of separate JSON files, so a crash or a full disk mid-save no longer loses your Autonomy Mode, update channel or other choices. Your existing settings carry over on first launch, and the old files stay in place for a downgrade.
- Switching displays, closing the Viewer, opening a modal sheet over the Viewer, or ending a Takeover while holding a mouse button now releases that button on the previous or active display (and releases held keys when blocked by a sheet or ending a Takeover) instead of leaving the button pressed.

## 0.1.49 (2026-12-04)

### Features

- A Displays window shows your own screens without Agent Displays, and tells you when Universal Control is linked to a hidden display. Open it with Displays… in the menu bar icon's menu or Your Screens in Settings. When the other Mac is linked to AeroSpace's hidden display or an Agent Display, your pointer can't reach it; How to Fix shows where to drag the other Mac's screen in System Settings, and the window confirms the link once you're back. It changes no setting.

### Fixes

- Agent Displays park in a more compact block beside a narrow screen. Six of them next to a laptop's built-in display now sit two across instead of one tall column, so System Settings' Arrange page shows your own screens larger. Displays already parked stay where they are until they end.
- Opening a USB iPhone that still needs setup no longer quits Agent Screen. The Viewer now shows what is missing (WebDriverAgent, iproxy) and how to set it up, and the picture starts on its own once the iPhone answers. An iPhone that is both plugged in and open in iPhone Mirroring shows as one tile in Peek, over USB while WebDriverAgent answers and through iPhone Mirroring otherwise. Phone tiles in Peek are only as wide as the phone.

## 0.1.48 (2026-12-04)

### Features

- You can now choose which side of your screens Agent Displays sit on: Settings > Agent Displays > Side of Your Screens, Left or Right. Right stays the default. If you use Universal Control with another Mac on the right, set Agent Displays to the left. Universal Control links the other Mac to the outermost display on that side, and Agent Displays count, so with Agent Displays on the right your pointer went to an Agent Display instead of the other Mac. On the left, your own screen keeps the right edge. New displays go to the new side at once. While an agent still uses a display on the old side, every Agent Display there stays put, so no window loses its display; once the last one there ends, they all move together.
- Agents can now see and operate a phone connected to your Mac, without touching your Mac's pointer or keyboard: an Android device or emulator over ADB, an iPhone over USB through WebDriverAgent, an iPhone through iPhone Mirroring, or a booted Xcode iOS Simulator. An agent attaches with `use_display` and `phone`, then taps, long-presses, swipes, types, presses phone keys, reads the screen's elements and opens apps with `computer`, `get_window_state`, `act_on_element` and `launch_app`, the tools it already uses on a display. In Ask, the menu bar card asks you before an agent attaches to a phone. Connected phones appear live in Peek and open in the Viewer, where your taps, swipes, scrolls, keys, Home and Back, and the side keys for mute, volume and power go straight to the phone and take it over until you press Let … Continue. When an agent asks for help on a phone, or asks to continue during your takeover, the menu bar card shows it as it does for an Agent Display.
- The Viewer's Move Here and Give menu now lists the windows you minimized to the Dock, marked Minimized. Pick one and it comes out of the Dock straight onto the display, without showing on your screen. A minimized window whose app is in front, or whose app has other windows on your screen, shows dimmed: open it from the Dock first. The menu also has a search field. Type part of an app's name or a window's title to filter, use the arrow keys and Return to pick, and Escape to close.
- New experimental setting, off by default: Settings > Agent Displays > Returned Windows Wait in Transit. With it on, a window you handed to an agent no longer lands back on your screen the moment the agent stops. It waits out of sight on the Transit Display (中转区) until you want it: click its app in the Dock or open it from a launcher, and the window goes back where it was. ⌘Tab doesn't bring it back; use Peek or the menu bar. Peek shows Transit as its last tile and the menu bar lists it while it holds windows, with Take Back in its Viewer. Take Back and closing a display still send windows straight home. Turning the setting off or quitting Agent Screen sends every waiting window home.
- Agents now take turns at a window without asking you. When one agent wants a window another agent has, such as WeCom shared by an agent that watches it and one that sends a report, it waits in line, and the window moves when the agent that has it says it is done, marks it free because it is only watching, or makes no call on it for 30 seconds. This works the same in Ask, Auto and YOLO. Nothing an agent is typing is cut short. A window taken from an agent that wasn't done goes back to it by itself when the other agent is done or idle, or ends its display, so a watcher keeps its window for hours while others borrow it. A window an agent is done with stays on its display: nothing lands on your screen for that. While an agent waits, the tile of the display that has the window says who is waiting, and the tile it was taken from says where it is. Agents read who has a window and what it is doing in a short `turns` entry, the same in Claude Code, Codex, Cursor and Gemini CLI, and say what they need with `turn` on calls they already make. A Protected App's window and a window waiting for your review still ask you.
- A Takeover no longer leaves the agent waiting after you finish and walk away. When you collapse the Viewer or switch it to another display, a card asks at once whether the agent may continue. Let It Continue hands the display back. Keep Control keeps it, and the card doesn't come back until you touch the display again. Reopening the Viewer puts the card away. While the card is up, the agent may also check the screen and go on by itself. If you leave the display alone for 20 seconds after using it instead, the agent hears that you may be done and gets a screenshot. It goes on by itself only if it sees its step done, never within 5 seconds of your last click or key on that display, and never once you touched the display again or chose Keep Control. A long drag never counts as leaving it alone. When the agent goes on by itself, a card under the menu bar icon names the agent and its reason, with Take Over to take the display back; cards from several displays show one after another. Before, the agent waited until its request timed out unless you pressed Let … Continue.
- Agents can now inspect and operate your main screen and external physical displays through the new `use_display` tool when you opt in. Turn on **Allow agents on your screens** under Autonomy in Settings or the menu bar to allow it; turning it off detaches active sessions immediately without moving or closing any window. All input on your physical screens runs through the Input Queue under your Autonomy Mode, with the red glow and ⌃⌥⌘. stop chord active. An agent's click on a macOS permission prompt or in a Protected App on your screen waits for your **Allow** on its card in every mode, and that Allow covers that one action. Password fields on your screens stay out. A separate **No restrictions** switch under Autonomy lifts Agent Screen's own blocks on System Settings, password managers and other Protected Apps, macOS prompts, Secure Input and password fields, and Kept Windows. It warns you that it is dangerous and asks you to confirm first. Once on it stays on until you turn it off, through locks, sleep, restarts and Stop (macOS itself may still restrict synthetic clicks on privileged system privacy dialogs).

### Fixes

- Agents can now get a display while your MacBook's lid is closed and no external screen is connected, for example while you run sessions from your phone. Before, every `create_display` failed with "could not create a virtual display at a verified safe position": with only AeroSpace's hidden closet display online, Agent Screen found no screen of yours to place the display beside. It now places it beside the spot your main display returns to, on the side you picked in Settings, so the display stays out of your way when you open the lid.
- A window that an agent's click opens up to 3 seconds later now comes to the agent's display even when the displays change in that time, as when another agent's display or a spare one is made. A new display keeps Agent Screen and the app busy for up to a second, so Agent Screen looked for the window too late, or just before the delayed window showed, and the window stayed on your screen. A window that first shows more than 3 seconds after the agent's action stays where it opens, as before.
- macOS prompts no longer get stuck where you can't see them. A prompt that opens on AeroSpace's hidden closet display now moves to your main display, as one on an Agent Display already did. The list of prompt hosts now includes SafariLaunchAgent, which shows an app's "Wants to Use … to Sign In" consent when your default browser declines it, and the crash, location, USB and network sign-in prompts. Agents can no longer answer a prompt: a click on one is refused, the prompt moves to your screen, and the agent is told to ask you. "Let the agent continue" now always runs the waiting action, also when the app's focused window can't be read or is the agent's own; before, the button did nothing then.
- When an agent can't get an app's window because another agent session has it, the agent now hears which session that is and what it is doing. `launch_app` for a running app that can't open a second window, such as Calculator, names the session using its window and points the agent at `place_window`; it no longer tells the agent to ask you to quit the app, which would have ended the other agent's work. When you keep such a window with Keep on the request card, or the request times out, `place_window`'s error names the same session. The answer comes as a short `turns` entry: the window, its app, the session's Display Label, and whether that session is using the window, idle for 30 seconds or more, or taken over by you. It reads the same in Claude Code, Codex, Cursor and Gemini CLI. Which session gets a window doesn't change.
- Two agents that each have their own window of one app, such as two WeCom chat windows, now take turns sending it input. While one agent types, clicks, drags, presses a menu item or opens a new window in the app, another agent's input to that app waits up to 15 seconds. Before, the second agent went ahead after 2 seconds, and part of one agent's text could land in the other's window. If the wait runs out, the agent hears which agent is using the app and that nothing was sent, and repeats its call. Keys are also refused, naming the other agent, when the app's key window is still on that agent's display, as behind its dialog.
- Typing one character per `type` call into a web page that drops keys coming too fast no longer loses characters. Each call returned as soon as its character showed, so the next call's key could reach the page a few milliseconds later, and the page dropped it while the call reported success. Now a `type` call that comes right after another key waits up to 25 ms before its first key.
- Pop-ups of an app that draws its own, such as WeChat's profile card and its "more" menu, now work for an agent in Auto and YOLO. When an agent's click with your mouse opens such a pop-up, Agent Screen keeps that app in front, with the red glow on, until the agent's next action, until the pop-up closes, until you touch the mouse or keyboard, or for 20 seconds at most. Before, your front app came back at once, the pop-up closed, and the agent's next click landed on the window under it. A click or drag aimed at a pop-up that has closed since the agent's last screenshot is now refused and nothing is sent. When an app closes a pop-up because it is in the background, the agent is told to open it with your mouse instead.
- After the displays change, Agent Screen no longer pulls a window back onto an agent's display once its app has moved it to your screen on purpose, as UTM does with a VM window too large for the display. For 12 seconds and more after an agent's display was made or a spare one was added, it used to move such a window back up to four times, against the app, and then stopped treating the window as the agent's. The window now stays where its app put it, and the agent can still place it again. A window that a display change itself drops off its display is put back as before.
- Settings scrolls as one page: the list of MCP clients no longer scrolls inside it when there are more than five.
- You can now type in your windows on a display whose agent stopped or disconnected. In the Viewer, keys and text from your input method reach the window you click, as clicks already did. Before, typing on such a display did nothing, so a chat app left there could not be used until you moved its window back. The Dismissal question still opens only from Review Windows… or Close Display….

## 0.1.47 (2026-11-29)

### Fixes

- In Auto and YOLO, an agent's click or drag no longer waits a full minute when Agent Screen can't take your mouse yet: it runs as soon as the problem clears, and the agent is told what it is waiting for instead of being told you are busy while your hands are off the Mac. A window an agent places now comes to the front of its app's windows on the agent's display, so a viewer or dialog that opened behind the main window shows up in the agent's screenshots; your own front app and focus stay as they were. A window an app opens up to three seconds after an agent's click, such as an image viewer that loads first, now follows onto the agent's display instead of staying on your screen, unless you clicked or typed in that app since. macOS's own windows that open on an agent's display, such as a crash report, are marked so agents leave them alone and ask you instead.

## 0.1.46 (2026-11-26)

### Fixes

- You can now choose how much agents may do without asking, in Settings and from the menu bar. Ask is what Agent Screen did before: agents ask for a window, your mouse or your keyboard. In Auto, agents take windows you haven't used for two minutes and use your mouse and keyboard once you've left them alone for five seconds, and they stop the moment you touch either; what you typed in that moment still reaches your window. In YOLO they take them at once, even while you work. Press Control-Option-Command-Period, or Stop, to end it and go back to Ask. YOLO turns itself off when your Mac locks or sleeps, and the menu bar icon stays red while it is on. In every mode, password fields, system prompts, password managers and System Settings stay out, a window you took back stays yours, and the red glow shows whenever an agent has your mouse or keyboard.
- While an agent uses your mouse or keyboard, the edges of your screens now glow red: a solid rim with a wide soft glow that tints the screen's edge, strongest while input goes out and steady while the agent may still use them. It replaces the thin red line, which was easy to miss. The glow also shows when an agent types through your input method, with the bar at the bottom of the screen naming the agent and offering Stop, and when "Let the agent continue" briefly takes the front. It lets every click through, never appears in an agent's screenshots, and goes away the moment control is back with you.

## 0.1.45 (2026-11-26)

### Fixes

- `set_value` on a closed pop-up button or a web page's select no longer stops partway through the item's title on a busy Mac with "the next key would have gone out too late". Each key may now go out up to 0.7 s after the last, within the second that macOS and Chromium keep a type-ahead search going.

## 0.1.44 (2026-11-25)

### Features

#### Connect now sets up every agent client it finds on your Mac, not only Claude Code and Codex: Cursor, Claude Desktop, Antigravity (app and `agy`), Gemini CLI, OpenCode, VS Code and Copilot CLI, Windsurf, Devin, Zed, Cline, Roo Code and Goose too. Agent Screen edits each client's own config file and keeps your other servers, your settings in its entry and your comments. A config file it can't read is left as it is, and a crash during a write never leaves half a file. Claude Code no longer needs its command line on the app's PATH, so Connect no longer waits seconds for your shell.

An entry left by a copy you ran from the disk image or Downloads is now repointed to the copy you run. Three commands show and change this from Terminal: `AgentScreen mcp status` lists each client and whether its config runs this copy, `mcp install --client cursor,zed` connects only the clients you name (`--dry-run` shows what would change), and `mcp uninstall` takes Agent Screen's entry out again. Each takes `--json`.

The Agent Screen skill now also goes to `~/.agents/skills/agent-screen`, which Codex and other agents read, so Codex gets no second copy. A copy that `npx skills` installed or that is a link stays as it is.

#### Settings now asks you to move Agent Screen to Applications when you open it from the disk image, from Downloads, or from the temporary copy macOS runs a downloaded app from. Permissions and agent connections set up from there stop working once the app moves. **Move to Applications…** copies it into Applications with its signature intact, asks before replacing a copy that is already there, and opens the moved copy at Settings. The disk image and the download are left as they were.

**Reset Permissions…** beside the Permissions title in Settings clears Agent Screen's own Screen Recording, Accessibility and Input Monitoring entries, ends open Agent Displays and reopens Settings so you can turn them on again. When a switch is on in System Settings but macOS still says no, the row offers **Reset & Reopen…** instead of asking you to remove and re-add the app by hand. It asks first, and it never touches another app's entries. `AgentScreen permissions reset` does the same from Terminal.

The Agents section of Settings now lists every agent client found on your Mac, each with its state: live now, configured (new sessions pick it up, or restart the app for Claude Desktop), an old path, not connected, or a config it can't read. Each row has one button, Connect, Fix Path or Disconnect, and **Connect All Detected** connects the rest at once, with no dialog to dismiss. **Other MCP Clients** copies the config as `mcpServers` JSON, OpenCode JSON, TOML or a command line. Once permissions are on and a client is configured, Settings shows a prompt to copy into a new session, which turns green when the agent loads the tools.

### Fixes

- Agent Displays get their own wallpaper on a first install too. Agent Screen now draws the picture itself, at each display's size and with the display's name, and keeps it in its Application Support folder, so it no longer depends on a picture file inside the app or on where the app was opened from. The old bundled picture still said Sidescreen; the drawn one says the display's name, which is how System Settings tells agent displays apart from your monitors. A display that macOS listed late gets its picture at the next screen change instead of going without one. A wallpaper you chose with Choose… stays as it was.
- When a display has ended, agents are now told why: the session ended it with `end_display`, the session's connection closed for longer than the 2-second grace (as when a client restarts its MCP server), or you closed it. An agent whose client started a new MCP server learns that the display belonged to its own earlier session, instead of reading that it belongs to another session. Each end also leaves one line with its reason in `displays.log`, and `get_diagnostics` lists the last few ends, so a bug report says why a display went away.
- On a first install, Agent Screen now shows up in System Settings' Screen & System Audio Recording list once you press Turn On… in its Settings window. Before, Agent Screen started watching the keyboard at launch, before it had Accessibility, so macOS asked for Input Monitoring ("Keystroke Receiving") right away, and the Screen Recording request then waited behind that prompt without adding Agent Screen to the list. Agent Screen now starts watching input only once Accessibility is on, so no Input Monitoring prompt comes up. Turn On… always asks macOS and then opens the pane, whatever macOS said before. Agents that hit a missing permission now tell you to press Turn On… in Agent Screen's Settings window, since System Settings opened by hand may not list Agent Screen yet.

#### Agents no longer report a window as closed when it only went out of sight. When an agent's window is minimized, its app is hidden, or it sits on a macOS Space (desktop) the agent's display isn't showing, `wait_for_change` now says which (`window_minimized`, `window_hidden`, `window_on_other_space`) instead of `window_closed`. `list_windows` keeps such a window with an `offScreen` entry instead of dropping it, and `get_window_state` and the other window tools say why they can't reach it and what to ask you, instead of "no window". Agent Screen still never switches your Space or shows a hidden app for the agent.

With "Displays have separate Spaces" off in System Settings > Desktop & Dock > Mission Control, as many AeroSpace users run it, every display shares one Space, so switching desktops on your screen also takes the agents' windows off their displays. Agent Screen now notices this. It tells the agent at `create_display`, shows you a card once, and lists the setting in Settings under Agent Displays with a button that opens Desktop & Dock. Turning the setting on takes a logout; Agent Screen doesn't change it for you.

## 0.1.43 (2026-11-23)

### Fixes

- A Chrome window an agent opens with `launch_app` now shows in front on its Agent Display. Since 0.1.42 the agents' own Chrome opened its window behind any window already on the display, such as another Chrome's, so the agent's screenshot showed the other window and its clicks and typing went there. Agent Screen now raises the new window on the display, which activates nothing and leaves your front app in front.
- An agent's click right after it chose a menu item with Return now reaches the page. The menu fades out for about a quarter second after Return, and Chrome dropped a click that came in that time, though the click reported success. The next click or key now waits until the menu is gone, 400 ms at most, and only right after an input closed a menu.
- When two agents launch the same running app at once, each now gets its own window. The second agent's new window opens on your screen for a moment before Agent Screen moves it, and the first agent's display, still within its 30 s start-up watch of that app, took it as its own. `launch_app` then failed for the second agent, saying the window could not be placed. A display that is launching the app now counts as a possible maker of the window, so the other display leaves it to that launch.
- An agent's `act_on_element` press in Dia no longer reports success when nothing happened. Dia's page elements offer no accessibility press and ignored every one, so a press on such an element now goes in as a background click at its center, and the agent is told. While your Dia window has focus, it waits in the Input Queue as a click, as a `computer` click already does. An agent can also choose an option of a page's select in Dia, or in another Chromium browser you started yourself, without opening the menu: `set_value` types the option's title into the closed select. A title with a space is still refused, since a space opens the menu, and nothing is typed while your window of that browser has focus.
- Typing over all of a masked field, as an expiry date "12/34" retyped as "0234", no longer fails with a report that the app dropped keys. The check after a `type` call now compares only letters, digits and symbols such as emoji, which a mask keeps, without case or accents, and ignores the separators and spaces it adds or removes. The check also catches a key dropped at the end of an address that repeats the typed number earlier, as "12" appended to "12 Main St, Apt " with only "1" shown, which it used to report as typed.
- Typing a few characters at a time into a slow web page no longer loses keys. Each `type` call now waits until its own characters show in the field before it returns, so the next call's keys no longer arrive while the page is still handling the last ones. Before, a short call returned as soon as its characters showed anywhere in the field, and a page that drops keys that come too fast lost some without a word.
- A window that left its Agent Display during a Takeover for a spot where almost none of it shows is put back when you hand the display back. A report showed the agents' Chrome window jumping above the main display while the user held the display, with only 30 points of it showing, out of sight for both the user and the agent. Only a window with almost nothing on any display goes back: less than 100 points wide, 40 points high, or a tenth of the window. One you dragged onto your own screen or another display, or parked at a screen's edge with a good part showing, stays where you put it.

## 0.1.42 (2026-11-22)

### Features

- When an agent opens Google Chrome, Agent Screen now starts a separate copy of Chrome for agents, on its own profile in Agent Screen's support folder, whether or not you use Chrome yourself. Your Chrome being in front no longer stops the agents' browser work, the agents' copy never takes your focus, and agents never use your own profile. Drags and selects in its pages work, and a sign-in you do there once stays for later sessions, shared by all agents. It has none of your own sign-ins, so an agent that needs your logged-in session still asks you to hand over a window. The agents' copy quits once no Agent Display holds its windows, and when Agent Screen quits. If you open Chrome from the Dock, Spotlight, Finder, Launchpad, Raycast or Alfred while your own Chrome isn't running and macOS hands that to the agents' copy, Agent Screen gives the front back and starts your Chrome. When the agents' copy comes forward by itself, Agent Screen only gives the front back. Dia and other Chromium browsers aren't verified for this yet: while you run one, agents' windows still open in your own browser, ignore clicks while you work in one of its windows, and the agent is told so and pointed to Chrome for long unattended work.
- A link you click in another app while only the agents' copy of Chrome runs now opens in your own Chrome. Before, macOS handed it to the agents' copy and it opened on an Agent Display. Agent Screen closes it there and opens it in your Chrome, starting it if needed. A page an agent opens itself stays where it is, and so does any page that opens without a click or key press of yours, such as a sign-in page an app on an Agent Display opens.
- An action that waits for you to leave your browser no longer needs you to switch apps. Beside "Waits for you to leave Dia", on the display's tile in Peek, in the Viewer header, and in the Input Queue card under the menu bar icon when it is open, "Let the agent continue" runs the waiting actions now. Agent Screen stands in front of your browser for the moment they take, then puts your browser back in front with your window focused. Keys you type meanwhile go to your window after; typing or clicking stops what is left, which waits again.
- When an agent works in a window of an app you're using in another window, such as your browser, an action that would reach your window or take its focus no longer just fails. Other shortcuts, right and double clicks, a select, and a click on a control that takes no accessibility press, as a page's buttons in Dia, now wait in the Input Queue with nothing sent. They need no approval and never use your pointer: as soon as you switch to another app, the action goes in the normal background way, for up to 10 minutes, unless the agent does something else on that display first. A click doesn't run if what was under it changed meanwhile. After 30 seconds the display's card in Peek and the Viewer header say "Waits for you to leave Dia", with no notification. Before, a click on a Dia page's button went in as an accessibility press that the page ignored, and the agent was told it might not have worked.
- Agents spend fewer tokens on Agent Screen. The tool descriptions are about half as long: about 8,300 tokens for all tool definitions, down from about 11,400, which clients such as Codex, Cursor, Gemini CLI and OpenCode load at the start of every session. Rules for rare cases now come in the result or error text when the case happens, or in the skill. `computer` takes `screenshot: false` to skip the screenshot after a step the agent doesn't need to see, such as a run of key presses, and `get_window_state` takes `image: false` to return the tree without the window image. Both default to the image, so agents that don't pass them work as before.
- Settings now works for any MCP client. Its MCP Clients row has Copy MCP Config, which copies a server entry with command and args for a JSON config, and Client Guide. When neither Claude Code nor Codex is installed, the alert after Connect offers Copy Config. Settings and the menu remember which agent last loaded the tools, and on which day, across restarts. When a permission is still off 30 seconds after its pane opened, the helper and Settings add a step for a switch that looks on while macOS still says no: remove Agent Screen from the list and add it again. With Screen Recording off, Peek, the Help Card and the mouse card say so instead of waiting for a picture. With Accessibility off, the Viewer says clicks and typing don't reach the apps and offers Fix Permissions…. An open Web Preview page shows "This preview has ended" when its display ends, and an old link opens a page that says why it stopped. Settings works from the keyboard: Tab, Return or Space, and Escape. VoiceOver reads each Dismiss choice with its window and whether it is set, names a display that is recording in Peek, and says why Allow is unavailable while you control the display.

#### Agents can now report an Agent Screen bug themselves with the new `report_issue` tool, in any MCP client, with no `gh` or token on your Mac. Agent Screen adds its version and build, your macOS version, the agent's client and version and the session's diagnostics. It redacts known patterns, such as window titles, quoted text, links, host names, IP addresses, paths, file names, email addresses, keys and your name, but it can't recognize every private word, so review each report before sending it.

Every report waits on a card under the menu bar icon. Show Report shows the whole report, and Open on GitHub opens that one report's prefilled bug report form for you to submit. Nothing leaves your Mac before your click. Once you have opened a report, later ones first check GitHub: a known issue comes back to the agent with its number, and a bug already fixed in a newer release comes back with a request to update, so nothing waits. The menu's Agent Bug Reports lists what you reported, and you can turn reports off there, on the card or in Settings.

### Fixes

- The agents' copy of Chrome no longer comes to the front for a moment as it starts. In about one start in five it took your focus for 20 to 120 ms before Agent Screen gave it back, and keys you typed then could reach the agent's page. Agent Screen now lets Chrome finish starting before it opens the agent's first window.
- When an agent clicks or types in its window of an app you also use, such as a browser or another Electron app, while that app is in the background and one of your own windows of it is key, the app is no longer told it became the active app. Your front app always stayed in front. But Electron apps reported themselves active several times per action, so an app that reacts to that, for example by bringing a window forward or marking messages read, could act as though you had switched to it. The agent's window still gets the input, and your window of that app gets key focus back afterwards.
- An agent can now choose an item from a web page's select in a Chrome window you handed over, while Chrome stays in the background. Before, its click right after the choice was refused as if you had closed the menu, because the chosen menu was still fading out. When the agent types into an open menu, the reply now says the text only moved the highlight and to press Return to choose.
- Kept display luma change counting active while an accessibility press check is in flight so `watch_for_changes`'s 2 s safety timer does not drop the display signal when `AXPress` blocks for more than 2 s.
- `launch_app` into a running app that is busy as its new window shows, as Dia can be, no longer fails with "opened no new window" while that window stays on your screen. Agent Screen waits up to 5 seconds for the app to say what the window is, then moves it to the agent's display. If the app stays busy longer, the agent is told so, and the window still moves to the agent's display once the app answers, unless you use that app first.
- When a running app such as System Settings can't open a new window, `launch_app` can open the URL in its window after a `place_window` handover and suggests that handover if the app still has a window elsewhere.
- An app you took back from an Agent Display now stays yours when Agent Screen restarts, as after an update. Before, the agent's next display adopted the app again, and the agent could move your window back onto its display without asking. A display you closed, or one the agent ended, is no longer reported to the agent as ended by the app quitting. And if the agent's first create_display after a restart is refused, its windows that macOS moved to your screen are still handed to its next display.
- `AgentScreen mcp install` now also gives Codex a 30 s startup timeout. The app's cold start can take longer than Codex's 10 s default, and Codex then drops the server for the session. Running install again keeps your own settings in the Codex entry, such as `env`, `enabled` or tool approvals, where it used to replace the whole entry. It also finds an entry written as `[mcp_servers."agent-screen"]` instead of adding a second one. [docs/clients.md](https://github.com/Fanzzzd/agent-screen/blob/main/docs/clients.md) now shows the tool timeout for Codex and Gemini CLI configs you write by hand, since their defaults (60 s and 600 s) can cut off a wait for the user. Every `timeout_seconds` now takes a number, so a wait of 1.5 s is no longer refused.
- Every MCP client now gets its own Agent Session, with its own displays. Before, a client started from a Claude Code terminal, such as Gemini CLI, inherited Claude Code's session variable and shared that Claude Code session's displays. Now Agent Screen trusts that variable only from Claude Code, and a client that names no session gets one per `AgentScreen mcp` process it starts. Codex still keeps each conversation apart. [docs/clients.md](https://github.com/Fanzzzd/agent-screen/blob/main/docs/clients.md) has the setup for Cursor, Gemini CLI, OpenCode, Claude Desktop, VS Code, Zed and other clients.
- When the Agent Screen app closes its connection while a tool call runs, the agent is no longer told to call the tool again for an action that may have run, such as typing, launching an app or asking you for a window. It is told to check the screen first. Read-only calls still say to call again. `end_display` now says which windows wait for your review, whether each has a disposition, and which of your windows went back to you. `computer` refuses a `wait` longer than 30 s or a `hold_key` longer than 10 s with the limit, where it used to cut the time short without a word. The server instructions and the skill now give one rule: prefer Agent Screen's tools over built-in computer use. The server instructions also name the steps that use your pointer or keyboard. `launch_app` and `report_issue` now mark themselves as reaching beyond the Mac, for clients that ask before such tools.
- A new Agent Display no longer flashes your screen. On a Mac where macOS mirrors a new display, Agent Screen now has macOS extend the desktop onto it while it makes the display, then sets your setting back. Before, your screen showed the new display's resolution for one to two seconds until Agent Screen turned the mirror off.
- Agent Screen now keeps every display of its own out of your screen's way after the displays change, including the hidden ones it keeps ready for the next agent. Before, a hidden display could end up beside your screen, and your pointer could slide onto it. A display that fails to park, or runs at the wrong size, is tried again a little later each time, instead of being left after three tries. While your displays sleep, Agent Screen no longer makes or parks hidden displays, which used to refuse agents' new displays for 10 minutes after you came back. And displays agents already ended no longer count against the limit on how many displays the Mac can handle.
- Windows on a display you made from Peek now stay on it when your displays change, as windows on agents' displays do.
- Moved stderr log writes onto a dedicated FIFO writer thread so log pipe backpressure never stalls the main UI thread while preserving line order and flushing on panic or exit.
- Batched Accessibility attribute reads in `press_new_window`, `belongs`, `item_name`, and `dock_app_at` using `AXUIElementCopyMultipleAttributeValues`, and replaced `wait_for_change`'s per-poll window presence check with a single zero-string-allocation WindowServer lookup.
- Bounded the asynchronous stderr logger queue to 4096 lines, dropping oldest entries when stderr stalls and writing a warning line with the dropped count once writes resume.
- Stopped CPU IOSurface luma scanning between agent settles (keeping `"agent-warm"` at 30 fps and seeding the luma baseline from the warm frame when counting resumes), reused the luma scratch buffer, cached `display_bounds` per frame in `Capture::start` with a live re-read on mismatch, coalesced and UI-rate-limited `Streams` main-thread wakeups with a trailing wake for throttled bursts, reset repair backoff from verified frames even when UI wakes are suppressed, and moved `wait_until_still` change polling off the main thread.
- Reduced idle CPU usage and wakeups when no Agent Display is open: stopped spawning a 2-second reconnect polling loop for in-process MCP hosts, made the cursor guard and alert watcher event-driven with zero idle timer wakeups, skipped hidden windows on mouse moves, checked parent PID before reading peer executable and arguments during orphan sweeps, and slowed idle permission and shell ticks.
- Reduced CPU usage during `launch_app` 20 ms polling by skipping pre-existing unrelated PIDs from the pre-launch scan while re-checking every newly spawned PID on each 20 ms tick (catching `xpcproxy` to `exec` transitions immediately), checking single-PID liveness directly, reusing the initial PID scan, and filtering new windows without string allocations.
- Moved blocking WindowServer IPCs off the main UI thread: the Input Queue HID event tap and its observer recovery now run on a background run-loop thread, screen lists and display names are cached between display changes, and Viewer/end-display window counts and mode checks run in the background.
- Released the `SCShareableContent` cache mutex before calling `SCShareableContent::get()` so concurrent captures across Agent Displays do not serialize on one listing, and reused a single WindowServer window scan inside `screenshot::filter_counting`.
- Reduced window-list scanning overhead during agent clicks and window lookups by filtering CoreGraphics window lists before allocating strings and caching off-screen remote panel lookups while the on-screen window layout is unchanged.
- Sped up `get_window_state`, `act_on_element`, and `launch_app` by capturing window screenshots in parallel with accessibility tree reads, skipping window capture for `act_on_element` calls with `result: "none"`, moving screenshot base64 encoding off the main thread, batching menu-item accessibility reads, and parsing `Info.plist` URL schemes in process without spawning `plutil`.
- `place_window` now brings a window you minimized to the Dock onto the agent's display without showing it on your screen, once you have told the agent to take it or answered Hand Over, and puts it back in the Dock where it was when the agent is done. It does this only while the window's app is in the background with no other window you could see; otherwise the agent asks you to click the window in the Dock. Before, it answered that no window was on screen, and you had to restore the window yourself first. For an app you hid, a closed window, or one on another macOS Space, the agent is now told which, so it knows to ask you to bring it up; Agent Screen doesn't show an app you hid, since that would bring back all its windows.
- When a click in a browser window you work in goes in as an accessibility press, the agent is no longer told that the page sees no mouse events. In Chrome the page gets the same pointer, mouse and click events as from a click, so the agent no longer avoids controls that react to a press.
- A click you allow an agent to make with your pointer in its Dia window now runs. Before, Dia stayed behind your front app, and the click stopped with "the app didn't come to the front". Agent Screen now brings Dia forward with the agent's window in front, makes the click, and then gives the front back to the app you were in.
- When the displays change, for example as Agent Screen makes a spare display while you are away, an agent's window that macOS moves off its Agent Display is now put back reliably. Agent Screen used to try twice and trust the answer, so a window whose move failed once stayed off its display. A window that landed on a spare display stayed there, out of sight, while the agent still saw it listed on its own display. Agent Screen now checks where each window really is several times while the displays settle, and tries again each time. A window it can't bring back goes to your screen rather than staying lost on a hidden display. A window its app closed meanwhile is noted in the log.
- After Agent Screen was force quit or crashed, AeroSpace could keep leaving windows alone that were back on your screen. Agent Screen now removes what a quit app left behind for AeroSpace when it starts. It also stays responsive when another program opens many connections to it.
- Clicks in a pop-up drawn by another process, such as Finder's Share pop-up, now reach it from the agent and from your clicks while you take over. Before, they had no effect and only `real_input` worked.
- When you take over an Agent Display, a click, key press or drag the agent sent a moment before no longer lands after you started. The agent hears that you took over and waits for you. Allow and Not Now on the pointer and keyboard request card no longer freeze Agent Screen while the app in front of you is busy. And if macOS briefly stops Agent Screen from seeing a press you started in the Viewer, the app under it gets its release, and your typing no longer waits behind that press.
- Some text said things that weren't true. The notification for an agent that wants your mouse no longer says this build can't execute real input; it names the card's Allow and Not Now. The card for a Window Request now points to Take Back in the Viewer, not a Windows menu that doesn't exist. Help and Control Request cards say "Waiting for you" instead of "Approval needed". The update prompt and the disconnect notification use the singular when one display or window is involved. In Settings, Smooth Display Changes offers Install…, so no button inside Settings reads 设置… in Chinese, and the Screen Recording note says it takes effect once Agent Screen reopens. An empty Recordings window says how to get a recording and where videos are saved.
- Each action now has one name in both languages. In Chinese, the menu says 打开 Viewer, 取回 means only taking a window back, 停止 ends your mouse's approval, 撤销授权 revokes window access, Keep Control reads 保持接手, every Not Now reads 暂不, and the recordings window is 录制列表. Before setup is done, the button at the bottom of Settings reads Later (稍后), since it only closes Settings. The mouse card and its notification say "mouse" throughout. A Window Request notification for a window another agent holds no longer names a Keep button the card doesn't show. Chinese text in Settings, cards and notifications now reads as product copy, with “” quotes only, and long Settings rows are shorter.
- Choosing Install and Relaunch in the update window now asks you first while Agent Displays are open, as Restart to Update does. Before, if you used Check for Updates before the daily check had downloaded the update, Install and Relaunch restarted Agent Screen at once and ended every Agent Display.

#### The Agent Screen tools now run inside the app. `AgentScreen mcp`, the process each agent session starts, only passes the session's messages to the app, so an update reaches every session at its next tool call instead of waiting for each client to restart its MCP connection. When the app restarts, a session's next call reconnects, and the agent's client is asked to load the tool list again. Sessions started before this version keep working with their old MCP process until their client restarts it.

Agent Screen now starts when an agent's client connects, not at the agent's first tool call. `AgentScreen mcp` also ends when the client that started it exits, even if the client left its input open, and the app ends any older MCP process whose client has exited and notes it in its log. An MCP process whose client still runs is never ended.

`get_diagnostics` now reports the build of the session's `AgentScreen mcp` beside the app's.

## 0.1.41 (2026-11-18)

### Fixes

- A display macOS mirrors onto your screen again, because the same displays were since arranged at another size, is now unmirrored and kept, with one flash, instead of being released and pausing new displays for 30 minutes. Each display size now gets its own identity, so macOS remembers each size's arrangement and agents switching between sizes no longer flash your screen every time. The 30-minute pause now applies only when the mirror can't be turned off, comes back right after Agent Screen stored the arrangement, the same displays needed unmirroring twice in 30 minutes, or it is the third display on your screen in 30 minutes, so your screen flashes at most three times in 30 minutes; and a pause in a test instance no longer pauses your own agents.

## 0.1.40 (2026-11-18)

### Fixes

- When macOS mirrors your screen onto a new display, which makes your screen take that display's resolution, Agent Screen now turns the mirror off, parks the display beside your screen, and has macOS remember that arrangement. Your screen flashes once, for about a second, and the agent keeps its display. The next display of that size, with the same displays connected, lands beside your screen with no flash. Agent Screen releases the display and pauses new displays for up to 30 minutes, as in 0.1.39, only when the mirror can't be turned off or comes back after macOS stored the arrangement.

## 0.1.39 (2026-11-18)

### Fixes

- Creating an Agent Display no longer leaves your screen at the wrong resolution for about 10 seconds when macOS mirrors the new display with your main display. On 18 November, macOS put every new virtual display that got a certain unit number on top of the main display, which then switched to the new display's size until that display went, and this lasted across Agent Screen restarts. Agent Screen now releases such a display as soon as macOS makes it and puts back any display that moved. For the next 30 minutes it makes no display that would land the same way, in any instance and across its own restarts, and `create_display` tells the agent not to retry, so sessions no longer resize your screen every few minutes. The menu bar icon's menu shows the pause with Allow New Displays, and + tells you why it made no display. A spare display already made still goes to the next session. Two failed attempts in a row to place a new display out of your way pause new displays for 10 minutes. Display modes Agent Screen sets now last for the login session only, so macOS no longer stores them with your display arrangement.

## 0.1.38 (2026-11-15)

### Fixes

- When an agent opens a new window of a browser you are typing in, such as Dia, with `launch_app`, Agent Screen now asks for the window through the browser's menu instead of sending Command-N, which reached your window. Your window gets its focus back as soon as the new window reports the agent's address, not after the page finishes loading. Keys and clicks in the meantime, about a second in Dia and 3 seconds at most, are held, and delivered in order once your window has its focus back, none to the agent's. If your window can't get its focus back, the keys you typed are dropped rather than sent to the agent's window; clicks and key releases still go out. Chrome in Chinese gets its new window too. When the browser moves focus during an agent's click or text, the error now names the window that took it. In a browser you are typing in, a click on a web page's link or button that shows no change, as when Dia ignores the press, now says it can't tell whether the click acted instead of reporting success.

## 0.1.37 (2026-11-15)

### Features

- You can now watch any live Agent Display in a local browser without opening the Viewer. `create_display` returns a `preview_url` on `127.0.0.1` with a random token for that display so your agent can paste the link in chat, and **Copy Web Link** in the display's menu in Peek or the menu bar copies it at any time. The page streams the display live while a tab is open, encodes nothing when nobody is watching, sends no clicks or keys, and returns `404` as soon as the display ends.

## 0.1.36 (2026-11-15)

### Fixes

- The first press on a window in the background that draws its own title bar or drag area now reaches the app, so dragging such a window in the Viewer, or clicking in it from the Viewer or an agent, works on the first try instead of needing a second press.
- Creating or ending an Agent Display keeps existing Agent Displays in place and moves their windows along whenever a display must shift, so an agent's windows stay on its own display instead of ending up on another agent's display or out of sight.
- Pending Help, Input, Window, and Window Authorization requests now show an orange count on the menu bar icon, highlight the approval card, and play a notification sound for Input Requests as well.
- Displays kept ready between tasks stay at their sharpness and size and are reused in a consistent order, reducing extra display flashes when an agent asks for a display and keeping Peek previews responsive without repeated restarts when a display's picture is unavailable.
- Pop-up menus inside sheets and System Settings panes now work with `act_on_element` value selection, background clicks, clicks outside the menu to close it, Takeover clicks in the Viewer, and approved clicks or drags with your pointer.
- Dragging a window by its title bar in the Viewer keeps tall, wide, and sheet-bearing windows on that Agent Display instead of letting them cross onto another display or your screen.
- When `place_window` cannot take a window on another Agent Display, the error now names every holding agent, display, session, last activity time, and whether that connection is still open. When an agent's MCP server restarts, Agent Screen keeps its displays for two seconds so the reconnected client resumes them on any tool call instead of losing them right away.

## 0.1.35 (2026-11-13)

### Features

- An agent that needs a window another agent is using, such as WeChat on another agent's display, now asks you for it instead of failing. A card drops from the menu bar icon, with a notification, naming the asking agent, the app and the agent that has it. Hand Over moves the window to the asking agent's display, and the other agent is told on its next call. Keep leaves it where it is. A window on a display waiting for your review is asked for the same way. A window you had given the first agent still comes back to you when the second one finishes. Window access you granted never covers another agent's window; only your answer, or your instruction naming that window or app, moves it. When you reply to a Help Request or give a window and then take over before the agent hears it, the agent now still gets your words or the window when you hand the display back.
- You can answer an agent's Help Request without taking over its display. The Help Card and its notification now offer Continue, which lets the agent go on, for a step you did yourself, and Reply, which sends the agent what you type, word for word, up to 2000 characters. Give a Window on the card opens the Give menu for that display, and the window you pick answers the request. Take Over works as before: the agent goes on when you hand the display back. The agent is told how you answered, and an agent that withdraws its own request no longer reads that you handed control back. Later now puts off only that request: the agent's next one brings the card back, even with the same reason. An agent session that started before this update keeps Take Over and Later only until its client restarts.
- An agent session can now use more than one display at once, up to four, when its task needs two screens side by side. An agent asks for another display only when it needs one; calling `create_display` again still returns the display it has, so agents don't pile up displays. Each display has its own label in Peek and the menu, and a repeated task title gets a number. The agent can move a window between its own displays without asking you, and a window you gave it stays yours wherever it moves. Window access you grant covers all of the session's displays. Ending one display leaves the others running; when the agent disconnects, all of them end. After Agent Screen restarts, an agent gets back only the apps it started itself, never another agent's. Several Codex conversations that share one connection to Agent Screen no longer lock each other out of their displays. If the Agent Screen app is older than its MCP server, asking for a second display says the app needs updating.

## 0.1.34 (2026-11-12)

### Fixes

- `AgentScreen mcp install` and **Connect…** in Settings now install the Agent Screen skill for Claude Code and Codex, so agents use their Agent Display for screen tasks without being told. The skill is the one this version of the app carries, and each update brings it up to date. If you installed the agent-screen plugin in Claude Code, Agent Screen writes no second copy there.

## 0.1.33 (2026-11-12)

### Fixes

- A click in the Viewer on a search result that opens in a window of its own, as WeCom's do, now picks that result. In 0.1.32 the list could still close as your click began, and the click then opened the chat under it. Agent Screen now delivers a click on such a list first, and only then takes the keyboard for the Viewer.

## 0.1.32 (2026-11-12)

### Fixes

- Agents now use their Agent Display on their own when a task needs a screen. Before, Claude Code often opened apps with `open -a` or AppleScript on your screen unless you told it to use Agent Screen, since it loads MCP tools only when it searches for them. Three changes fix that. Claude Code now sees `create_display` and what it is for from the start of a session. The server's instructions name the tasks that need a screen and the commands its tools replace. And a new Agent Screen skill tells Claude Code, Codex, Cursor and Gemini CLI when and how to use the tools. Install it with `claude plugin install agent-screen --marketplace Fanzzzd/agent-screen` (Claude Code 2.1.292 or later), or `npx skills add Fanzzzd/agent-screen -g` for other agents (README, Install step 4).
- Peek no longer shows another screen in a display's tile after you lock and unlock your Mac. When macOS mixes displays up after a display change, Agent Screen now starts that display's picture again at once, without waiting for you to open the Viewer. A picture macOS stops is started again too, and the display log notes each case.
- A click in the Viewer on an item of an app's pop-up list, such as a contact in WeCom's search results, now picks that item. Before, the app took your click in the Viewer for a click outside it and closed the list, and the click landed on whatever was under the list. Opening the Viewer also no longer clicks the top of such a list, which could pick its first item.

## 0.1.31 (2026-11-11)

### Fixes

- When you take over a display to help an agent, for example to approve a passkey, and then leave the mouse and keyboard alone for 15 seconds, the agent waiting for the display is told you may be done. It can then ask you in the chat to click Let … Continue, or to tell it to go on, instead of waiting again without knowing why.
- When you work in a browser while an agent uses another of its windows, an agent's click on a button there now presses it even when the page doesn't announce that the button can be pressed. Before, the click was refused, as on a GitHub settings expander in Dia. When a click is still refused, the message names what is under the point and what the agent can try instead.

## 0.1.30 (2026-11-11)

### Fixes

- After a click or drag with your pointer, the app you were using comes back to the front. Some apps, such as Dia, ignored the request to come back, so the agent's app stayed in front of your work.
- A click or drag that an agent makes while your approval is still active now starts right away. Before, it could wait up to a second for the app's next check.

## 0.1.29 (2026-11-10)

### Fixes

- A drag with your pointer, such as a file from Finder onto a web page, now takes about a second instead of several. In 0.1.27 a 580-point drag took almost 8 seconds after you allowed it: it moved 4 points at a time and read every window on your Mac twice before each move. Now the drag moves in 12 to 24 steps, checks the same things before each step with one cheaper read, and waits only as long as the drop needs: half a second for the window to come forward while AeroSpace runs, a short wait for the drag to start, and a moment on the drop point so a web page takes the file. A completed drag tells the agent to say it is done, which brings your pointer back at once. `input_queue status` now reports when each request was asked, allowed, started and ended, so an agent can tell how long you took to answer from how long the drag ran.

## 0.1.28 (2026-11-10)

### Features

- Agents can wait for a window to update with the new `wait_for_change` tool, instead of sleeping and taking another screenshot. One call watches a window, or one part of it, and returns as soon as anything in it changes, or an element with a given role or text appears or disappears, such as a "Delivered" mark replacing "Sending…". The answer lists only the elements that changed, in the same form as `act_on_element` with `result: "changes"`. A wait lasts 30 seconds unless the agent asks for up to 120, and also ends when the window closes or the display ends.

## 0.1.27 (2026-11-10)

### Fixes

- An agent can click and type in an app that is your front app when the app's focused window is on the agent's display, such as WeCom with its only window handed over. Every click and key used to be refused as reaching "the user's window", which was that handed-over window. When the app's focused window is on your screen, or the app has another window there, input is still refused as before. When `place_window` finds no window of a running app, its error now says that the user can reopen a closed main window from the app's Dock icon.
- A window you handed over goes back to where it came from as soon as the agent ends its display, or its session disconnects. It used to stay on the ended display until you dismissed it there, and the same agent's next `place_window` for that app failed, saying other agent sessions held the window when there were none. The error now says which display holds a window: another agent's, one waiting for your review, or one that isn't the agent's.

## 0.1.26 (2026-11-10)

### Fixes

- `launch_app` with a file path for a browser that is already running opens the file in a new window on the agent's display, as it does a URL. The browser used to open it as a tab of its front window, which may be yours, and the agent got `still_opening` with no window.
- `place_window` reports the frame a window ended with when the app answers a resize with an error but takes it anyway, as some apps such as Dia do. It used to fail with "the app rejected the change" for a window that had moved and resized. It fails only when the window kept its frame, and then says which frame that is.
- An agent can drag a file from one window to another on its display, such as from Finder onto a web page's upload area. In 0.1.25 the drag failed both ways. In the background it reported success while it only selected the file, since only your pointer starts the system drag session that carries a file. With your pointer it stopped at once after you allowed it, saying the drag was outside its authorized window, because it had to end in the window where it began. Now a drag between two windows asks for your pointer on the approval card instead of claiming it ran. Allowed, it may end in any window on the agent's display and cross the windows between them, but never leaves that display. If the window it drops on moved while you decided, nothing is pressed.
- `launch_app` finds Finder and the other apps in /System/Library/CoreServices by name, and any other app macOS knows by name. It used to answer `not_found` for "Finder" and work only with `com.apple.finder`.

## 0.1.25 (2026-11-10)

### Fixes

- Your Chinese, Japanese or Korean input method composes in the Viewer after you click on the display's picture. In 0.1.24, a click on the picture brought Agent Screen to the front but left the Viewer without the keyboard focus an input method needs, so it composed nothing there: the letters you typed went to the app as typed, such as "nihao" into WeCom's message box, and a number typed a digit instead of picking a candidate. Now the Viewer takes the keyboard focus before Agent Screen comes to the front. The candidates show at the app's text cursor in the Viewer, and the app gets only the text you pick. The Viewer no longer draws a box with the letters you are typing over the picture; the input method's own window shows them.

## 0.1.24 (2026-11-10)

### Fixes

- Your Chinese, Japanese or Korean input method works in the Viewer during a Takeover (#117). Before, the Viewer sent every key straight to the app, so the input method never saw one and you could type only letters. Now the input method composes in the Viewer: the text you are typing shows at the app's text cursor, underlined, with the input method's candidates under it, and the app gets only the text you pick. With a keyboard layout such as ABC, keys go to the app as before. Keys the input method passes through, such as the arrows, Return and Escape when you aren't composing, and shortcuts with Command or Control, go to the app as keys. In a password field, keys skip the input method, including one you reach with Tab or a page focuses by itself. Korean and Vietnamese Return, Tab and arrows after a syllable commit it and still reach the app. Clicking elsewhere on the display or leaving the Viewer commits the text you were composing, as in a native field. Handing the display back drops it.

## 0.1.23 (2026-11-10)

### Fixes

- Agent Displays work again on a Mac whose screens' tops don't line up, such as a built-in display placed lower than the main one. Since 0.1.20 every `create_display` failed there with "macOS could not create a virtual display at a verified safe position" (#155). Agent Screen now parks a new display at the top-right corner of your rightmost screen, where macOS keeps it, and accepts the position macOS chooses when that position touches your screens at most at a corner. A display that would share an edge with one of your screens, overlap one, or sit between them is still refused, so your pointer can't slide onto it.
- When an agent works in one window of a browser while you use another window of it, the answer to a click on a link or button in the agent's window now says whether anything in that window changed afterwards, so a link whose page cancels the click no longer reads as one that worked (#110). A click, press or Return on a select there no longer opens its menu, which took your keyboard; the agent is told to choose the item with `act_on_element set_value`. The agent's context menu there isn't opened either, and the agent can't press an item of the browser's menu bar, such as Close Tab, whose command would act on your window. When the browser doesn't say which of its windows has focus while one is on your screen, Agent Screen no longer sends the agent's click as a real click, which could take your window's focus; it presses through accessibility or refuses.

## 0.1.22 (2026-11-09)

### Fixes

#### Agents can choose an item in a pop-up button or a web page's select, such as a country or birth date field, with `act_on_element set_value` and the item's exact title (#79). No menu opens, so your keyboard stays yours.

- In a Chromium browser or Electron app the agent started with `launch_app`, a page's select is chosen directly through the app's private DevTools pipe, with one change event.
- In an AppKit app, Agent Screen types the title into the closed pop-up, sent only to that app, once the pop-up has the app's focus. It never types a space, so a title with one is refused. Keys stop if another window or field takes them, if the window leaves the display, or if a key would come too late. The app may run the pop-up's action for items shown on the way, and the answer says so.
- Anything else gets no key at all: a Safari or other WebKit page's select, a select in a frame from another site or in a browser you started yourself, a button that opens a menu, and Qt, Java or Flutter pop-ups. The call says why and suggests asking you. If Agent Screen can't tell what kind of control it is, it sends nothing.

If the control ends up showing another item, the call fails and names it. A control that already shows the title gets no keys. A combo box gets its value and then a confirmation, and the call fails if the app rejects it. A web page's combobox has nothing to confirm, so the call says the text is set but no option is chosen. When you take over the display, the choice stops before the next key and says what the control shows. A text field that reports an error but shows the new value now counts as set.

## 0.1.21 (2026-11-09)

### Fixes

- Recover input monitoring after a macOS event-tap timeout. Previously, Allow could appear to do nothing because the app immediately revoked every new approval after that timeout. The app now re-enables and checks the input monitor after ending the previous grant and releasing its inputs. Queued actions still need a fresh Allow; recovery never resumes an old approval.

## 0.1.20 (2026-11-09)

### Features

- Some apps take a click sent in the background only partway. In WeCom, for example, it selects a chat in the sidebar but doesn't open it (#134). An agent that sees its click had no effect can now ask to make the same click with your pointer. The request shows on the same approval card as drags, names the click, the app and the window, and marks the point on the display's picture, with a ring for each press of a double or triple click. Allow it and the window comes forward on the agent's display, and your pointer clicks there. When no other agent is using the approval, it then ends at once, and your pointer, your front app and the window you were using in it come back. If what is under the point changed while you decided, nothing is clicked and the agent is told to look again. Decline it and nothing is clicked, not even in the background. Right, middle and Control clicks can't use your pointer, since the menu they open would close as soon as your front app comes back. Agents still click in the background first and ask only after a click visibly did nothing.
- An agent can choose a menu item of an Electron app while a text field has focus. Electron takes an item pressed in the background as its keyboard shortcut, and many apps ignore shortcuts while you type, so the press did nothing (#39). Now such a press asks to use your pointer, on the same approval card as drags, and the card names the item. Allow it and the app's menus show on the agent's display, your pointer clicks the item there, and the approval ends once it is chosen. Your pointer and front app come back. Decline it and nothing is chosen. With no field focused, the press still runs in the background. Agents can ask for the click, or skip it, with `real_input` on `act_on_element`.

#### After you approve the input queue, complete web drags that have no background route can use your pointer, one at a time. The approval card now looks like the other cards from the menu bar icon: it names the agent that wants your mouse and draws each drag's path on its display's picture, numbered when there are several. While approval lasts, a thin red edge with a soft inner glow runs around the inside of your screens, following a 14- or 16-inch MacBook Pro display's rounded corners and notch. The card shows which step runs, and a small pill at the bottom of the screen names the agent using your mouse, or how long the queue has been idle, with a Stop button. Move your mouse or press a key to take control back. A stopped drag releases its button and reports that it stopped. When approval ends normally, your pointer and front app come back.

Background input stays first and needs no approval. Split presses held across calls and real-keyboard actions are not executed by this queue.

### Fixes

- Agents can use `act_on_element` with `increment` or `decrement` to adjust a slider or stepper by one app-defined step when the control supports accessibility adjustment. These actions do not move your pointer or fall back to a click. If the app does not confirm an action, the error asks the agent to inspect the value before retrying, since the adjustment may already have run.
- Agents can pass `root` to `get_window_state` to read one numbered element's subtree, or to `act_on_element` to scope its returned state. `max_depth` now stops the accessibility traversal before deeper elements spend its budget. A shallow read marks each branch it left unread with how many children it has, so it can find the message pane after a long conversation list, then a rooted read can reach its contents. Partial reads keep other element numbers available, and `result: "changes"` compares only reads with the same root and depth. A stale root fails before an action runs, and an action on an app too busy to answer Accessibility fails without running instead of reporting the element gone. If an action removes the subtree requested for its result, the reply still acknowledges that the action ran.
- When `launch_app` starts Chrome or another Chromium browser, its first window opens on the Agent Display. Before, it was made on your main screen and moved, and about one launch in three showed it there for 40 to 70 ms (#123).
- With the AeroSpace build for Agent Screen, a window that leaves an Agent Display now stays claimed until it is on your screen. Before, Agent Screen released the window first and then moved it. If the move failed, the window stayed on a display you can't see, and AeroSpace, which had taken it back once before, left it there. Now, when a window you take back can't leave the display, Agent Screen tells you, the window stays in the Viewer with its place to return to, and Take Back can try again. An agent that returns a window on your word hears that it didn't leave.
- Agent Displays park in a compact grid off the top-right corner of your screens instead of one row that grew to the right with every display, so System Settings → Displays shows your own screens at a usable size and the same displays always land in the same places. A window zoomed to fill an Agent Display is moved below the strip that holds your menu bar, so its toolbar can be clicked (#103).
- A display made to fill a gap in macOS's display numbering is no longer kept when it shares its number with another Agent Display. Kept, it stopped Agent Screen from capturing that display for as long as both were online, and the Viewer showed its last small thumbnail stretched up and blurry. A display Agent Screen can't capture for that reason now says so in Peek and the Viewer instead of showing an old frame.
- An app that `launch_app` starts and that opens its main window a few seconds after a loading window, as WeCom does, now opens that window on the Agent Display. Before, if the app was too busy to answer Accessibility as the window appeared, the window stayed on your screen and AeroSpace tiled it into your workspace. For 30 seconds after the agent starts an app, its new windows go to the agent's display unless you click or type in that app, Finder, the Dock or a launcher. If you click or type in that app, Finder, the Dock or a launcher as it opens a window, or take a window of it back, the 30 seconds end, and if you hide the app, Agent Screen leaves it hidden.
- Peek's card no longer flashes wider after a closed display's tile has shrunk out, and a new display's tile grows in once instead of twice. A closed display's tile now shrinks out with its last picture and label instead of turning into a blank box, and Peek's shadow and outline no longer trail behind the card while it changes width.
- `place_window` finds an app's window by the app's name as you see it, its bundle id, its .app path, or the owner name macOS gives its windows, in any case. An agent that asked for WeCom as 企业微信 or `com.tencent.WeWorkMac` got `not_found`, because its windows are listed as "WeCom". When `place_window` finds no window, it now tells the agent why: no app has that name or bundle id, the app isn't running, it has no window on screen, its only windows are dialogs, its window is already on the agent's display, or the window is minimized, hidden, a dialog, or on another agent's display.
- Recordings lists videos newest first, with each display's label and start time. Dragging the progress bar no longer blanks the picture: the video pauses, keeps its last frame and resumes on release if it was playing. Space, the arrow keys and ⌘W work in the Recordings window, and Show in Finder reveals the file. The menu bar icon's menu groups its items and adds Report a Problem…, which copies this build's diagnostics after asking and opens the bug report form.
- Every explicit click on an app's Dock icon can show its orange window-location reminder again, including repeated clicks within five seconds. A reminder already open restarts its five-second close timer from the latest trigger instead of disappearing on the first trigger's deadline. Automatic app activation remains limited to one reminder a minute, and a pinned Peek stays pinned.
- Agent Screen verifies that a new or reused Agent Display is above and to the right of your screens before giving it to an agent. A taller reused display is moved there first. If macOS does not accept that position after retrying, creation fails and releases the display instead of leaving an invisible screen beside yours for your pointer to enter.
- A scroll of many wheel clicks now moves a page by all of them. Agent Screen sends them a few lines at a time, a frame apart, as a mouse wheel does; Chrome scrolled at most one page for a single event, so 60 or 800 clicks moved a long list no further than about 15 (#104).
- An agent's `type`, `key` and `hold_key` now check which window will get the keys before sending any. When an app you use also has a window on an Agent Display, keys go to whichever of its windows has focus. If that is one of your windows and Agent Screen can't give the agent's window focus without bringing the app to the front, the call fails, names your window and sends nothing. The agent can then set the field's text with `act_on_element` instead. Agent Screen also has one more way to give the agent's window focus in the background, so more of these calls go through.
- An agent can keep working in its window of a browser you're using in another window (#110). It used to have its keys refused while that browser was your front app, and its clicks there were sometimes lost. Now Agent Screen sends no keys or clicks to that browser at all, since they would reach your window. Instead, a plain left click presses the button or link under it, or picks the text field under it, through accessibility. Typed text goes into the picked field and is read back. Return, Escape, Backspace and Command-A act on what the click picked. Other keys, such as Tab or shortcuts, still fail, and the error names the window that has focus. Your window keeps its focus and selection throughout.
- An agent working in its window of a browser you're also using can now press Tab and Shift-Tab there (#110). Focus moves to the next or previous field, button or link of its page through accessibility, and your window keeps its focus. The order follows the page's structure, so it can differ from the page's own tab order. Return in a web form's text field still doesn't submit the form, because the browser doesn't say which of the form's buttons submits it. The error now names those buttons, so the agent can click the right one.
- Pressing a menu item in an app built on VS Code, such as Cursor or Windsurf, now answers with a note: the app ran the item as its keyboard shortcut in whatever has focus, so with the terminal focused Edit > Find opens the terminal's find box. The note points to the Command Palette to run the command itself (#39).
- After you take a window back, hand it over and take another window of that app back, the app's new windows open on the screen the latest window returned to. Before, they could open on the screen from an earlier Take Back.

#### Unsupported web drags now create an approval request in a queue shared by agent sessions, without sending a mouse-down first. The card names the agent that wants your mouse, shows each request, spells out what approval covers, and fits its content. During approval it shows a live thumbnail, and lets you stop and take control. New requests share an active approval until 30 seconds of queue inactivity. Agents can inspect, wait for or withdraw their own requests with `input_queue`; disconnecting or ending a display clears its work. This build provides approval and scheduling only. It has no real-input executor, and approval never reports an unexecuted drag as completed.

A drag can also use a slider's accessibility value when its range, orientation and current thumb position determine the direction. Ambiguous controls stay untouched. A value write must be confirmed before it is reported as successful; an uncertain result does not trigger a second drag. Successful drags identify their background route.

#### A Help Request's card now shows before the input queue's card, so a queue that cannot run no longer hides it. After you allow a batch and its approval lapses with nothing run, the card and notification don't ask about the same requests again; a new request or a revocation asks again.

A slider drag that grabs beside the thumb's centre now moves the value by the drag's distance, the way the drag goes, and a drag that goes nowhere leaves the value alone.

An agent that drags A, then B, then A again gets a fresh request for A instead of the replaced one; a declined or completed request still stands. One agent session can keep at most 64 input requests, so it can't fill the queue for others, and `input_queue` `done` no longer reports an error after it succeeded when given a request id: it now refuses the id before doing anything.

When an approval you gave lapses with nothing run, the agent now sees `approval_lapsed` and stops waiting, instead of waiting up to a minute for a card that won't come back.

A slider in a Chromium page with no DevTools pipe, such as Electron or Chrome started outside `launch_app`, now moves when an agent drags it: Chromium ignored the value Agent Screen wrote, so the drag went to the input queue. It now moves by the slider's own steps, each confirmed.

## 0.1.19 (2026-10-29)

### Features

#### Tell your agent to continue, pause, take a window or return handed-over windows in the conversation. It can relay your explicit instruction without asking you to click a second confirmation. Agent Screen trusts the agent to relay your words; it does not read or independently verify the chat.

You can also authorize the session to take windows from selected apps or all apps. Viewer and Peek show the scope and a Revoke action. Taking over pauses automatic acquisition. Revoking stops future acquisition without moving existing windows, and authorization expires when the display ends or the agent disconnects. A window you take back stays excluded until you explicitly give it again.

Repeated requests to hand control back keep one pending request without another notification. Only your explicit hand-back resumes the agent.

## 0.1.18 (2026-10-28)

### Features

- `get_window_state` and `act_on_element` take `max_depth`, which leaves out elements nested deeper and says how many. `act_on_element` takes `result`: `changes` returns only the elements that appeared, changed or went away since the window's last tree, with the window image, and `none` returns only "Done.". The default still returns the whole window state. On Calculator, a press with `changes` returned 166 bytes of text in place of 1,859.
- `place_window` takes `x`, `y`, `width` and `height` to move or resize a window on the agent's display, in screenshot pixels from the display's top-left corner. It returns the frame the window ended with, since apps keep to their own minimum sizes, and says when that isn't the frame asked for. An agent no longer needs System Events to resize a window, where a position meant for the display moved the window onto the user's screen.
- Recordings… in the menu bar icon's menu opens a local video library. Select a recording to play, pause or seek in the app. Show Pointer toggles a visual overlay without changing the video, sound or playhead. New recordings store timed pointer coordinates; older videos still play when their timelines cannot accurately replay a pointer. The overlay hides during Takeover because user pointer movements were not recorded. New recordings request HEVC/MP4 when macOS advertises it and use H.264/MP4 when HEVC is unavailable. The recording result reports the selected codec. Hardware encoder use and same-quality size or CPU improvements have not been verified for ScreenCaptureKit. Sound still joins through passthrough export, and the pointer stays outside the encoded video.
- `request_control` lets an agent ask for its display back while you are operating it. You get a notification and a card under the menu bar icon with its reason, and answer Let It Continue, which hands the display back, or Keep Control, which tells the agent you kept it. Nothing else ends your Takeover: an unanswered request stays open, and the agent can withdraw it. When the agent already has control, the call returns at once.
- Agent Screen now updates itself. It checks for a new version once a day, downloads it in the background and installs it once no Agent Display is open, so an update never ends an agent's work. The menu bar icon's menu has **Check for Updates…**, and **Restart to Update…** once an update is waiting; with Agent Displays open, it asks before the restart ends them. This version is the last to install by hand.
- Drags in web pages work in Chromium and Electron apps an agent starts with `launch_app`: splitters, sliders, sortable lists and HTML5 drag and drop. Before, every move reached the page with no button held, so the page took the drag for hover. `launch_app` now starts these apps itself with a private DevTools pipe that only Agent Screen holds. No port opens. A drag goes through the pipe inside the app, so your mouse button and pointer stay yours. For a browser, the agent starts a new instance on a throwaway profile. A drag in a web page of an app without the pipe, such as Safari or an app you opened, now fails with a message that suggests `launch_app` or `request_help`. Before, it seemed to succeed and did nothing.

### Fixes

- The Apple Account sign-in alert ("Your Apple Account is being used to sign in to a new device", with Don't Allow and Allow) and its verification code window now move to your main display when macOS opens them on an Agent Display. Before, they stayed on the agent's display, where you didn't see them and an agent could answer them.
- Collect build information for a bug with the MCP tool `get_diagnostics` in the failing session, or `AgentScreen diagnostics --json` for the CLI and responding app. Reports use compiled package versions and source revisions, distinguish stale or unknown builds, and leave the app stopped if it is not running. The bug report form and reporting guide explain older-build fallbacks and what to attach.
- The Help Card and a Window Request's card end a long reason after two lines with "…". Before, the rest of the text ran on in the second line past the card's edge and was cut mid-letter. The Viewer is at least 640 pt wide, so its header's buttons fit for a tall, narrow display. A 640×1600 display made a 365 pt Viewer that pushed Give, Take Back and the close and collapse buttons past its edge.
- Agent Screen retries an AeroSpace claim-file write after it fails, even when the next request repeats the same claim. It keeps the intended displays and windows separate from the last published file, so a failed display registration does not prevent later window claims.
- The display log in `~/Library/Logs/Agent Screen/displays.log` records when the app starts and quits, and a `released … quit` line for each display still connected at quit. Before, most displays left with the process and the log never said so, so a slow or frozen Mac couldn't be matched to those display changes.
- When you bring up an app whose windows are all on Agent Displays, from the Dock or a launcher, Peek drops down from the menu bar icon and shows where they are: that display's tile glows orange with the app's windows outlined. Click the tile to open it in the Viewer, or Take Back to bring the windows to your screen. Peek goes after 5 seconds unless your pointer is on it. Clicking the app's Dock icon does this too, also when the app is already the front app. Before, the app seemed to open with no window. It shows at most once a minute for an app, and not when an app the agent started brings itself forward.
- Pressing a menu item of an Electron app with `act_on_element` now comes back with a note. Electron tells the app that the press was the item's keyboard shortcut, and some apps ignore shortcuts while a text field has focus. The note, the tool's description and the agent instructions all say to click outside the field first. Agent Screen can't make the press look like a click: macOS runs an accessibility press with no current event.
- An Agent Display keeps the size it was made with. When macOS switches it to another mode by itself, as it did under heavy load from 1600×1000 to 800×600, Agent Screen switches it back as soon as macOS reports the change, and notes it in the display log (`~/Library/Logs/Agent Screen/displays.log`).
- `launch_app` with arguments or an environment takes the instance it started. Every checkout of an Electron project runs the same Electron.app, and a copy another tool started from a shell during the launch could be taken for it: that copy's windows went to the agent's display, and the agent's own window was lost. Agent Screen now picks the new process launchd started with the arguments it asked for.
- `launch_app` with arguments or an environment, on an app that allows only one instance and already runs, answers with the running instance's window on your display and says the app was already running. It used to wait about 10 seconds and answer that the app was still starting, or fail with "did not start". When the running instance has no window on the display, the error says the app is already running.
- When you open an app from Spotlight, Raycast or Alfred while you work in a Viewer, its window now leaves your screen within about 70 ms. Before, it showed there for 150 to 430 ms, and AeroSpace re-tiled your windows around it meanwhile. Agent Screen now checks for the new window every frame instead of every 150 ms, and moves it before it asks AeroSpace anything.
- macOS closes an app's open menu, such as a web page's select, at your next click or key anywhere, on your own screen too. An agent that opened one on its display and then clicked or typed to choose an item hit the page under the closed menu instead, or changed the field without seeing it. Now that click or key fails, says the menu closed, and nothing is sent.
- Clicking the menu bar icon after hovering now pins Peek instead of closing it. A later click closes the pin. Hover opening uses a 300 ms dwell, and an unpinned Peek uses a 500 ms grace period after the pointer leaves both the icon and Peek. A left-button press keeps its original intent while hover timers run, so its release cannot turn a close into a reopen.
- `place_window` answers `placed` only once the window has stayed on the display for half a second after its last move. When the app keeps moving it back to the user's screen, the call fails and says so. A window of the agent's that leaves the display later, as a UTM VM window did, is listed by `list_windows` with `strays: true` and `place_window` places it again. Before, `place_window` could answer `placed` for a window that was already on its way back, and then refused it, or asked the user for it as if it were theirs.
- Clicks to remote panels drawn by an app's background service now use the target window's current frame when macOS omits it from a targeted window lookup. Before, the event could carry global coordinates in place of window-local coordinates. The fallback checks both the process and window id; it does not use the visible host's frame.
- A new window that an app the agent started opens by itself, long after the agent's last action, goes to the agent's display when none of the app's other windows is on your screen. Before, it opened on your screen until the agent called `place_window`. UTM did this on every guest reboot, opening a new VM window each time.
- The Agent Pointer in the Viewer and Peek uses a new original cubic arrow with a rounded cap, shoulder and heel. Uniform light and dark outlines keep the theme accent visible on different backgrounds. Existing movement and click feedback stay shared, and the image boundary clips the pointer and ripple without moving the hotspot. The Mac's system cursor is unchanged.
- An agent's screenshot no longer shows your menu bar's status items, such as the clock, battery and CPU, right after an app on its display quits or a window there changes. macOS moves the same status item windows from your screen onto the Agent Display at those moments, and Agent Screen now checks where they are at each capture.
- An app on an Agent Display that brings itself to the front, as Electron apps do when they open a window, no longer keeps your keyboard. Your app is back in front about 10 ms later. Before, the agent's app stayed in front for 2 to 4 seconds. A click in the Dock or a launcher that opens the app still brings it forward.
- An explicit `place_window` frame now stays below the reserved menu strip, so an agent can move or shrink a zoomed window whose toolbar became unreachable. The result reports the actual frame and explains when the constraint shrinks a dimension. For a window already on the display, placement without frame arguments keeps its frame. Shared-browser key refusals now describe foreground/focused-window evidence instead of claiming the user is active. Browser drag guidance explains that a fresh profile has separate sign-ins and cannot add a pipe to an existing window.
- Agent Screen no longer quits when you click a field in the Viewer and paste into it during a Takeover. If the Viewer gets redrawn while it is still handling your click or key, it now finishes handling the input first and then applies the new layout.
- `computer type` checks the field after typing. A page that drops keys arriving faster than its script handles them, as an address autocomplete did, used to lose characters while the call reported success. Now, when the focused field's text lacks some of the typed characters, typing stops, and the call fails with how far it got and what the field holds. Typing into a busy page waits until the page shows the text.
- Viewer clicks can be traced with `AGENTSCREEN_VIEWER_CLICK_DIAGNOSTICS=1` at startup. The opt-in stderr records link a press and release to their coordinate mapping, window target, focus handshake and event stamp. They contain no text, window titles, keys or screenshots. Diagnostics are off by default and do not confirm that the target app executed an action.

## 0.1.17 (2026-10-25)

### Fixes

- Agents ask you to confirm a captcha immediately before they solve it, then fill it when they can. They still open a Help Request if you prefer to do it or they cannot. Confirming the challenge does not approve a new account.
- create_display and list_windows now return scale, screenshot pixels per display point, so an agent can tell why a window's size in the tools is smaller than the app reports on a large display.
- The `key` action types `]` and `[` on Macs whose keyboard is JIS. It used to send `[` and `@`, so `cmd+]` went Back instead of Forward.

## 0.1.16 (2026-10-25)

### Features

- The menu bar icon's right-click menu is shorter: New Display, Settings… (⌘,) and Quit, plus whatever needs fixing, such as unfinished setup or an AeroSpace workspace on an agent's display. Settings groups the permissions, connecting Claude Code and Codex, Smooth Display Changes, the Agent Display wallpaper and AeroSpace. The wallpaper row shows the picture you chose.

### Fixes

- Agent Screen has a new graphite app icon. On macOS 26 it follows the system's Dark, Tinted and Clear icon styles.
- A click on the menu bar icon closes Peek when hover opened it. Before, the first click kept it up and only the second closed it.

## 0.1.15 (2026-10-22)

### Features

#### Sidescreen is now Agent Screen

The app has a new name and a website, [agentscreen.app](https://agentscreen.app). It installs as Agent Screen.app from the tap `fanzzzd/agent-screen`: `brew tap fanzzzd/agent-screen && brew trust fanzzzd/agent-screen && brew install --cask agent-screen`. Agent Displays are named "Agent Screen 1", "Agent Screen 2" and so on, and the agents' MCP server is `agent-screen`.

### Fixes

- With the AeroSpace build from Fanzzzd/AeroSpace, Agent Screen tells AeroSpace which displays and windows are the agents'. AeroSpace no longer moves an agent's window into your workspace when the window's app comes to the front by itself, as a VPN app does to show its login window. It also leaves alone the windows macOS puts back on a display after Agent Screen restarts.
- If Agent Screen quits while an agent works, the agent's next call says the app quit instead of "does not exist". After create_display, the windows of apps it launched on the old display are listed as strays, and place_window brings them back. A crash leaves its message and backtrace in displays.log.
- Launching an app no longer stalls the menu bar icon, Peek and the Viewer for a quarter second or more: Agent Screen watches for the app's new windows on a thread of its own, since registering that watch waits on the app.
- Adding or removing a display stops every window on the Mac from drawing for a moment, so Agent Screen now does it while you are away. Displays you end are released once you have been idle for a minute, and while you use Agent Screen a spare display waits ready, made while you are idle, so the next + shows a display without that stop.
- The setup window opens centered on the screen, after it has grown to fit its content. While it is open, Agent Screen shows in the Dock and the app switcher, so you can find the window behind others, and its menu has Set Up, Hide and Quit. Once it closes, Agent Screen is a menu bar app again: a regular app also takes part in each display's menu bar, which keeps it busier on every display change when many displays are open.
- An agent's click answers in about 75 ms instead of about 450 ms. Agent Screen read the full window list twice per click, about 1,900 windows each time; it now reads it once, with CoreFoundation directly, and skips windows that can't be the target.
- launch_app answers about 0.8 s sooner, 1.3 to 1.4 s instead of about 2.2 s for Calculator started cold. The click that makes a new window key goes ahead of the agent's next input instead of holding up the answer, and a placed window is checked once before the answer, with the watch that follows for 3 s catching a later move.
- A new display is ready about a second sooner. Agent Screen parks it right after macOS makes it, without waiting for the app's main thread, which every new display stalls for a while, and parks it for the session only: made permanent, macOS took 2.3 s instead of 1.3 s and still showed the next display at its default spot first.
- Screenshots answer in about half the time, 26 ms instead of 50 ms in the median. Agent Screen asked ScreenCaptureKit to list every window before each one, about 20 ms. It now asks only when a window has come or gone since, which the window server tells in under a millisecond, and reads where windows are now from the window server.
- Agent Screen's windows keep responding while a display is added or removed. Each window now draws into a texture of its own, and a separate thread hands finished frames to macOS. Before, waiting on macOS for a frame could freeze the Viewer and Peek for up to a second.
- The menu bar icon is a little heavier and sits in the middle of its space, and it stays where you put it in the menu bar after an update instead of being pushed out of sight.
- An app you open with Spotlight, Raycast or Alfred while you work in a Viewer opens its window on that Viewer's display, as a window you handed over. After a click on your own screen, it opens there as before.
- The menu bar icon is new: two screens and a pointer, as the app icon, so it no longer looks like macOS's own screen icons. Its front screen fills while a display is in use, a raised hand takes the pointer's place while an agent asks for help, and a slash crosses it while a permission is missing.
- Your monitors stay where you arranged them when Agent Screen adds a display. macOS adds a display beside the main one and moves a monitor already there out of its way, then remembers that arrangement. Agent Screen now puts such a monitor back in the same change that parks the new display, for displays you add from the menu bar too.
- Peek, the Viewer and the Help Card no longer show an empty, see-through strip when they resize while a display is added or removed. They now draw at their new size in the same step that resizes them.
- Peek no longer shows an older picture of itself over the current one after several displays come in a row.
- One click in the Viewer on a text field of an app that brought itself to the front before, such as aTrust's login window, puts the caret in the field. It used to take two clicks, or the clicks were dropped.
- In Peek, + shows a tile for the new display at once and grows it in, and a closed display's tile shrinks out, while the card follows smoothly at the screen's refresh rate. Peek, the Viewer and the Help Card animate at the screen's full rate instead of 30 fps.
- A display you make with + gets the Agent Display wallpaper, as one an agent makes does. A window that resizes while displays change shows its new frame at once, without the UI waiting for macOS.
- Closing an Agent Display whose app asks whether to save no longer drops that question on your screen. The display stays and the Viewer opens on it, so you answer there; the display goes once the window has closed. After Cancel, the window and the display stay for you to review.
- The screenshot after an action no longer shows the display too early when the agent works quickly. Agent Screen now counts the display's changes from the action on, and waits half a second from the action, then until the display has been still for 120 ms. Before, an app that drew its result a moment after a first quick change, such as a page that updates a counter at once and redraws 400 ms later, could be caught before the redraw.
- A kept spare display now takes any size an agent asks for, with one mode change, instead of Agent Screen adding another display. Fewer displays stay online, so each later display change stalls apps for less time. In a three-round test with a new size each round, display changes went from 9 to 4.
- The displays log names where each main-thread stall of 150 ms or more went: while the main thread is late, Agent Screen reads its stack every 10 ms, and the full counts go to a `hang` file beside the log.
- Two spare displays wait ready instead of one, so two + in a row show displays without the Mac stopping to draw, and up to three ended displays stay as spares.
- Agent Screen's menu bar icon, Peek and Viewer no longer freeze for up to a second and a half while the setup window is open. Checking permissions, following System Settings, counting windows, guarding the cursor and the window lookups behind agents' requests now wait on WindowServer off the UI thread.
- Clicking the Viewer while another window had the keyboard could quit Agent Screen. It doesn't anymore.
- An agent can ask for one of your windows, such as one of an app it opened with a script instead of launch_app. A card drops from the menu bar icon and a notification names the window: Hand Over gives it to the agent as a Handover, and Keep leaves it with you. Before, the agent could only ask you in words to drag the window over, and some agents quit the app to start it again.

#### Browsers an agent starts no longer flash on your screen

Agent Screen starts an app hidden so its first window opens out of sight, but Chrome, Firefox and Brave show themselves as they start, so their first window appeared on your screen for up to half a second. Agent Screen now hides such an app again until its window sits on the agent's display.

#### Agent Screen asks AeroSpace far less often

Every command makes AeroSpace refresh all of your windows first, which takes up to two seconds on a busy Mac and stalls AeroSpace meanwhile. Agent Screen asked it on every display change, up to 25 times a minute while agents worked. It now asks once, when the first agent display appears, and not at all when no agent display is online.

#### A new display no longer makes every other display move

When a monitor you unplugged left a gap in macOS's display numbers, every new agent display came out with a number another display had, so Agent Screen made it twice and removed the first. Each of those changes moved all the other displays and could drop their windows on your screen. Agent Screen now keeps that first display, out of the way, until its last display goes, so each new display is one change.

#### launch_app follows an app to its document window

Pages, given a text file, closes the window it opened first and shows the document in another. launch_app kept trying to place the closed one and failed. It now places the app's new window instead.

#### Agent Screen logs when it stops responding

When Agent Screen's main thread, which draws the menu bar icon, Peek and the Viewer, doesn't answer for 150 ms or more, `~/Library/Logs/Agent Screen/displays.log` says so beside the display changes. A stall still going at 300 ms also saves a one-second sample of Agent Screen to that folder, at most once every ten minutes, keeping the last five.

#### A new agent display is one display change instead of two

Agent Screen moved every new display out of the way after macOS added it, and each move is another change every app on the Mac handles. macOS now remembers where each display goes, so the next display with the same slot appears there at once.

#### Peek and the Viewer keep responding while agents make displays and start apps

Parking a new display waited on macOS for 100 ms or more on Agent Screen's main thread, and finding a starting app asked macOS about every running app 50 times a second. Both stalled the menu bar icon, Peek and the Viewer. Display changes now run on a thread of their own, one at a time, and Agent Screen finds a starting app in the process table.

#### Agents' windows stay on their displays while other agents add or end displays

Each display that comes or goes makes macOS move the others, and it could drop their windows on your screen, where AeroSpace tiled them among yours. Agent Screen puts such a window back as soon as the displays settle, and no longer mistakes a display that is moving for its window leaving.

## 0.1.14 (2026-10-16)

### Features

#### Smooth Display Changes: a helper keeps macOS's display records short

The setup window has a new optional step, Smooth Display Changes. It asks for your administrator password once and installs a small tool that Sidescreen runs as root through `sudo`. It runs after a display is created or ended, and every 30 minutes. It removes macOS's color records of displays that aren't connected, and keeps display names in English and your languages. macOS reads every record, once per display online, on each display change, so with many records the whole Mac stuttered. Profiles you chose stay. `Sidescreen colorsync remove` takes the tool away. `Sidescreen colorsync reclaim` runs it at once.

When the reads would take longer than macOS waits for them, `create_display` now says so and asks the agent to use or end a display it has, instead of slowing the Mac down.

#### Sidescreen changes the Mac's displays far less often

Every display Sidescreen added or removed made each app on the Mac reconfigure its screens, and with a virtual display connected each change left macOS doing more color work for minutes. After many agent displays in a short while, the whole Mac could slow down or freeze. Sidescreen now keeps an emptied display for a few minutes and gives it to the next agent that needs one of the same size, adds each new display with one change, and lets agents make at most ten new displays in ten minutes. `~/Library/Logs/Sidescreen/displays.log` records every display it adds, keeps, reuses and removes.

#### A Help Request can list steps

`request_help` takes up to five `steps` beside its one-line reason. While you are in control, the Viewer lists them under its header, so you can follow them as you work on the display.

#### Agents can type through your input method

`computer` `type` and `key` take `via_input_method`, so an agent can type pinyin or another input method's keys and see the composition, as when testing an input-method bug. For the call, the agent's app gets keyboard focus and the agent uses your keyboard; the Viewer and Peek say so. Sidescreen waits until you've left the keyboard and pointer alone for 2 seconds, stops when you touch either, and sends nothing while a password field or a system prompt has the keyboard. See ADR 0008.

#### launch_app starts development builds

`launch_app` takes the path of an `.app` bundle, and `arguments` and `environment` for a new instance of the app, so an agent can start a development build without a wrapper bundle. An app that makes itself an accessory app after it starts, as Electron builds that open windows in the background do, now shows its windows on the display, and `list_windows` lists them. An app that takes more than a few seconds to open its first window now gets that window on the display too.

#### Agents can record their display

`record_display` records an Agent Display to an MP4 in ~/Movies/Sidescreen, at the display's full size, with a timeline file beside it: one line per agent action and Takeover, each with its seconds into the video. A recording stops when the agent stops it, when the display ends, or after 30 minutes. The Viewer header and Peek show a red Recording mark while it runs.

#### Recordings have sound, and agent displays can wear your wallpaper

A recording made with `record_display` now has the sound of the apps on the display. Only apps whose every window is on that display are heard: macOS separates sound by app, not by window, so an app you also use elsewhere, such as your browser, stays silent, and `record_display` stop lists which apps were heard and which were left out. In a test, a tone from an app on the display came through at -7.5 dB, and one from a process elsewhere at -100 dB.

Agent Display Wallpaper… in the menu sets the picture agent displays show in the Viewer and in recordings; Use Sidescreen's Wallpaper puts the default back. Agents' screenshots leave the wallpaper out either way.

### Fixes

#### A new window stays on its agent display under AeroSpace

AeroSpace sometimes moved a window back into your workspace just after Sidescreen placed it on an agent display, so a browser an agent opened could end up tiled on your screen. For 3 s after placing a window, Sidescreen puts it back on the display if it leaves.

#### The Agent Pointer is a rounded arrow that arcs to each point

The Agent Pointer in the Viewer and Peek is now a drawn arrow in your accent color, with a soft shadow and a glow, in the style of Codex's computer-use cursor. It travels to each point on a curve in 0.09 to 0.22 s, fast off the mark and soft on landing, and catches up when the agent clicks again before it lands, so it no longer trails the clicks. It turns a little with its speed and direction, as if its tail trailed behind, and settles with a small wobble. On a click it presses in and sends out a ripple. For a few seconds after each action it sways slightly while the agent works out its next step.

#### Agents' clicks land when several apps run at once

When another app came to the front, even for a moment as when a second agent started an app, Chrome on an agent display ignored every click in its page, and an app such as Numbers dropped the first click on a window it had just swapped in. A window of an app in the background takes clicks only after one click makes it key. Sidescreen now spends that click itself, on an empty spot of the window's title bar, whenever a window hasn't had one since the front app last changed. It never does this in your front app.

The same goes for an app you and an agent both use: after you open a new TextEdit document, the agent's typing goes to its own window again instead of yours.

#### Close Display is its own button in the Viewer

The Viewer's ⋯ button held only Close Display…, so it is now an × button beside Collapse. Give and Take Back highlight in the capsule's shape on hover.

#### Clicks no longer crash Electron and Chrome pages, and drags start on the first move

Sidescreen posted input without a time. A click that changed a page's URL, as in most single-page apps, made Chromium kill the page. Every event now carries the time it is sent. A press just outside a resizable window's edge now resizes the window, and the first `mouse_move` after `left_mouse_down` now moves the drag. A screenshot an action returns now waits for what the app draws a moment after the action, also when the display was idle before.

#### Typing through the input method works call after call

Several problems with `type` and `key` with `via_input_method` are fixed:

- After a call, an app that ignores the Accessibility request to come to the front, such as an Electron app, stayed behind the agent's app. Switching your input source back then committed the agent's composition as plain letters. Sidescreen now waits until your app is in front, activates it another way when it doesn't come, and only then switches your input source back.
- A second call sent its keys nowhere: the agent's window had lost key status while your app was in front. Each call now makes the window key with a click on its title bar first.
- A call right after another was refused as if you were typing, because the keys Sidescreen had just posted reset the idle timer. Sidescreen now tells its own events apart from yours.
- The agent's input source takes over before the first key, so the first letter is composed too.
- Sidescreen could crash when an input source changed during a call. It now makes input source calls on the main thread.

The tool description now says to compose and commit in one call, such as "nihao " for 你好: what the input method holds is dropped when your app comes back to the front.

#### Releases are notarized by Apple

The downloaded app opens like any other: no more Open Anyway in System Settings or `xattr` to run first.

#### Peek closes once the pointer leaves it

Peek opened by hovering the menu bar icon used to stay up after it had once been closed with Escape while the pointer was on it.

#### Many agent displays no longer leave macOS re-reading color profiles

Every display change makes macOS read its color records of all displays ever connected, once per display online, and retry every 5 seconds until a read finishes within 50 ms. Sidescreen used to leave a new record for each display it made, so after many displays the reads stopped finishing in time, the retries piled up, and apps that ask about displays stuttered. New displays now reuse the numbers of displays that are gone. Smooth Display Changes, in the setup window, removes the records earlier versions left and keeps each record's names in English and your languages, after which 13 displays online read in 19 ms. A new agent display also gets its own color profile right away, where it used to keep sRGB.

#### System prompts stay on your screen

When macOS puts one of its own prompts on an Agent Display, such as a keychain password request or an Apple Account alert, Sidescreen moves it to the middle of your main display within a second. The agent can't see or answer it there.

#### Dragging a window in the Viewer keeps it on the agent's display

Dragging a window by its title bar in the Viewer moved it to your own screen, where your window manager could tile it. The window now moves on the agent's display, as far as you drag, and stays inside it. This also works for title bars drawn by SwiftUI, such as Calculator's. When an app draws its own title bar, as Electron apps do, a window that a drag carries off the display goes back onto it when you let go.

#### The Viewer, Peek and agent screenshots never show another display

macOS sometimes gives a new virtual display the same internal number as another display, such as the one AeroSpace keeps hidden windows on. Every picture of the new display then showed the other one. Sidescreen now makes the display again until its number is free. If two displays share a number later, Sidescreen shows no picture of them and says why.

#### Screenshots of large displays show the whole display

A `computer` screenshot of a display wider than the image limit used to show only its top-left part, while clicks and `list_windows` used the scaled-down whole. It now shows the whole display scaled down. A zoom over the full screenshot works at the size the screenshot reports, and a zoom whose capture fails for a moment, as after a window was resized, tries again and then cuts the region from a whole capture.

## 0.1.13 (2026-10-13)

### Features

#### A Help Card, more notifications, and Give | Take Back in the Viewer

- An agent asking for help now drops a card from the menu bar icon: the display's picture, the agent's reason, Take Over and Later. Later puts it away until the agent asks again; the icon stays orange.
- The help notification has a Take Over button. Clicking the notification itself only opens the display; your first input there takes over.
- Sidescreen also notifies you when an agent finishes or disconnects and leaves windows on its display.
- The setup window asks for notifications. If you set up before, Sidescreen asks once at its next launch.
- The Viewer's Windows button is now Give | Take Back, each opening its list of windows directly, with Close Display… under ⋯.

### Fixes

#### Sidescreen ignores AeroSpace's closet display

The AeroSpace build for Sidescreen keeps hidden windows on a virtual display of its own, the closet. Sidescreen now leaves that display out: its panels and the Viewer never go there, a window handed back never lands there, and agent displays park as if it weren't there.

#### Agent Displays are labelled in System Settings

Each Agent Display gets a desktop picture that says "Sidescreen", and System Settings > Displays shows each display with a thumbnail of its desktop, so agents' displays are told apart from your monitors there. Agents don't see it: their screenshots show windows on a plain backdrop.

#### Browsers take the first click, open URLs in the new window, and choose select items

- `launch_app` with a URL now returns once the page has loaded, so a click right after it reaches a page whose scripts have run. An app started by `launch_app` gets a click on its top edge first, because its first click only makes its window key; the agent's first click now lands.
- A click on an item of a web page's select menu chooses it. The menu follows the real pointer, so the click now presses the menu item through Accessibility.
- `launch_app` starts Safari. It looked for Safari at its symlinked path and reported that it did not start.
- A URL opened in a running Safari goes to the new window on the display, through its address field. Before, Safari opened it in the window it had last made active.
- `get_window_state` reads web pages in Chrome. Chrome ignores the switch Dia and Electron apps answer, and builds its page tree only for the one VoiceOver uses; Sidescreen sets that one, and turns it off while it moves a Chrome window, which it slows.

#### A development build no longer interferes with the installed app

A debug build of Sidescreen is now its own app, "Sidescreen Dev", with its own bundle id, privacy grants, control socket and agent registration (`sidescreen-dev`), and a purple menu bar icon. Before, it shared the installed app's bundle id, which could cost the installed app its Screen Recording and Accessibility grants, and Connect in a dev build replaced the installed app's registration with Claude Code and Codex.

#### New Display is made off the main thread

Displays you make with **New Display** are made off the main thread too. If an agent's session ends, or a parallel call of the same session gets a display, while macOS is still making one, that one is dropped instead of left running.

#### Agents can use file Open and Save panels

An app's Open or Save panel is drawn by a separate macOS process, behind an empty window of the app's, so an agent's clicks and keys never reached it and the panel looked frozen. Clicks and keys now go to the process that draws the panel, and the first keys wake it the way a click would, so an agent can pick a file with Go to Folder (cmd+shift+g) and a path. `get_window_state` also reads a panel that a browser such as Dia or Chrome shows as a sheet.

#### Firefox's file panel, fresher screenshots, web pages in window state

- Firefox shows its file panel at the modal panel level; clicks and keys now reach it too.
- After an action, the screenshot waits up to 500 ms for a first change, so it shows a panel or sheet the action opened instead of the moment before.
- The first `get_window_state` of a Chromium or Electron window waits for the page's accessibility tree, instead of listing only the browser's toolbar.

#### Agent Displays go back out of the way when moved

An Agent Display dragged in System Settings > Displays, or pushed aside by macOS, goes back to its place off the top-right corner of your screens after the change, where the pointer doesn't wander onto it. Your own displays aren't moved. A display macOS keeps putting elsewhere gets three tries, so Sidescreen doesn't fight it.

#### Keys stay on the agent's display

When the window an agent was typing into leaves its display, as when you take it back, the agent's next keys go nowhere and it's told so; they used to reach that app's window on your screen. Resizing a window from its left or top edge over the Viewer no longer hands it over. A Help Request banner that arrives after the request was withdrawn only opens the display. A window returns to the main display when the monitor it came from is gone. `place_window` can be retried after a failed move, and a busy app no longer reads as a closed window.

#### The setup window shows all of itself

After you clicked Turn On, the setup window added a line explaining what to do in System Settings and cut off its last row. The window now grows to fit what it shows, and is a little wider, so "Screen & System Audio Recording" fits on one line.

#### Agent keys never reach the app you're using

When the agent's window belongs to the app you're working in and isn't that app's focused window, typing, key presses and held keys stop with a message telling the agent to set text with `act_on_element` instead: macOS would send those keys to your window. Long typing checks again every 20 characters, and Sidescreen re-focuses the agent's window when the app has moved its keys to another of its windows, then hands focus back to your window when the agent's keys are done, so your typing in that app still goes to your window. Select All only selects in the agent's window. On displays larger than 1280×800, window bounds and element positions now come in screenshot pixels, so the agent clicks where it means to. Dragging a tiled window onto the Viewer hands it over again. A takeover lets go of a button the agent held where its drag was, not where you clicked, and a held key is released in the window it was pressed in. Keys typed in the Viewer no longer follow a window you took back.

#### The Viewer is sharp again

Agent displays could come up at 1x and look blurry in the Viewer: macOS remembers the resolution last used for a display's serial number, and Sidescreen's serials repeat across launches, so a display could inherit another size from an earlier one. Sidescreen now sets each display to its size at 2x as it makes it. The Viewer also no longer keeps showing a small preview frame, scaled up, when the display it opens on is still.

#### Your app's new windows open on your screen

After you take back a window, the app is yours. Some apps, TextEdit among them, open a new document next to their main window, which could still be on the agent's display, out of your sight. Sidescreen now moves such a window back to the screen the window you took came from. It stays only if the agent was acting there at that moment and you weren't using the app. Handing the app over again ends this.

## 0.1.12 (2026-10-12)

### Fixes

#### Peek and the Viewer keep drawing while a display is made

macOS takes about half a second to make a virtual display. Sidescreen now does that off its main thread, so Peek and the Viewer keep drawing, and parks the display right after. `create_display` measured 771 ms median at load 27, down from 884 to 913 ms. `launch_app` notices a running app's new window up to 25 ms sooner. When another agent or you started an app moments ago, `launch_app` waits up to 3 seconds for its menus and then says it just started, instead of telling the agent to ask you to quit it.

#### The right place to hand over a window

Agents now tell you to hand a window over from **Windows** in the Viewer's header, where the command is; they used to point at the menu bar icon's menu, which has no Windows item. Chinese copy is more consistent: 查看窗口…, 放回原位置, 需要你帮助, and the AeroSpace hint names Agent displays. A slow or busy app no longer stalls Sidescreen while a launch checks which file its window shows.

#### Taking over and asking for help

While you answer a help request in the Viewer, its reason stays in the header. When you take over, the agent's typing stops at the next character and its drag lets go where the pointer is, short of the drop; the agent is told how far it got. A finger resting on the trackpad over the Viewer no longer takes the display over; a scroll that moves does. An agent whose help request goes unanswered hears that the request is still open, and can take it back with `withdraw: true`. If you close the display while the agent waits, it is told you closed it. A new window of an app that another agent is also using on its own display, opened while both were acting, stays where it opened. Closing a display now also closes or returns windows the agent opened while you were deciding.

`hold_key` lets go as soon as you take over, so your typing doesn't come out with the agent's Shift held. A drag stopped right after it starts lets go a step away from what it grabbed, which usually keeps it from acting as a click. Text with Windows line endings types one Return per line.

A key sequence such as Down × 40 also stops when you take over, and the agent hears how many keys went in. `launch_app` on an app that has just started and has no window yet says it is still starting, not that it has no New Window command.

## 0.1.11 (2026-10-12)

### Fixes

#### The menu names Claude Code and Codex by name

The menu bar line says "Claude Code loaded Sidescreen's tools" instead of the raw client id. When Sidescreen starts after the agent, or restarts after an update, the line comes back within 2 seconds.

#### Connect your agent from the setup window

The setup window has a row for Claude Code and Codex with a **Connect…** button, and shows which agent loaded the tools. Connect now finds a `claude` installed with npm, nvm, volta or fnm, because it uses the PATH your terminal has; if it still fails, the alert gives the command to run in Terminal. Peek with no displays says agents create their own, and that the menu opens on right-click. "Waiting for picture…" is easier to read in light mode. The Chinese name of the Screen Recording permission matches System Settings: 录屏与系统录音.

#### Setup picks up where it left off

After you press **Reopen Sidescreen**, the setup window opens again at the Connect step. The Connect row says "Connecting…" while it works, ignores a second press, and once Claude Code or Codex has Sidescreen it says so and offers **Connect Again…**. If neither client is installed, Connect gives the command and argument for any other MCP client. Connect's results are in your language. If the Screen Recording grant starts working without a reopen, agents stop being told to ask for one. Closing the setup window is no longer undone by the agent's next call.

"Added to" now counts only an entry that runs this copy of Sidescreen, so a registration left by a moved or older copy shows **Connect…** again. While the setup window asks you to reopen, it checks every 2 seconds whether the grant took effect anyway. The Chinese setup window calls displays 显示器, like the rest of the app.

#### Closing a display stops the agent

When you close a display the agent is using, the agent is told you closed it and to ask before making another, instead of being told to create a new one. When Screen Recording needs Sidescreen to reopen, the menu offers **Finish Setup: Reopen Sidescreen…**, and agents are told to ask you to reopen it. `wait` reports the time it waited, at most 30 seconds.

#### Your clicks and keys keep your windows yours

A new window of an app the agent started now goes to the agent's display only if the agent acted there in the last 3 seconds and you didn't click or type meanwhile in that app, Finder, the Dock or a launcher such as Spotlight. A window you open yourself stays on your screen. A window that opens while you both act, or with nobody acting, stays where it opened; the agent's next screenshot or window state tells it, and it can place the window with `place_window`. For an app the agent cold-starts, this holds for 30 seconds from the launch. Raycast and Alfred count like Spotlight. Clicks and keys you send through a display's viewer count as driving that display. When a session disconnects, its display stops taking new windows.

## 0.1.10 (2026-10-12)

### Features

#### See when an agent has loaded Sidescreen

The menu bar menu and the setup window name the agent once its session has loaded Sidescreen's tools, so you can tell setup worked before asking the agent for anything. Until one has, it says to start a new session after connecting.

### Fixes

#### Which windows of an agent's app are the agent's

A new window of an app the agent started goes to the agent's display only when it appears within 3 seconds of the agent acting on that display. Bringing the app to the front no longer decides it, so the agent's own late window can't get stuck on your screen. After you take back a window of the app, `place_window` says the app is yours now. A `file://` link with `#` or `?` opens its file in apps other than browsers, and a missing file is reported before anything opens.

#### A late file window is caught as it names its document

When an app you run opens a file after Sidescreen's 4-second turn, Sidescreen watches the new window until it shows the file and then moves it to the agent's display.

## 0.1.9 (2026-10-12)

### Fixes

#### Windows you make in an agent's app stay yours

A window you open in an app the agent started, while that app is in front or after you took one of its windows back, is never listed by `list_windows` with `strays: true` and never moved onto the agent's display later. A `file://` link opened in a browser gets a window of its own on the agent's display again, and `file://` links with `#` or `?` work.

## 0.1.8 (2026-10-12)

### Fixes

#### A slow file window moves as it opens

When an app you are running takes a while to open a file, Sidescreen now moves the file's window onto the agent's display the moment it appears, instead of after it showed on your screen. `launch_app` says `existing_window` only when a window the app already had shows the file; otherwise `still_opening`. `file://` URLs open like their paths.

#### An agent's app stops taking your windows when you use it

A window you open in an app the agent started stays on your screen while that app is in front, and after you take back one of its windows. `place_window` on a window you took back says so. `list_windows` marks further windows of the agent's apps as `launched`.

## 0.1.7 (2026-10-12)

### Fixes

#### create_display asks AeroSpace less

Once AeroSpace has left an Agent Display alone, Sidescreen trusts that until AeroSpace restarts or its config file changes, instead of asking AeroSpace again on each new display.

#### A file opened in a running app finds its way to the agent's display

When an agent opens a file in an app you are running, Sidescreen recognizes the file's window by the document it shows. If the app takes longer than 4 seconds, the window still moves to the agent's display when it opens, for up to 30 seconds, and `still_opening` says so. Your other windows in that app stay where they are.

#### New Window in other languages

`launch_app` finds New Window and New in German, French, Spanish, Italian, Portuguese, Dutch, Swedish, Russian, Japanese, Korean and Chinese menus. When an app's menus can't be read, it answers `menus_unreadable` instead of `no_new_window`.

#### A window you take back stays yours

A window you take back from an agent is never listed by `list_windows` with `strays: true` again, and `place_window` refuses it, even in an app the agent started. Once an agent ends its display, Sidescreen stops moving that app's new windows onto it.

## 0.1.6 (2026-10-12)

### Fixes

#### A running app gets asked for a window, not sent Command-N

For an app you are running, `launch_app` now looks in its menus for New Window, or a document app's New, and uses that item. In Notes, Music or Calendar, where Command-N makes a note, playlist or event, it creates nothing and answers `no_new_window`. A greyed-out item answers `app_busy`. A URL that can't get its own window fails instead of opening in your window.

#### Windows of an app the agent started stay on its display

A later window of an app `launch_app` started, such as the extra window TextEdit opens when two sessions start it at once, now goes to the agent's display instead of your screen. `list_windows` with `strays: true` lists such windows that still landed elsewhere, and `place_window` takes only those.

## 0.1.5 (2026-10-11)

### Fixes

#### launch_app answers at once for a single-window app

For a running app whose menus have no New Window command, such as Calculator, `launch_app` answers `no_new_window` right away instead of after 3 seconds. Its answers now include `wasRunning`.

#### place_window keeps to an agent's own windows

`place_window` refuses a window on another session's display, and its description says how an agent gets one of your windows: you hand it over.

#### Sidescreen takes a running app's windows for at most 4 seconds

When an agent opens a file in an app you are running, Sidescreen stops taking that app's windows 4 seconds after the request at most, even if the app is still opening the file; `launch_app` then answers with `still_opening`. Before, an app slow to open a file kept that window open for 6 seconds.

## 0.1.4 (2026-10-11)

### Fixes

#### AeroSpace settings count once AeroSpace has loaded them

Sidescreen treats AeroSpace as leaving its displays alone only when AeroSpace has loaded `ignored-monitors`, not as soon as the config file says so.

#### launch_app says why there is no window

When `launch_app` returns no window it now gives a `reason`: `still_starting`, `existing_window` (an app you were running opened the file in a window it had) or `no_new_window` (an app you were running made none, such as Calculator), with the next step for each. For an app you were running, Sidescreen stops taking its windows 3 seconds after asking it for a new window, or 2 seconds after it opened the file; a window you open in that app after that stays on your screen. An app that is slow to open a file could still hand Sidescreen a window you opened in it up to 6 seconds after the request.

## 0.1.3 (2026-10-11)

### Fixes

#### AeroSpace config edits keep dotfile links and comments

Adding `ignored-monitors` from the menu writes to the file a symlinked config points to, so dotfile managers keep tracking it, and reads lists with comments in them. Sidescreen also notices when AeroSpace is started, quit or reconfigured while it runs.

#### launch_app reports a failed open

An app or file that macOS can't open fails `launch_app` with "could not open" within about a second, and a URL whose `open` fails after the new window appeared is an error instead of a success.

#### Windows you open stay on your screen while an agent launches the same app

When an agent launched an app you were also using, a window you opened in that app within the next half minute could move onto the agent's display. Now Sidescreen moves only the window it asked the app for.

## 0.1.2 (2026-10-11)

Agents' windows stay off your screen, and launch_app is faster.

- A launched app's new window moves onto the agent's display the moment macOS creates it. An app that wasn't running starts hidden and shows once its window is there.
- When an agent opens a window in an app you also use, the window it asked for moves onto its display the moment macOS creates it.
- `launch_app` for an app that is already running: 612 ms median, was 1244. `create_display`: 772 ms median. Measured with AeroSpace set to ignore agent displays.

If you use AeroSpace: Sidescreen puts any workspace a new display takes back on the monitor it came from, and the menu offers to set AeroSpace's `ignored-monitors` so it leaves agent displays alone. See [docs/aerospace.md](https://github.com/Fanzzzd/sidescreen/blob/main/docs/aerospace.md).

Install or update: `brew upgrade --cask sidescreen`, or download the DMG below. Not notarized: the first time, allow it under System Settings → Privacy & Security, or run `xattr -dr com.apple.quarantine /Applications/Sidescreen.app`.
