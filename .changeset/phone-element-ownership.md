---
default: patch
---

On Android, an old element number could tap a different control after a refresh or a change of session. Agent Screen now rejects stale numbers. If you take over between an agent's tap and typing, the agent stops before entering text, even if you already handed control back.
