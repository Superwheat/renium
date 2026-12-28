"""python test_score.py     the arithmetic of score.py on made-up answers"""
import json
import tempfile
from pathlib import Path

import score

RULES = score.RULES


def write(root, code, value, answers, extras):
    task = code.split("-")[0]
    (root / "play" / code).mkdir(parents=True)
    checks = {c: (None if "(panel: extras)" in text else value) for line in RULES["tasks"][task]["lines"] for c, text in line["checks"].items()}
    (root / "play" / code / "facts.json").write_text(json.dumps({"checks": checks}))
    (root / "judged").mkdir(exist_ok=True)
    if RULES["tasks"][task]["made"]:
        for n, a in enumerate(answers, 1):
            (root / "judged" / f"{code}-{n}.json").write_text(json.dumps({"answers": {**{q: {"why": "", "score": a} for q in RULES["tasks"][task]["panel"]}, "extras": {"found": [], "score": extras}}}))


with tempfile.TemporaryDirectory() as folder:
    root = Path(folder)
    write(root, "coins-aaaa", 1, [4, 4, 4], 1)
    write(root, "coins-bbbb", 1, [2, 2, 2], 1)
    write(root, "coins-cccc", 1, [4, 4, 4], 0)
    write(root, "saves-dddd", 0, [], 1)
    write(root, "coins-eeee", 1, [4, 4], 1)
    got = {c: score.game(root / "play" / c, root / "judged") for c in ("coins-aaaa", "coins-bbbb", "coins-cccc", "saves-dddd", "coins-eeee")}
    assert got["coins-aaaa"]["score"] == 100
    assert got["coins-bbbb"]["score"] == 75 and got["coins-bbbb"]["made"] == 50
    assert round(got["coins-cccc"]["asked"], 2) == round(100 * 6 / 7, 2), "one line of seven is lost"
    assert got["saves-dddd"]["score"] == 0 and got["saves-dddd"]["made"] is None
    assert got["coins-eeee"]["missing"] == ["panel"], "two judges are not a panel"
    rows = [dict(task=t, tool=tool, score=s, asked=s, made=s) for t, tool, s in (("coins", "renium", 100), ("coins", "renium", 80), ("obby", "renium", 60), ("coins", "studio-mcp", 70), ("obby", "studio-mcp", 70))]
    assert score.means(rows, "score")["renium"]["all"] == 75, "every prompt counts the same, however many games it has"
    low, high = score.spread(rows, "score")
    assert low <= 75 - 70 <= high
    third = [*rows, *(dict(task=t, tool="third", score=s, asked=s, made=s) for t, s in (("coins", 50), ("obby", 50)))]
    assert score.spread(third, "score") == [low, high], "a third tool changes nothing between the other two"
    assert score.tools(third) == ["renium", "studio-mcp", "third"] and score.spread(third, "score", "third")[0] > 0

    # a whole set, opened
    whole = root / "whole"
    for n, (code, tool) in enumerate((("coins-aaaa", "renium"), ("coins-bbbb", "studio-mcp"), ("coins-cccc", "third"), ("saves-aaaa", "renium"), ("saves-bbbb", "studio-mcp"), ("saves-cccc", "third"))):
        write(whole, code, 1, [4 - n % 3] * 3, 1)
    (whole / "key.sealed.json").write_text(json.dumps({f"{t}-{c * 4}": {"tool": tool, "run": f"{t}-{tool}-1"} for t in ("coins", "saves") for c, tool in (("a", "renium"), ("b", "studio-mcp"), ("c", "third"))}))
    score.main(whole, True)
    text = (whole / "quality.md").read_text(encoding="utf-8")
    assert "| All prompts | 100% | 94% | 88% |" in text and "Renium minus third: +12.5 points" in text, text
for t, task in RULES["tasks"].items():
    ids = [c for line in task["lines"] for c in line["checks"]]
    assert len(ids) == len(set(ids)), t
print("ok")
