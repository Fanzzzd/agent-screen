---
default: patch
---

Upgraded GPUI to the standalone `zed-industries/gpui` renderer and macOS backend. Image and animation atlas memory leaks are fixed, display-link recovery after hiding or reconnecting windows is improved, Metal drawable acquisition now runs off the main thread upstream without an extra frame copy, and rounded card edges composite cleanly against transparent windows while keeping continuous corners.
