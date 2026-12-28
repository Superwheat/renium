"""python chart.py RESULTS OUT_DIR [VERSION] [QUALITY]   draws ai-tasks-speed and ai-tasks-tokens (.html and .png) from RESULTS/report.json, in the look of the published charts. QUALITY: the quality.json of that set, its score stands beside every bar then."""
import json, statistics as st, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent
data = json.loads((ROOT / sys.argv[1] / "report.json").read_text(encoding="utf-8"))
out = Path(sys.argv[2]).resolve()
out.mkdir(parents=True, exist_ok=True)
style = f"<style>{(ROOT / 'chart.css').read_text(encoding='utf-8')}</style>"
version = sys.argv[3] if len(sys.argv) > 3 else "0.7.7"
judged = json.loads(Path(sys.argv[4]).read_text(encoding="utf-8")) if len(sys.argv) > 4 else {}
score = judged.get("score")
NAMES = {"coins": ("Coin game", "new game"), "obby": ("Obby", "new game"), "sword": ("Sword", "new game"), "saves": ("Lost coins", "bug fix"), "lag": ("Lag after 10 minutes", "bug fix"),
         "pets": ("Pet shop", "feature"), "trading": ("Trading", "feature"), "phone": ("Shop on phones", "ui fix")}
R, M, T = "renium", "studio-mcp", "robloxstudio-mcp"
THERE = [t for t in (T, M, R) if t in data["coins"]]
LOOK = {R: ("p-ren", " b", "sw-ren", f"Renium {version}"), M: ("p-mcp", "", "sw-mcp", "Studio MCP"), T: ("p-rsm", "", "sw-rsm", "robloxstudio-mcp")}
mean = {t: {tool: {k: st.mean(r[k] for r in rs) for k in ("seconds", "through", "calls", "cost")} for tool, rs in tools.items()} for t, tools in data.items()}
tasks = [t for t in NAMES if t in mean and len(mean[t]) == len(THERE)]
total = {tool: {k: sum(mean[t][tool][k] for t in tasks) for k in ("seconds", "through", "calls", "cost")} for tool in THERE}
passed = {tool: [r["passed"] for t in tasks for r in data[t][tool]] for tool in THERE}
each = sorted({len(data[t][tool]) for t in tasks for tool in THERE})


def clock(s):
    return f"{int(round(s)) // 60}m {int(round(s)) % 60:02d}s" if round(s) >= 60 else f"{round(s)} s"


def kilo(n):
    return f"{n / 1000:.1f}k" if n < 100_000 else f"{n / 1000:.0f}k"


def faster(key, other=M):
    return total[other][key] / total[R][key]


def page(title, head, key, show, top, unit, kpis):
    rows = ""
    for t in sorted(tasks, key=lambda t: mean[t][M][key]):
        bars = ""
        for tool in THERE:
            css, blue, v = *LOOK[tool][:2], mean[t][tool][key]
            bars += f'<div class="p-bar"><div class="p-trk"><div class="{css}" style="width:{v / top * 100:.1f}%"></div></div><div class="p-val{blue}">{show(v)}</div>' + (f'<div class="p-score{blue}">{score[tool][t]:.0f}%</div>' if score else "") + "</div>"
        ratios = {o: mean[t][o][key] / mean[t][R][key] for o in THERE if o != R}
        lines = "".join(f'<div class="ratio{" slow" if ratios.get(o, 1) < 1 else ""}">{f"{ratios[o]:.1f}x" if o in ratios else "&nbsp;"}</div>' for o in THERE if len(THERE) > 2 or o != R)
        rows += f'<div class="t-row"><div><div class="t-lbl">{NAMES[t][0]}</div><div class="t-cat">{NAMES[t][1]}</div></div><div class="pair">{bars}</div><div class="ratios">{lines}</div></div>\n'
    boxes = "".join(f'<div class="kpi"><div class="kpi-num">{a}</div><div class="kpi-lbl">{b}</div><div class="kpi-sub">{c}</div></div>' for a, b, c in kpis)
    return f"""<!doctype html><html><head><meta charset="utf-8">{style}</head><body>
<div class="card{" scored" if score else ""}" id="chart">
<div class="hdr"><div><div class="title">{title}</div><div class="sub">8 prompts, {each[0] if len(each) == 1 else f"{each[0]} to {each[-1]}"} runs each per tool &middot; Claude Opus 5.6, high effort &middot; finished games checked in Play</div></div>
<div class="legend">{"".join(f'<span class="lg-item"><span class="swatch {LOOK[t][2]}"></span>{LOOK[t][3]}</span>' for t in THERE)}</div></div>
<div class="kpi-row{" four" if len(kpis) == 4 else ""}">{boxes}</div>
<div class="cols-head"><div>Prompt</div>{f'<div class="bars-head"><span>{head} (0 to {unit})</span><span></span><span>Quality</span></div>' if score else f"<div>{head} (0 to {unit})</div>"}<div style="text-align:right">Ratio</div></div>
{rows}</div></body></html>"""


def limit(key, step):
    return (max(mean[t][tool][key] for t in tasks for tool in THERE) // step + 1) * step


def pace(t):
    r = faster("seconds", t)
    return round((r - 1) * 100) if r >= 1 else -round((1 / r - 1) * 100)


others = [t for t in (M, T) if t in THERE]
rest = lambda show: ", ".join(f"{LOOK[t][3]} {show(t)}" for t in others)


def said(show):
    """What of Renium and of every other tool, by name."""
    return show(R) + " vs " + " vs ".join(show(t) for t in others) if len(others) == 1 else f"Renium {show(R)}, {rest(show)}"


def lead(shares, word):
    return f"{shares[0]} {word}" if len(shares) == 1 else f"{' / '.join(shares)} {word}"


def sided(shares, better, worse):
    """The other tools' shares over Renium, with one word for all when they point the same way."""
    if len({s >= 0 for s in shares}) == 1:
        return lead([f"{abs(s)}%" for s in shares], better if shares[0] >= 0 else worse)
    return " / ".join(f"{abs(s)}% {better if s >= 0 else worse}" for s in shares)


runs = (f"{sum(passed[R])} / {len(passed[R])} passed", rest(lambda t: f"{sum(passed[t])} / {len(passed[t])}"), "Runs whose finished game passed every check")
speed = sided([pace(t) for t in others], "faster", "slower")
tokens = lead([f"{faster('through', t):.1f}x" for t in others], "more token efficient")
cheaper = sided([round((1 - total[R]["cost"] / total[t]["cost"]) * 100) for t in others], "cheaper", "dearer")
order = "One run of all 8 prompts" if len(others) == 1 else "One run of all 8 prompts, " + " / ".join(f"vs {LOOK[t][3]}" for t in others)
minutes, amount = said(lambda t: f"{total[t]['seconds'] / 60:.1f} min"), said(lambda t: kilo(total[t]["through"])) + (" tokens" if len(others) == 1 else "")
s, k = limit("seconds", 60), limit("through", 10_000)
quality = [(f"{score[R]['all']:.0f}% quality score", rest(lambda t: f"{score[t]['all']:.0f}%"), "What was asked for and how well it is made, judged blind" + (": no clear difference" if all(low <= 0 <= high for low, high in (d["score"] for d in judged["Renium minus, 95%"].values())) else ""))] if score else []
pages = {
    "ai-tasks-speed": page("Making and fixing games: Renium vs Roblox Studio MCP" if len(others) == 1 else "Making and fixing games: time per prompt", "Mean time per run", "seconds", clock, s, f"{int(s // 60)} min",
                           [(speed, minutes, order), (tokens, amount, "Tool calls and their answers (o200k_base)"), runs, *quality]),
    "ai-tasks-tokens": page("Tool tokens per prompt: Renium vs Roblox Studio MCP" if len(others) == 1 else "Making and fixing games: tool tokens per prompt", "Mean tool tokens per run", "through", kilo, k, f"{int(k // 1000)}k",
                            [(tokens, amount, "Tool calls and their answers (o200k_base)"),
                             (f"{total[R]['calls']:.0f} tool calls", rest(lambda t: f"{total[t]['calls']:.0f}"), "One run of all 8 prompts"),
                             (cheaper, said(lambda t: f"${total[t]['cost']:.2f}"), "API list prices, everything Claude read and wrote"), *quality]),
}
from playwright.sync_api import sync_playwright  # noqa: E402
with sync_playwright() as p:
    browser = p.chromium.launch(channel="chrome", headless=True)
    tab = browser.new_page(viewport={"width": 1100, "height": 1200}, device_scale_factor=2)
    for name, html in pages.items():
        (out / f"{name}.html").write_text(html, encoding="utf-8")
        tab.set_content(html)
        tab.locator("#chart").screenshot(path=str(out / f"{name}.png"), omit_background=True)
    browser.close()
print(speed, "|", tokens, "|", runs[:2])
