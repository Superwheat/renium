"""How far chance and the repeated games reach, once a set's key is open.

    python chance.py SET

For every pair of tools: how often a difference at least this large, in either direction, comes up when the games of each prompt are dealt to the two tools at random (20,000 deals, fixed seed).
For the games in SET/set-aside, which were played again: the first result, the one that counts, and the scores with the first results wherever there was one.
"""
import json
import random
import statistics as st
import sys
from pathlib import Path

import score

HERE = Path(__file__).resolve().parent


def total(rows, part="score"):
    return {tool: v["all"] for tool, v in score.means(rows, part).items()}


def dealt(rows, a, b, times=20_000):
    dice, prompts = random.Random(1), {}
    for r in rows:
        if r["tool"] in (a, b):
            prompts.setdefault(r["task"], ([], []))[r["tool"] == b].append(r["score"])
    real, hits = abs(total(rows)[a] - total(rows)[b]), 0
    for _ in range(times):
        apart = []
        for one, two in prompts.values():
            both = one + two
            dice.shuffle(both)
            apart.append(st.mean(both[:len(one)]) - st.mean(both[len(one):]))
        hits += abs(st.mean(apart)) >= real - 1e-9
    return hits / times


def main(name):
    folder = HERE / name
    rows = json.loads((folder / "quality.json").read_text(encoding="utf-8"))["games"]
    for part in ("score", "asked", "made"):
        print(part, {tool: round(v, 2) for tool, v in total(rows, part).items()})
    there = list(total(rows))
    for i, a in enumerate(there):
        for b in there[i + 1:]:
            print(f"{a} minus {b}: {total(rows)[a] - total(rows)[b]:+.2f}, as large in {100 * dealt(rows, a, b):.0f} % of the deals")
    print("everything asked for:", sum(r["asked"] > 99.999 for r in rows), "of", len(rows), "games; the others:", {r["run"]: r["lost"] for r in rows if r["asked"] <= 99.999})
    apart = [max(r["judges"]) - min(r["judges"]) for r in rows if r.get("judges")]
    print(f"judges of a game apart: {st.mean(apart):.1f} on average, {max(apart):.1f} at most")
    first, aside = {r["game"]: r for r in rows}, folder / "set-aside"
    for old in sorted(aside.iterdir()) if aside.exists() else ():
        if old.name == "judged" or not (old / "facts.json").exists():
            continue
        row, now = score.game(old, aside / "judged"), first[old.name]
        print(now["run"], old.name, "no first result" if row["missing"] else f"first {row['score']:.1f}", f"counts {now['score']:.1f}", "first lost", row["lost"])
        if not row["missing"]:
            first[old.name] = {**row, "tool": now["tool"], "run": now["run"]}
    if aside.exists():
        print("with the first results:", {tool: round(v, 2) for tool, v in total(list(first.values())).items()})


if __name__ == "__main__":
    main(sys.argv[1])
