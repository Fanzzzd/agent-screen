---
default: patch
---

Creating an Agent Display no longer freezes Agent Screen for seconds when its saved state is slow to write. Before, the app saved the new display's ColorSync identity and serial on its main thread, and when another instance held the database's lock or the disk stalled, the menu bar and every agent's calls stopped for up to 5 s (3.8 s seen with 10 agents). Now those saves run on a background thread, and display creation never waits for them.
