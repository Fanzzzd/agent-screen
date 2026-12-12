---
default: patch
---

Several agents asking for a display at the same moment could each get one past the display limit, because a display still being made didn't count yet. A run of ten agents ended with ten Agent Displays plus the main screen, more than macOS's color lookups keep up with. Displays being made now count toward the limit from the moment they are asked for, and a display macOS fails to make frees its place right away.
