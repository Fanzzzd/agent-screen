---
default: patch
---

When an accessibility tree snapshot was truncated by node, depth, time, or partial-read limits, `get_window_state` and `wait_for_change` could report missing elements beyond the cut as `-` deletions and overwrite the stored diff baseline with the partial tree. Truncated snapshots now preserve the complete baseline, never emit deletion lines for omitted subtrees, and report structured truncation reasons.
