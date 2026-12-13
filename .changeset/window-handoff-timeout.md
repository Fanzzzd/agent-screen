---
default: patch
---

When `place_window`'s `timeout_seconds` ran out while the window was already moving to your display, the call answered `window_pending` as if the window were still with another session. Now it says the window is arriving, gives its `window_id`, and asks you to call `place_window` again with that `window_id` and your other arguments in a few seconds, also when you asked by app name. That call returns once the window is yours and applies any frame you asked for, or puts you back in line if the move failed. A window that arrives during the call's last window check now counts as arrived.
