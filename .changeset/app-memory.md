---
default: minor
---

Agents now remember how to operate each app. Before, every agent session met an app cold and spent turns on clicks an earlier session already knew fail, such as clicking WeCom's chat list in the background. Now an agent records what works with the new `app_notes` tool, by bundle id, and the next session gets that app's note with its first `launch_app`, `place_window` or `get_window_state` of it, once per session. Built-in notes cover WeChat and WeCom. Settings has a new App Notes pane, where you can read every note, see whether it is built in or learned, delete one, clear the learned notes or restore the built-in ones. Notes hold UI tips only: the tool refuses text that looks like a credential.
