#!/usr/bin/env python3
"""Score the runs bench.py wrote. Standard library only.

    score.py OUT_DIR [ENGINE...]

The rule, fixed before the first run:
  time         median ms from the request to the first picture that shows the
               result, over the tries whose app state came out right
  speed        100 * (best engine's time / this engine's time)
  reliability  share of tries where the app did what was asked and the first
               picture handed back already showed it
  score        speed * reliability; the total is the mean over scenarios
"""

import json
import statistics
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from bench import FIELD, HEIGHT, SCENARIOS, TEXT, pixels

NAMES = ["look", *SCENARIOS]
CELLS = {"count0": 0, "count1": 1, "count2": 2, "text": 3, "scroll": 4}


def wanted(name):
    """What each step must leave behind: {event: how many}."""
    want, typed = {}, ""
    for kind, value in SCENARIOS[name][0]:
        if kind == "type":
            typed += value
        elif kind == "scroll":
            want["scroll"] = 1
        elif value != FIELD:
            i = (value[0] - 120) // 200
            want["down"] = want.get("down", 0) + 1
            if i < 3:
                want[f"count{i}"] = want.get(f"count{i}", 0) + 1
    return want, typed


def did_it(row, before):
    """`before` is the text and the scroll offset at the start; a click puts the caret anywhere in the text."""
    before, offset = before
    want, typed = wanted(row["scenario"])
    seen = {}
    for event in row["events"]:
        seen.setdefault(event["e"], []).append(event["v"])
    if any(name.startswith("count") and name not in want for name in seen):
        return False  # another button than the one asked for
    after = seen.get("text", [before])[-1]
    if "miss" in seen or all(
        before[:i] + typed + before[i:] != after for i in range(len(before) + 1)
    ):
        return False
    return all(
        seen.get(name, [offset])[-1] > offset if name == "scroll" else len(seen.get(name, [])) == times
        for name, times in want.items()
    )


def shows(picture, window, values):
    x, y, scale = window
    try:
        width, height, get = pixels(picture)
    except Exception:
        return False
    for cell, value in values.items():
        at = round(x + (cell * 100 + 50) * scale), round(y + (HEIGHT - 30) * scale)
        if not (0 <= at[0] < width and 0 <= at[1] < height):
            return False
        if abs(get(*at)[0] - (40 + 30 * (value % 8))) > 14:
            return False
    return True


def judge(row, before, window, shots):
    """(ms or None, app state right, first picture current)"""
    if row["scenario"] == "look":
        return (row["end"] - row["start"]) * 1000, True, True
    if row.get("error") or not did_it(row, before):
        return None, False, False
    values = {}
    for event in row["events"]:
        if event["e"] in CELLS:
            # Rows are 20 points tall; the text's cell shows its length.
            drawn = {"text": len, "scroll": lambda y: int(y / 20)}.get(event["e"], int)
            values[CELLS[event["e"]]] = drawn(event["v"])
    for turn, (when, name) in enumerate(row["pictures"]):
        if shows((shots / name).read_bytes(), window, values):
            return (when - row["start"]) * 1000, True, turn == 0
    return None, True, False


def main():
    out = Path(sys.argv[1])
    engines = sys.argv[2:] or sorted(p.stem for p in out.glob("*.json") if p.stem != "scores")
    table = {}
    for engine in engines:
        run = json.loads((out / f"{engine}.json").read_text())
        if not run["rows"]:
            sys.exit(f"{engine} did not run: {run['error']}")
        last, before = {"text": "", "scroll": 0}, []
        for row in run["rows"]:
            before.append((last["text"], last["scroll"]))
            last.update({e["e"]: e["v"] for e in row.get("events", []) if e["e"] in last})
        with ThreadPoolExecutor(6) as pool:
            judged = list(pool.map(lambda r, b: judge(r, b, run["window"], out / engine), run["rows"], before))
        table[engine] = {}
        for name in NAMES:
            mine = [j for row, j in zip(run["rows"], judged) if row["scenario"] == name]
            times = [j[0] for j in mine if j[0] is not None]
            table[engine][name] = {
                "ms": statistics.median(times) if times else None,
                "worst": max(times) if times else None,
                "done": sum(j[1] for j in mine) / max(1, len(mine)),
                "current": sum(j[1] and j[2] for j in mine) / max(1, len(mine)),
                "tries": len(mine),
            }
    for name in NAMES:
        best = min((t[name]["ms"] for t in table.values() if t[name]["ms"]), default=None)
        for cell in (t[name] for t in table.values()):
            cell["speed"] = 100 * best / cell["ms"] if cell["ms"] else 0
            cell["score"] = cell["speed"] * cell["current"]
    # The second total forgives a stale first picture; it shows whether the
    # ranking hangs on that part of the rule.
    totals = {
        e: (
            statistics.mean(t[n]["score"] for n in NAMES),
            statistics.mean(t[n]["speed"] * t[n]["done"] for n in NAMES),
        )
        for e, t in table.items()
    }
    (out / "scores.json").write_text(json.dumps({"scenarios": table, "totals": totals}, indent=1))
    print("| scenario | " + " | ".join(engines) + " |")
    print("|---|" + "---|" * len(engines))
    for name in NAMES:
        cells = []
        for engine in engines:
            c = table[engine][name]
            ms = f"{c['ms']:.0f} ms" if c["ms"] else "-"
            cells.append(f"{ms}, done {c['done']:.0%}, current {c['current']:.0%}, **{c['score']:.0f}**")
        print(f"| {name} | " + " | ".join(cells) + " |")
    print("| **total** | " + " | ".join(f"**{totals[e][0]:.1f}**" for e in engines) + " |")
    print("| stale pictures forgiven | " + " | ".join(f"{totals[e][1]:.1f}" for e in engines) + " |")


main()
