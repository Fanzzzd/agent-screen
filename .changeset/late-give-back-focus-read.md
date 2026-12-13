---
default: patch
---

When an agent's input brought an app to the front while Agent Screen was busy, the app could keep the front and take the keys you typed, though its focused window was on an Agent Display. Agent Screen skipped the app's focused window when it got to the check half a second late. It now always reads that window once, and gives the front back to your app.
