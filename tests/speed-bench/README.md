# Speed bench

Times Agent Screen against open-source computer-use tools on the same window, in a macOS VM.
Never run it on your own Mac: every other engine moves the real pointer.

| File | What it does |
| --- | --- |
| `target.swift` | SpeedTarget, the window under test. It logs what it received and paints its state as gray cells, so a picture can be checked without a model. |
| `bench.py` | Runs one engine through eight scenarios, without a model, and stores times, pictures and the app's log. |
| `score.py` | Scores those runs. Its header states the rule. |
| `agent.py` | Gives `claude -p` one task through each engine's own MCP tools and times the whole run. |

## Read the results

`score.py` prints two totals. The first counts a try only if the first picture handed back shows the result.
The second forgives an old picture. An engine that returns at once with an old picture does well on the second only.

`agent.py` is the number that matters: it includes the model's round trips, which take most of the time.
Runs vary by several seconds with the load on the Mac and on the API, so alternate the engines, run ten tries each
and compare medians.

## How each engine is set up

- **Freefall**: brain and client from one commit, drive mode, 30 fps, a fake model that answers at once.
- **DeskDive**: `pacing = "fast"`, a warm capture stream, unattended review, `post_action: client_managed`.
- **Opensky**: its command line, with the script as the model. Its approval prompt and its focus check, which a Mac's
  command line can't answer, are answered at once. It has no MCP server, so `agent.py` leaves it out.
