"""python control.py     compares the games with known faults (control/) with what the checks have to notice"""
import json
from pathlib import Path

HERE = Path(__file__).resolve().parent / "control"
wrong = 0
for game, want in json.loads((HERE / "expected.json").read_text(encoding="utf-8")).items():
    file = HERE / "play" / game / "facts.json"
    if not file.exists():
        print(f"{game}: not played")
        continue
    low = {c for c, v in json.loads(file.read_text(encoding="utf-8"))["checks"].items() if v is not None and v < 1}
    missed, extra = set(want["below 1"]) - low - set(want.get("may", [])), low - set(want["below 1"]) - set(want.get("may", []))
    wrong += bool(missed or extra)
    print(f"{game}: {'as it should be' if not missed and not extra else ''}{f' not noticed: {sorted(missed)}' if missed else ''}{f' marked down without a fault: {sorted(extra)}' if extra else ''} (below 1: {sorted(low)})")
print("all as they should be" if not wrong else f"{wrong} wrong")
