---
default: patch
---

When an agent session passed `set_disposition` with a `turn` and a `window_id` from one of its displays that didn't have the window, the call answered `{"turn":"done"}` and nothing changed: the window stayed with the session's other display, and the session it was taken from kept waiting for it. Now the call fails and names the display that has the window, so the agent repeats it with that `display_id`.
