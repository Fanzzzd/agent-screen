---
default: patch
---

When `place_window`'s `timeout_seconds` ran out while the window was already moving to your display, the call answered `window_pending` as if the window were still with another session. Now it says the window is arriving and gives its window id. Confirm it with `get_window_state` or `wait_for_change` instead of repeating `place_window` while it moves; call `place_window` again only if it did not arrive. A window that arrives during the call's last window check now counts as arrived.
