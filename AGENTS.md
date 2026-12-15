# Repository Guidelines

`CLAUDE.md` is a symlink to this file. Edit only this one.

This file is for agents working on Agent Screen's code. `docs/agents/AGENTS.md` is a different file: the snippet users paste into their own projects so agents use Agent Screen's tools. `skills/agent-screen/SKILL.md` is that snippet with skill frontmatter on top. Edit the snippet, then copy it with `AGENTSCREEN_BLESS_SKILL=1 cargo test -p agent-screen-mcp --test skill`.

## Read before the task

| Task                                                      | Read                                                |
| --------------------------------------------------------- | --------------------------------------------------- |
| Anything that names a domain concept (display, Takeover…) | `CONTEXT.md`                                        |
| Finding which folder/module owns a feature                | `ARCHITECTURE.md`                                   |
| Input, display lifecycle, window ownership, AeroSpace     | the matching ADR in `docs/adr/`                     |
| Building, tests, debug control methods, releases          | `docs/DEVELOPMENT.md`                               |
| User-visible behavior                                     | `README.md`, which describes it and changes with it |

## Constraints

- Agent Screen exists so agents never take the user's pointer, keyboard or focus. Agent input goes to the target process through SkyLight (ADR 0001). The exceptions are the user-approved Input Queue and Keyboard Borrow (ADR 0013, ADR 0008) what the user's Autonomy Mode permits (ADR 0025), and User Displays the user switched on (ADR 0032). Outside those exceptions, nothing in the app warps the cursor, activates an app, or raises a window on the user's screen to get a job done.
- Displays are addressed by the handle `create_display` or `use_display` returns (ADR 0002, ADR 0032, ADR 0033). The control socket's NDJSON protocol is the contract between `AgentScreen mcp` and the app (ADR 0005).
- `crates/model` holds domain rules with no OS calls (enforced by `#![forbid(unsafe_code)]`, `#![cfg_attr(not(test), no_std)]` behind the single private `std` facade `crates/model/src/host.rs`, `crates/model/clippy.toml`, `.github/scripts/check-architecture.py`, `.github/scripts/test-model-isolation.sh`, and Linux CI). Put a rule there when it can be tested without macOS.
- A display ends in review, and a Takeover ends only when the user hands control back (ADR 0004), or when the agent ends it after a checked Done Signal (ADR 0027). A new window belongs to the agent only under ADR 0007's rule.
- Agent Screen ignores AeroSpace's closet display (vendor 0x4145, model 1) everywhere it lists displays (`mac::cg::is_closet`).
- UI copy: `t("English", "中文")` or `tf!(…)` at the call site, both languages every time. Text sent to agents and log lines are English only.
- Test-only control methods (`debugShow`, `debugTakeover`, …) sit behind `debug_methods()`. Give every new UI surface a `debugShow` entry so scripts can drive it without a real click. List each new method in `debug_gate::METHODS`, and each new surface in its preview or consent list, with its reach (ADR 0036); an unlisted one answers only on `e2e`.
- App state is a `Record` in `crates/store` (ADR 0035); add no JSON state file. Settings that grant agents more are sealed (ADR 0036), and no CLI or debug method outside the `e2e` instance writes them.
- Source files outside `vendor/` must stay at or below 800 lines, enforced by `.github/scripts/check-file-lines.py` (with `rustfmt.toml`, `clippy.toml`, and `[workspace.lints]` at the repo root). Use `#[expect(..., reason = "...")]` instead of bare `#[allow(...)]` for justified lint suppressions. Split growing files along `CONTEXT.md` domain seams rather than slicing mechanically by line count, and extract large `#[cfg(test)]` suites into dedicated test modules. Never add entries to or raise budgets in `.github/scripts/file-lines-ratchet.txt`; after shrinking or finishing a ratcheted file, run `.github/scripts/check-file-lines.py --tighten`.
- Workspace lints (`[workspace.lints]` in `Cargo.toml`) deny `unreachable_pub`, `unused_qualifications`, `clippy::pedantic` (minus uv's 11 high-noise allows), `unwrap_used`, `let_underscore_must_use`, `undocumented_unsafe_blocks`, `print_*`, `use_self`, `too_many_lines`, `cognitive_complexity`, and slow-path/correctness guards across every crate. Future lint migrations can stage flags in `RATCHET_FLAGS` of `.github/scripts/check-lint-ratchet.py` with budgets in `.config/lint-ratchet.txt` (currently empty); never add entries or raise counts for existing lints.
- Layering is checked by `.github/scripts/check-architecture.py`: workspace crates depend only along `CRATE_DEPS` (`model` has no internal deps and takes no OS/IO/runtime crates; `model`, `store`, `mcp` take no macOS binding crate), and inside `apps/macos/src` a lower layer never names a higher one (`mac/` and `phone/` name no `control`/`core`/`ui`, `core` names no `ui`/`control`, production `control` names no `ui`; only `control/debug` may reach `ui`). `.config/architecture-ratchet.txt` is empty; invert any new upward dependency (callback, event, or lower-layer type) rather than adding an entry.

## Testing on this Mac

The developer's Agent Screen, AeroSpace and apps are running while you work.

- Run scripts beside the user's app with `AGENTSCREEN_INSTANCE=e2e`. It is a separate instance with its own socket and displays.
- The e2e instance keeps its own Autonomy Mode. Never change the default instance's mode from a test, and never put the installed app into Auto or YOLO to try something: use the e2e instance and `debugActivity`.
- `autoinput`, `autofront` and `yoloinput` move the real pointer, and `yoloinput` holds the keyboard for up to 3 s at a time. Run them only when the user is away or asks. Never lock the Mac to test the lock rule: use the e2e instance's `debugActivity`.
- `cargo e2e run` moves the real pointer. Run it only when the user is away or asks for it.
- TextEdit, Safari and Preview may be the user's. The scripts skip when they are running; don't work around that. Quit Calculator after a script that opens it.
- Don't move the user's windows and don't switch their AeroSpace workspace. If you do, put it back and say so.
- Create virtual displays sparingly, one at a time, and never from several agents at once. Each new display makes WindowServer and ColorSync reconfigure; dozens in a few hours once froze the machine.
- `apps/macos/scripts/install.sh` replaces the installed app and ends its Agent Displays, including other agents' displays. Check before running it.

## Checks

Before committing, run what CI runs:

```sh
pnpm check        # <= 800-line check, architecture, cargo fmt --all --check, clippy -D warnings, lint ratchet, nextest/tests, doctests
pnpm check:tools  # cargo deny (licenses/sources/bans), cargo shear, typos, shellcheck, file-line/lint-ratchet/architecture/model-isolation/ratchet-shrink self-tests, actionlint, zizmor
```

The test scripts are Rust too, in `tests/e2e` (see `docs/DEVELOPMENT.md`, Test). Clippy covers them; CI doesn't run them, since they need a Mac with the app's grants.

For a change under `apps/macos` or `crates`, run `AGENTSCREEN_INSTANCE=e2e cargo suite --changed` and say which scripts ran. It picks the scripts that cover the changed files.

## Delivery

- A change users will notice gets a changeset, `.changeset/<slug>.md`, written for users: front matter `default: patch`, `minor` or `major`, then what users saw before and what happens now (see `docs/DEVELOPMENT.md`, Release). A pull request that changes the shipped sources of `apps/macos` or `crates/{mcp,model,store}` without one needs `- [x] Not needed` checked in its description.
- Commits follow Conventional Commits: `type(scope): summary`, at most 72 characters, imperative, lowercase after the colon, no period. The body, wrapped at 72, says what changed for users and why. A footer `Fixes #N` closes an issue. Types, scopes and breaking changes are in `CONTRIBUTING.md`, Commits and pull requests.
- Pull requests merge by squash. The commit on `main` takes its subject from the title (from the one commit's subject when the branch has one) and its body from the branch's commit messages. The description stays on GitHub. So the title and every commit on the branch follow the same rule (CI checks the title).
- A pull request that changes `apps/macos/src/ui` or `apps/macos/assets` shows the change in its description: a `| Surface | Before | After |` table with a row per changed surface. Write the table into a body file with `![before](./before.png)` references and run `gh pr edit <number> --body-file body.md --attach ./before.png --attach ./after.png`, which uploads the PNGs and points the references at them. Write `new` under Before for a new surface. When nothing on screen changed, add a line `Visual-exempt: <reason>` instead. `.github/workflows/pr-evidence.yml` checks both rules.
- knope ignores commit messages: versions and the changelog come from changesets only.
- A new test script gets an entry in `tests/e2e/src/manifest.rs` and a line under its first area in `docs/DEVELOPMENT.md`'s test list. A new or renamed debug surface goes in its `debugShow` list.

## Agent skills

### Issue tracker

Issues live in GitHub Issues of the public repo `Fanzzzd/agent-screen`, via the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

The five default labels, unchanged. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `CONTEXT.md` plus `docs/adr/` at the repo root. See `docs/agents/domain.md`.
