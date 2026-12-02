---
default: patch
---

macOS prompts no longer get stuck where you can't see them. A prompt that opens on AeroSpace's hidden closet display now moves to your main display, as one on an Agent Display already did. The list of prompt hosts now includes SafariLaunchAgent, which shows an app's "Wants to Use … to Sign In" consent when your default browser declines it, and the crash, location, USB and network sign-in prompts. Agents can no longer answer a prompt: a click on one is refused, the prompt moves to your screen, and the agent is told to ask you. "Let the agent continue" now always runs the waiting action, also when the app's focused window can't be read or is the agent's own; before, the button did nothing then.
