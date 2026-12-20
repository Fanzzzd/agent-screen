---
default: minor
---

The Viewer batches keystrokes and combines trackpad gestures for connected phones. It skips extra screenshots during live video. You can reconnect a phone or open iPhone Mirroring from the Viewer.

- **Zero-setup Android, higher-quality `scrcpy`, and Unicode/Chinese typing:** `Agent Screen.app` bundles official `adb` (sharing any existing port-5037 daemon), upgrades `scrcpy` to 8 Mbps low-latency H.264 with zero-copy VideoToolbox decode, types Unicode and Chinese text directly over `scrcpy-server` clipboard paste with `ACK_CLIPBOARD` synchronization without `ADBKeyboard`, and adds one-click **Restart ADB** recovery.
- **Remote Android control over Tailscale and EraMesh.** Add Device detects Android peers and ADB forwards, shows whether they are online and saves remote ADB addresses. EraMesh System Proxy mode uses its local SOCKS5 proxy.
