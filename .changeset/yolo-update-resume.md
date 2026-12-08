---
default: minor
---

YOLO no longer turns off when Agent Screen restarts to install an update. Before, every update restart, and every reinstall with `scripts/install.sh`, came back in your stored mode, and you had to confirm YOLO again in Settings. Now, when the new version starts within two minutes in the same login session with your screen unlocked, YOLO comes back once, and a card from the menu bar icon says so, with Stop to switch to Ask. A crash, a plain quit, a reboot, a locked screen or a later start still ends YOLO. `AgentScreen quit --for-install` quits the running app this way for scripts that replace it.
