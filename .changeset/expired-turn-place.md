---
default: patch
---

When an agent session asks again for a window another session holds, more than 120 seconds after its last wait for it ended, it now joins the line as a new arrival. Before, it could keep its old place and the time it had been away counted as waiting, so a long task could go ahead of another session's short visit to the window. Thanks to @timerring for the report.
