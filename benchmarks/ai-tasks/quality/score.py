"""Turns facts and judgements into percent.

    python score.py SET            every game by its code, without saying which tool made it
    python score.py SET --open     opens SET/key.sealed.json and writes SET/quality.json and SET/quality.md; only when every game is complete
    python score.py --freeze       notes the fingerprints of the rules and scripts; --open says whether they are still the same
"""
import hashlib
import json
import random
import statistics as st
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
RULES = json.loads((HERE / "rules.json").read_text(encoding="utf-8"))
NAMES = {"coins": "Coin game", "obby": "Obby", "sword": "Sword", "saves": "Lost coins", "lag": "Lag after 10 min", "pets": "Pet shop", "trading": "Trading", "phone": "Shop on phones"}
TOOLS = {"renium": "Renium", "studio-mcp": "Studio MCP"}  # any other tool goes by the name it has in the key
FROZEN = ["rules.json", "panel.json", "island.json", "core.py", "judge.py", "../checks.py", "../studio.py", "studio_mac.py", "luau/TestStore.luau", "luau/prepare.luau", "luau/screen.luau", *sorted(p.name for p in HERE.glob("play*.py"))]


def prints(root=HERE):
    return {f: hashlib.sha256((root / f).read_bytes().replace(b"\r\n", b"\n")).hexdigest() for f in FROZEN if (root / f).exists()}


def game(folder, judged):
    """One game's halves in percent, from its facts and the panel's answers."""
    task = folder.name.split("-")[0]
    facts = json.loads((folder / "facts.json").read_text(encoding="utf-8"))["checks"]
    rules = RULES["tasks"][task]
    panel = [json.loads(f.read_text(encoding="utf-8"))["answers"] for f in sorted(judged.glob(f"{folder.name}-*.json"))] if rules["made"] else []
    missing = [] if not rules["made"] or len(panel) == RULES["panel"]["judges"] else ["panel"]
    lines = []
    for line in rules["lines"]:
        values = []
        for check, text in line["checks"].items():
            value = st.mean(a["extras"]["score"] for a in panel) if "(panel: extras)" in text and panel else facts[check]
            if value is None:
                missing.append(check)
            else:
                values.append(value)
        lines.append({"line": line["line"], "score": st.mean(values) if values else None})
    known = [x["score"] for x in lines if x["score"] is not None]
    row = {"game": folder.name, "task": task, "asked": 100 * st.mean(known), "made": None, "lines": {x["line"]: x["score"] for x in lines},
           "lost": {c: v for c, v in facts.items() if v is not None and v < 1}, "missing": missing}
    if panel:
        row["panel"] = {q: st.mean(a[q]["score"] for a in panel) for q in rules["panel"]}
        row["judges"] = [100 * st.mean(a[q]["score"] / 4 for q in rules["panel"]) for a in panel]
        row["made"] = st.mean(row["judges"])
    row["score"] = st.mean([row["asked"], row["made"]]) if row["made"] is not None else row["asked"]
    return row


def tools(rows):
    there = {r["tool"] for r in rows}
    return [t for t in TOOLS if t in there] + sorted(there - set(TOOLS))


def means(rows, part):
    """Per tool: the mean of its games per prompt, then of the prompts."""
    out = {}
    for tool in tools(rows):
        per = {t: [r[part] for r in rows if r["tool"] == tool and r["task"] == t and r[part] is not None] for t in NAMES}
        per = {t: st.mean(v) for t, v in per.items() if v}
        out[tool] = {"all": st.mean(per.values()), **per}
    return out


def spread(rows, part, other="studio-mcp", times=10_000):
    """The middle 95% of Renium minus another tool when each prompt's games are drawn again, with a fixed seed."""
    dice, groups, found = random.Random(1), {}, []
    for r in rows:
        if r[part] is not None:
            groups.setdefault(r["task"], {}).setdefault(r["tool"], []).append(r[part])
    for _ in range(times):
        found.append(st.mean(st.mean(dice.choices(g["renium"], k=len(g["renium"]))) - st.mean(dice.choices(g[other], k=len(g[other]))) for g in groups.values()))
    found.sort()
    return [round(found[int(times * 0.025)], 1), round(found[int(times * 0.975)], 1)]


def main(name, open_key):
    folder = HERE / name
    rows = [game(d, folder / "judged") for d in sorted((folder / "play").iterdir()) if (d / "facts.json").exists()]
    if not open_key:
        for r in rows:
            made = "" if r["made"] is None else f"made {r['made']:5.1f}  judges {[round(j) for j in r['judges']]}"
            print(f"{r['game']:14} {r['score']:5.1f}  asked {r['asked']:5.1f}  {made}  lost {r['lost']}  missing {r['missing']}")
        return
    key = json.loads((folder / "key.sealed.json").read_text(encoding="utf-8"))
    open_ones = {r["game"]: r["missing"] for r in rows if r["missing"]}
    if open_ones or len(rows) != len(key):
        raise SystemExit(f"not complete, the key stays closed: {len(rows)} of {len(key)} games, missing {open_ones}")
    frozen = json.loads((HERE / "frozen.json").read_text(encoding="utf-8"))
    own = folder / "scripts" / "quality"  # the scripts this set was played with, where they are kept beside it
    changed = [f for f, h in prints(own if own.exists() else HERE).items() if frozen["files"].get(f) != h]
    reasons = HERE / f"corrected-{folder.name}.json"
    reasons = json.loads(reasons.read_text(encoding="utf-8")) if reasons.exists() else {}
    for r in rows:
        r.update(tool=key[r["game"]]["tool"], run=key[r["game"]]["run"])
    result = {"frozen": frozen["at"], "changed since": {f: reasons.get(f, {}).get("why", "no reason noted") for f in changed}, "rules": RULES["score"], "score": means(rows, "score"), "asked": means(rows, "asked"), "made": means(rows, "made"),
              "Renium minus, 95%": {o: {p: spread(rows, p, o) for p in ("score", "asked", "made")} for o in tools(rows) if o != "renium"}, "games": rows}
    (folder / "quality.json").write_text(json.dumps(result, indent=1), encoding="utf-8", newline="\n")
    s, a, m, there = result["score"], result["asked"], result["made"], tools(rows)
    each = lambda table, t: " vs ".join(f"{table[tool][t]:.0f}%" for tool in there)
    text = "| Prompt | " + " | ".join(TOOLS.get(t, t) for t in there) + " | Asked for | Made well |\n|---|" + "---:|" * len(there) + "---|---|\n"
    for t in ["all", *(n for n in NAMES if n in s[there[0]])]:
        text += f"| {NAMES.get(t, 'All prompts')} | " + " | ".join(f"{s[tool][t]:.0f}%" for tool in there) + f" | {each(a, t)} | {each(m, t) if t in m[there[0]] else 'nothing to see was asked for'} |\n"
    for other, parts in result["Renium minus, 95%"].items():
        low, high = parts["score"]
        text += f"\nRenium minus {TOOLS.get(other, other)}: {s['renium']['all'] - s[other]['all']:+.1f} points, 95% range {low:+.1f} to {high:+.1f}" + (", which is no clear difference" if low <= 0 <= high else "") + ".\n"
    (folder / "quality.md").write_text(text, encoding="utf-8", newline="\n")
    print(text, "changed since the freeze:", changed or "nothing")


if __name__ == "__main__":
    if sys.argv[1] == "--freeze":
        (HERE / "frozen.json").write_text(json.dumps({"at": time.strftime("%Y-%m-%d %H:%M:%S"), "files": prints()}, indent=1), encoding="utf-8", newline="\n")
    else:
        main(sys.argv[1], "--open" in sys.argv)
