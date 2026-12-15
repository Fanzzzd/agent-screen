---
default: patch
---

Harden SQLite store lock handling, phone `get_window_state` detachment reporting, and MCP pipe JSON-RPC framing:

- `agent-screen-store` now requires acquiring the shared recovery lock before opening SQLite on every ordinary open, secondary reader open, and state dump, falling back to volatile/unreadable mode instead of opening unguarded beside recovery.
- Phone `get_window_state` now propagates phone detachment, reattachment, and session-ownership errors that happen during its optional screenshot instead of returning stale tree output as success.
- `AgentScreen mcp` discards truncated non-newline EOF fragments from a crashing app before emitting a clean JSON-RPC error, and tracks synthetic `initialize` replay state per connection so valid client requests whose JSON-RPC id matches the replay id never lose their response.
