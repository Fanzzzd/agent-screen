# Agent Screen with OmniWM

OmniWM 0.9.7 and later leave Agent Displays and the windows on them alone, once
you turn that on. Until then OmniWM lays agents' windows out in your workspaces
again, and placing a window on an Agent Display often fails.

1. Install OmniWM 0.9.7 or later from [its releases](https://github.com/OmniNull/OmniWM/releases)
   or with `brew install --cask omniwm`. It also replaces the fork preview
   `v0.9.6-agent-screen-preview.1`.
2. In OmniWM, turn on **Settings > Advanced > External Tools > External Claims**.
3. In Agent Screen, check that **Settings > Agent Displays > Keep OmniWM Off
   Agent Displays** shows **On**.

## How it works

Agent Screen currently checks for the [`omniwm.external-claims` protocol](https://omniwm.app/developers/external-claims/)
at `~/Library/Application Support/com.barut.OmniWM/external-claims/capability.json`.
After a rollback or restart, Agent Screen ignores this file if it predates
every running OmniWM instance.
If OmniWM is running and External Claims is enabled, Agent Screen waits for
OmniWM to acknowledge each display reservation before creation and each window
claim before moving the window. It confirms each display by ID and UUID.

Displays and windows go in separate claim files, each with its own producer ID.
A window that OmniWM cannot settle yet therefore never delays a new display.
OmniWM acknowledges no file with a window that Accessibility stops listing, such
as a pop-up its app hid. When the window file goes 500 ms without an
acknowledgement, Agent Screen keeps only the window or reservation it needs
there, and each other window returns when an action needs it. A third file, which
no action waits for, names every window throughout, so all of them stay claimed.
If OmniWM skips a window with `windowNotSettled`, Agent Screen keeps waiting. A
wait that runs out after 5 seconds fails the action and leaves the window where
it is. The error names the generation Agent Screen needed and the last one
OmniWM acknowledged.

OmniWM briefly holds new windows centered on a claimed display while it waits
for an owner reservation or window claim. It resumes normal management when
the hold expires without a claim or reservation, or when Agent Screen releases
a claim. If OmniWM quits or restarts without External Claims while Agent Screen
is waiting for an acknowledgement, the pending action fails. Retry the action.
