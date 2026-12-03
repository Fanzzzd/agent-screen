---
default: patch
---

Agents can now get a display while your MacBook's lid is closed and no external screen is connected, for example while you run sessions from your phone. Before, every `create_display` failed with "could not create a virtual display at a verified safe position": with only AeroSpace's hidden closet display online, Agent Screen found no screen of yours to place the display beside. It now places it beside the spot your main display returns to, on the side you picked in Settings, so the display stays out of your way when you open the lid and nothing moves then.
