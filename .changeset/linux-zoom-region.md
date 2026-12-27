---
default: patch
---

On Linux, a screenshot zoom `region` that is backwards or reaches outside the screenshot, such as `[100, 100, 50, 50]` or `[0, 0, 9999, 9999]`, now fails with an error that names the screenshot size. Before, it returned a tiny or wrongly cropped image as if it had worked, so an agent could act on a picture that was not what it asked for. This matches Mac.
