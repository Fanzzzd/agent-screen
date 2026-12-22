---
default: patch
---

On Mac, an agent could read a window, open another chat, document or page in it, and then act on an element number from the first view. Chat apps show every conversation in the same text field, so the text could land in the wrong chat. Agent Screen now refuses such a number with `stale_element` and sends nothing, and the agent reads the window again. A number is refused when its element's role or label changed, when the window's title changed, when the window left the display, and when the agent's own click, drag, Return, Escape, Tab, up or down arrow or shortcut, or your takeover, came after the read. Typing into a field, moving the caret and pressing buttons with a name still work without another read.
