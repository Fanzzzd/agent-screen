---
default: patch
---

Before: clicking Turn On… for Screen Recording or Accessibility popped both macOS's permission alert and System Settings at once, granting Screen Recording first could pull Agent Screen over System Settings' Quit & Reopen sheet, and Reset Permissions… always appeared during clean first-launch setup.

Now: Turn On… opens System Settings directly with a drag-to-authorize helper pinned beside it and no duplicate macOS alert. Setup guides Accessibility before Screen Recording and waits for System Settings' Quit & Reopen sheet before bringing Agent Screen back to front, while Reset Permissions… stays hidden on clean first installs and surfaces automatically when a duplicate, previously granted, or stuck entry needs clearing.
