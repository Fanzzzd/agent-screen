---
default: patch
---

After an element action, agents see the picture and what changed since their own last read. Agents sharing an MCP connection could previously compare against another session's window. Each session now keeps its own bounded history. Agents can request just the picture or the full tree. When a window cannot provide controls, agents can still see its available image.

On macOS, reading text no longer cancels a pending click or releases a held popup. When a control opens a menu outside its window, the agent can see the menu in the display screenshot.

If you take over a display while an agent's action is still settling, the follow-up picture now stops instead of reaching the agent.
