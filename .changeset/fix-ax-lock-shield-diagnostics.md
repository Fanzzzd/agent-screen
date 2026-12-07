---
default: patch
---

`launch_app`, `place_window`, and `get_diagnostics` now detect and report when macOS Accessibility is blocked by a locked screen or a stuck lock-screen shield after a WindowServer restart, and idle spare-display maintenance now pauses while the Mac is locked.
