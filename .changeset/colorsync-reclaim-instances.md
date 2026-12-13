---
default: patch
---

A second Agent Screen instance, such as a test instance or another install, no longer drops the ColorSync record of a display the first one just made and released. Before, when the first instance's save of that display's identity waited on a busy disk or another instance's write, the second instance's cleanup ran without it, and macOS made the record again, in all 39 languages, the next time that display came back. Now a new display's identity holds every instance's cleanup back until it is saved, and a display made while a cleanup runs waits for it, usually a second or two.
