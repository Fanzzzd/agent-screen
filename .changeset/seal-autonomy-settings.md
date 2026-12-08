---
default: patch
---

Your Autonomy Mode is now sealed with a key Agent Screen keeps in your login keychain. Before, any process running as you, an agent's shell included, could edit the saved setting and start the next launch in Auto with No restrictions on. Now a setting changed outside Agent Screen, or an older copy put back, loads as Ask with Allow agents on your screens and No restrictions off, and Settings says it was reset. Because settings saved by earlier versions carry no seal, Auto, Allow agents on your screens and No restrictions turn off once after this update; turn them on again in Settings. Release builds also stop answering the test control methods that stand in for your clicks, even with `AGENTSCREEN_DEBUG=1`, and an Input Queue click or drag never lands on Agent Screen's own windows.
