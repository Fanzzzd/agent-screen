---
default: patch
---

`use_display` could report success when a USB iPhone lost its connection during attachment. It now reports the phone as unavailable and releases the new attachment if WebDriverAgent stops responding.
