---
default: patch
---

A click on a window button in the Viewer could miss or return the pointer to your desktop when macOS reported an old position on release. The Viewer now keeps the release at the press point until you start dragging.

Small movements in a scaled Viewer could be lost in apps that track relative mouse motion. The Viewer now carries fractional movement across events, including when you reverse a drag.
