---
default: patch
---

Agent Screen writes its display log on a background thread, so logging a display change no longer waits on the disk.
