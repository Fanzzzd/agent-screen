---
default: patch
---

Choosing a menu item of an Electron app with a real click could stop with "the menu item is no longer where it was in the app's menu bar". Figma's Edit > Paste did this every time, because Figma rebuilds its menus when its window comes to the front. Agent Screen now finds the item in the menu that is on screen, even if it moved.

- An item that is off while the app is in the background can be chosen with `real_input: true` if the app turns it on in front. If it stays off, the agent hears that it is disabled.
- A menu that is already open on the Agent Display stays open for the click. If you have one of the app's menus open on your own screen, the click is refused and your menu stays open.
- If the menu changes while the button is down, the button is let go without choosing anything.
- An item that scrolled out of sight is refused with the reason.
- A request you declined stays declined after the app rebuilds its menus.
- When nothing was clicked, the agent's reply says so. A click that was withdrawn after it went out is no longer reported as not sent, and one the app doesn't confirm is reported as unconfirmed.
- While you work in another window of the same app, a menu command that Agent Screen can't identify is no longer sent.
- The status of a stopped input request says whether any of its input went out, as when typing stopped partway.
