---
default: patch
---

An agent that ended its display while one of its windows was minimized, hidden with its app or on another Space no longer loses that display. Before, Agent Screen took the display for empty within a second, removed it from review and could hand it to the next agent's session as a spare, with the minimized window still on it. Now the display waits for your review with that window, as end_display already told the agent, and goes once the window closes or its app quits. A display macOS briefly stopped listing, as while your screens sleep, is no longer taken for empty either.
