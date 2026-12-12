---
default: patch
---

A menu an agent opens in an app on its display no longer takes what you type in your own app. Before, when an agent right-clicked in Finder, or pressed a pop-up button there, while you typed in another app, macOS sent your keys to Finder's open menu: your app lost them, and the letters and Return chose menu items, so windows such as Finder's Get Info or View Options opened on your screen and Finder could come to the front. Now Agent Screen holds your input while such a menu is open, closes the agent's menu at your first key or click, and then sends your input on to your app. A menu the agent closes itself ends this with nothing held. A menu the agent leaves open stays open while it thinks, and closes when you move to another app or after 10 minutes.
