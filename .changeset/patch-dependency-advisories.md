---
default: patch
---

Agent Screen now ships SQLite 3.54.1 through rusqlite 0.41, and newer rmcp, serde_json, tokio and url releases. The versions it shipped before had published security advisories (RUSTSEC-2026-0459, -0457, -0461, -0462, -0592, -0649); a weekly audit now flags new ones.
