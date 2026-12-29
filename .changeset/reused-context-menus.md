---
default: patch
---

Some Mac apps open a menu by revealing a window they already keep on screen, fully transparent. A real right click that opened such a menu could fail with "another window of the same app covered the click point", or the menu could close before the agent's next click. Agent Screen now recognizes it as a newly opened menu.
