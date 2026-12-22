---
default: patch
---

On Mac, an out-of-process Open or Save panel left on a Review or unheld display could cause `place_window` to fail with `Accessibility refused: no such window` and `launch_app` to loop back to `place_window`. Agent Screen now skips hosted Open/Save panels when choosing movable windows, falls back cleanly to other windows or explains why a panel cannot be moved, and recognizes an Open/Save panel's Go-to-Folder sheet on an Agent Display so pressing `Return` or clicking it works even while the host app is in front with another window on the user's screen.
