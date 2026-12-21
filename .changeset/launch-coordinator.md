---
default: patch
---

Unify macOS app-launch tracking in an OS-free Launch Coordinator with typed outcomes (`launched`, `unsupported`, `requested_pending`, `timed_out`, `user_intervened`, and `failed`), request ownership, and bounded settled history.

Before, macOS launch state was split across separate bundle-launch sets and ad-hoc watchers, settle timeouts and user interventions collapsed into generic reasons, and late-arriving windows could bypass display lifetime, process-identity, or intervention boundaries. Now each macOS launch registers a typed request bound to its original display lifetime and live process identity, holds its bundle serialization slot until execution stops or drops, gates catches and exact-window late placement on ADR 0007 ownership and revocable coordinator authorization, and surfaces structured `outcome`, `launch_id`, `pending_late_window`, and `intervention` fields on `launch_app` (with typed `outcome` reporting on Linux and Phone launches as well) while keeping all existing fields intact.
