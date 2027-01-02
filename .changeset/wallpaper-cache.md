---
default: patch
---

Agent displays no longer fill your disk with desktop pictures. Since 0.1.61, every new agent display got a picture of its own: Agent Screen kept the picture it drew, and macOS kept a 16 MB copy for its wallpaper, and neither was ever deleted. Displays with the same number and size now share one picture, so macOS stops adding a copy per display. Agent Screen also removes the pictures it drew once no display has used them for a week, or for a month when a later display could use them again. It checks a minute after it starts and then once a day. It never removes a picture you chose, and it keeps those that check finds in use on a connected screen. The copies macOS already made are not removed.
