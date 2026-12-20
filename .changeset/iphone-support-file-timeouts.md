---
default: patch
---

USB setup could wait indefinitely when an iPhone stopped responding during a developer image update. Agent Screen now checks that the phone is unlocked before removing the existing image and lets you retry if the phone stops responding.
