---
default: minor
---

Add structured multi-agent negotiation to Window Turn and the Input Queue: sessions can declare a short `purpose` (<=40 chars) and `expect_seconds` (with short-visit <=30 s priority and 60 s anti-starvation), holders can promise yield timing with `in_seconds` or `at_step_end` (surfaced as `eta` / `want` in `turns`), and `input_queue` exposes a compact cross-session `queue` summary plus `action: "defer"` to yield behind a peer.
