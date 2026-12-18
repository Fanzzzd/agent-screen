---
default: patch
---

Moving the pointer over a busy Viewer could stutter. The Viewer now updates the cursor separately from the display picture and captures only the detail the card can show. After fast mouse movement, a click could move the pointer or start an unintended drag. Clicks now stay on the point you reached, even when the mouse reports a different position at button-down. Clicking empty wallpaper in the Viewer no longer reveals the desktop on all screens.
