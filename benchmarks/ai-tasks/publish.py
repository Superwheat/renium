"""python publish.py RESULTS OUT_DIR   writes results.json (every run's numbers and checks, no transcripts) and results.md (the tables of the README)."""
import json, statistics as st, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent
results, out = ROOT / sys.argv[1], Path(sys.argv[2])
report = json.loads((results / "report.json").read_text(encoding="utf-8"))
NAMES = {"coins": "Coin game", "obby": "Obby", "sword": "Sword", "saves": "Lost coins", "lag": "Lag after 10 min", "pets": "Pet shop", "trading": "Trading", "phone": "Shop on phones"}
TOOLS = {"renium": "Renium 0.7.7", "studio-mcp": "Studio MCP"}
first = min(r["number"] for r in report["coins"]["renium"]) - 1


def one(folder, row=None):
    r = json.loads((folder / "result.json").read_text(encoding="utf-8"))
    keep = {"prompt": r["task"], "tool": r["tool"], "round": r["number"] - first, "passed": r["passed"], "seconds": r["seconds"], "tool_calls": r["tool_calls"], "turns": r["turns"], "cost_usd": round(r["cost"], 4)}
    if row:
        keep |= {"tool_tokens": row["through"], "billed_tokens": row["billed"], "reread_tokens": row["reread"], "output_tokens": row["output"], "pictures": row["pictures"]}
    keep |= {k: r.get(k) for k in ("timed_out", "lowest_free_gb", "low_memory_seconds", "own_test_studios", "cpu_percent")}
    return keep | {"checks": {c["check"]: c["passed"] for c in r["checks"]}}


runs = [one(results / f"{t}-{tool}-{row['number']}", row) for t in NAMES for tool in TOOLS for row in report[t][tool]]
aside = [one(d) for d in sorted((ROOT / "redo").glob(f"{results.name}-*")) if (d / "result.json").exists()]
about = json.loads((results / "about.json").read_text(encoding="utf-8"))
(out / "results.json").write_text(json.dumps({"about": about, "runs": runs, "set_aside": aside}, indent=1) + "\n", encoding="utf-8", newline="\n")

KEYS = ("seconds", "tool_calls", "tool_tokens", "billed_tokens", "reread_tokens", "cost_usd")
mean = {(t, tool): {k: st.mean(r[k] for r in runs if (r["prompt"], r["tool"]) == (t, tool)) for k in KEYS} for t in NAMES for tool in TOOLS}
total = {tool: {k: sum(mean[t, tool][k] for t in NAMES) for k in KEYS} for tool in TOOLS}
passed = {tool: sum(r["passed"] for r in runs if r["tool"] == tool) for tool in TOOLS}
count = {tool: sum(r["tool"] == tool for r in runs) for tool in TOOLS}
R, M = (total[t] for t in TOOLS)
clock = lambda s: f"{int(round(s)) // 60}m {int(round(s)) % 60:02d}s"
rows = [("Runs passing every check", *(f"{passed[t]} / {count[t]}" for t in TOOLS), ""),
        ("Time", clock(R["seconds"]), clock(M["seconds"]), f"{(M['seconds'] / R['seconds'] - 1) * 100:.0f}% faster"),
        ("Tool calls", f"{R['tool_calls']:.0f}", f"{M['tool_calls']:.0f}", f"{M['tool_calls'] / R['tool_calls']:.1f}x fewer"),
        ("Tokens of tool calls and their answers (`o200k_base`)", *(f"{x['tool_tokens']:,.0f}" for x in (R, M)), f"{M['tool_tokens'] / R['tool_tokens']:.1f}x fewer"),
        ("Tokens Claude read for the first time and wrote", *(f"{x['billed_tokens']:,.0f}" for x in (R, M)), f"{M['billed_tokens'] / R['billed_tokens']:.1f}x fewer"),
        ("Tokens reread from the cache", *(f"{x['reread_tokens']:,.0f}" for x in (R, M)), f"{M['reread_tokens'] / R['reread_tokens']:.1f}x fewer"),
        ("Cost at API list prices", *(f"${x['cost_usd']:.2f}" for x in (R, M)), f"{(1 - R['cost_usd'] / M['cost_usd']) * 100:.0f}% cheaper")]
text = "| One run of all 8 prompts (sum of the means) | Renium 0.7.7 | Studio MCP | Renium |\n|---|---:|---:|---:|\n" + "".join("| " + " | ".join(r) + " |\n" for r in rows)
text += "\n| Prompt | Tool | Passed | Mean time | Fastest to slowest | Tool calls | Tool tokens | First-read and written tokens | Reread tokens | Cost |\n|---|---|---:|---:|---:|---:|---:|---:|---:|---:|\n"
for t in NAMES:
    for tool in TOOLS:
        mine, m = [r for r in runs if (r["prompt"], r["tool"]) == (t, tool)], mean[t, tool]
        times = sorted(r["seconds"] for r in mine)
        text += f"| {NAMES[t]} | {TOOLS[tool]} | {sum(r['passed'] for r in mine)} / {len(mine)} | {m['seconds']:.0f} s | {times[0]:.0f} to {times[-1]:.0f} s | {m['tool_calls']:.0f} | {m['tool_tokens']:,.0f} | {m['billed_tokens']:,.0f} | {m['reread_tokens']:,.0f} | ${m['cost_usd']:.2f} |\n"
text += "\n| Set aside | Tool | Round | Time | Tool calls | Passed | Lowest free memory |\n|---|---|---:|---:|---:|---|---:|\n" + "".join(f"| {NAMES[r['prompt']]} | {TOOLS[r['tool']]} | {r['round']} | {r['seconds']} s | {r['tool_calls']} | {'yes' if r['passed'] else 'no'} | {r['lowest_free_gb']} GB |\n" for r in aside)
(out / "results.md").write_text(text, encoding="utf-8", newline="\n")
print(text)
