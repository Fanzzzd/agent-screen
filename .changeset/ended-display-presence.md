---
default: patch
---

On Mac, ending a display could report that a window failed to return after its app had already closed it. Agent Screen now releases that window even when the app keeps it in memory. If a window really fails to return, Agent Screen looks up the app name even when the window is off screen.
