---
default: patch
---

`launch_app` now reopens the closed main window of a running app in the background when the app has no open windows and no New Window menu command, and `place_window` points agents to `launch_app` instead of advising them that `launch_app` cannot reopen it.
