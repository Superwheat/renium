"""Times Play in an open Studio: solo and multiplayer starts, stops, a start right
after a stop, and restarts.

    python -I tools/plugin_ws_bridge/tests/live/play-timing.py --cwd PROJECT [--place NAME] [--players 2] [--rounds 1]

Run it on a scratch place with no Play session running and no other Studio
testing. Each line gives the seconds the command took and splits them at the
moments Studio logged:

    asked to stop    Studio got the stop; the time before it is Renium's
    test closed      the last test DataModel unloaded, close callbacks included
    asked to start   Studio got the start; the time before it is Renium's
    playable         the last player can play
    answered         the command returned; the time before it is Renium's
"""

import argparse
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

LOGS = Path.home() / "Library/Logs/Roblox" if sys.platform == "darwin" else Path(os.environ["LOCALAPPDATA"]) / "Roblox/logs"
NO_WINDOW = 0x08000000 if os.name == "nt" else 0
LINE = re.compile(r"\S+Z,([\d.]+),")
MARKS = (
    ("asked to stop", re.compile(r"stopPlaySoloImpl|Sending test result to"), min),
    ("test closed", re.compile(r"Unloading plugin 'user_Renium\.rbxm' in datamodel StudioGameStateType_Play"), max),
    ("asked to start", re.compile(r"Handling request to start test"), max),
    ("playable", re.compile(r"PlaySoloPlayableTotalTime"), max),
)
WAITS = ("waitedForStudioMs", "startAttempts", "retriedAfterMs", "readySeconds", "closedProcesses")


def rbx(options, *command):
    place = ["--place", options.place] if options.place else []
    started = time.time()
    done = subprocess.run(
        [options.rbx, "--output-mode", "json", *place, *command],
        cwd=options.cwd, capture_output=True, encoding="utf-8", stdin=subprocess.DEVNULL, timeout=600, creationflags=NO_WINDOW,
    )
    ended = time.time()
    answers = [line for line in done.stdout.splitlines() if line.startswith("{")]
    answer = json.loads(answers[-1]) if answers else {}
    if done.returncode or answer.get("ok") is False or answer.get("playersReady") is False:
        raise SystemExit(f"rbx {' '.join(command)} failed: {done.stdout}{done.stderr}")
    return started, ended, answer


def log_sizes():
    return {log: log.stat().st_size for log in LOGS.glob("*.log")}


def logged_marks(before):
    """What Studio logged since `before`, as (time, mark). A log's lines carry
    exact seconds since the process started, and its file is created with the
    first one; the clock time in a line is up to a second off."""
    found = []
    for log, size in log_sizes().items():
        if size == before.get(log):
            continue
        info = log.stat()
        created = getattr(info, "st_birthtime", info.st_ctime)
        with log.open(encoding="utf-8", errors="replace") as lines:
            seconds = ((float(at[1]), line) for line in lines if (at := LINE.match(line)))
            first = None
            for at, line in seconds:
                first = at if first is None else first
                found += [(created + at - first, mark) for mark, pattern, _ in MARKS if pattern.search(line)]
    return found


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--cwd", required=True, help="Renium project folder")
    parser.add_argument("--place", help="open place, as in rbx --place")
    parser.add_argument("--players", type=int, default=2)
    parser.add_argument("--rounds", type=int, default=1)
    parser.add_argument("--rbx", default="rbx")
    options = parser.parse_args()
    multiplayer = f"{options.players}-player"
    steps = [
        ("solo start", "play", "-s"),
        ("solo stop", "play", "-x"),
        ("solo start after stop", "play", "-s"),
        ("solo restart", "play", "-r"),
        ("solo stop", "play", "-x"),
        (f"{multiplayer} start", "play", "-s", "-p", str(options.players)),
        (f"{multiplayer} restart", "play", "-r"),
        (f"{multiplayer} stop", "play", "-x"),
        (f"solo start after {multiplayer}", "play", "-s"),
        ("solo stop", "play", "-x"),
    ] * options.rounds
    if any(client["role"] != "edit" for client in rbx(options, "cs")[2]["clients"]):
        raise SystemExit("A Play session is running; stop it first")
    before = log_sizes()
    runs = []
    try:
        for label, *command in steps:
            runs.append((label, *rbx(options, *command)))
    finally:
        rbx(options, "play", "-x")
    time.sleep(2)
    logged = logged_marks(before)
    for label, started, ended, answer in runs:
        moments = [("answered", ended)]
        for mark, _, pick in MARKS:
            times = [at for at, name in logged if name == mark and started <= at <= ended]
            if times:
                moments.append((mark, pick(times)))
        moments.sort(key=lambda moment: moment[1])
        previous = started
        parts = []
        for mark, at in moments:
            parts.append(f"{mark} +{at - previous:.2f}")
            previous = at
        waits = " ".join(f"{key}={answer[key]}" for key in WAITS if key in answer)
        print(f"{label:28}{ended - started:7.2f} s   {', '.join(parts)}   {waits}".rstrip())


if __name__ == "__main__":
    main()
