---
default: patch
---

Two agents that each have their own window of one app, such as two WeCom chat windows, now take turns sending it input. While one agent types, clicks, drags, presses a menu item or opens a new window in the app, another agent's input to that app waits up to 15 seconds. Before, the second agent went ahead after 2 seconds, and part of one agent's text could land in the other's window. If the wait runs out, the agent hears which agent is using the app and that nothing was sent, and repeats its call. Keys are also refused, naming the other agent, when the app's key window is still on that agent's display, as behind its dialog.
