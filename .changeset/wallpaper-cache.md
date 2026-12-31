---
default: patch
---

Agent displays no longer fill your disk. Since 0.1.61, macOS kept another 16 MB picture for every agent display that was made and never deleted it. Displays with the same number now share one picture. To get the space back, quit Agent Screen and delete `~/Library/Containers/com.apple.wallpaper.agent/Data/Library/Caches/com.apple.wallpaper.caches`; macOS makes what it needs again.
