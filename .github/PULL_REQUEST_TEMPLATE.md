<!-- From a fork, keep "Allow edits by maintainers" checked. The maintainer
may push a small fix to your branch to land it, and it still merges as yours. -->

## What and why

What changes for users, and why.

Fixes #

## How I checked it

- [ ] `pnpm check` passes
- Repro before the fix (command and the end of its output):
- Repro after the fix:
- e2e scripts run, with `AGENTSCREEN_INSTANCE=e2e`:

## Changeset

<!-- Required for changes under src/, resources/, assets/ or native/ of
apps/{macos,linux,windows} or crates/{mcp,model,store,ui,colorsync}. -->

- [ ] Added as `.changeset/<slug>.md` (`default: patch`, `minor` or `major`), written for users
- [ ] Not needed: users won't notice this change

## Growth

<!-- Only when the change adds over 1,000 net source lines: which existing path
you considered, and why it can't carry this. Otherwise delete this section.
Growth: ... -->

## Before and after

<!-- A change under apps/{macos,linux,windows}/{src/ui,assets},
apps/macos/resources/{AppIcon.icon/**,AppIcon.icns,Assets.car}, or
crates/ui/{src,assets} needs a row per surface you changed. Drag each PNG into
its cell, or attach it with
`gh pr edit <number> --body-file body.md --attach before.png --attach after.png`.
Write new under Before for a surface that didn't exist. Delete this section
when no UI file changed. -->

<!-- visual:begin -->
| Surface | Before | After |
| --- | --- | --- |
| <!-- e.g. Settings · Autonomy --> | <!-- Before screenshot or `new` --> | <!-- After screenshot --> |
<!-- visual:end -->

<!-- When the UI code changed but nothing on screen did, replace the table with
a line like this one, outside the comment:
Visual-exempt: moves the Viewer's hit testing into a helper, no pixels change -->
