---
default: patch
---

On Windows, agents read pages in Edge and other Chromium apps much faster. A page with 400 elements that took about a second now takes about a tenth of one. The same read before each click on an element and after each edit is shorter too. A page that changes while it is read also no longer comes back with most of it missing.
