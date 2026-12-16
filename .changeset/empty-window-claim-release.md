---
default: patch
---

When macOS reported empty window bounds during a return, Agent Screen could let AeroSpace manage a window still on an Agent Display. Agent Screen now keeps the window claimed until valid bounds show it has left all Agent Displays or AeroSpace confirms it reached its workspace.
