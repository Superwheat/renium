"""Every prompt three times with Renium and three times with Roblox Studio MCP, all runs new, one agent at a time.

    python rounds.py BUILD_DIR RESULTS NUMBER...     skips what already has a result, so it can be started again

BUILD_DIR holds the published Renium; its plugin must be the installed one. The two tools run a prompt right after each other and take turns going first.
When the PC ran out of memory in a run, that prompt runs again with both tools, whatever its results were."""
import hashlib, json, os, subprocess, sys, time
from pathlib import Path

import psutil

ROOT = Path(__file__).resolve().parent
build, results, numbers = Path(sys.argv[1]).resolve(), sys.argv[2], [int(n) for n in sys.argv[3:]]
os.environ.update(BENCH_BIN=str(build), BENCH_RUNS=results, PYTHONIOENCODING="utf-8", PYTHONUNBUFFERED="1")
from bench import free_gb  # noqa: E402
TOOLS, TASKS = ("renium", "studio-mcp"), ("coins", "obby", "sword", "saves", "lag", "pets", "phone", "trading")
LOW_SECONDS = 10
installed = Path(os.environ["LOCALAPPDATA"]) / "Roblox/Plugins/Renium.rbxm"
same = [hashlib.sha256(p.read_bytes()).hexdigest() for p in (installed, build / "Renium.rbxm")]
if same[0] != same[1]:
    sys.exit("the installed plugin is not the one of this build")


def say(*words):
    print(time.strftime("%H:%M:%S"), *words, flush=True)


def folder(run):
    return ROOT / results / f"{run[0]}-{run[1]}-{run[2]}"


def result(run):
    file = folder(run) / "result.json"
    return json.loads(file.read_text(encoding="utf-8")) if file.exists() else {}


def testing():
    """Whether another project's Studio runs a test with a server and clients of its own, which takes about 6 GB."""
    for p in psutil.process_iter(["name", "cmdline"]):
        if p.info["name"] == "RobloxStudioBeta.exe" and "StartServer" in " ".join(p.info["cmdline"] or []):
            return True
    return False


def go(run):
    start = time.time()
    # The PC is in use: a run starts when there is room for it and nothing else keeps the processor busy.
    while free_gb() < 5.5 or testing() or psutil.cpu_percent(5) > 40:
        time.sleep(2)
        if time.time() - start > 21600:
            sys.exit(f"no room for six hours: {free_gb():.1f} GB free, processor {psutil.cpu_percent(5)} %")
    subprocess.run([sys.executable, "bench.py", "run", *map(str, run)], cwd=ROOT, stdin=subprocess.DEVNULL, creationflags=0x08000000)


def again(runs):
    """Puts a round's runs of one prompt aside when fewer than 0.5 GB were free for 10 s or more of one of them, whatever their results were.
    A test with several players that the agent itself started is part of its work and counts."""
    if not any(result(r).get("low_memory_seconds", 0) >= LOW_SECONDS and not result(r).get("own_test_studios") for r in runs):
        return False
    for run in filter(result, runs):
        aside = ROOT / "redo" / f"{results}-{folder(run).name}-{time.strftime('%H%M%S')}"
        aside.parent.mkdir(exist_ok=True)
        for wait in range(60):
            try:
                folder(run).rename(aside)
                break
            except PermissionError:  # its Studio is still closing
                time.sleep(2)
    say(*(folder(r).name for r in runs), "ran out of memory, this prompt runs again with both")
    return True


def prompt(task, number, first):
    runs = [(task, TOOLS[(first + k) % 2], number) for k in range(2)]
    aside = [len(list((ROOT / "redo").glob(f"{results}-{folder(r).name}-??????"))) for r in runs]
    for tries in range(max(aside), 5):
        for run in runs:
            if not result(run):
                go(run)
            if tries < 4 and again(runs):
                break
        if all(map(result, runs)):
            return
    if all(not result(r) or result(r).get("error") for r in runs):
        sys.exit(f"{task} {number}: neither agent finished")


for number in numbers:
    for place, task in enumerate(TASKS):
        prompt(task, number, place + number)
    say("round", number, "done")
say("all rounds done")
