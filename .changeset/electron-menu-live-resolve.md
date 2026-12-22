---
default: patch
---

Choosing a menu item of an Electron app with a real click could stop with "the menu item is no longer where it was in the app's menu bar". Figma's Edit > Paste did this every time, because Figma rebuilds its menus when its window comes to the front. Agent Screen now finds the item in the menu that is on screen, even if it moved.

- An item that is off while the app is in the background can be chosen with `real_input: true` if the app turns it on in front. If it stays off, the agent hears that it is disabled.
- A menu that is already open stays open for the click.
- An item that scrolled out of sight is refused with the reason.
- A request you declined stays declined after the app rebuilds its menus.
- When nothing was clicked, the agent's reply says so.
- While you work in another window of the same app, a menu command that Agent Screen can't identify is no longer sent.
