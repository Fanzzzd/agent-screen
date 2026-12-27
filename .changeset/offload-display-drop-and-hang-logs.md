---
default: patch
---

The menu bar icon, Peek and the Viewer no longer freeze while Agent Screen removes a display or saves which session has which display. A display being removed could hold them up for more than a second, and a slow disk for almost five. Both now happen in the background, and an agent still gets its answer only once what it made is saved.

Reports of such freezes, in `~/Library/Logs/Agent Screen`, now name the instance and process they came from. Each instance keeps its own newest 20, so a development build no longer pushes out the installed app's. A Mac that is short of CPU no longer makes a freeze look longer than it was.
