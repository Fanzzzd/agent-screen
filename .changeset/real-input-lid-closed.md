---
default: patch
---

In Auto or YOLO with the lid closed and no other screen on, an agent's `real_input` click waited 60 seconds and then reported only that nothing waited on it. Meanwhile Agent Screen kept trying to take your mouse about once a second. It still never uses your mouse without a screen to show the red glow on, but now it doesn't try, and it tells the agent the reason at once. When a real click times out for another reason, the agent now sees that reason too.
