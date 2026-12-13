"""Render the README figures with Python, Playwright and local Chrome.

See the root README for sample sizes and methodology. The numbers below are
a public snapshot. Rendering doesn't need the private fixture or Studio.
"""
from pathlib import Path

from playwright.sync_api import sync_playwright

CSS = """
* { box-sizing:border-box }
body { margin:0; background:#0d1117; color:#f0f4fa; font:16px 'Segoe UI', sans-serif;
       font-variant-numeric:tabular-nums }
main { width:940px; padding:28px 32px 26px; border:1px solid #293341; border-radius:16px;
       background:#121a24 }
header { display:flex; align-items:center; justify-content:space-between }
h1 { margin:0; font-size:26px; letter-spacing:-.6px; font-weight:650 }
small { color:#abd2ff; background:#192c43; padding:5px 10px; border-radius:5px; font-weight:600 }
p,footer { margin:7px 0 0; font-size:15px; color:#adbbcc; line-height:1.45 }
section { align-items:center; padding:18px 0 9px; color:#aab8ca; font-weight:600; font-size:13px;
          text-transform:uppercase; letter-spacing:1.1px }
article,section { display:grid; grid-template-columns:245px 1fr 1fr; gap:26px }
article { border-top:1px solid #26303d; padding:11px 0; font-weight:500; align-items:center }
article div { display:grid; grid-template-columns:1fr 85px; gap:8px; align-items:center; text-align:right }
i { background:#25303f; height:10px; border-radius:3px; overflow:hidden }
b { display:block; height:100%; border-radius:3px; background:currentColor }
article div:first-of-type,section span:nth-child(2) { color:#70b8ff }
article div:last-of-type,section span:last-child { color:#63d7bd }
footer { border-top:1px solid #324054; padding-top:14px; font-size:14px }
.wide { grid-template-columns:192px 1fr 322px }
.wide div { grid-template-columns:1fr 92px }
.wide div:first-of-type { color:#aab8ca }
.wide:last-of-type div:first-of-type { color:#63d7bd }
em { color:#bdcadb; font-size:15px; font-style:normal; font-weight:400 }
"""


def bar(value, maximum, unit):
    if value is None:
        return '<em>Failed after 33+ min</em>'
    assert 0 <= value <= maximum
    number = f"{value:,}" if isinstance(value, int) else f"{value:.2f}"
    label = f"{number} {unit}".strip()
    return f'<div><i><b style="width:{100 * value / maximum}%"></b></i>{label}</div>'


def group(labels, rows, limits, units=("", "")):
    """Use None as the second unit for a notes column. Zero limits scale by row."""
    style = ' class="wide"' if units[1] is None else ''
    head = ''.join(f'<span>{label}</span>' for label in labels)
    html = f'<section{style}>{head}</section>'
    for name, a, b in rows:
        first = bar(a, limits[0] or max(a, b), units[0])
        last = f'<em>{b}</em>' if style else bar(b, limits[1] or max(a, b), units[1])
        html += f'<article{style}>{name}{first}{last}</article>'
    return html


def chart(name, title, badge, intro, body, note):
    page.set_content(f"""<style>{CSS}</style><main>
        <header><h1>{title}</h1><small>{badge}</small></header>
        <p>{intro}</p>{body}<footer>{note}</footer></main>""")
    page.locator("main").screenshot(path=Path(__file__).with_name(name + ".png"))


with sync_playwright() as pw:
    browser = pw.chromium.launch(channel="chrome")
    page = browser.new_page(viewport={"width": 960, "height": 1100}, device_scale_factor=2)

    edits = [
        ("Check an unchanged push", 0.111, 0.31),
        ("Push one script", 0.191, 0.36),
        ("Push one property", 0.250, 0.36),
        ("Push 500 changed parts", 0.274, 0.35),
        ("Pull one property", 0.418, 0.44),
        ("Start Live Sync", 0.469, 0.36),
        ("Push 200 scripts", 0.540, 0.34),
        ("Clear a Terrain region", 0.811, 0.51),
        ("Fill a Terrain region", 0.901, 0.63),
    ]
    whole = [
        ("Save and close Studio", 2.155, 1.13),
        ("Pull into an empty project", 2.271, 0.93),
        ("Push into an empty place", 7.390, 1.21),
        ("Read back after the push", 3.198, 0.99),
    ]
    chart("renium-202k-operations", "Syncing a 202k-instance place", "Renium 0.6.18",
          "Windows x64 · Three runs per operation · Studio already open",
          group(("Everyday changes", "Median time · 0–1 s", "Peak RAM · 0–1.5 GiB"), edits, (1, 1.5), ("s", "GiB"))
          + group(("Whole place", "Median time · 0–8 s", "Peak RAM · 0–1.5 GiB"), whole, (8, 1.5), ("s", "GiB")),
          "The full push returns before readback finishes. Peak RAM is the largest working set sampled for the CLI or daemon, excluding Studio.")

    sizes = [
        ("Source .rbxl", 37.087972, "One binary place file"),
        ("Renium 0.6.17", 36.999642, "33.07 MB of stores + 3.93 MB of scripts"),
        ("Renium 0.6.18", 27.445688, "23.51 MB of stores + 3.93 MB of scripts"),
    ]
    chart("tool-comparison-disk-size", "Project size fell by 26%", "Store v14",
          "202,552 instances in the source file · 18 stores and 684 Luau files in each project",
          group(("Format", "File sizes · 0–40 MB", "Contents"), sizes, (40, None), ("MB", None)),
          "Both releases produced identical scripts and builds. Totals use unrounded bytes from src/ and instances/.")

    offline = [
        ("Import .rbxl into files", 1.4025, 1.34015),
        ("Repack current stores", 0.6782, 0.6307),
        ("Build .rbxl from files", 1.46635, 1.30455),
    ]
    chart("tool-comparison-speed-memory", "Offline work on the same place file", "Windows x64",
          "37.09 MB source · Median elapsed time · Both columns use the same 0–1.6 second scale",
          group(("Operation", "Renium 0.6.17", "Renium 0.6.18"), offline, (1.6, 1.6), ("s", "s")),
          "Four imports, four repacks and twelve builds per version. Each release won one of the two build batches.")

    # November 2026 trials. Task times include only successful runs.
    tasks = [
        ("Daily calendar bugs", 174, 55), ("Ranked shield bugs", 163, 62),
        ("Honk shop bugs", 172, 63), ("Win streak playtest", 148, 102),
        ("Obby playtest", 251, 132), ("Mute Honks setting", 211, 134),
        ("Quest ID migration", 291, 152), ("Lobby network traffic", 315, 162),
        ("Number format refactor", 259, 180), ("Promo codes", 366, 184),
        ("What’s New panel", 315, 372), ("Skid Pad map", None, 205),
    ]
    chart("ai-real-tasks-speed", "Time spent on 12 game tasks", "November 2026",
          "On the 11 tasks both completed, Studio MCP took 44.4 minutes and Renium took 26.6 minutes.",
          group(("Task", "Roblox Studio MCP", "Renium"), tasks, (400, 400), ("s", "s")),
          "Mean time per successful attempt. Renium passed 46 of 48 runs. Studio MCP passed 11 of 12.")

    calls = [
        ("Read a script", 2672, 1928), ("Run Luau in Edit", 550, 362),
        ("Search scripts", 783, 477), ("Run Luau on the server", 222, 117),
        ("List a subtree", 1867, 274), ("Read the console", 1040, 107),
    ]
    chart("ai-tokens-comparison", "Tokens per tool call", "November 2026",
          "30,000 calls per tool · 774 tokens on average with Studio MCP and 493 with Renium",
          group(("Selected calls", "Roblox Studio MCP", "Renium 0.6.6"), calls, (0, 0)),
          "Tool definitions cost 18,602 tokens for Studio MCP and 4,443 for Renium. Each row has its own scale.")
    browser.close()
