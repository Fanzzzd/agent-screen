---
default: patch
---

On Mac, a cancelled launch could still move a window, and an old launch task could stop watching an app after it moved to another display. Agent Screen now revokes permission on cancellation and ignores results from the old display. When an agent ends a display and its app moves to another display in the same session, late windows follow the app. Closing the display yourself still stops the watch.
