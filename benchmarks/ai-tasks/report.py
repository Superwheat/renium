"""python report.py RESULTS   sums up a results folder: per prompt and in all, time, cost, tokens, calls and what passed.

Tokens are counted twice. `through` is what went through the tools: every call the agent wrote and every answer it got, counted with o200k_base,
pictures left out. An agent that ran into the time limit reports neither tokens nor cost: `unsaid` takes them from Claude Code's own record. `billed` is what Claude reports for the whole run: input + cache writes + output, and separately the cached input it read again."""
import json, statistics as st, sys
from pathlib import Path
import tiktoken

sys.stdout.reconfigure(encoding="utf-8")
enc = tiktoken.get_encoding("o200k_base")
count = lambda text: len(enc.encode(text, disallowed_special=()))
ROOT, out = Path(__file__).resolve().parent / sys.argv[1], {}


def through(run):
    calls = answers = pictures = own = 0
    for line in (run / "stream.jsonl").open(encoding="utf-8"):
        e = json.loads(line)
        if e.get("type") not in ("assistant", "user") or not isinstance(e["message"]["content"], list):
            continue
        for part in e["message"]["content"]:
            if part.get("type") == "tool_use":
                own += not part["name"].startswith("mcp__")  # Claude Code's own tools: looking for a deferred tool, reading a file
                calls += count(part["name"] + json.dumps(part["input"], ensure_ascii=False))
            elif part.get("type") == "tool_result":
                got = part.get("content") or ""
                for piece in got if isinstance(got, list) else [{"type": "text", "text": got}]:
                    if piece.get("type") == "image":
                        pictures += 1
                    else:
                        answers += count(piece.get("text") or json.dumps(piece, ensure_ascii=False))
    return calls, answers, pictures, own


def unsaid(run):
    """The tokens and the cost of an agent that was ended at the time limit, from Claude Code's own record of the session, which has the final count of every answer. The same sums and prices give exactly what Claude reported for all of 192 finished agents. The record is copied to claude-records, since Claude Code deletes its own after a while."""
    with (run / "stream.jsonl").open(encoding="utf-8") as lines:
        session = next(e["session_id"] for e in map(json.loads, lines) if e.get("session_id"))
    seen = {}
    for line in (Path(__file__).resolve().parent / f"claude-records/{session}.jsonl").open(encoding="utf-8"):
        e = json.loads(line)
        if e.get("type") == "assistant" and e["message"].get("usage"):
            seen[e["message"]["id"]] = e["message"]["usage"]
    u = {k: sum(m.get(k) or 0 for m in seen.values()) for k in ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens")}
    return u, (4 * u["input_tokens"] + 8 * u["cache_creation_input_tokens"] + 0.2 * u["cache_read_input_tokens"] + 20 * u["output_tokens"]) / 1e6


for file in sorted(ROOT.glob("*/result.json")):
    r = json.loads(file.read_text(encoding="utf-8"))
    untold = r["cost"] is None and r.get("timed_out")
    if untold:
        r["usage"], r["cost"] = unsaid(file.parent)
    u = r["usage"] or {}
    calls, answers, pictures, own = through(file.parent)
    out.setdefault(r["task"], {}).setdefault(r["tool"], []).append(dict(
        number=r["number"], passed=r["passed"], failed=[c["check"] for c in r["checks"] if not c["passed"]], checks=len(r["checks"]), seconds=r["seconds"], cost=r["cost"],
        calls=r["tool_calls"], own=own, through=calls + answers, written=calls, answered=answers, pictures=pictures, output=u.get("output_tokens", 0),
        billed=u.get("input_tokens", 0) + u.get("cache_creation_input_tokens", 0) + u.get("output_tokens", 0), reread=u.get("cache_read_input_tokens", 0), **({"from_record": True} if untold else {})))
(ROOT / "report.json").write_text(json.dumps(out, indent=1), encoding="utf-8")
KEYS = ("seconds", "cost", "calls", "through", "billed", "reread")
means = {t: {tool: {k: st.mean(r[k] for r in rs) for k in KEYS} for tool, rs in tools.items()} for t, tools in out.items()}
print(f"{'prompt':9}{'tool':17}{'passed':>8}" + "".join(f"{k:>11}" for k in KEYS))
for t, tools in means.items():
    for tool, m in tools.items():
        rs = out[t][tool]
        print(f"{t:9}{tool:17}{sum(r['passed'] for r in rs):>5}/{len(rs)} " + "".join(f"{m[k]:>11.2f}" if k == "cost" else f"{m[k]:>11.0f}" for k in KEYS) + "   " + "; ".join(sorted({f for r in rs for f in r['failed']})))
tools = [t for t in ("renium", "studio-mcp", "robloxstudio-mcp") if any(t in m for m in means.values())]
shared = [t for t in means if all(tool in means[t] for tool in tools)]
if len(tools) > 1 and shared:
    total = {tool: {k: sum(means[t][tool][k] for t in shared) for k in KEYS} for tool in tools}
    for tool, m in total.items():
        print(f"{len(shared)} tasks  {tool:17}{'':9}" + "".join(f"{m[k]:>11.2f}" for k in KEYS))
    print("(the sum of each prompt's mean: one run of every prompt)")
    for other in tools[1:]:
        print(f"{other} / {tools[0]}", {k: round(total[other][k] / total[tools[0]][k], 2) for k in KEYS})
