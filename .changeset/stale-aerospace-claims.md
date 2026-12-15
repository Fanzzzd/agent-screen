---
default: patch
---

Fixed AeroSpace losing track of your windows after the Mac's display slept or the lid closed while Agent Screen had spare displays. Before, Agent Screen could move your windows onto an Agent Display that macOS had made the main display and claim them there. When your display came back, AeroSpace kept those windows out of every workspace until Agent Screen restarted. Now Agent Screen leaves your windows where they are until one of your displays is back, never claims a window it returns to you, and drops any claim on a window that sits on your screen within a few seconds of a display change.
