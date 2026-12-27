---
default: patch
---

On Linux, listing or moving a window while the display's compositor is slow to answer no longer holds up the app's other work. Before, one slow window list or move could freeze other agents' calls and the control server for up to 3 seconds. Now only that call waits.
