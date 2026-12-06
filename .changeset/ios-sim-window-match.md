---
default: patch
---

Matching an iOS Simulator window now checks the runtime OS version suffix when present and refuses ambiguous multi-window matches instead of routing input or streaming to whichever simulator window sits in front.
