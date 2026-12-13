---
default: patch
---

A busy app could take your keystrokes in an agent's menu while you typed in another app. Agent Screen now retries briefly when the menu does not answer. If the menu stays open past the deadline, Agent Screen drops the held key presses to keep them from choosing a menu command. Key releases and modifier changes still go through.
