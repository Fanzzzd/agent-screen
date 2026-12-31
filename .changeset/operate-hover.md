---
default: patch
---

Agents reach buttons that show only under the pointer in fewer calls: `operate` takes a `hover` step. Before, they had to find the display and hover with a separate tool.

When an agent presses an element by its number, its pointer now goes there too. Before, an app the agent had hovered in still saw the pointer at the old place.
