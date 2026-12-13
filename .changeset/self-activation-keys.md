---
default: patch
---

Keys you type while an agent's action makes another app bring itself to the front now reach your own app. Before, an agent's Command-N, Go to Folder or Command-F in Finder made Finder the active app for 0.1 to 0.5 s, and the two or three keys you typed in that moment went to Finder, where one run renamed an app. Now Agent Screen holds the keys you type from the moment that app comes to the front until your app is back in front, then sends them to your app in order, at most 3 s later. Nothing is held while the app stays in the background.
