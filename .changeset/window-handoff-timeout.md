---
default: patch
---

When `place_window`'s `timeout_seconds` ran out while the window was already moving to your display, the call answered `window_pending` as if the window were still with another session. Now it says the window is arriving and asks you to confirm it with `get_window_state` or `wait_for_change` instead of calling `place_window` again. A window that arrives during the call's last window check now counts as arrived.
