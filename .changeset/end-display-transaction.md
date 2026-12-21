---
default: patch
---

On Mac, `end_display` previously marked handed-over windows as returned before window restoration or Transit Display parking finished, even when a window failed to leave the ended display or stayed in transit. Agent Screen now tracks an explicit `end_display` transaction (`returning`, `returned`, `transit`, `failed`, `review`), waits for restoration or transit placement to settle (returning `returning` if still in flight and allowing idempotent retries), blocks premature display sweeps while returns run, and reports explicit failure reasons without collapsing failed or transit windows into `returned`.
