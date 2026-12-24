# Contributing to Agent Screen

Agent Screen gives each AI agent a virtual display of its own on a Mac. The agent clicks and types there through an MCP server, while the user's pointer, keyboard and windows stay with the user.

## Where to talk

Use [GitHub Issues](https://github.com/Fanzzzd/agent-screen/issues) for bugs and feature requests, and [Discussions](https://github.com/Fanzzzd/agent-screen/discussions) for questions and ideas that aren't a concrete change yet. Open an issue before a large change, so we agree on the behavior before you write it. Report a vulnerability privately, as [SECURITY.md](SECURITY.md) says, and not in an issue.

For a bug report or a fix-verification report, follow [Reporting bugs](docs/REPORTING_BUGS.md). Keep the failing session's diagnostics and the reproduction result.

- Anyone can take a `ready-for-agent` issue. Look for `good first issue` if you're new here.
- To claim an unassigned issue, leave a comment saying you'll work on it.
- `needs-triage` means a maintainer hasn't reviewed the issue yet.
- `needs-info` means the reporter has a question to answer in the comments.

## Build and check

Agent Screen builds on a Mac with macOS 26's SDK. The toolchain is pinned in `rust-toolchain.toml`. [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) has the layout, the build and every test script.

```sh
pnpm install
pnpm check                          # what CI runs: cargo fmt, clippy -D warnings, cargo test
apps/macos/scripts/bundle.sh        # target/Agent Screen Dev.app, a debug bundle
```

Without Node, run the same checks with cargo:

```sh
cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

The debug bundle is a separate app, Agent Screen Dev, with its own privacy grants and control socket, so it runs beside an installed Agent Screen.

The end-to-end scripts in `tests/e2e` drive the real app. They need a Mac where the debug app has Screen Recording and Accessibility, so CI doesn't run them. Run them beside your own Agent Screen with a separate instance:

```sh
AGENTSCREEN_INSTANCE=e2e cargo e2e robust
```

Every script shows a countdown sign on your main screen before it starts. Orange with "don't touch the mouse or keyboard" means the script uses your pointer, keyboard or screen, so keep your hands off until it ends. Blue means it stays on its own displays. `cargo e2e run` moves the real pointer and restarts the installed app, so run it when you can step away. Most scripts create virtual displays, and every new display makes macOS reconfigure all of them. Run scripts one at a time and don't loop them.

## Rules the code keeps

- Agent Screen exists so agents never take the user's pointer, keyboard or focus. Agent input goes to the target process through SkyLight. The exceptions are the user-approved Input Queue and Keyboard Borrow, what the user's Autonomy Mode permits, Popup Hold, User Displays the user switched on (and `No restrictions`), the user's own pointer through the Viewer (Viewer Pointer Portal), and Phone Screens, which take no Mac input. Outside those, nothing may warp the cursor, activate an app or raise a window on the user's screen to get a job done.
- A hard-to-reverse system choice gets one row in [ARCHITECTURE.md](ARCHITECTURE.md)'s Core trade-offs table, changed in the same pull request. A constraint from macOS or another vendor goes in a comment beside the code it shapes. There is no `docs/adr/`.
- `crates/model` holds domain rules with no OS calls. Put a rule there when it can be tested without macOS, and test it there.
- UI copy is in both languages at the call site: `t("English", "中文")` or `tf!(…)`. Text sent to agents and log lines are English only.
- Every new UI surface gets a `debugShow` entry behind `debug_methods()`, so scripts can drive it without a real click. List it in docs/DEVELOPMENT.md. A new test script gets a line there too.
- [CONTEXT.md](CONTEXT.md) names the domain concepts: display, Takeover, Handover and the rest. Use those names in code, issues and pull requests.
- [README.md](README.md) describes what users see. A change to that behavior updates it.

## Commits and pull requests

Pull requests merge by squash. The commit on `main` takes its subject from the pull request's title (from the one commit's subject when the branch has one) and its body from the messages of the branch's commits. The description stays on GitHub and never enters the history, so screenshots and checklists belong there. Titles and commit messages follow [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/):

```
fix(mcp): keep a placed window on the display

place_window answered before the app moved the window back, so the
agent's next screenshot showed an empty display. It now waits until the
window has stayed on the display.

Fixes #123
```

- The subject reads `type(scope): summary`, at most 72 characters. Write the summary in the imperative and start it in lowercase, unless it starts with the name Agent Screen. It has no period.
- Types: `feat`, `fix`, `perf`, `refactor`, `test`, `docs`, `build`, `ci`, `chore`, `revert`.
- Scopes, optional: `app` (apps/macos), `mcp` (crates/mcp), `model` (crates/model), `store` (crates/store), `colorsync` (crates/colorsync), `e2e` (tests/e2e), `website` (apps/website), `docs`, `release`.
- The body wraps at 72 characters. It says what changed for users and why.
- A footer `Fixes #N` closes the issue.
- A breaking change to the control socket's protocol or to an MCP tool's schema gets `!` after the type or scope, as in `feat(mcp)!: rename place_window's frame arguments`, and a `BREAKING CHANGE:` footer that says what callers must change.

CI checks the title on every pull request. The branch's commit messages become the squash commit's body, so write them in the same form. The maintainer may tidy the message when merging.

From a fork, keep **Allow edits by maintainers** checked on your pull request. When a small fix is all that stands between it and a merge, the maintainer may push it to your branch, and the pull request still merges as yours. Only you can set the box, and GitHub offers it only on a fork in your personal account, so open the pull request from a personal fork rather than an organization's. See [Allowing changes to a pull request branch created from a fork](https://docs.github.com/en/pull-requests/how-tos/work-with-forks/allowing-changes-to-a-pull-request-branch-created-from-a-fork).

The pull request template asks what changed and why, how you checked it, and whether it has a changeset. For a bug fix, show the repro failing before the fix and passing after it, with the command and the end of its output. Name the e2e scripts you ran.

### Before and after

A pull request that changes `apps/{macos,linux,windows}/{src/ui,assets}`, `apps/macos/resources/{AppIcon.icon/**,AppIcon.icns,Assets.car}`, or `crates/ui/{src,assets}` shows the change. Fill in the template's table with a row per surface you changed:

```markdown
| Surface | Before | After |
| --- | --- | --- |
| Settings · Autonomy | ![before](./before.png) | ![after](./after.png) |
```

- In the browser, drag each PNG into its cell. GitHub uploads it and writes the link.
- From a shell, as agents do, write the description into `body.md` with references like the ones above and run `gh pr edit <number> --body-file body.md --attach ./before.png --attach ./after.png`. gh uploads the files and points the references at them.
- For a surface that didn't exist, write `new` under Before.
- When the UI code changed but nothing on screen did, replace the table with a line that says why, at least 10 characters: `Visual-exempt: moves the Viewer's hit testing into a helper, no pixels change`.

The PR evidence workflow checks the description. Screenshots count only when GitHub hosts them, and Before and After must be different images. A table or line inside an HTML comment or a code block doesn't count. Editing the description runs the check again.

### Growth

A pull request that adds over 1,000 net source lines, tests included, says why on a line of its description, at least 40 characters: `Growth: <which existing path you considered, and why it can't carry this>`. Extending a path or replacing it in the same pull request keeps the count down. `.github/scripts/check-pr-growth.sh` checks it.

## Changesets

A change users will notice comes with a changeset: a file `.changeset/<slug>.md` that names the change type and says, for users, what they saw before and what happens now.

```markdown
---
default: patch
---

place_window now waits until the window has stayed on the display, so the next screenshot shows it.
```

`default` is knope's package name and takes `patch`, `minor` or `major`. Write the file by hand, or run `knope document-change`, which asks for the same. [knope](https://knope.tech) builds the version and `CHANGELOG.md` from changesets only and reads no commit messages.

Tests, refactors and docs need none. When a pull request changes the shipped sources (`src/`, `resources/`, `assets/` or `native/` of `apps/{macos,linux,windows}` or `crates/{mcp,model,store,ui,colorsync}`) and users won't notice, check `- [x] Not needed` in the description. CI fails a pull request that has neither, and checks every changeset's front matter. Release steps are in docs/DEVELOPMENT.md, Release.

## Review and merge

The maintainer reviews every pull request. CI must pass: formatting, clippy, unit tests, the macOS 15 start check, the title check, and the Before and after and changeset checks. Until branch protection or a ruleset on `main` requires them, the checks are maintainer policy: the maintainer merges only when they pass. `.github/CODEOWNERS` requests the maintainer's review on changes to `/.github/` and the other paths it lists. `pr-evidence.yml` runs on `pull_request`, with a read-only token and no secrets, and runs the checker scripts from the base commit, so a pull request's own edits to them don't judge it. The maintainer squash merges, and the branch is deleted after the merge.

## Pull requests written with AI

Pull requests written with an AI agent are welcome. They meet the same bar as any other: you have read the diff, the checks pass, and the repro or e2e output in the description is from a real run. `AGENTS.md` holds the rules agents follow in this repo.

## License

Agent Screen is MIT licensed. Your contribution is licensed the same way.
