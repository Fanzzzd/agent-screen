---
default: patch
---

Hardened DevTools select handling, AeroSpace home-monitor resolution, and Accessibility focus/text readback against silent error fallbacks.

- Before: unexpected JSON from a Chromium DevTools `<select>` script fell back to keyboard type-ahead, a transient AeroSpace `monitor_id` timeout fell back to `"main"`, `FocusGuard` queried the focused AX element without a 0.1 s timeout, transient `AXValue` read failures were treated as empty strings `""`, and clearing the recordings library left stale scrub state.
- Now: only explicit cross-origin `unreachable` DevTools results fall back to keyboard typing while unexpected payloads stop safely, transient AeroSpace errors abort the guard pass instead of guessing `"main"`, focused AX element checks bound their timeout to 0.1 s, transient `AXValue` read errors are skipped or reported explicitly instead of fabricating `""`, and an empty recordings library resets scrub and seek state cleanly.
