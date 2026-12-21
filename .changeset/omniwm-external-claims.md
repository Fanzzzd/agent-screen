---
default: minor
---

Agent Screen now supports OmniWM through OmniWM's **External Claims** setting (**Advanced** settings), without a helper app or AeroSpace installation. Agent Screen reserves each Agent Display before creating it, claims windows before moving them, keeps cold-launched apps hidden until their windows are confirmed on the Agent Display (with deadline recovery and `list_windows` recovery instructions for unresponsive apps), and releases claims when windows return or a display ends. AeroSpace claims continue to work independently alongside OmniWM.
