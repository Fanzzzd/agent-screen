---
default: patch
---

Typing one character per `type` call into a web page that drops keys coming too fast no longer loses characters. Each call returned as soon as its character showed, so the next call's key could reach the page a few milliseconds later, and the page dropped it. The call still reported success, because the field already held the same letter elsewhere. Now a `type` call that comes right after another waits up to 25 ms before its first key. If the field already showed earlier typing, nothing is selected, and a key still never shows, the call fails and says what the field holds, as a longer call does. Keys within one call go out as fast as before.
