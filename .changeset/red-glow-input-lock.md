---
default: minor
---

Lock keyboard and mouse input while Red Glow is live so stray input cannot dismiss open context menus, trigger busy-input failures, or interrupt an active Input Loan or Popup Hold. Swallowed input is discarded (safely releasing pre-lock keys, buttons, and modifiers), an 8-second dead-man switch unlocks automatically, and `⌃⌥⌘.` unlocks immediately. The Input Bar hides the unclickable Stop button while locked and shows four interactive `⌃ + ⌥ + ⌘ + .` keycaps that highlight as you press them.
