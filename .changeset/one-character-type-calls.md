---
default: patch
---

Typing one character per `type` call into a web page that drops keys coming too fast no longer loses characters. Each call returned as soon as its character showed, so the next call's key could reach the page a few milliseconds later, and the page dropped it while the call reported success. Now a `type` call that comes right after another key waits up to 25 ms before its first key.
