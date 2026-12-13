---
default: patch
---

Agent Screen could freeze its menu bar, Viewer and cards for a fraction of a second while macOS was busy. Before, every few seconds the main thread asked WindowServer whether the input observer was still on, to tell whether you had left the mouse and keyboard alone long enough to tidy spare displays, and waited for the answer. Now a background thread asks a few times a second, and the tidy reads its last answer.
