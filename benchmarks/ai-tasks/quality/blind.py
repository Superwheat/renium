"""Gives finished games names that say nothing about the tool that made them.

    python blind.py RESULTS SET        copies RESULTS/*/final.rbxl to SET/games/TASK-CODE.rbxl, in random order, and writes who is who to SET/key.sealed.json

Whoever plays or judges the games works on SET/games alone. key.sealed.json is opened by score.py when every game has its score.
"""
import hashlib
import json
import re
import secrets
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent


def main(results, name):
    results, to = Path(results).resolve(), HERE / name
    if (to / "key.sealed.json").exists():
        raise SystemExit(f"{name} has its names already")
    (to / "games").mkdir(parents=True)
    runs = sorted(d for d in results.iterdir() if (d / "final.rbxl").exists())
    key, taken = {}, set()
    for run in sorted(runs, key=lambda _: secrets.token_hex(8)):
        task, tool, number = re.match(r"([a-z]+)-(.+)-(\d+)$", run.name).groups()
        code = secrets.token_hex(2)
        while code in taken:
            code = secrets.token_hex(2)
        taken.add(code)
        shutil.copyfile(run / "final.rbxl", to / "games" / f"{task}-{code}.rbxl")
        key[f"{task}-{code}"] = {"run": run.name, "task": task, "tool": tool, "number": int(number), "sha256": hashlib.sha256((run / "final.rbxl").read_bytes()).hexdigest()}
    (to / "key.sealed.json").write_text(json.dumps(dict(sorted(key.items())), indent=1), encoding="utf-8")
    print(len(key), "games in", to / "games")


if __name__ == "__main__":
    main(*sys.argv[1:3])
