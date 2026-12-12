---
default: patch
---

Agent Screen no longer freezes for a moment each time an Agent Display comes or goes while many are open. Before, every screen change asked macOS again which desktop picture each Agent Display showed, and with about ten displays each change froze the app for 165 ms to 1 s. Now Agent Screen remembers the picture it gave each display, asks macOS about a new display once, and asks in the background.
