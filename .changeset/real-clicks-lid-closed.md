---
default: patch
---

With the lid closed and no other screen connected, agents could not make real clicks at all, even in YOLO on an unlocked Mac: the red glow had no screen of yours to show on. Now the glow shows on every Agent Display instead, where someone watching over a remote desktop can see it, and real left and right clicks, menus and drags on an Agent Display work. Your pointer and front app come back afterwards. Opening the lid, or any display coming, going or changing, ends what runs. `⌃⌥⌘.` still stops it at once; the Input Bar doesn't show, as it has no screen of yours to sit on. A locked Mac or sleeping displays still allow no real input.

Real input on your own screens now also waits, for up to 1.5 seconds, while the red glow follows a display change, and stops if it can't. When a display change ends a grant, your pointer and front app no longer go back over what you do meanwhile.
