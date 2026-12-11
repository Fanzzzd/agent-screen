---
default: patch
---

Agents can now search and pick in apps that show their search results only while they are in front, such as WeChat. Before, in Auto and YOLO, an agent's `real_input` click on the search box kept the app in front, but the first key it typed sent the app back behind your front app, and the app hid its results: no result showed and Return did nothing. Now keys and typed text keep the app in front while its pop-up is open, for 20 seconds after the last key and 60 seconds after the click at most, so the results show and the agent can choose one. A click, a scroll, Return, Escape or Tab with no pop-up left open, or your first touch of the mouse or keyboard, gives your front app back as before.
