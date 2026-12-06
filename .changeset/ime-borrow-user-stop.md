---
default: patch
---

Typing through your input method (`via_input_method`) now stops at your first key, click, scroll, trackpad gesture or pointer move, and refuses to run without the input observer (or without the armed hold in Auto and YOLO). Before, in Ask mode and for a Protected App, it carried on for up to 10 s and your keys went into the agent's window. Hand-back now restores and confirms your window even when it shares an app with the agent's window before replaying held keys. A call of 250 keys also finishes now, where it used to stop a few keys short. When typing stops early the agent is told the real reason (Stop, YOLO lock/sleep revocation, your input, observer loss, lost focus, secure input or the time limit) and whether your previous app was confirmed back in front.
