"""python island_baseline.py START.rbxl   notes the untouched start game's world, settings and items in island.json"""
import json
import sys
from pathlib import Path

from core import Game
from play_island import GAME_READY, HERE, RULES_NOW, world

g = Game(sys.argv[1], HERE / "work-baseline")
g.open()
things = world(g)
g.start(ready=GAME_READY)
rules = g.server(RULES_NOW)
g.stop()
g.close()
(HERE / "island.json").write_text(json.dumps({"rules": rules, "world": things}, indent=0), encoding="utf-8")
print(len(things), "things,", rules)
