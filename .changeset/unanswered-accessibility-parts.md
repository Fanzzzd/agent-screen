---
default: patch
---

On Mac, some controls could not be used by their element number, however often the agent read the window again. TextEdit's text area and Calculator's Show Sidebar and Mode buttons were listed with a number, but each action on them failed with `stale_element` and "it appeared after your last read", the tree was reported as truncated, and reading with the text area as `root` said the app didn't answer. macOS answers such a control's description or subrole with an error on every read. Agent Screen now treats that part as missing, so these controls take actions and the tree is complete. A labelled element that has no role works too. An element the app didn't answer for in time no longer gets a number that can't be used: it is left out, and the tree says it is truncated. Numbers from another view are still refused.
