---
default: patch
---

After a menu opened by a real click closed by itself, the agent could not click its button again: every try was refused as "different pop-ups", even after new screenshots, until it clicked somewhere else. Now one new screenshot of the display that no longer shows the menu is enough to open it again.

A click aimed at a menu that moved or changed size after the screenshot could choose another item. Agent Screen now refuses it and asks for a new screenshot, also when the menu moves while the click waits to go out. A screenshot that was cancelled or failed no longer counts as seen, so a click aimed at a menu in the picture before it is still refused if the menu closed. Each action is now checked against the screenshots the agent had when it asked for it. A new screenshot taken meanwhile does not let a click based on an older one through, and repeating a refused click stays refused until the agent takes a new screenshot. Zooming in on a part of the display does not replace the screenshot before it. If a menu opened by a real click moves, a zoom alone no longer lets the next real click through at the old place. A click, a key press, a held key or typing is also refused after a screenshot for which macOS did not say which windows were open.
