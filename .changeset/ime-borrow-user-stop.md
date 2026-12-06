---
default: patch
---

Typing through your input method (`via_input_method`) now stops at your first key, click, scroll or pointer move. Before, in Ask mode and for a Protected App, it carried on for up to 10 s and your keys went into the agent's window. A call of 250 keys also finishes now, where it used to stop a few keys short. When typing stops early the agent is told the real reason: you touched your input, another app took keyboard focus, a password field took the keyboard, or the call ran out of time.
