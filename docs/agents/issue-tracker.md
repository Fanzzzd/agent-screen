# Issue tracker: GitHub

Issues and specs for this repo live as GitHub issues in the public repo `Fanzzzd/agent-screen` (remote `git@github-personal:Fanzzzd/agent-screen.git`). Use the `gh` CLI for all operations.

## Conventions

- **Create an issue**: `gh issue create --type Bug --title "..." --body "..."`. Use `Feature` or `Task` as appropriate. Use a heredoc for multi-line bodies.
- **Read an issue**: `gh issue view <number> --comments`.
- **List issues**: `gh issue list --state open --json number,title,body,labels,comments --jq '[.[] | {number, title, body, labels: [.labels[].name], comments: [.comments[].body]}]'` with `--label` / `--state` filters as needed.
- **Comment on an issue**: `gh issue comment <number> --body "..."`.
- **Apply / remove labels**: `gh issue edit <number> --add-label "..."` / `--remove-label "..."`. Only apply existing labels listed in `.github/labels.json`; see [`triage-labels.md`](triage-labels.md) for mutual exclusivity rules. Never create, rename, or delete labels during triage.
- **Set Issue Type**: `gh issue edit <number> --type Bug|Feature|Task` (or `--remove-type`).
- **Close**: `gh issue close <number> --reason completed --comment "..."`. Use `--reason "not planned"` for declined work or `--duplicate-of <original>` for duplicates. Remove any active triage state label.

**PRs as a request surface: no.** _(Set to `yes` if this repo treats external PRs as feature requests; `/triage` reads this flag.)_

GitHub shares one number space across issues and PRs, so a bare `#42` may be either: resolve with `gh pr view 42` and fall back to `gh issue view 42`.

## Multi-issue work (parent issues and dependencies)

For work broken into child tickets under a parent tracking issue, use GitHub's native primitives rather than custom labels:

- **Parent / child**: link child issues to a parent issue as GitHub sub-issues (`gh api` on the sub-issues endpoint), or list children in the parent body and put `Part of #<parent>` at the top of each child body. Note any category (such as research, prototype, or task) in the issue body or title, and set the Issue Type (`Task`, `Bug`, or `Feature`).
- **Blocking**: use GitHub's native issue dependencies (`gh api --method POST repos/Fanzzzd/agent-screen/issues/<child>/dependencies/blocked_by -F issue_id=<blocker-db-id>`, where `<blocker-db-id>` is the blocker's numeric database `id` from `gh api repos/Fanzzzd/agent-screen/issues/<n> --jq .id`, not `#number` or `node_id`). GitHub reports open blockers in `issue_dependencies_summary.blocked_by`. Fall back to a `Blocked by: #<n>, #<n>` line at the top of the child body where dependencies are unavailable.
- **Frontier query**: list open children of the parent issue, drop any with an open blocker, an assignee, or an active contributor claim comment, and take the first in parent order.
- **Claim**: `gh issue edit <n> --add-assignee @me` as the first write.
- **Resolve**: comment the outcome on `<n>`, remove any active triage state label, close `<n>`, and record the decision on the parent issue.
