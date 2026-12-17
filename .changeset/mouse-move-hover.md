---
default: patch
---

`mouse_move` could report success while a web page ignored the move. It now triggers hover on pages connected through DevTools without moving your pointer. It tells the agent when a background move may have no effect or when no window received it.
