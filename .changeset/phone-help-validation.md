---
default: patch
---

Phone `request_help` and `answer_help` now enforce the same parameter validation as desktop displays. Before, a phone `request_help` accepted arbitrary step lists without the 5-step / length checks and a phone `answer_help` accepted calls without `user_instruction`; now both run through the shared control wire decoders so malformed steps and missing or overlong user instructions fail cleanly with `invalid`.
