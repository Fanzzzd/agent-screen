---
default: patch
---

Agent Screen now asks OmniWM to leave a new window on a claimed Agent Display alone before its exact window claim arrives. A cold launch that is still hidden at its placement deadline gets one recovery attempt. If the app cannot answer, `list_windows` names the hidden window and gives a `place_window` instruction for recovering it.
