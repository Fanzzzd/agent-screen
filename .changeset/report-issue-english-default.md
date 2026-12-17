---
default: patch
---

An agent chatting with you in another language could file an Agent Screen bug report in that language, which the English issue tracker could not match to earlier reports. `report_issue` now tells agents to write in English and rejects a report whose unquoted title, steps, expected or actual prose contains non-Latin letters (it cannot catch other Latin-script languages).
