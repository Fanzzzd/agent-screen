---
default: patch
---

The pointer could jump when entering the Viewer, and a drag could end early at a shared display edge. The Viewer now follows macOS mouse acceleration and shows a matching cursor while the system pointer is on the Agent Display. Apps that check the live pointer receive clicks there. Movements under 3 pt still count as clicks.
