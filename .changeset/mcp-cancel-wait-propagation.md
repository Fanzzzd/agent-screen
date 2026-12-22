---
default: patch
---

Queued input could still run after you cancelled an MCP call. Cancelling `computer`, `act_on_element` or an Input Queue wait now stops the app from waiting on that call's behalf.
