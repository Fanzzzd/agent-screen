---
default: patch
---

`act_on_element` with `result: "none"` previously read the window's accessibility tree after acting and updated the cached change baseline, and `result: "changes"` still captured a window screenshot on every call. `result: "none"` now settles the display without reading the tree or altering change baselines, and `result: "changes"` returns accessibility diffs without forcing screenshots.

`wait_for_control` now carries the wait's remaining timeout budget into Done Signal display looks instead of resetting to a full 3-second look limit near expiry. `report_issue` also tracks GitHub issue search and latest-release lookups with distinct outcomes so a release lookup failure neither masks an open duplicate nor mislabels a closed issue as a regression.
