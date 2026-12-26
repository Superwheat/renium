"""python chart.py RESULTS OUT_DIR   draws ai-tasks-speed and ai-tasks-tokens (.html and .png) from RESULTS/report.json, in the look of the published charts."""
import json, statistics as st, sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent
data = json.loads((ROOT / sys.argv[1] / "report.json").read_text(encoding="utf-8"))
out = Path(sys.argv[2]).resolve()
out.mkdir(parents=True, exist_ok=True)
style = f"<style>{(ROOT / 'chart.css').read_text(encoding='utf-8')}</style>"
NAMES = {"coins": ("Coin game", "new game"), "obby": ("Obby", "new game"), "sword": ("Sword", "new game"), "saves": ("Lost coins", "bug fix"), "lag": ("Lag after 10 minutes", "bug fix"),
         "pets": ("Pet shop", "feature"), "trading": ("Trading", "feature"), "phone": ("Shop on phones", "ui fix")}
R, M = "renium", "studio-mcp"
mean = {t: {tool: {k: st.mean(r[k] for r in rs) for k in ("seconds", "through", "calls", "cost")} for tool, rs in tools.items()} for t, tools in data.items()}
tasks = [t for t in NAMES if t in mean and len(mean[t]) == 2]
total = {tool: {k: sum(mean[t][tool][k] for t in tasks) for k in ("seconds", "through", "calls", "cost")} for tool in (R, M)}
passed = {tool: [r["passed"] for t in tasks for r in data[t][tool]] for tool in (R, M)}
each = sorted({len(data[t][tool]) for t in tasks for tool in (R, M)})


def clock(s):
    return f"{int(round(s)) // 60}m {int(round(s)) % 60:02d}s" if round(s) >= 60 else f"{round(s)} s"


def kilo(n):
    return f"{n / 1000:.1f}k" if n < 100_000 else f"{n / 1000:.0f}k"


def faster(key):
    return total[M][key] / total[R][key]


def page(title, head, key, show, top, unit, kpis):
    rows = ""
    for t in sorted(tasks, key=lambda t: mean[t][M][key]):
        bars = ""
        for tool, css, blue in ((M, "p-mcp", ""), (R, "p-ren", " b")):
            v = mean[t][tool][key]
            bars += f'<div class="p-bar"><div class="p-trk"><div class="{css}" style="width:{v / top * 100:.1f}%"></div></div><div class="p-val{blue}">{show(v)}</div></div>'
        ratio = mean[t][M][key] / mean[t][R][key]
        rows += f'<div class="t-row"><div><div class="t-lbl">{NAMES[t][0]}</div><div class="t-cat">{NAMES[t][1]}</div></div><div class="pair">{bars}</div><div class="ratio{" slow" if ratio < 1 else ""}">{ratio:.1f}x</div></div>\n'
    boxes = "".join(f'<div class="kpi"><div class="kpi-num">{a}</div><div class="kpi-lbl">{b}</div><div class="kpi-sub">{c}</div></div>' for a, b, c in kpis)
    return f"""<!doctype html><html><head><meta charset="utf-8">{style}</head><body>
<div class="card" id="chart">
<div class="hdr"><div><div class="title">{title}</div><div class="sub">8 prompts, {each[0] if len(each) == 1 else f"{each[0]} to {each[-1]}"} runs each per tool &middot; Claude Opus 5.6, high effort &middot; finished games checked in Play</div></div>
<div class="legend"><span class="lg-item"><span class="swatch sw-mcp"></span>Studio MCP</span><span class="lg-item"><span class="swatch sw-ren"></span>Renium 0.7.7</span></div></div>
<div class="kpi-row">{boxes}</div>
<div class="cols-head"><div>Prompt</div><div>{head} (0 to {unit})</div><div style="text-align:right">Ratio</div></div>
{rows}</div></body></html>"""


def limit(key, step):
    return (max(mean[t][tool][key] for t in tasks for tool in (R, M)) // step + 1) * step


runs = (f"{sum(passed[R])} / {len(passed[R])} passed", f"Studio MCP {sum(passed[M])} / {len(passed[M])}", "Runs whose finished game passed every check")
speed, tokens = f"{round((faster('seconds') - 1) * 100)}% faster", f"{faster('through'):.1f}x more token efficient"
s, k = limit("seconds", 60), limit("through", 10_000)
pages = {
    "ai-tasks-speed": page("Making and fixing games: Renium vs Roblox Studio MCP", "Mean time per run", "seconds", clock, s, f"{int(s // 60)} min",
                           [(speed, f"{total[R]['seconds'] / 60:.1f} min vs {total[M]['seconds'] / 60:.1f} min", "One run of all 8 prompts"),
                            (tokens, f"{kilo(total[R]['through'])} vs {kilo(total[M]['through'])} tokens", "Tool calls and their answers (o200k_base)"), runs]),
    "ai-tasks-tokens": page("Tool tokens per prompt: Renium vs Roblox Studio MCP", "Mean tool tokens per run", "through", kilo, k, f"{int(k // 1000)}k",
                            [(tokens, f"{kilo(total[R]['through'])} vs {kilo(total[M]['through'])} tokens", "Tool calls and their answers (o200k_base)"),
                             (f"{total[R]['calls']:.0f} tool calls", f"Studio MCP {total[M]['calls']:.0f}", "One run of all 8 prompts"),
                             (f"{round((1 - total[R]['cost'] / total[M]['cost']) * 100)}% cheaper", f"${total[R]['cost']:.2f} vs ${total[M]['cost']:.2f}", "API list prices, everything Claude read and wrote")]),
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
