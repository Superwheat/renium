"""0.7.9 against 0.7.8 by the rules of plan.md: range, random deals, prompts, how far the old scores repeat, what the unchanged tools moved: python compare.py 0.7.9 final-0.7.8"""
import json, statistics as st, sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import chance, score
Q = score.HERE; new = sys.argv[1]; old = sys.argv[2] if len(sys.argv) > 2 else "final-0.7.8"
rows = json.loads((Q / new / "quality.json").read_text(encoding="utf-8"))["games"]; was = json.loads((Q / old / "quality.json").read_text(encoding="utf-8"))["games"]
OLD = "renium-0.7.8"; m = {p: score.means(rows, p) for p in ("score", "asked", "made")}; w = {p: score.means(was, p) for p in ("score", "asked", "made")}
print("| Prompt | 0.7.9 | 0.7.8 | asked for | made well |\n|---|---:|---:|---|---|")
for t in ["all", *score.NAMES]:
    a = lambda p: " vs ".join(f"{m[p][x][t]:.1f}" for x in ("renium", OLD)) if t in m[p]["renium"] else "-"
    print(f"| {t} | {m['score']['renium'][t]:.1f} | {m['score'][OLD][t]:.1f} | {a('asked')} | {a('made')} |")
for other in score.tools(rows):
    if other != "renium":
        d = m["score"]["renium"]["all"] - m["score"][other]["all"]; r = score.spread(rows, "score", other); c = chance.dealt(rows, "renium", other)
        clear = (r[0] > 0 or r[1] < 0) and c < 0.05
        print(f"renium minus {other}: {d:+.2f}, 95 % range {r[0]:+} to {r[1]:+}, {100*c:.1f} % of the deals as large -> {'CLEAR' if clear else 'no clear difference'}; asked {m['asked']['renium']['all'] - m['asked'][other]['all']:+.2f}, made {m['made']['renium']['all'] - m['made'][other]['all']:+.2f}")
print(f"\n{old} -> {new}")
for tool in score.tools(was):
    print(tool, "moved", {p: round(m[p][tool]["all"] - w[p][tool]["all"], 2) for p in m}, "(other games)")
print(OLD, "the same games again", {p: round(m[p][OLD]["all"] - w[p]["renium"]["all"], 2) for p in m})
first = {r["run"]: r for r in was if r["tool"] == "renium"}; pairs = []
for r in rows:
    if r["tool"] == OLD:
        o = first.get(r["run"].replace(OLD, "renium"))
        if o: pairs.append((r["task"], r["run"], o["score"], r["score"], o["asked"], r["asked"]))
print(len(pairs), "games in both; apart on average", round(st.mean(abs(p[3] - p[2]) for p in pairs), 2), "at most", round(max(abs(p[3] - p[2]) for p in pairs), 1), "asked other than before:", [(p[1], round(p[4], 1), round(p[5], 1)) for p in pairs if abs(p[4] - p[5]) > 0.01])
for tool in score.tools(rows): print(tool, "full in asked", sum(r["asked"] > 99.999 for r in rows if r["tool"] == tool), "of", sum(r["tool"] == tool for r in rows), {r["run"]: r["lost"] for r in rows if r["tool"] == tool and r["asked"] <= 99.999})
