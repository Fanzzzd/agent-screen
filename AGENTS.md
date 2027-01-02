# Repository Guidelines

`CLAUDE.md` is a symlink to this file. Edit only this one.

This file is for agents working on Agent Screen's code. `docs/agents/AGENTS.md` is a different file: the snippet users paste into their own projects so agents use Agent Screen's tools. `skills/agent-screen/SKILL.md` is that snippet with skill frontmatter on top. Edit the snippet, then copy it with `AGENTSCREEN_BLESS_SKILL=1 cargo test -p agent-screen-mcp --test skill`.

## Read before the task

| Task                                                      | Read                                                |
| --------------------------------------------------------- | --------------------------------------------------- |
| Anything that names a domain concept (display, Takeover…) | `CONTEXT.md`                                        |
| Which module owns a feature, and the core trade-offs      | `ARCHITECTURE.md`                                   |
| Building, tests, debug control methods, releases          | `docs/DEVELOPMENT.md`                               |
| User-visible behavior                                     | `README.md`, which describes it and changes with it |

## Constraints

- Agent Screen exists so agents never take the user's pointer, keyboard or focus. Agent input goes to the target process through SkyLight. The exceptions are the user-approved Input Queue and Keyboard Borrow, what the user's Autonomy Mode permits, Popup Hold, User Displays the user switched on (and `No restrictions`), the user's own pointer through the Viewer (Viewer Pointer Portal), and Phone Screens, which take no Mac input. Outside those exceptions, nothing in the app warps the cursor, activates an app, or raises a window on the user's screen to get a job done.
- Agent Screen ignores AeroSpace's closet display (vendor 0x4145, model 1) everywhere it lists displays (`mac::cg::is_closet`).
- UI copy: `t("English", "中文")` or `tf!(…)` at the call site, both languages every time. Text sent to agents and log lines are English only.
- Test-only control methods (`debugShow`, `debugTakeover`, …) sit behind `debug_methods()`. Give every new UI surface a `debugShow` entry so scripts can drive it without a real click. List each new method in `debug_gate::METHODS`, and each new surface in its preview or consent list, with its reach; an unlisted one answers only on `e2e`.
- App state is a `Record` in `crates/store`; add no JSON state file. Settings that grant agents more are sealed, and no CLI or debug method outside the `e2e` instance writes them.

## Docs and comments

- Encode a recurring rule in a type, lint, test or `.github/scripts/` check, and delete the prose it replaces.
- Add no `docs/adr/` files. A hard-to-reverse system choice gets one row in `ARCHITECTURE.md`'s Core trade-offs table.
- Comment only public API contracts, lint suppressions, and external platform, vendor or OS constraints we cannot reshape. When our own code surprises, rename, retype or test it instead.
- Write comments in the present tense so they make sense without the diff: no conversation history, iteration chronology or "used to".

## Testing on this Mac

The developer's Agent Screen, AeroSpace and apps are running while you work.

- Run scripts beside the user's app with `AGENTSCREEN_INSTANCE=e2e`. It is a separate instance with its own socket and displays.
- The e2e instance keeps its own Autonomy Mode. Never change the default instance's mode from a test, and never put the installed app into Auto or YOLO to try something: use the e2e instance and `debugActivity`.
- `autoinput`, `autofront` and `yoloinput` move the real pointer, and `yoloinput` holds the keyboard for up to 3 s at a time. They ask on the user's screen and start when the user clicks Start or leaves the Mac unused for 60 s; set `E2E_NOW=1` only when the user already said yes to that run. Never lock the Mac to test the lock rule: use the e2e instance's `debugActivity`.
- `cargo e2e run` moves the real pointer. Run it only when the user is away or asks for it.
- TextEdit, Safari and Preview may be the user's. The scripts skip when they are running; don't work around that. Quit Calculator after a script that opens it.
- Don't move the user's windows and don't switch their AeroSpace workspace. If you do, put it back and say so.
- Run one workspace build at a time, at low priority and with 8 jobs: `lockf -k /tmp/agent-screen-build.lock nice -n 10 cargo clippy --workspace --all-targets -j 8`. Two jobs behind that lock leave most cores idle while every other agent waits. Below 12 GB of free disk, build nothing.
- Create virtual displays sparingly, one at a time, and never from several agents at once. Each new display makes WindowServer and ColorSync reconfigure; dozens in a few hours once froze the machine.
- `apps/macos/scripts/install.sh` replaces the installed app and ends its Agent Displays, including other agents' displays. Check before running it.

## Checks

Before committing, run what CI runs: `pnpm check` and `pnpm check:tools`. Their checks enforce file length, layering, lints and doc links; read a failing check's message rather than a copy of its rule here.

The test scripts are Rust too, in `tests/e2e` (see `docs/DEVELOPMENT.md`, Test). Clippy covers them; CI doesn't run them, since they need a Mac with the app's grants. For a change under `apps/macos` or `crates`, run `AGENTSCREEN_INSTANCE=e2e cargo suite --changed` and say which scripts ran.

## Delivery

- A change users will notice gets a changeset, `.changeset/<slug>.md`, written for users: front matter `default: patch`, `minor` or `major`, then what users saw before and what happens now (see `docs/DEVELOPMENT.md`, Release). A pull request that changes the shipped sources (`src/`, `resources/`, `assets/` or `native/`) of `apps/{macos,linux,windows}` or `crates/{mcp,model,store,ui,colorsync}` without one needs `- [x] Not needed` checked in its description.
- Commits follow Conventional Commits: `type(scope): summary`, at most 72 characters, imperative, lowercase after the colon, no period. The body, wrapped at 72, says what changed for users and why. A footer `Fixes #N` closes an issue. Types and scopes are in `CONTRIBUTING.md`.
- Pull requests merge by squash. The commit on `main` takes its subject from the title and its body from the branch's commit messages, so the title and every commit follow the same rule (CI checks the title).
- A pull request that changes `apps/{macos,linux,windows}/{src/ui,assets}`, `apps/macos/resources/{AppIcon.icon/**,AppIcon.icns,Assets.car}`, or `crates/ui/{src,assets}` shows the change in its description: a `| Surface | Before | After |` table with a row per changed surface. Write the table into a body file with `![before](./before.png)` references and run `gh pr edit <number> --body-file body.md --attach ./before.png --attach ./after.png`. Write `new` under Before for a new surface. When nothing on screen changed, add a line `Visual-exempt: <reason>` instead.
- knope ignores commit messages: versions and the changelog come from changesets only.
- A new test script gets an entry in `tests/e2e/src/manifest.rs` and a line under its first area in `docs/DEVELOPMENT.md`'s test list. A new or renamed debug surface goes in its `debugShow` list.

## Issues

Issues live in GitHub Issues of the public repo `Fanzzzd/agent-screen`, via the `gh` CLI: see `docs/agents/issue-tracker.md`.

- Use GitHub Issue Types for `Bug`, `Feature` and `Task`.
- Apply only existing labels listed in `.github/labels.json`.
- Never create, rename or delete labels during triage.
- Propose taxonomy changes through a pull request.
- See `docs/agents/triage-labels.md` for triage transitions.
