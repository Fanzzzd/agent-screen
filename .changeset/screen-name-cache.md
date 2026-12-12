---
default: patch
---

Agent Screen no longer freezes for a moment when an agent acts on a display right after any display comes or goes. Each such change made the next agent request ask macOS again for the display's name on the main thread, which took up to 160 ms with ten agents at work. Agent Screen now keeps the name it gave each Agent Display when it made it.
