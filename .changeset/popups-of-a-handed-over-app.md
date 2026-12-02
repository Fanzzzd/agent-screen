---
default: patch
---

Pop-ups of an app that draws its own, such as WeChat's profile card and its "more" menu, now work for an agent in Auto and YOLO. When an agent's click with your mouse opens such a pop-up, Agent Screen keeps that app in front, with the red glow on, until the agent's next action, until the pop-up closes, until you touch the mouse or keyboard, or for 20 seconds at most. Before, your front app came back at once, the pop-up closed, and the agent's next click landed on the window under it. A click or drag aimed at a pop-up that has closed since the agent's last screenshot is now refused and nothing is sent. When an app closes a pop-up because it is in the background, the agent is told to open it with your mouse instead.
