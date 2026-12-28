---
default: minor
---

Agents finish work on screen sooner. `launch_app` now makes the agent's display when it has none and returns a screenshot, where agents used to make three calls before they saw the app. `computer` takes a list of next actions in `then`, so an agent can fill in a form in one call. An action without a screenshot no longer waits half a second: Agent Screen goes on as soon as the app has reacted and the display is still.
