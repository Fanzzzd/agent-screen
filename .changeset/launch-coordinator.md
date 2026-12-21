---
default: patch
---

Unify app-launch state in a Launch Coordinator with typed outcomes (`launched`, `unsupported`, `requested_pending`, `timed_out`, `user_intervened`, and `failed`), request ownership, and bounded late-window correlation under ADR 0007.

Before, launch state was split across bundle-launch sets and ad-hoc watchers, distinct outcomes such as settle timeouts and user intervention collapsed into generic reasons, and late-arriving windows could lose track of request ownership or display lifetime boundaries. Now each launch registers a typed request with explicit outcome transitions, never evicts active requests from bounded settled history, surfaces structured `outcome`, `launch_id`, `pending_late_window`, and `intervention` fields on `launch_app` while keeping all existing fields intact, and rejects late-arriving windows whenever the user intervened, the display ended or was reused, or the late-window budget expired.
