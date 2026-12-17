# Issue Types and Triage Labels

The allowlist in [`.github/labels.json`](../../.github/labels.json) is the sole source of truth for labels in `Fanzzzd/agent-screen`. `.github/scripts/check-labels.sh` checks that every issue form only references listed labels and valid Issue Types, and `.github/workflows/check-labels.yml` flags any drift against live GitHub labels.

## Issue Types

Use GitHub's native Issue Types for kind instead of labels:

| Issue Type | When to use |
| --- | --- |
| `Bug` | Broken behavior, regressions, crashes, or reliability defects |
| `Feature` | New capabilities or behavior improvements |
| `Task` | Refactors, docs, chores, or engineering follow-ups |

Leave the Issue Type empty on non-work meta issues (for example, pinned guides).

## Allowed labels

### Triage states (mutually exclusive; none is valid)

| Label | Meaning |
| --- | --- |
| `needs-triage` | Awaiting maintainer review |
| `needs-info` | Waiting for the reporter to answer a maintainer's question |
| `ready-for-agent` | Ready for implementation by a contributor or an AI agent |

Keep at most one triage state label on an open issue. Remove active triage state labels when closing an issue. When you apply `needs-info`, leave a comment asking for the missing details. When the reporter replies, replace `needs-info` with `needs-triage`.

### Independent and automation labels

| Label | Meaning |
| --- | --- |
| `good first issue` | Suitable for a first-time contributor (independent of triage state) |
| `dependencies` | Managed by Dependabot for dependency update PRs |
| `github_actions` | Managed by Dependabot for GitHub Actions update PRs |
| `rust` | Managed by Dependabot for Rust dependency update PRs |

## Standard GitHub actions instead of extra labels

- **Human-owned work**: assign the issue to the person taking it. Note any manual steps in the body.
- **Won't fix / out of scope**: close with reason `Not planned` and explain why.
- **Duplicate**: close as duplicate using GitHub's native duplicate link.
- **Questions / support**: redirect to Discussions Q&A and close.
- **Invalid / unactionable**: close with a short explanation.

## Changing the taxonomy

Never create, rename, or delete labels during issue triage. Propose taxonomy changes by editing `.github/labels.json` in a pull request, then sync GitHub after merge.
