---
default: minor
---

Agents can now see and operate a phone connected to your Mac, without touching your Mac's pointer or keyboard: an Android device or emulator over ADB, an iPhone over USB through WebDriverAgent, an iPhone through iPhone Mirroring, or a booted Xcode iOS Simulator. An agent attaches with `use_display` and `phone`, then taps, long-presses, swipes, types, presses phone keys, reads the screen's elements and opens apps with `computer`, `get_window_state`, `act_on_element` and `launch_app`, the tools it already uses on a display. In Ask, the menu bar card asks you before an agent attaches to a phone. Connected phones appear live in Peek and open in the Viewer, where your taps, swipes, scrolls, keys, Home and Back, and the side keys for mute, volume and power go straight to the phone and take it over until you press Let … Continue.
