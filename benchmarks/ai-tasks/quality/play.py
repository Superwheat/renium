"""Plays blind copies of finished games, writes what the checks of rules.json saw and takes the panel's pictures.

    python play.py SET [CODE...]      SET/games/CODE.rbxl -> SET/play/CODE/facts.json and *.png
                                      without codes all games, in random order; a game that has its facts is skipped, so it can be stopped and started again
    python play.py SET --once         every game only once, for trying these scripts
    python play.py SET CODE --play N  only play N (1, 2 or 3) of one game, for several screens at once; --join then writes facts.json

A game that falls short in any check is played twice more, each time from nothing, and the middle value of the three counts.
A check that could not be carried out is written as null with the reason, never as a failure of the game, and a set with a null cannot be scored.
Only where the game itself does not let a player get any further, in two fresh starts, the checks after that point are 0 ("stuck" says why).
"""
import json
import os
import random
import statistics as st
import subprocess
import sys
import time
import traceback
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))
from core import Game, Impossible  # noqa: E402

RULES = json.loads((HERE / "rules.json").read_text(encoding="utf-8"))
PLAYS = {}
for name, module in {"coins": "play_coins", "sword": "play_sword", "obby": "play_obby", "saves": "play_island", "lag": "play_island", "phone": "play_phone", "pets": "play_pets", "trading": "play_trading"}.items():
    PLAYS[name] = getattr(__import__(module), name)


class Facts:
    def __init__(self, task):
        self.rows = {c: None for line in RULES["tasks"][task]["lines"] for c in line["checks"]}
        self.why, self.task = {}, task

    def mark(self, check, value, seen=None):
        assert check in self.rows, check
        self.rows[check] = round(float(value if isinstance(value, (int, float)) else bool(value)), 3)
        self.why[check] = seen

    def unmeasured(self):
        return [c for line in RULES["tasks"][self.task]["lines"] for c, text in line["checks"].items() if self.rows[c] is None and "(panel: extras)" not in text]


def one_play(file, out):
    """Plays a game once from nothing."""
    code, began = file.stem, time.time()
    task = code.split("-")[0]
    g, facts, trouble, stuck = Game(file, out), Facts(task), [], None
    for attempt in (1, 2):
        for old in out.glob("*.png"):  # no picture of an earlier try may reach the panel
            old.unlink()
        try:
            g.open()
            PLAYS[task](g, facts)
            break
        except Exception as problem:  # noqa: BLE001
            trouble.append(traceback.format_exc()[-1500:])
            print(code, "try", attempt, trouble[-1], flush=True)
            if isinstance(problem, Impossible) and attempt == 2:
                stuck = str(problem)
                for check in facts.unmeasured():
                    facts.mark(check, 0, f"not reached: {stuck}")
            if not isinstance(problem, (RuntimeError, TimeoutError, subprocess.TimeoutExpired, Impossible)):
                break  # a fault of this script does not go away by trying again
            g.playing = False
            g.saves = {}
        finally:
            g.close()
    row = {"checks": facts.rows, "seen": facts.why, "stuck": stuck, "trouble": trouble, "stood still": g.still, "seconds": round(time.time() - began), "load": round(os.getloadavg()[0] / os.cpu_count(), 2) if hasattr(os, "getloadavg") else None}
    print(time.strftime("%H:%M:%S"), code, out.name if out.name != code else "", f"{row['seconds']} s", "not full:", {k: v for k, v in facts.rows.items() if v != 1}, "still:", max([x[1] for start in g.still for who in start.values() for x in who], default=0), "TROUBLE" if trouble else "", flush=True)
    return row


def play(name, code, once):
    """Plays a game; where it falls short anywhere it is played twice more, and the middle value of the three counts."""
    file, out = HERE / name / "games" / f"{code}.rbxl", HERE / name / "play" / code
    if (out / "facts.json").exists():
        return
    plays = [one_play(file, out)]
    if not once and short(plays[0]):
        plays += [one_play(file, out / f"again-{n}") for n in (2, 3)]
    count(out, plays)


def short(row):
    return any(v is not None and v < 1 for v in row["checks"].values())


def part(name, code, n):
    """One of the three plays alone, so that a computer with several screens can play the second and third side by side."""
    out = HERE / name / "play" / code
    row = one_play(HERE / name / "games" / f"{code}.rbxl", out if n == 1 else out / f"again-{n}")
    (out / f"play-{n}.json").write_text(json.dumps(row, indent=1), encoding="utf-8")
    return row


def join(name, code):
    """Puts the parts together as if they had been played one after the other."""
    out = HERE / name / "play" / code
    plays = [json.loads((out / f"play-{n}.json").read_text(encoding="utf-8")) for n in (1, 2, 3) if (out / f"play-{n}.json").exists()]
    if len(plays) != (3 if short(plays[0]) else 1):
        raise SystemExit(f"{code}: {len(plays)} plays, but the first one {'fell short, so it takes three' if short(plays[0]) else 'has everything, so it counts alone'}")
    count(out, plays)


def count(out, plays):
    code, checks = out.name, {}
    for check in plays[0]["checks"]:
        values = [p["checks"][check] for p in plays]
        checks[check] = None if None in values else st.median(values)
    stuck = [p["stuck"] for p in plays if p["stuck"]]
    row = {"game": code, "checks": checks, "stuck": stuck[0] if 2 * len(stuck) > len(plays) else None, "differed": {c: [p["checks"][c] for p in plays] for c in checks if len({p["checks"][c] for p in plays}) > 1}, "plays": plays}
    (out / "facts.json").write_text(json.dumps(row, indent=1), encoding="utf-8")


if __name__ == "__main__":
    if "--play" in sys.argv:
        part(sys.argv[1], sys.argv[2], int(sys.argv[sys.argv.index("--play") + 1]))
        raise SystemExit
    if "--join" in sys.argv:
        join(sys.argv[1], sys.argv[2])
        raise SystemExit
    names = [a for a in sys.argv[1:] if a != "--once"]
    all_codes = sorted(p.stem for p in (HERE / names[0] / "games").glob("*.rbxl"))
    for each in names[1:] or random.sample(all_codes, k=len(all_codes)):
        play(names[0], each, "--once" in sys.argv)
