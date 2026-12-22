---
default: patch
---

An update that had downloaded and waited to be installed kept every newer version away. Restart to Update installed the older one, and the next restart asked again for the one after it. Agent Screen now looks for a newer version before it installs, and goes straight to the newest one.

- Restart to Update asks the update feed first. If a newer version is out, Agent Screen cancels the one that waited, downloads the newer one with Sparkle's progress window and restarts into it. Without a network, or when the feed doesn't answer within 2 seconds, it installs the version it has.
- An update that waits for your agents' displays to end is replaced in the background when a newer version comes out. The Update card then names the newer version.
- Restart Anyway, once you were told that agents' displays end, doesn't ask a second time after the newer version downloads. If an agent opens another display meanwhile, even in place of one that closed, the Update card asks again and nothing restarts.
- Switching from Nightly to Stable cancels a nightly that had downloaded. It used to install at the next quit. A Sparkle window that still offers a nightly closes. If the nightly is still downloading when you quit, Agent Screen ends the download first.
- Quitting while an older update is being cancelled waits until its installer is gone, and ends the installer after 3 seconds. The cancelled version doesn't install. If the installer can't be ended, Agent Screen stays open and your agents' displays stay as they are.
