---
default: patch
---

On Linux, `AGENTSCREEN_LANG=en` or `AGENTSCREEN_LANG=zh` now sets the language of Agent Screen's own windows. Before, only the system locale counted, so the variable that works on Mac and Windows did nothing. Without it, the system locale still decides.
