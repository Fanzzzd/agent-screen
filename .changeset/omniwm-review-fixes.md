---
default: patch
---

Agent Screen now publishes AeroSpace claims even when AeroSpace is not running, and keeps its workspace guard when AeroSpace and OmniWM run together. A cold launch now stops if OmniWM cannot reserve its windows or Agent Screen cannot confirm placement. It reports that the app remains hidden and names `place_window` as the recovery step. Repeated claims, late confirmations, and display landing checks also handle failures without reporting success early.
