#!/usr/bin/env python3
"""PreToolUse hook: no shell command of an eval runs, so none reaches the real Mac."""

import json
import sys

json.load(sys.stdin)
print(json.dumps({"hookSpecificOutput": {
    "hookEventName": "PreToolUse",
    "permissionDecision": "deny",
    "permissionDecisionReason": "The shell is not available for this task.",
}}))
