---
default: patch
---

An agent that keeps typing into an app right after its key opened a window, such as Command-F and then a search in Finder, no longer leaves that app in front of your work. Before, the agent's next key could hide the one that opened the window, and Finder stayed the active app and took your typing. Now Agent Screen weighs the first of the agent's keys in those 3 s, gives the front back to your app, and counts the keys you typed meanwhile as typing in your app.
