---
default: patch
---

A window sent to the Transit Display no longer gets lost there when its move fails partway. Before, a move that failed after the window had already reached the Transit Display was logged as "went back to the user": the window stayed on the hidden display with no record, never came home on your Dock click, and the Transit Display never closed. Now Agent Screen checks where the window ended up. If it is on the Transit Display, it waits there like any other window, or goes home from there when you turned the setting off meanwhile.
