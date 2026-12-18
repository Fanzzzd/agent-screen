---
default: patch
---

Clicks and drags in the Viewer could fail on apps that read the live system cursor or mouse button state (such as WeCom avatars and contacts), and moving the pointer while pressing or dragging could make the cursor jump to a screen corner or disappear. The Viewer now transfers the real pointer onto the Agent Display once on entry, renders a live local surrogate cursor matching the system cursor shape, keeps small movements under 3 pt as clicks, and returns the pointer cleanly to the matching User Display position on exit.
