---
default: patch
---

When a window you lent for a short visit failed to come back, your waiting `place_window` call answered `window_pending` at its timeout and never said why. Now it answers the error at once. A move that failed while the call ran its last check, or a window that landed then, no longer turns into a plain `window_pending`. When a window's app became a Protected App right at the end of the wait, the Window Request card could start a second full `timeout_seconds`. Now the call answers `window_pending` at its timeout, and a card waits only for the time the call has left.
