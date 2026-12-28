"""python publish.py RESULTS OUT_DIR [VERSION]   writes results.json (every run's numbers and checks, no transcripts) and results.md (the tables of the README)."""
import datetime, json, statistics as st, sys  # VERSION: a build before its release still says the number of the last one
from pathlib import Path

ROOT = Path(__file__).resolve().parent
results, out = ROOT / sys.argv[1], Path(sys.argv[2])
report = json.loads((results / "report.json").read_text(encoding="utf-8"))
NAMES = {"coins": "Coin game", "obby": "Obby", "sword": "Sword", "saves": "Lost coins", "lag": "Lag after 10 min", "pets": "Pet shop", "trading": "Trading", "phone": "Shop on phones"}
about = json.loads((results / "about.json").read_text(encoding="utf-8"))
NAMES = {t: name for t, name in NAMES.items() if t in report}  # a set can be a part of the prompts
TOOLS = {"renium": "Renium " + (sys.argv[3] if len(sys.argv) > 3 else about["renium"].split()[1]), "studio-mcp": "Studio MCP", "robloxstudio-mcp": "robloxstudio-mcp"}
TOOLS = {t: name for t, name in TOOLS.items() if t in report[next(iter(NAMES))]}
first = min(r["number"] for r in report[next(iter(NAMES))]["renium"]) - 1


def one(folder, row=None):
    there = folder / "result.json"  # a run that was set aside as a whole can end before its last checks: passed is null then
    r = json.loads((there if there.exists() else folder / "agent.json").read_text(encoding="utf-8"))
    keep = {"prompt": r["task"], "tool": r["tool"], "round": r["number"] - first, "passed": r.get("passed"), "seconds": r["seconds"], "raw_seconds": r.get("raw_seconds"), "tool_calls": r["tool_calls"], "turns": r["turns"], "cost_usd": None if r.get("cost") is None else round(r["cost"], 4)}  # an agent that was cut off did not say what it cost
    if row:
        keep |= {"tool_tokens": row["through"], "billed_tokens": row["billed"], "reread_tokens": row["reread"], "output_tokens": row["output"], "pictures": row["pictures"], "claude_code_calls": row.get("own")}
    if (row or {}).get("from_record"):
        keep |= {"cost_usd": round(row["cost"], 4), "cost_and_tokens_from": "Claude Code's own record of the session: the agent was ended at the time limit and did not report them (report.py, unsaid)"}
    keep |= {k: r.get(k) for k in ("timed_out", "lowest_free_gb", "low_memory_seconds", "own_test_studios", "cpu_percent")}
    if r.get("beside"):  # the machine was shared: who computed how many processors' worth meanwhile, and for how much of the time something of the benchmark waited for one
        keep |= {"processors_used": {"the benchmark": r["beside"].get("benchmark", 0), "others": round(sum(n for who, n in r["beside"].items() if who != "benchmark"), 1)}, "waited_percent": r["waited_percent"], "memory_stall_seconds": r.get("memory_stall_seconds"), "graphics_card_percent": r.get("card_percent")}
    if about.get("taken from the run before"):
        parts = sorted(set(about["taken from the run before"].values()))
        keep["part"] = (parts.index(about["taken from the run before"][r["run"]]) if r["run"] in about["taken from the run before"] else len(parts)) + 1
        if folder.parent.name == "redo" and r.get("t0") and about.get("start"):  # one that was set aside: by the moment it began. The runs before the last one end where the next begins
            begun = [min(o["t0"] for o in (json.loads((results / g / "agent.json").read_text(encoding="utf-8")) for g, f in about["taken from the run before"].items() if f == p) if o.get("t0")) for p in parts if any(f == p for f in about["taken from the run before"].values())]
            begun.append(datetime.datetime.fromisoformat(about["start"]).timestamp())
            keep["part"] = max(1, sum(r["t0"] >= b for b in begun))
    if folder.parent.name == "redo" and r.get("error") and not r.get("timed_out"):
        keep["interrupted"] = True  # its agent did not get to the end: the time, when there is one, runs until it was cut off
    if (folder / "why.txt").exists():
        keep["why_set_aside"] = (folder / "why.txt").read_text(encoding="utf-8")
    before = folder / "result-first.json"  # it failed among other games and was checked once more alone (par/fast.py)
    if before.exists():
        keep["first_checks"] = {c["check"]: c["passed"] for c in json.loads(before.read_text(encoding="utf-8"))["checks"]}
    return keep | {"checks": {c["check"]: c["passed"] for c in r.get("checks", [])}}


runs = [one(results / f"{t}-{tool}-{row['number']}", row) for t in NAMES for tool in TOOLS for row in report[t][tool]]
aside = [one(d) for d in sorted((ROOT / "redo").glob(f"{results.name}-*")) if (d / "agent.json").exists()]
for t in NAMES:  # a check can be left out when the step before it did not work, and the game passes all the same: that has to be said
    every = list(dict.fromkeys(c for r in runs if r["prompt"] == t for c in r["checks"]))
    for r in runs:
        if r["prompt"] == t:
            r["checks_not_run"] = [c for c in every if c not in r["checks"]]
if about.get("taken from the run before"):  # load.json, others.json and card.json count their seconds from the start of the last part and know nothing of the games before it
    parts = sorted(set(about["taken from the run before"].values()))
    about["load of each part"] = {}
    for n in range(1, len(parts) + 2):
        begins = {r_["t0"] - r_["began"] for g in results.glob("*-3[123]/agent.json") for r_ in [json.loads(g.read_text(encoding="utf-8"))] if (parts.index(about["taken from the run before"][r_["run"]]) + 1 if r_["run"] in about["taken from the run before"] else len(parts) + 1) == n}
        about["load of each part"][n] = {"games": sum(r["part"] == n for r in runs), "second 0 (UTC)": datetime.datetime.fromtimestamp(round(min(begins) + 0.5), datetime.timezone.utc).strftime("%Y-%m-%d %H:%M:%S"), "files": f"logs/out/sample-{parts[n - 1]}.txt" if n <= len(parts) else f"load.json, others.json, card.json, logs/out/sample-{results.name[5:]}.txt"}
(out / "results.json").write_text(json.dumps({"about": about, "runs": runs, "set_aside": aside}, indent=1) + "\n", encoding="utf-8", newline="\n")

KEYS = ("seconds", "tool_calls", "tool_tokens", "billed_tokens", "reread_tokens", "cost_usd")
mean = {(t, tool): {k: st.mean(r[k] for r in runs if (r["prompt"], r["tool"]) == (t, tool)) for k in KEYS} for t in NAMES for tool in TOOLS}
total = {tool: {k: sum(mean[t, tool][k] for t in NAMES) for k in KEYS} for tool in TOOLS}
passed = {tool: sum(bool(r["passed"]) for r in runs if r["tool"] == tool) for tool in TOOLS}
count = {tool: sum(r["tool"] == tool and r["passed"] is not None for r in runs) for tool in TOOLS}
first_tool, *others = TOOLS
R = total[first_tool]
clock = lambda s: f"{int(round(s)) // 60}m {int(round(s)) % 60:02d}s"
def times(key):
    """How often the other tool's number is Renium's, said from Renium's side."""
    return lambda M: f"{M[key] / R[key]:.1f}x fewer" if M[key] >= R[key] else f"{R[key] / M[key]:.1f}x more"
def share(key, less, more, base):
    def say(M):
        low, high = sorted((R[key], M[key]))
        return f"{((high / low - 1) if base == 'low' else (1 - low / high)) * 100:.0f}% {less if R[key] <= M[key] else more}"
    return say
rows = [("Runs passing every check", lambda t: f"{passed[t]} / {count[t]}", lambda M: ""),
        ("Time", lambda t: clock(total[t]["seconds"]), share("seconds", "faster", "slower", "low")),
        ("Tool calls", lambda t: f"{total[t]['tool_calls']:.0f}", times("tool_calls")),
        ("Tokens of tool calls and their answers (`o200k_base`)", lambda t: f"{total[t]['tool_tokens']:,.0f}", times("tool_tokens")),
        ("Tokens Claude read for the first time and wrote", lambda t: f"{total[t]['billed_tokens']:,.0f}", times("billed_tokens")),
        ("Tokens reread from the cache", lambda t: f"{total[t]['reread_tokens']:,.0f}", times("reread_tokens")),
        ("Cost at API list prices", lambda t: f"${total[t]['cost_usd']:.2f}", share("cost_usd", "cheaper", "more expensive", "high"))]
heads = ["Renium"] if len(others) == 1 else [f"Renium beside {TOOLS[t]}" for t in others]
text = f"| {'One run of all 8 prompts (sum of the means)' if len(NAMES) == 8 else ', '.join(NAMES.values()) + ' (mean of the rounds)'} | " + " | ".join([*TOOLS.values(), *heads]) + " |\n|---|" + "---:|" * (len(TOOLS) + len(heads)) + "\n"
text += "".join(f"| {name} | " + " | ".join([*(show(t) for t in TOOLS), *(against(total[t]) for t in others)]) + " |\n" for name, show, against in rows)
text += "\n| Prompt | Tool | Passed | Mean time | Fastest to slowest | Tool calls | Tool tokens | First-read and written tokens | Reread tokens | Cost |\n|---|---|---:|---:|---:|---:|---:|---:|---:|---:|\n"
for t in NAMES:
    for tool in TOOLS:
        mine, m = [r for r in runs if (r["prompt"], r["tool"]) == (t, tool)], mean[t, tool]
        times = sorted(r["seconds"] for r in mine)
        text += f"| {NAMES[t]} | {TOOLS[tool]} | {sum(bool(r['passed']) for r in mine)} / {len(mine)} | {m['seconds']:.0f} s | {times[0]:.0f} to {times[-1]:.0f} s | {m['tool_calls']:.0f} | {m['tool_tokens']:,.0f} | {m['billed_tokens']:,.0f} | {m['reread_tokens']:,.0f} | ${m['cost_usd']:.2f} |\n"
left_out = [f"{NAMES[r['prompt']]}, {TOOLS[r['tool']]}, round {r['round']}: {', '.join(r['checks_not_run'])}" for r in runs if r["checks_not_run"]]
text += "\nChecks that did not run, although the other games of that prompt went through them: " + ("; ".join(left_out) or "none") + ".\n"
text += "\n| Set aside | Tool | Round | Time | Tool calls | Passed | Lowest free memory |\n|---|---|---:|---:|---:|---|---:|\n" + "".join(f"| {NAMES[r['prompt']]} | {TOOLS[r['tool']]} | {r['round']} | {'interrupted' if r['seconds'] is None else f'interrupted after {r['seconds']} s' if r.get('interrupted') else f'{r['seconds']} s'} | {r['tool_calls']} | {'not checked' if r['passed'] is None else 'yes' if r['passed'] else 'no'} | {'not measured' if r['lowest_free_gb'] is None else f'{r['lowest_free_gb']} GB'} |\n" for r in aside)
(out / "results.md").write_text(text, encoding="utf-8", newline="\n")
print(text)
