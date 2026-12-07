---
default: patch
---

Agent Screen now keeps its settings and saved state in one SQLite database per instance instead of separate JSON files, so a crash or a full disk mid-save no longer loses your Autonomy Mode, update channel or other choices. Your existing settings carry over on first launch, and the old files stay in place for a downgrade.
