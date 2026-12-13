---
default: patch
---

Fewer of the keys you type are lost when an agent's action makes another app bring itself to the front. Before, an agent's Command-N, Go to Folder or Command-F in Finder made Finder the active app for 0.1 to 0.5 s, and the two or three keys you typed in that moment went to Finder, where one run renamed an app. Now Agent Screen holds the keys you type from the moment that app takes them until your app is back in front, then sends them to your app in order, at most 3 s later. If you switch to a third app meanwhile, or your app's window can't be confirmed, the held keys are dropped instead of going to the wrong window. In a test with a person typing while an agent drove Finder, the keys lost per activation fell from 2.3 to 0.8.
