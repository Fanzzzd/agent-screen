---
default: patch
---

A second Agent Display no longer fails to start on a small main screen. Before, on a Mac whose main screen was narrower than the spot an earlier Agent Display had been given, every later `create_display` failed with "macOS could not create a virtual display at a verified safe position" while that display stayed online, and a retry could then hit the display rate limit. macOS had moved the earlier display to the main screen's corner when the new one arrived, and Agent Screen tried to put it back on a spot macOS won't keep. Now Agent Screen leaves it where macOS attached it, which is just as far out of the way, and only counts a new display as parked once it is attached to your screens.
