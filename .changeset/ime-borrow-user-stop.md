---
default: patch
---

Typing through your input method (`via_input_method`) now stops at your first key, click, scroll, trackpad gesture, tablet event or pointer move, and refuses to run without the input observer (or without an active armed hold in Auto and YOLO). Before, in Ask mode and for a Protected App, it carried on for up to 10 s and your keys went into the agent's window. Focus checks now require the exact target window, switching Autonomy Mode or losing the armed hold stops the borrow immediately, an input-source switch timeout fails instead of typing under the wrong source, and hand-back confirms your front app, global keyboard focus and window (even in the same app) before replaying held keys. A call of 250 keys also finishes now, where it used to stop a few keys short. When typing stops early the agent is told the real reason and whether your previous app was confirmed back in front.
