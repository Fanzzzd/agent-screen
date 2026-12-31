---
default: patch
---

Agent Screen now bundles scrcpy-server 5.2 and Google's adb 37.0.3, up from 5.0.1 and 37.0.0. When an Android phone can't send any video data for 10 seconds, its server now ends the stream instead of waiting forever. Once Agent Screen sees that the stream ended, it shows screenshots and tries to reconnect. A picture that freezes for another reason may take longer to recover.
