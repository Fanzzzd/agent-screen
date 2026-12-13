---
default: patch
---

Agent Screen could freeze its menu bar, Viewer and cards for a fraction of a second while macOS was busy. Before, the main thread asked WindowServer whether the input observer was still on each time it read how long you had left the mouse and keyboard alone, and waited for the answer. Now a background thread asks a few times a second, and the main thread reads its last answer.
