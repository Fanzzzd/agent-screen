---
default: patch
---

When an agent can't get an app's window because another agent session has it, the agent now hears which session that is and what it is doing. `launch_app` for a running app that can't open a second window, such as Calculator, names the session using its window and points the agent at `place_window`; it no longer tells the agent to ask you to quit the app, which would have ended the other agent's work. When you keep such a window with Keep on the request card, or the request times out, `place_window`'s error names the same session. The answer comes as a short `turns` entry: the window, its app, the session's Display Label, and whether that session is using the window, idle for 30 seconds or more, or taken over by you. It reads the same in Claude Code, Codex, Cursor and Gemini CLI. Which session gets a window doesn't change.
