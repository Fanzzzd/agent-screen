---
default: patch
---

On Linux, one app that stopped responding could hold up reading and using every other app on the same Agent Display for up to 25 seconds per request. Agent Screen now leaves other apps out of it and gives up on the hung one within seconds. A button press the app did not confirm is no longer followed by a second click, and the agent is told to check first. Cancelling one click, key or typing call no longer stops the agent's other calls.
