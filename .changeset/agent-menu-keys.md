---
default: patch
---

A menu an agent opens in an app on its display no longer takes what you type in your own app. Before, when an agent right-clicked in Finder, or pressed a pop-up button there, while you typed in another app, macOS sent your keys to Finder's open menu: your app lost them, and the letters and Return chose menu items, so windows such as Finder's Get Info or View Options opened on your screen and Finder could come to the front. Now Agent Screen holds your input while such a menu is open, closes the agents' menus at your first key, modifier tap or click, and then sends your input on to your app. A menu the agent closes itself ends this with nothing held. A menu the agent leaves open stays open while it thinks, also while you switch apps or visit the Viewer, and stays guarded until you type or 10 minutes pass. Two agents' menus open at once no longer close each other.
