---
default: patch
---

An agent that works in two apps on its display no longer gets stuck on the one behind. Once it had clicked in one app, macOS ignored Agent Screen's request to bring the other app's window forward, so choosing from a pop-up menu there failed, and clicks were refused because another window covered them. The window now comes forward every time, and the app you are using stays in front.
