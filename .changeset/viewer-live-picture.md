---
default: patch
---

When capture restarts, a late frame could make the Viewer jump back to an older picture. The Viewer now keeps the newest verified frame and clears it if capture repeatedly fails.
