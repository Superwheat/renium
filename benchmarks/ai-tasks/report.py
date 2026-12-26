"""python report.py RESULTS   sums up a results folder: per prompt and in all, time, cost, tokens, calls and what passed.

Tokens are counted twice. `through` is what went through the tools: every call the agent wrote and every answer it got, counted with o200k_base,
pictures left out. `billed` is what Claude reports for the whole run: input + cache writes + output, and separately the cached input it read again."""
import json, statistics as st, sys
from pathlib import Path
import tiktoken

sys.stdout.reconfigure(encoding="utf-8")
enc = tiktoken.get_encoding("o200k_base")
count = lambda text: len(enc.encode(text, disallowed_special=()))
ROOT, out = Path(__file__).resolve().parent / sys.argv[1], {}


def through(run):
    calls = answers = pictures = 0
    for line in (run / "stream.jsonl").open(encoding="utf-8"):
        e = json.loads(line)
        if e.get("type") not in ("assistant", "user") or not isinstance(e["message"]["content"], list):
            continue
        for part in e["message"]["content"]:
            if part.get("type") == "tool_use":
                calls += count(part["name"] + json.dumps(part["input"], ensure_ascii=False))
            elif part.get("type") == "tool_result":
                got = part.get("content") or ""
                for piece in got if isinstance(got, list) else [{"type": "text", "text": got}]:
                    if piece.get("type") == "image":
                        pictures += 1
                    else:
                        answers += count(piece.get("text") or json.dumps(piece, ensure_ascii=False))
    return calls, answers, pictures


for file in sorted(ROOT.glob("*/result.json")):
    r = json.loads(file.read_text(encoding="utf-8"))
    u = r["usage"] or {}
    calls, answers, pictures = through(file.parent)
    out.setdefault(r["task"], {}).setdefault(r["tool"], []).append(dict(
        number=r["number"], passed=r["passed"], failed=[c["check"] for c in r["checks"] if not c["passed"]], checks=len(r["checks"]), seconds=r["seconds"], cost=r["cost"],
        calls=r["tool_calls"], through=calls + answers, written=calls, answered=answers, pictures=pictures, output=u.get("output_tokens", 0),
        billed=u.get("input_tokens", 0) + u.get("cache_creation_input_tokens", 0) + u.get("output_tokens", 0), reread=u.get("cache_read_input_tokens", 0)))
(ROOT / "report.json").write_text(json.dumps(out, indent=1), encoding="utf-8")
KEYS = ("seconds", "cost", "calls", "through", "billed", "reread")
means = {t: {tool: {k: st.mean(r[k] for r in rs) for k in KEYS} for tool, rs in tools.items()} for t, tools in out.items()}
print(f"{'prompt':9}{'tool':12}{'passed':>8}" + "".join(f"{k:>11}" for k in KEYS))
for t, tools in means.items():
    for tool, m in tools.items():
        rs = out[t][tool]
        print(f"{t:9}{tool:12}{sum(r['passed'] for r in rs):>5}/{len(rs)} " + "".join(f"{m[k]:>11.2f}" if k == "cost" else f"{m[k]:>11.0f}" for k in KEYS) + "   " + "; ".join(sorted({f for r in rs for f in r['failed']})))
both = [t for t in means if len(means[t]) == 2]
if both:
    total = {tool: {k: sum(means[t][tool][k] for t in both) for k in KEYS} for tool in ("renium", "studio-mcp")}
    for tool, m in total.items():
        print(f"{'8 tasks':9}{tool:12}{'':9}" + "".join(f"{m[k]:>11.2f}" for k in KEYS))
    print("(the sum of each prompt's mean: one run of every prompt)")
    print("Studio MCP / Renium", {k: round(total["studio-mcp"][k] / total["renium"][k], 2) for k in KEYS})
