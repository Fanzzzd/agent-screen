---
default: patch
---

A window brought out of the Dock now always records its Dock origin and minimizes before restoring its old frame when it goes back, so a slow Accessibility read or a failed hide does not drop it un-minimized onto your screen. If it cannot minimize back into the Dock during dismissal, the Agent Display stays open so you can take it back safely.
