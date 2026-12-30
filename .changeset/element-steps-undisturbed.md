---
default: minor
---

Agents finish tasks in fewer calls. The new `operate` tool opens an app, runs the steps and returns the resulting window in one call, and the display ends by itself afterwards. Before, an agent made separate calls to open the app, look, act and close.

Placing a window on an agent's display no longer waits a fixed 1.5 seconds. It waits that long only when a window manager such as AeroSpace could pull the window back.

Filling in a field of a web page in Safari and in apps that show pages with WebKit now works at once. Before, the page dropped the text unless the field had focus, and the agent had to type it key by key.

Lists in native apps now work in the background. A click selects the row, `⌘Z` undoes, and a dragged row lands where it was dropped, in another window of the same app too. Before, the app ignored these, or the drag waited for your pointer. Agents can't press `⌘C` or `⌘X`, so your clipboard stays yours.

Choosing an item of a closed pop-up button in a background app now works. Before, the app ignored the keys, so the agent opened the menu instead, and the menu took your keyboard while it was open. Item titles with a space work too.

A window you gave the agent no longer lands on top of the window you are working in when it comes back to your screen. Filling in a field or pressing a button no longer moves the window above yours either.
