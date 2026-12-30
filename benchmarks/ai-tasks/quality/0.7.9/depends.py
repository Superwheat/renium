"""How much the scores of this set depend on single games, corrections and replays: python depends.py (after score.py 0.7.9 --open)"""
import json, sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import chance, score
F = score.HERE / "0.7.9"; rows = json.loads((F / "quality.json").read_text(encoding="utf-8"))["games"]
aside = {}
for d in sorted((F / "set-aside").iterdir()):
    if d.name != "judged" and (d / "facts.json").exists():
        r = score.game(d, F / "set-aside/judged"); aside[d.name] = r
def say(name, rs, others=("renium-0.7.8", "studio-mcp", "robloxstudio-mcp")):
    m = score.means(rs, "score"); out = []
    for o in others:
        r = score.spread(rs, "score", o); out.append(f"{o} {m['renium']['all'] - m[o]['all']:+.2f} [{r[0]:+}, {r[1]:+}] {100 * chance.dealt(rs, 'renium', o):.1f}%")
    print(name, "|", " | ".join(out))
def swap(codes): return [{**aside[r["game"]], "tool": r["tool"], "run": r["run"]} if r["game"] in codes and not aside[r["game"]]["missing"] else r for r in rows]
say("counts", rows)
say("without the obby correction", swap({"obby-150d"}))
say("without the replay of trading-0f7e", swap({"trading-0f7e"}))
say("first coin results", swap({c for c in aside if c.startswith("coins")}))
say("first sword results", swap({c for c in aside if c.startswith("sword")}))
say("all first results", swap(set(aside)))
print("\nleaving a prompt out")
for t in score.NAMES: say("  without " + t, [r for r in rows if r["task"] != t], ("renium-0.7.8",))
print("\nleaving one game out, 0.7.9 minus 0.7.8")
one = []
for r in rows:
    if r["tool"] in ("renium", "renium-0.7.8"):
        rs = [x for x in rows if x is not r]; m = score.means(rs, "score"); one.append((m["renium"]["all"] - m["renium-0.7.8"]["all"], r["run"], r["game"], round(r["score"], 1)))
one.sort(); print(one[:4], one[-2:])
for t in ("obby", "phone", "pets", "trading"): print(t, {tool: [(r["run"][-2:], round(r["asked"], 1), round(r["made"], 1)) for r in rows if r["task"] == t and r["tool"] == tool] for tool in ("renium", "renium-0.7.8")})
x = next(r for r in rows if r["run"] == "trading-renium-33"); print(x["lines"], x["panel"])
