---
default: patch
---

Select All no longer jumps to an unrelated text field when a list, table or button has focus: Agent Screen presses cmd+a there instead. set_value and insert_text now wait a moment for apps such as Chromium to show the new text before reporting a mismatch, and no longer fail on password fields, which read back masked. A control's later focus calls no longer time out after 0.1 s.
