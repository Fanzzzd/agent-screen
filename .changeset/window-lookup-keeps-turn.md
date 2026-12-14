---
default: patch
---

A `place_window` call waiting in line for another session's window checks every 2 s that the window still exists. If that check ran while the window was moving between displays, it could miss the window, answer that it had closed, and erase the window's turn: every session's place in line, and a failed move could no longer give the window back. Now the check waits while the window moves, and a miss counts only if nothing moved the window during the check.
