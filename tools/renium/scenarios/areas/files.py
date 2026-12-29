"""The project as files, without Studio: reading and editing scripts and instances, models and places,
checks, terrain, tests, and the project in Git (matrix/files.md, FILE and GIT rows). Every row does what
somebody does in a day's work and looks at the result with another command than the one that made it."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
from pathlib import Path

from run import CommandResult, Context, Scenario

MAIN = "src/ServerScriptService/Main.server.luau"
UTIL = "src/ReplicatedStorage/Shared/Util.luau"
WORKSPACE = "instances/Workspace.renium"


def _says(ctx: Context, *args: str, **kwargs) -> str:
    """What a person reads of a command: its answer in the default text form."""
    result = ctx.rbx(*args, json_mode=False, ok=None, **kwargs)
    ctx.expect(result.code == 0, f"{' '.join(args)}: exit {result.code}: {result.stderr[:400]}")
    return result.stdout


def _value(ctx: Context, path: str, name: str, cwd: Path | None = None):
    return ctx.rbx("in", f"{path}.{name}", timeout=60, cwd=cwd).pointer(f"/props/{name}")


def _tree(ctx: Context, file: Path, path: str) -> dict:
    """A model's or place's subtree as names, classes, values and children, without ids."""

    def plain(node: dict) -> dict:
        kept = {key: node[key] for key in ("name", "className", "attributes", "source", "tags") if node.get(key)}
        kept["properties"] = {key: value for key, value in (node.get("properties") or {}).items() if key not in ("UniqueId", "HistoryId")}
        kept["children"] = [plain(child) for child in node.get("children") or []]
        return kept

    nodes = ctx.rbx("v", str(file), path, "--json", timeout=60).get("roots") or []
    ctx.expect(len(nodes) == 1, f"v {file.name} {path}: {str(nodes)[:300]}")
    return plain(nodes[0])


# ---------------------------------------------------------------- A. reading


def look_around(ctx: Context):
    """FILE-001: tr, in and bg tell what is there; a name two instances have is answered with both paths, and
    a path that is not there with the part of it that is missing."""
    shown = _says(ctx, "tr", "Workspace", "--depth", "2")
    for name in ("Props", "Crate", "Sign"):
        ctx.expect_in(name, shown, "tr Workspace")
    ctx.expect(_value(ctx, "Workspace.Props.Sign", "Value") == "hello", "in PATH.PROPERTY")
    ctx.expect(ctx.rbx("bg", "Workspace", "Props.Sign", "Value").json == "hello", "bg")
    several = ctx.rbx("in", "Workspace.Props.Crate", ok=False, timeout=60)
    ctx.expect("Crate[1]" in several.error and "Crate[2]" in several.error, f"two Crates: {several.error}")
    ctx.expect(ctx.rbx("in", "Workspace.Props.Crate[2]", timeout=60).ok, "in of one of them")
    missing = ctx.rbx("in", "Workspace.Props.Nope", ok=False, timeout=60)
    ctx.expect_in("Nope", missing.error, "the missing name")


def read_scripts(ctx: Context):
    """FILE-002: sr by name, path, lines, function and outline; ss and sg find scripts by what they say."""
    body = "local Shop = {}\n\nfunction Shop.price(item)\n\treturn #item * 5\nend\n\nfunction Shop.buy(player, item)\n\treturn player, Shop.price(item)\nend\n\nreturn Shop\n"
    ctx.write("src/ReplicatedStorage/Shared/Shop.luau", body)
    ctx.expect(ctx.rbx("sr", "Shop:3-5", timeout=60).get("source", "").strip() == "function Shop.price(item)\n\treturn #item * 5\nend", "sr NAME:LINES")
    ctx.expect(ctx.rbx("sr", "ReplicatedStorage.Shared.Shop", "--all", timeout=60).get("totalLines") == 11, "sr PATH --all")
    outline = _says(ctx, "sr", "Shop", "--outline")
    ctx.expect("Shop.price(item)" in outline and "Shop.buy(player, item)" in outline, f"outline: {outline}")
    one = _says(ctx, "sr", "Shop", "--fn", "buy")
    ctx.expect("Shop.buy" in one and "#item * 5" not in one, f"--fn buy: {one}")
    found = [row.get("path") for row in ctx.rbx("ss", "Shop", "player", timeout=60).get("results") or []]
    ctx.expect(found == ["src/ReplicatedStorage/Shared/Shop.luau"], f"ss: {found}")
    hits = ctx.rbx("sg", "Shop.price", timeout=60).get("results") or []
    ctx.expect(hits and [hit["line"] for hit in hits[0]["hits"]] == [3, 8], f"sg: {hits}")


# ---------------------------------------------------------------- B. editing


def edit_scripts(ctx: Context):
    """FILE-003: se replaces text in several files at once, or in none when one text is not there; whole words,
    patterns and every occurrence; a new script gets its place in the tree."""
    ctx.write(MAIN, "local wait = 1\nlocal waits = 2\nprint(wait, waits)\n")
    ctx.rbx("se", "Main", "local waits = 2", "local waits = 3", "-f", UTIL, "return", "-- changed\nreturn", "--no-push", timeout=60)
    ctx.expect("waits = 3" in ctx.read(MAIN) and "-- changed" in ctx.read(UTIL), "both files hold their edit")
    before = ctx.read(MAIN), ctx.read(UTIL)
    refused = ctx.rbx("se", "Main", "waits = 3", "waits = 4", "-f", UTIL, "not in there", "x", "--no-push", ok=False, timeout=60)
    ctx.expect(refused.get("written") is False and before == (ctx.read(MAIN), ctx.read(UTIL)), f"one text missing, so nothing is written: {refused.json}")
    ctx.rbx("se", "Main", "-w", "wait", "pause", "--all", "--no-push", timeout=60)
    ctx.expect(ctx.read(MAIN) == "local pause = 1\nlocal waits = 3\nprint(pause, waits)\n", f"-w: {ctx.read(MAIN)!r}")
    ctx.rbx("se", "Main", "-E", r"waits = (\d)", "waits = 1$1", "--no-push", timeout=60)
    ctx.expect_in("waits = 13", ctx.read(MAIN), "-E with its group")
    made = "src/ServerScriptService/Rounds/Clock.luau"
    ctx.rbx("se", made, "--new", "-", "--no-push", stdin="return { seconds = 60 }\n", timeout=60)
    ctx.expect(ctx.read(made).strip() == "return { seconds = 60 }", "the new script's text")
    ctx.expect_in("Clock", _says(ctx, "tr", "ServerScriptService", "--depth", "2"), "the new script in the tree")
    broken = ctx.rbx("se", "Main", "local pause = 1", "local pause = ", "--no-push", ok=None, timeout=60)
    ctx.expect(not broken.ok and "Main" in broken.stdout + broken.stderr, f"a syntax error is told: {broken.stdout[:300]} {broken.stderr[:300]}")


def move_functions(ctx: Context):
    """FILE-004: se FILE:NAMES --to MODULE takes functions into another module, and what is left still parses."""
    ctx.write(MAIN, "local function price(item)\n\treturn #item\nend\n\nlocal function sell(item)\n\treturn price(item) * 2\nend\n\nprint(sell(\"axe\"))\n")
    ctx.rbx("se", "Main:price", "--to", "src/ServerScriptService/Prices.luau", "--no-push", timeout=60)
    ctx.expect("function price" not in ctx.read(MAIN).replace(".", " ") or "require" in ctx.read(MAIN), f"what is left: {ctx.read(MAIN)}")
    ctx.expect_in("return #item", ctx.read("src/ServerScriptService/Prices.luau"), "the module has the function")
    ctx.rbx("ck", "src", timeout=60)


def edit_instances(ctx: Context):
    """FILE-005: ba, bs, cp, mv, rn and br one after the other, each seen by the next command."""
    ctx.rbx("ba", "Workspace", "-n", "Lamp", "-c", "Part", "-I", "Props", timeout=60)
    ctx.rbx("bs", "Workspace", "Props.Lamp", "-p", "Transparency", "--num", "0.5", timeout=60)
    ctx.rbx("cp", "Workspace.Props.Lamp", "ReplicatedStorage.Models", timeout=60)
    ctx.expect(_value(ctx, "ReplicatedStorage.Models.Lamp", "Transparency") == 0.5, "the copy keeps the value")
    ctx.rbx("rn", "ReplicatedStorage", "Models.Lamp", "Light", timeout=60)
    ctx.rbx("mv", "ReplicatedStorage.Models.Light", "ServerStorage", timeout=60)
    ctx.expect(_value(ctx, "ServerStorage.Light", "Transparency") == 0.5, "moved and renamed")
    gone = ctx.rbx("br", "Workspace", "Props.Lamp", "Props.Crate[2]", timeout=60)
    ctx.expect(gone.get("removedInstances") == 2, f"br of two: {gone.json}")
    left = _says(ctx, "tr", "Workspace", "--depth", "2")
    ctx.expect("Lamp" not in left and "Crate" in left, f"what is left: {left}")


def store_batches(ctx: Context):
    """FILE-006: bss sets a script's text through the store and bb answers several questions in one call."""
    ctx.rbx("bss", "ServerScriptService", "Main", "--str", "return 'through the store'", timeout=60)
    ctx.expect(ctx.read(MAIN).strip() == "return 'through the store'", "bss writes the file")
    counted = ctx.rbx("bb", "Workspace", "-j", '{"ops":[{"type":"counts"}]}', timeout=60)
    ctx.expect(counted.pointer("/rs/0/n", 0) >= 5, f"bb counts: {counted.json}")


# ---------------------------------------------------------------- C. models and places


def model_there_and_back(ctx: Context):
    """FILE-007: a subtree goes into a model file of both kinds and comes back out of it the same, attributes
    included."""
    wanted = None
    for form in ("rbxm", "rbxmx"):
        file = ctx.root / f"props.{form}"
        ctx.rbx("bem", "Workspace", "Props", "-o", str(file), timeout=60)
        held = _tree(ctx, file, "Props")
        ctx.expect([child["name"] for child in held["children"]] == ["Crate", "Crate", "Sign"], f"{form}: {held}")
        wanted = wanted or held
        ctx.expect(held == wanted, f"both kinds hold the same: {held} {wanted}")
        ctx.rbx("ba", "ServerStorage", "-n", form, "-c", "Folder", timeout=60)
        ctx.rbx("bim", "ServerStorage", form, "--model", str(file), timeout=60)
        ctx.expect(_value(ctx, f"ServerStorage.{form}.Props.Sign", "Value") == "hello", f"{form} imported")
        again = ctx.root / f"again.{form}"
        ctx.rbx("bem", "ServerStorage", f"{form}.Props", "-o", str(again), timeout=60)
        ctx.expect(_tree(ctx, again, "Props") == wanted, f"{form} after the round trip")


def place_there_and_back(ctx: Context):
    """FILE-008: bep writes the project as a place, cmp finds no difference, pi makes an equal project of it in
    an empty folder, and cmp names exactly what is changed afterwards."""
    place = ctx.root / "whole.rbxl"
    ctx.rbx("bep", "-o", str(place), timeout=120)
    same = ctx.rbx("cmp", str(place), "--full", timeout=120)
    ctx.expect(same.get("matches") is not False and not same.get("differences"), f"cmp of the built place: {str(same.json)[:400]}")
    other = ctx.root / "imported"
    other.mkdir()
    ctx.rbx("init", ".", cwd=other, timeout=120)
    ctx.rbx("pi", str(place), "-r", str(other), cwd=other, timeout=120)
    ctx.expect((other / MAIN).read_text(encoding="utf-8").strip() == ctx.read(MAIN).strip(), "the script came along")
    ctx.expect(_value(ctx, "Workspace.Props.Sign", "Value", cwd=other) == "hello", "the value came along")
    ctx.rbx("bs", "Workspace", "Props.Sign", "-p", "Value", "--str", "other", timeout=60)
    told = _says(ctx, "cmp", str(place), "--full")
    ctx.expect("Sign" in told and "Crate" not in told, f"cmp after one edit: {told[:400]}")


def import_scripts(ctx: Context):
    """FILE-009: ip shows what it would write, then takes a folder of scripts and a single one into the tree."""
    outside = ctx.root / "other" / "lib"
    outside.mkdir(parents=True)
    (outside / "A.luau").write_text("return 'a'\n", encoding="utf-8")
    (outside / "B.server.luau").write_text("print('b')\n", encoding="utf-8")
    ctx.rbx("ip", str(outside), "--destination", "src/ServerStorage/Lib", "--dry-run", timeout=60)
    ctx.expect(not (ctx.root / "src/ServerStorage/Lib").exists(), "--dry-run writes nothing")
    ctx.rbx("ip", str(outside), "--destination", "src/ServerStorage/Lib", timeout=60)
    ctx.rbx("ip", str(outside / "A.luau"), "--path-json", "ServerStorage.Solo", timeout=60)
    shown = _says(ctx, "tr", "ServerStorage", "--depth", "2")
    ctx.expect(all(name in shown for name in ("Lib", "A", "B", "Solo")), f"tree after ip: {shown}")


# ---------------------------------------------------------------- D. checks


def check_project_and_scripts(ctx: Context):
    """FILE-010: pv and ck pass on a sound project and name file and line of what is broken; fmt puts the project
    file in order and --check only tells."""
    ctx.rbx("pv", timeout=60)
    ctx.rbx("ck", "src", timeout=60)
    ctx.write(MAIN, 'print("main")\nlocal x = = 1\n')
    broken = ctx.rbx("ck", "src", ok=False, timeout=60)
    row = next((row for row in broken.get("files") or [] if not row.get("ok")), broken.json)
    ctx.expect(str(row.get("file")).replace("\\", "/") == MAIN and "2" in json.dumps(row), f"ck names file and line: {row}")
    ctx.write("renium.project.jsonc", '{"schemaVersion":1,\n  // kept\n"name":"scratch"}')
    ctx.expect_in("is not formatted", ctx.rbx("fmt", "--check", ok=False, timeout=60).error, "fmt --check tells")
    ctx.expect_in('{"schemaVersion":1,', ctx.read("renium.project.jsonc"), "and leaves the file alone")
    ctx.rbx("fmt", timeout=60)
    ctx.expect_in("// kept", ctx.read("renium.project.jsonc"), "fmt keeps comments")
    ctx.expect(ctx.rbx("fmt", "--check", timeout=60).get("formatted") is True, "formatted now")
    ctx.write("renium.project.jsonc", '{"schemaVersion":1,,}')
    ctx.expect_in("renium.project.jsonc", ctx.rbx("pv", ok=False, timeout=60).error, "pv names the broken file")


def explain_paths(ctx: Context):
    """FILE-011: xp tells which instance a file stands for."""
    told = ctx.rbx("xp", MAIN, timeout=60)
    ctx.expect((told.get("filterCandidates") or [{}])[0].get("path") == "ServerScriptService/Main" and told.get("ignored") is False, f"xp: {told.json}")


def tests_without_studio(ctx: Context):
    """FILE-012: test --offline runs spec files beside their modules, fails with the name of the case that failed,
    and says what to write where there is none."""
    none = ctx.rbx("test", "--offline", ok=False, timeout=60)
    ctx.expect_in(".spec.luau", none.error, "no tests yet")
    ctx.write(UTIL, "return { double = function(n) return n * 2 end }\n")
    spec = "src/ReplicatedStorage/Shared/Util.spec.luau"
    body = 'local Util = require(script.Parent.Util)\n\ndescribe("Util", function()\n\tit("doubles", function()\n\t\texpect(Util.double(4)).to.equal(%s)\n\tend)\nend)\n'
    ctx.write(spec, body % 8)
    passed = ctx.rbx("test", "--offline", timeout=60)
    ctx.log.append(f"passed: {passed.json}")
    ctx.write(spec, body % 9)
    failed = ctx.rbx("test", "--offline", ok=False, timeout=60)
    ctx.expect_in("doubles", failed.stdout + failed.stderr, "the case that failed")


def build_terrain(ctx: Context):
    """FILE-013: terrain builds a world from a Luau file and draws it; the saved world is judged afterwards."""
    empty = ctx.rbx("terrain", ok=False, timeout=60)
    ctx.expect_in("Terrain is empty", empty.error, "no world yet")
    ctx.write("world.luau", "return { size = 256, height = function(x, z) return 10 + math.sin(x / 30) * 6 end }\n")
    picture = ctx.root / "map.png"
    ctx.rbx("terrain", "world.luau", "-o", str(picture), timeout=120)
    ctx.expect(picture.read_bytes()[:4] == b"\x89PNG", "the map is a picture")
    ctx.expect(ctx.rbx("terrain", timeout=120).ok, "the saved world is there")


# ---------------------------------------------------------------- E. Git


def _git(ctx: Context, *args: str, ok: bool = True) -> str:
    done = subprocess.run(["git", "-c", "user.name=Row", "-c", "user.email=row@example.invalid", "-c", "commit.gpgsign=false", *args], cwd=ctx.root, capture_output=True, text=True, encoding="utf-8", errors="replace", stdin=subprocess.DEVNULL, timeout=120)
    ctx.log.append(f"$ git {' '.join(args)} [exit {done.returncode}]\n{done.stdout[:800]}\n{done.stderr[:400]}")
    ctx.expect((done.returncode == 0) or not ok, f"git {' '.join(args)}: {done.stderr[:400]}")
    return done.stdout


def _repository(ctx: Context):
    ctx.rbx("vci", timeout=60)
    _commit(ctx, "first")
    _git(ctx, "branch", "-M", "main")


def _commit(ctx: Context, message: str):
    _git(ctx, "add", "-A")
    _git(ctx, "commit", "-qm", message)


def _sign(ctx: Context, value: str):
    ctx.rbx("bs", "Workspace", "Props.Sign", "-p", "Value", "--str", value, timeout=60)


def history_in_git(ctx: Context):
    """GIT-001: after vci the diff, blame and cmp of a store tell the changed value in words, the store on the
    disk stays what Renium reads, and a checkout brings the old value back."""
    _repository(ctx)
    _sign(ctx, "second")
    shown = _git(ctx, "diff")
    ctx.expect('-  Value = "hello"' in shown and '+  Value = "second"' in shown, f"git diff: {shown[:600]}")
    ctx.expect(shown.count("\n+") + shown.count("\n-") <= 4, f"only that line differs: {shown[:800]}")
    told = _says(ctx, "cmp", "HEAD", "--full")
    ctx.expect("Sign" in told and "second" in told and "Crate" not in told, f"cmp HEAD: {told[:400]}")
    _commit(ctx, "the sign says second")
    log = _says(ctx, "cmp", "HEAD", "Workspace.Props.Sign", "--log")
    ctx.expect("the sign says second" in log and "second" in log, f"cmp --log: {log[:400]}")
    ctx.expect_in("Row", _git(ctx, "blame", "-L", '/Value = "second"/,+1', "--", WORKSPACE), "git blame")
    ctx.expect(not _git(ctx, "status", "--porcelain").strip(), "nothing is left changed")
    _git(ctx, "checkout", "-q", "HEAD~1")
    ctx.expect(_value(ctx, "Workspace.Props.Sign", "Value") == "hello", "the old commit's value")
    _git(ctx, "checkout", "-q", "main")
    ctx.expect(_value(ctx, "Workspace.Props.Sign", "Value") == "second", "and the new one again")


def branches_merge(ctx: Context):
    """GIT-002: two branches that change different values of one store merge by themselves."""
    _repository(ctx)
    _git(ctx, "checkout", "-qb", "other")
    ctx.rbx("bs", "Workspace", "Props.Crate[1]", "-p", "Transparency", "--num", "0.25", timeout=60)
    ctx.rbx("ba", "Workspace", "-n", "Theirs", "-c", "Part", "-I", "Props", timeout=60)
    _commit(ctx, "other")
    _git(ctx, "checkout", "-q", "main")
    _sign(ctx, "mine")
    ctx.rbx("ba", "Workspace", "-n", "Mine", "-c", "Part", "-I", "Props", timeout=60)
    _commit(ctx, "mine")
    _git(ctx, "merge", "--no-edit", "other")
    ctx.expect(_value(ctx, "Workspace.Props.Sign", "Value") == "mine" and _value(ctx, "Workspace.Props.Crate[1]", "Transparency") == 0.25, "both values")
    shown = _says(ctx, "tr", "Workspace", "--depth", "2")
    ctx.expect("Mine" in shown and "Theirs" in shown, f"both new parts: {shown}")


def conflicts_are_decided(ctx: Context):
    """GIT-003: the same value changed in two branches is a conflict with an id; vcm --staged decides it, one by
    one or by side, and the merge can be committed."""
    _repository(ctx)
    _git(ctx, "checkout", "-qb", "other")
    _sign(ctx, "theirs")
    _commit(ctx, "other")
    _git(ctx, "checkout", "-q", "main")
    _sign(ctx, "mine")
    _commit(ctx, "mine")
    _git(ctx, "merge", "--no-edit", "other", ok=False)
    ctx.expect_in(f"UU {WORKSPACE}", _git(ctx, "status", "--porcelain"), "git names the conflict")
    asked = ctx.rbx("vcm", "--staged", WORKSPACE, ok=False, timeout=60)
    told = asked.stdout + asked.stderr
    ctx.expect("Sign" in told and "mine" in told and "theirs" in told, f"vcm names both values: {told[:500]}")
    ctx.rbx("vcm", "--staged", WORKSPACE, "--prefer", "theirs", timeout=60)
    ctx.expect(_value(ctx, "Workspace.Props.Sign", "Value") == "theirs", "their value is taken")
    _commit(ctx, "merged")
    ctx.expect(not _git(ctx, "status", "--porcelain").strip(), "the merge is done")


def pull_request_workflow(ctx: Context):
    """GIT-004: vci --github writes one workflow file and leaves the rest as it was."""
    _repository(ctx)
    made = ctx.rbx("vci", "--github", timeout=60)
    workflow = Path(made.get("workflow") or "")
    ctx.expect(workflow.is_file() and workflow.parent == ctx.root.resolve() / ".github" / "workflows", f"workflow: {workflow}")
    changed = _git(ctx, "status", "--porcelain", "--untracked-files=all").split()
    ctx.expect(changed == ["??", ".github/workflows/" + workflow.name], f"what vci --github wrote: {changed}")


SCENARIOS = [
    Scenario(id, title, "small", run, needs_studio=False)
    for id, title, run in (
        ("FILE-001", "look around", look_around),
        ("FILE-002", "read scripts", read_scripts),
        ("FILE-003", "edit scripts", edit_scripts),
        ("FILE-004", "move functions to a module", move_functions),
        ("FILE-005", "edit instances", edit_instances),
        ("FILE-006", "store batches", store_batches),
        ("FILE-007", "model there and back", model_there_and_back),
        ("FILE-008", "place there and back", place_there_and_back),
        ("FILE-009", "import scripts", import_scripts),
        ("FILE-010", "check project and scripts", check_project_and_scripts),
        ("FILE-011", "explain paths", explain_paths),
        ("FILE-012", "tests without Studio", tests_without_studio),
        ("FILE-013", "build terrain", build_terrain),
        ("GIT-001", "history in Git", history_in_git),
        ("GIT-002", "branches merge", branches_merge),
        ("GIT-003", "conflicts are decided", conflicts_are_decided),
        ("GIT-004", "pull request workflow", pull_request_workflow),
    )
]
