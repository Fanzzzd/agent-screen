---
default: minor
---

Android phones and emulators now stream live at up to 60 fps in Peek and the Viewer, instead of a new screenshot about every half second. Agent Screen bundles the scrcpy server, decodes the stream on your Mac's GPU, and sends taps, drags, scrolls, keys and plain text straight to the phone, so dragging and scrolling in the Viewer follow your pointer as you move. When the stream can't start, the picture falls back to screenshots and input to `adb`.
