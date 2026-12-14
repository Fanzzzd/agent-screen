---
default: patch
---

When an agent session asked for another session's window from one display and then from a second display, the first `place_window` call kept waiting until its `timeout_seconds` ran out, although the window was going to the second display. Now the first call ends at once and names the display that took its place in line.
