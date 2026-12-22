---
default: patch
---

Calling `act_on_element` `set_value` on a search field (`AXSearchField` role or subrole, such as a macOS Open/Save panel search box) previously returned success without warning when the field updated its text visually without starting an incremental search. `set_value` now stays write-only (without pressing Return) and returns an actionable note on non-empty writes reminding agents to focus the field and type or press Return if results did not update, while the agent skill now advises using `cmd+shift+g` (Go to Folder) in macOS file pickers.
