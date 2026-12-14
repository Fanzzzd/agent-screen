---
default: patch
---

Agent Screen tidies spare displays only while you leave the mouse and keyboard alone. Before, a background thread asked WindowServer about the input observer four times a second, even with no display open. The tidy also checked your idle time only before it looked at windows, so a display could be added or removed just after you started working again. Now Agent Screen asks WindowServer once before each tidy, every 15 s, and once more before it changes a display, when it also checks your idle time again. While the input observer is down, your last input it saw still counts, so a click right after one of Agent Screen's own key presses no longer reads as idle time.
