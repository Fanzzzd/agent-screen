---
default: patch
---

Agents could lose their place in line when a shared window moved, was minimized or belonged to a hidden app. They now keep their place. A repeat request during a move and a request whose window arrives late both return `window_pending` without resizing the window. If another display takes the request's place or the window moves elsewhere, the reply explains what happened.

Agent Screen now skips a queued spare display if you start working again before it is created. This avoids a brief pause in drawing while you work.
