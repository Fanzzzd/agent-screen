---
default: patch
---

When Agent Screen parked mixed-height Agent Displays across multiple rows and a narrower display wrapped above a shorter neighbor beside a taller one, the planned layout left an air gap under the wrapped display, causing macOS to treat it as floating and move displays on its own. `arrangement::plan` now settles wrapped displays flush onto the display below them so every planned layout stays connected.
