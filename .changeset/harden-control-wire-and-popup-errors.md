---
default: patch
---

Control requests and accessibility value checks now reject malformed inputs instead of falling back silently.

- Before: `drag` accepted an unknown `button` name by silently falling back to a left-button drag, `click` treated non-string `button` values as left-click, non-string `turn` arguments were ignored, and `set_value` on pop-up controls reported `""` when Accessibility returned no value or failed when a field stored `\r\n` line endings.
- Now: unknown or non-string `button` values on `click` and `drag` and non-string `turn` values fail with an `invalid` error, pop-up verification reports no readable value when Accessibility returns none, and text-field verification normalizes `\r\n` and `\r` line endings.
