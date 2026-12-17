---
default: patch
---

When a window closed or left an Agent Display, the agent's next keystrokes could go to a different app. Agent Screen now stops those keys and tells the agent which window it lost. Opening a document as a tab could also pull your window or another agent's window onto the requesting display. Agent Screen now leaves that window in place and tries to close only the new tab.
