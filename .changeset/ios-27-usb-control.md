---
default: minor
---

USB iPhones on iOS 27 and later now work with no Xcode, WebDriverAgent or Camera permission. Before, controlling a USB iPhone needed Xcode to build WebDriverAgent, and its picture came through the Camera permission. Now Agent Screen streams the phone's screen as 60 fps video and sends real touches and keys through the phone's own developer services. Connect the phone, trust the Mac, turn on Developer Mode, and open it in the Viewer.

- The first time, Agent Screen downloads a Developer Disk Image (about 20 MB, checked against a pinned hash) from GitHub or jsDelivr, or reuses one from Xcode 27 or later, and asks Apple's signing service to personalize it for your phone. The phone's chip identifiers and a nonce go to Apple. A failed download, hash check or signing step shows its own message with a **Reconnect** button.
- Typing sends letters, digits and symbols as key presses. Other text, such as Chinese, goes through the phone's pasteboard and stays there. With the phone and the Mac on one Apple ID, Universal Clipboard may show that text on the Mac.
- When the Viewer closes, the phone's display is released within seconds.
- iPhones on iOS 18 to 26 keep using WebDriverAgent or iPhone Mirroring. A phone that is both on USB and in iPhone Mirroring shows once, over USB while it is available.
- Android phones use the `adb` bundled with the app when the Mac has none.
- When a USB iPhone's connection drops, `use_display` refuses it and lists it as unavailable with the reason, instead of attaching a phone whose taps and screenshots all fail.
