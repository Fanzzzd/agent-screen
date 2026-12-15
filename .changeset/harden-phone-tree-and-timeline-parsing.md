---
default: patch
---

Phone accessibility tree parsing now fails explicitly on malformed, truncated, or deeply nested XML dumps and invalid iOS display scales instead of returning an empty tree or silently assuming `1.0` scale, and recording timeline playback now marks empty or unrecognized `.timeline.jsonl` files as invalid instead of legacy.
