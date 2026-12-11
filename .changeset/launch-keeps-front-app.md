---
default: patch
---

`launch_app` of an app that was already running no longer takes your front app. Before, an app such as Finder, asked for a new window while it had none open, made itself the active app and stayed active after the window moved to the agent's display, so what you typed went to it: one person's typing renamed the agent's new folder. Now Agent Screen gives the front back to your app, with its window key, within about 100 ms of the launched app taking it, while the launch runs and for 5 seconds after. If you bring the app forward yourself, from the Dock, a launcher or a click on its window, it stays in front.
