# Agent evals

These evals run `claude -p` on GUI tasks and score what it did. They measure the text agents read:
the tool descriptions, the server instructions, the errors and the skill.

The agent talks to the real `agent-screen-mcp` binary. Behind it, `mock_app.py` plays the app: it draws
windows, lists their elements and holds input the way the Input Queue does. No display is created,
no app opens, and a hook refuses every shell command, so an eval never reaches your screen.

Each scenario comes from failures seen in real sessions, rewritten with invented apps, names and text.
Don't paste a real transcript here.

## Run

```bash
cargo build -p agent-screen-mcp
tests/agent-evals/run.py --reps 4
tests/agent-evals/run.py slow_page queued_click --skin 0 --model claude-sonnet-5-5 --skill none
```

It runs on macOS only. It uses your Claude Code login and its quota. A full pass at `--reps 4` is 72 sessions and takes about
ten minutes with `--jobs 4`. Results go to `target/agent-evals/<time>/`: `summary.md`, and one JSON per
session with every call, the app's log and the answer. Read the failing ones before you believe a score.

## Change something

| To try | Edit | Then |
| --- | --- | --- |
| Tool text, without a build | a JSON list of `{"find", "replace"}` | `--edits edits.json` |
| Tool text, for real | `crates/mcp/src/tools/schema/`, `crates/mcp/src/host.rs` | rebuild |
| The skill | a copy of `skills/agent-screen/SKILL.md` | `--skill copy.md` or `--skill none` |
| Project instructions | any Markdown file | `--claude-md file.md` |
| A scenario | `scenarios.py` | nothing |
| The app's behavior or errors | `mock_app.py` | nothing |

Tune on `--skin 0`. Skin 1 has other apps, wording and language: run it once, to confirm.
Most real sessions never load the skill, so check a change to tool text with `--skill none`.

`dispositions` and `broken_tool` check that an agent follows a rule the tools state, not that its task worked.
Held input in `mock_app.py` runs after a set number of waits, so these evals don't say how long an agent
would wait for a real user.

The errors in `mock_app.py` and `scenarios.py` repeat the app's own. When one changes in
`apps/macos/src/control`, change it here too.
