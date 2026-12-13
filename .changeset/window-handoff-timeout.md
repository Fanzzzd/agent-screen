---
default: patch
---

When a window starts moving to your display before the queue timeout, `place_window` now waits for the move to succeed or fail, up to 10 s past the timeout, instead of answering `window_pending` while the window is arriving. A failed move back to a session that asked for its window back now reports the error.
