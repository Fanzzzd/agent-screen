---
default: patch
---

Agent Screen no longer runs Xcode's `simctl` every few seconds to look for iOS Simulators. It asks again when a simulator starts or stops, and at most once a minute while one runs.
