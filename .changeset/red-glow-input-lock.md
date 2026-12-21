---
default: minor
---

Lock keyboard and mouse input while Red Glow is live so stray input cannot dismiss open context menus, trigger busy-input failures, or interrupt an active Input Loan, Popup Hold, or Keyboard Borrow. Swallowed input is discarded (safely releasing pre-lock keys, buttons, and modifiers), Auto preserves its 400 ms advance-warning window before locking, Popup Hold tightens to a 5-second idle cap and 8-second max hold matching the mandatory 8-second dead-man watchdog, and `⌃⌥⌘.` unlocks and stops immediately. The Input Bar hides the unclickable Stop button while locked (including during post-grant restoration) and shows four interactive `⌃ + ⌥ + ⌘ + .` keycaps that highlight as you press them.
