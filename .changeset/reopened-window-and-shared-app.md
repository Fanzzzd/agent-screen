---
default: patch
---

Two agents that use the same app no longer take each other's windows, and a window an app closed and shows again works with OmniWM.

Before, when one agent clicked in an app that another agent was launching, the window its click opened could go to the other agent's display, if the Mac was busy. Now the window goes to the agent that clicked. If either may have opened it, it stays where it is.

Before, with OmniWM running, `place_window` and `launch_app` could fail on an app whose window was closed and came back, or put the window on your screen for a few seconds. They could also wait until they timed out, because OmniWM looked at a window that was not ready yet only once. Now Agent Screen asks OmniWM again, and the window goes to the agent's display.
