---
default: patch
---

The installed app can now write a debug log for a bug report. Before, the installed app logged only warnings, to a stderr that an app opened from Finder discards, so a report had nothing on what Agent Screen did. Now, with `launchctl setenv AGENTSCREEN_LOG_DEBUG 1` and Agent Screen reopened, it writes its debug lines, each with the time, to `~/Library/Logs/Agent Screen/app.log`. The file moves to `app.old` past 32 MB. Without the variable nothing changes.
