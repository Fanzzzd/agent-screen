---
default: patch
---

Remove dead pre-ADR-0021 legacy-app fallbacks and harden control-socket and store-lock handling:

- `act_on_element` with `root` no longer runs a preflight `windowState` dump before acting; macOS and phone `elementAction` now validate `root` directly before executing, avoiding double accessibility/phone tree reads and phone tree renumbering races.
- `AgentScreen mcp` now surfaces actual handshake refusal messages instead of reporting them as an older app, rejects malformed control replies instead of treating them as empty success, never emits null image blocks on missing screenshot payloads, and never falls through to `wait_for_control` on `request_control` with `resume`.
- `agent-screen-store` now shares a bounded 5 s lock wait across both recovery and seal key locks instead of blocking unboundedly on `seal.key.lock`, and `agent-screen-mcp` no longer bypasses pre-boot ledger staleness checks on bare-list payloads.
