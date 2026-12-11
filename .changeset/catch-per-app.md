---
default: patch
---

A running app's new window for an agent now moves to the agent's display sooner when many agents work at once. Before, one thread caught every session's new windows, so with 10 agents a new Finder window waited behind other apps' windows and showed on your screen for about 1.4 s. Now each app's new windows are caught on a thread of its own, so a busy app no longer delays another app's window.
