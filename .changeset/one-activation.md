---
default: patch
---

Clicks and typing reach background apps the first time. In an app with several windows, the first click on another window was often lost, and some Electron apps ignored clicks after you switched apps. Agent Screen now prepares every app the same way, without the extra click on the window's title bar it sent before.
