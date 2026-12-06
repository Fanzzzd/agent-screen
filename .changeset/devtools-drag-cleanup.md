---
default: patch
---

DevTools drags now attempt to cancel any intercepted HTML5 drag, release the left mouse button, and turn off HTML5 drag interception when an intermediate press, move, drag, or drop step fails or the drag is dropped early, and surface an error if disabling interception fails on release.
