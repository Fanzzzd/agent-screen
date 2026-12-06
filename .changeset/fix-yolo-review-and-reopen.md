---
default: patch
---

YOLO now moves a Review Display window directly even when `user_instruction` is passed, respects the live `No restrictions` and screen-lock state, and reclaims windows still physically stranded on an ended Review Display instead of looping with "no longer has the window". Switching to Auto or YOLO while a Window Request card is open now resolves covered cards right away, cards and timeout errors state which rule still asked, Settings > Autonomy lists what still asks across modes, and `launch_app` now reopens the main window of a running app that has no open windows in the background.
