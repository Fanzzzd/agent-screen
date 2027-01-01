---
default: patch
---

Agents lost steps when windows of several apps lay over each other on their display: a click went to the window on top, and a covered Chrome or Electron window took no keys or text. Now the window a step is for comes in front of the other apps' windows on that display first. Your own front app and your screen stay as they are.

When you told an agent to take a window you have open and it asked for it without passing on your words, a card waited for your answer. The reply now tells the agent how to pass them on, so the window moves right away.
