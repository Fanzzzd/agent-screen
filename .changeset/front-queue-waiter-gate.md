---
default: patch
---

A key, click or text that waited for you to leave an app could still go in up to 10 minutes later, after the agent's call had stopped waiting. A Return the agent was about to cancel could be sent anyway. Such an action now runs only while a call of the agent waits for it. Auto and YOLO no longer bring it in once that call has answered.

- The agent repeats the action or calls `input_queue` with `wait` to wait again. An action asked for more than 10 minutes ago is not sent.
- Cancelling it with `input_queue` `withdraw` works up to the moment its input goes out. The answer comes once it is over and says whether it ran.
- If you take over the display just before it runs, nothing is sent.
- `input_queue` `wait` keeps to its `timeout_seconds` for these actions, 60 seconds by default. It used to stop at 30.
- "Let the agent continue" shows after 15 seconds instead of 30, while the agent still waits, and goes away when it stops waiting.
- When two calls wait for the same action, both hear how it ended.
