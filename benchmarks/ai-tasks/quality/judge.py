"""The blind panel: independent judges who see a game's pictures and the prompt, nothing else.

    python judge.py SET [CODE...]      SET/play/CODE/*.png -> SET/judged/CODE-1.json ... -3.json (answers that are there are kept)

Every judge is a fresh Claude Code call without tools, settings, memory or project files, in an empty folder.
It gets the prompt from tasks.json (not the prompt.txt of a run, which ends with a file name that tells the tool)
and the pictures inside the message, so it never sees a path or a code.
"""
import base64
import io
import json
import os
import random
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import psutil
from PIL import Image

HERE = Path(__file__).resolve().parent
BOOK = json.loads((HERE / "rules.json").read_text(encoding="utf-8"))
RULES, ASKED = BOOK["panel"], {name: task["panel"] for name, task in BOOK["tasks"].items() if task["made"]}
PANEL = json.loads((HERE / "panel.json").read_text(encoding="utf-8"))
TASKS = json.loads((HERE.parent / "tasks.json").read_text(encoding="utf-8"))
CLAUDE = os.environ.get("BENCH_CLAUDE", "claude")
AT_ONCE = int(os.environ.get("BENCH_JUDGES", 1))
FREE_GB = float(os.environ.get("BENCH_FREE_GB", 1.5))  # with less free memory no judge starts
QUIET = 0x08000000 | 0x00004000 if os.name == "nt" else 0  # no window, and everything else on the computer goes first
GATE, LAST = threading.Lock(), [0.0]


def picture(file):
    im = Image.open(file).convert("RGB")
    if im.width > PANEL["width"]:
        im = im.resize((PANEL["width"], round(im.height * PANEL["width"] / im.width)), Image.LANCZOS)
    out = io.BytesIO()
    im.save(out, "JPEG", quality=90)
    return {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": base64.b64encode(out.getvalue()).decode()}}


def schema(task):
    answer = {"type": "object", "properties": {"why": {"type": "string"}, "score": {"type": "integer", "minimum": 0, "maximum": 4}}, "required": ["why", "score"], "additionalProperties": False}
    extras = {"type": "object", "properties": {"found": {"type": "array", "items": {"type": "string"}}, "score": {"type": "number", "enum": [0, 0.5, 1]}}, "required": ["found", "score"], "additionalProperties": False}
    names = ASKED[task]
    return {"type": "object", "properties": {**{n: answer for n in names}, "extras": extras}, "required": [*names, "extras"], "additionalProperties": False}


def message(folder, task, before):
    """The same words for every game of a prompt; only the pictures differ."""
    captions = PANEL["captions"][task]
    parts = [{"type": "text", "text": f"THE REQUEST\n\n{TASKS[task]['prompt']}\n\nABOUT THE PICTURES\n\n{PANEL['notes']}" + (f" {PANEL['before']}" if before else "")}]
    for name, caption in PANEL["before_pictures"].get(task, {}).items() if before else ():
        parts += [{"type": "text", "text": f"BEFORE: {caption}"}, picture(before / f"{name}.png")]
    stuck = json.loads((folder / "facts.json").read_text(encoding="utf-8")).get("stuck")
    for name, caption in captions.items():
        if stuck and not (folder / f"{name}.png").exists():
            parts += [{"type": "text", "text": f"PICTURE {name.split('-')[0]}: {caption}. There is none, because the game does not let a player get this far."}]
            continue
        parts += [{"type": "text", "text": f"PICTURE {name.split('-')[0]}: {caption}"}, picture(folder / f"{name}.png")]
    lines = ["THE QUESTIONS", ""]
    for name in ASKED[task]:
        q = RULES["questions"][name]
        lines.append(f"{name}: {q['text']} " + "; ".join(f"{n} = {q[n]}" for n in "43210"))
    lines.append(f"extras: {RULES['extras']['text']} " + "; ".join(f"{n} = {RULES['extras'][n]}" for n in ("1", "0.5", "0")))
    lines += ["", "Answer each with a reason of one or two sentences first, then the number."]
    return parts + [{"type": "text", "text": "\n".join(lines)}]


def ask(content, task):
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith(("CLAUDE", "RENIUM", "ANTHROPIC", "T3", "MCP_", "AI_AGENT", "BENCH", "QUALITY"))}
    env["CLAUDE_CODE_DISABLE_AUTO_MEMORY"] = "1"
    command = [CLAUDE, "-p", "--model", PANEL["model"], "--effort", PANEL["effort"], "--tools", "", "--setting-sources", "", "--strict-mcp-config", "--no-session-persistence",
               "--system-prompt", PANEL["system"], "--json-schema", json.dumps(schema(task)), "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"]
    line = json.dumps({"type": "user", "message": {"role": "user", "content": content}}) + "\n"
    with tempfile.TemporaryDirectory() as empty:
        done = subprocess.run(command, input=line, cwd=empty, env=env, capture_output=True, text=True, encoding="utf-8", timeout=600, creationflags=QUIET)
    last = [x for x in map(json.loads, filter(lambda x: x.startswith("{"), done.stdout.splitlines())) if x.get("type") == "result"]
    if not last or not last[0].get("structured_output"):
        raise RuntimeError((done.stdout + done.stderr)[-500:])
    return {"answers": last[0]["structured_output"], "model": list(last[0].get("modelUsage", {})), "cost": last[0].get("total_cost_usd")}


def judge(job):
    folder, task, before, to = job
    with GATE:  # one start after the other, ten seconds apart, so each sees the memory the last one took
        while time.time() < LAST[0] + 10 or psutil.virtual_memory().available < FREE_GB * 2**30:
            time.sleep(2)
        LAST[0] = time.time()
    try:
        to.write_text(json.dumps(ask(message(folder, task, before), task), indent=1), encoding="utf-8")
    except Exception as problem:  # noqa: BLE001
        print(to.name, repr(problem)[:300], flush=True)
        return
    print(to.name, flush=True)


if __name__ == "__main__":
    name, codes = sys.argv[1], sys.argv[2:]
    play, judged, before = HERE / name / "play", HERE / name / "judged", HERE / "before"
    judged.mkdir(exist_ok=True)
    jobs = []
    for folder in sorted(play.iterdir()):
        task = folder.name.split("-")[0]
        if task in PANEL["captions"] and (folder / "facts.json").exists() and (not codes or folder.name in codes):
            jobs += [(folder, task, before if task in PANEL["before_pictures"] else None, judged / f"{folder.name}-{n}.json") for n in range(1, PANEL["judges"] + 1)]
    jobs = [j for j in jobs if not j[3].exists()]
    random.shuffle(jobs)
    with ThreadPoolExecutor(AT_ONCE) as pool:
        list(pool.map(judge, jobs))
