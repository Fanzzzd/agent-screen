---
default: patch
---

Agent Screen now bundles scrcpy-server 5.2 and Google's adb 37.0.3, up from 5.0.1 and 37.0.0. When an Android phone's video connection stalls for 10 seconds, the server on the phone now ends the stream, and Agent Screen shows screenshots until it reconnects. Before, the server could wait forever.
