---
default: patch
---

Recordings previously kept capturing video and audio during Takeover and wrote typed text, Help reasons, chat instructions, and resume notes into `.timeline.jsonl`. Recordings now blank video and mute audio while you control a display (discarding the files if redaction fails), and `.timeline.jsonl` records only allowlisted metadata such as character counts.

Cancelling an MCP tool call previously left active waits running in the app, and non-queue errors returned only plain text. MCP cancellations now stop active calls and `wait_for_control` waits on macOS and Linux, and every control error returns structured `code` and `message` fields.

`launch_app` now resolves common short aliases and normalized installed app names (such as `Chrome` or `text edit`) while rejecting ambiguous names with candidate details. macOS virtual display management also preflights private CoreGraphics classes and selectors, treats invalid mirror-set queries safely, and retires closed displays on a single shared background thread.
