---
default: patch
---

On Mac, an approved real click could make an app resize or move its window onto your screen, as a chat app's search box can. The window stayed there, and the log did not say what had moved it. Agent Screen now watches the window for 3 seconds after a real click, menu choice or drag and puts it back on its Agent Display, at most twice. It stops as soon as you move the mouse, press a key or take over, and leaves the window where it is. Each escape is logged with where the window was and whether its app or the window manager most likely moved it, and never with its title.
