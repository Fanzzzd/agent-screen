---
default: patch
---

After the displays change, Agent Screen no longer pulls a window back onto an agent's display once its app has moved it to your screen on purpose, as UTM does with a VM window too large for the display. For 12 seconds and more after an agent's display was made or a spare one was added, it used to move such a window back up to four times, against the app, and then stopped treating the window as the agent's. The window now stays where its app put it, and the agent can still place it again. A window that a display change itself drops off its display is put back as before.
