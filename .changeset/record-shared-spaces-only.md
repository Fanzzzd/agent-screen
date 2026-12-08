---
default: patch
---

With "Displays have separate Spaces" off, Agent Screen showed a card under the menu bar icon, a warning row in Settings and in Needs You, and a note in each `create_display` reply asking you to change the setting. Now it only records the setting in its log and in `get_diagnostics` (`shared_spaces`). It still moves the agents' windows to the desktop each display shows after a desktop switch, so nothing needs your attention.
