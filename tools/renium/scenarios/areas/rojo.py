"""Renium in the place of `rojo`: the commands people and their tools call by Rojo's names, in a project made
the way Rojo makes one (matrix/files.md, ROJO rows)."""

from __future__ import annotations

import json
import os
import shutil
import subprocess
import time
from pathlib import Path

from run import RBX, Context, Scenario, run_captured

TREE = {
    "name": "demo",
    "tree": {
        "$className": "DataModel",
        "ReplicatedStorage": {"Shared": {"$path": "src/shared"}},
        "ServerScriptService": {"Server": {"$path": "src/server"}},
        "Workspace": {
            "$properties": {"Gravity": 100},
            "Pad": {"$className": "Part", "$properties": {"Anchored": True, "Size": [4, 1, 6]}},
        },
    },
}


def _project(ctx: Context, name: str = "demo") -> Path:
    folder = ctx.root / name
    for path, text in {
        "default.project.json": json.dumps(TREE),
        "src/server/init.server.luau": "print('server')\n",
        "src/shared/Lib.luau": "return { lib = true }\n",
        "src/shared/Prices.json": '{ "axe": 5 }\n',
        "src/shared/Note.txt": "a note\n",
        "src/shared/Lamp.model.json": '{ "ClassName": "PointLight", "Properties": { "Brightness": 3 } }\n',
    }.items():
        (folder / path).parent.mkdir(parents=True, exist_ok=True)
        (folder / path).write_text(text, encoding="utf-8")
    return folder


def _nodes(ctx: Context, file: Path) -> dict:
    """Every instance of a place or model file by its path."""
    found = {}

    def walk(node: dict, above: str):
        path = f"{above}/{node['name']}" if above else node["name"]
        found[path] = node
        for child in node.get("children") or []:
            walk(child, path)

    for node in ctx.rbx("v", str(file), "--json", "--all", timeout=60).get("roots") or []:
        walk(node, "")
    return found


def _names(map: dict, above: str = "") -> set:
    path = f"{above}/{map['name']}" if above else map["name"]
    return {path}.union(*(_names(child, path) for child in map.get("children") or []))


def build_every_format(ctx: Context):
    """ROJO-001: build writes the same tree as .rbxl and .rbxlx, a model as .rbxm and .rbxmx, and leaves nothing
    else in the project."""
    folder = _project(ctx)
    before = {path.relative_to(folder).as_posix() for path in folder.rglob("*")}
    trees = []
    for form in ("rbxl", "rbxlx"):
        ctx.rbx("build", "default.project.json", "-o", f"out.{form}", cwd=folder, timeout=60)
        held = _nodes(ctx, folder / f"out.{form}")
        trees.append({path: (node["className"], node.get("source")) for path, node in held.items()})
        ctx.expect(held["Workspace/Pad"]["properties"].get("Anchored") is True, f"{form}: the part's value")
        ctx.expect(held["Workspace"]["properties"].get("Gravity") == 100, f"{form}: the service's value")
        ctx.expect(held["ReplicatedStorage/Shared/Lamp"]["properties"].get("Brightness") == 3, f"{form}: the .model.json")
    ctx.expect(trees[0] == trees[1], f"both hold the same: {trees}")
    for path, name in {"ServerScriptService/Server": "Script", "ReplicatedStorage/Shared/Lib": "ModuleScript", "ReplicatedStorage/Shared/Prices": "ModuleScript", "ReplicatedStorage/Shared/Note": "StringValue"}.items():
        ctx.expect(trees[0].get(path, ("",))[0] == name, f"{path} is a {name}: {trees[0].get(path)}")
    (folder / "lib.project.json").write_text(json.dumps({"name": "Lib", "tree": {"$path": "src/shared"}}), encoding="utf-8")
    for form in ("rbxm", "rbxmx"):
        ctx.rbx("build", "lib.project.json", "-o", f"lib.{form}", cwd=folder, timeout=60)
        ctx.expect("Lib/Lib" in _nodes(ctx, folder / f"lib.{form}"), f"{form}: the library")
    after = {path.relative_to(folder).as_posix() for path in folder.rglob("*")}
    ctx.expect(after - before == {"out.rbxl", "out.rbxlx", "lib.project.json", "lib.rbxm", "lib.rbxmx"}, f"left in the project: {sorted(after - before)}")


def sourcemap_for_the_language_server(ctx: Context):
    """ROJO-002: sourcemap prints scripts with their files, writes them with -o, names whole paths with
    --absolute and lists the rest with --include-non-scripts."""
    folder = _project(ctx)
    printed = ctx.rbx("sourcemap", "default.project.json", cwd=folder, timeout=60).json
    names = _names(printed)
    ctx.expect("demo/ServerScriptService/Server" in names and "demo/ReplicatedStorage/Shared/Lib" in names, f"scripts: {names}")
    ctx.expect("demo/Workspace/Pad" not in names, "a part is no script")
    ctx.rbx("sourcemap", "default.project.json", "-o", "sourcemap.json", "--include-non-scripts", cwd=folder, timeout=60)
    ctx.expect("demo/Workspace/Pad" in _names(json.loads((folder / "sourcemap.json").read_text(encoding="utf-8"))), "--include-non-scripts")
    whole = json.dumps(ctx.rbx("sourcemap", "default.project.json", "--absolute", cwd=folder, timeout=60).json)
    ctx.expect_in((folder / "src/shared/Lib.luau").resolve().as_posix(), whole.replace("\\\\", "/"), "--absolute")


def syncback_takes_a_place(ctx: Context):
    """ROJO-003: syncback asks before it writes, lists without writing on --dry-run, takes the place on `y`, and
    rev brings the files back."""
    folder = _project(ctx)
    script = folder / "src/server/init.server.luau"
    old = script.read_text(encoding="utf-8")
    script.write_text("print('from the place')\n", encoding="utf-8")
    ctx.rbx("build", "-o", "new.rbxl", cwd=folder, timeout=60)
    script.write_text(old, encoding="utf-8")
    told = ctx.rbx("syncback", "--input", "new.rbxl", "--dry-run", "--list", cwd=folder, json_mode=False, timeout=60)
    ctx.expect_in("from the place", told.stdout, "--list shows the change")
    ctx.expect(script.read_text(encoding="utf-8") == old, "--dry-run writes nothing")
    ctx.rbx("syncback", "--input", "new.rbxl", cwd=folder, stdin="n\n", json_mode=False, ok=None, timeout=60)
    ctx.expect(script.read_text(encoding="utf-8") == old, "the answer n writes nothing")
    taken = ctx.rbx("syncback", "--input", "new.rbxl", cwd=folder, stdin="y\n", timeout=60)
    ctx.expect_in("from the place", script.read_text(encoding="utf-8"), "the place's script")
    ctx.rbx("rev", "--sync", str(taken.get("historyId")), cwd=folder, timeout=60)
    ctx.expect(script.read_text(encoding="utf-8") == old, "rev brings the files back")


def new_projects(ctx: Context):
    """ROJO-004: init --kind makes a place, a model and a plugin that build as they are."""
    for kind, form in (("place", "rbxl"), ("model", "rbxm"), ("plugin", "rbxm")):
        ctx.rbx("init", "--kind", kind, kind, timeout=60)
        ctx.expect((ctx.root / kind / "default.project.json").is_file(), f"{kind}: Rojo's project file")
        ctx.rbx("build", kind, "-o", f"{kind}.{form}", timeout=60)
        classes = {node["className"] for node in _nodes(ctx, ctx.root / f"{kind}.{form}").values()}
        ctx.expect(classes & {"Script", "ModuleScript"}, f"{kind}: {classes}")


def called_as_rojo(ctx: Context):
    """ROJO-005: the same program under the name rojo, as a tool manager installs it, answers rojo's command
    lines; one that fails ends with an error code."""
    folder = _project(ctx)
    program = Path(shutil.which(RBX) or RBX).resolve()
    if program.name == "rbx":  # the start script beside it
        program = program.with_name("renium")
    rojo = ctx.root / "bin" / ("rojo.exe" if os.name == "nt" else "rojo")
    rojo.parent.mkdir()
    shutil.copy2(program, rojo)

    def call(*args: str):
        done = run_captured([str(rojo), *args], cwd=folder, timeout=60, env=dict(os.environ))
        ctx.log.append(f"$ rojo {' '.join(args)} [exit {done.returncode}]\n{done.stdout[:600]}\n{done.stderr[:400]}")
        return done

    ctx.expect(call("--version").returncode == 0, "rojo --version")
    built = call("build", "default.project.json", "--output", "game.rbxl")
    ctx.expect(built.returncode == 0 and (folder / "game.rbxl").is_file(), f"rojo build: {built.stderr[:300]}")
    mapped = call("sourcemap", "default.project.json")
    ctx.expect("demo/ServerScriptService/Server" in _names(json.loads(mapped.stdout)), "rojo sourcemap prints only the map")
    missing = call("build", "nothing.project.json", "--output", "x.rbxl")
    ctx.expect(missing.returncode != 0 and "nothing.project.json" in missing.stdout + missing.stderr, "a project that is not there")


def upload_needs_a_key(ctx: Context):
    """ROJO-006: upload without a key says how to give one, before anything leaves the computer."""
    folder = _project(ctx)
    saved = os.environ.pop("ROBLOX_API_KEY", None)
    os.environ["HOME" if os.name != "nt" else "LOCALAPPDATA"] = str(ctx.root / "no-keys")
    try:
        refused = ctx.rbx("upload", "--asset-id", "1", cwd=folder, ok=False, timeout=60)
    finally:
        if saved is not None:
            os.environ["ROBLOX_API_KEY"] = saved
    ctx.expect_in("API key", refused.error, "what is missing")


def watched_sourcemap(ctx: Context):
    """ROJO-007: sourcemap --watch writes the map again after a script is added, and ends when it is told to."""
    folder = _project(ctx)
    target = folder / "sourcemap.json"
    process = subprocess.Popen([RBX, "sourcemap", "default.project.json", "-o", "sourcemap.json", "--watch"], cwd=folder, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline and not target.is_file():
            time.sleep(0.1)
        ctx.expect(target.is_file(), "the first map")
        (folder / "src/shared/Later.luau").write_text("return 1\n", encoding="utf-8")
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline and "Later.luau" not in target.read_text(encoding="utf-8"):
            time.sleep(0.1)
        ctx.expect_in("Later.luau", target.read_text(encoding="utf-8"), "the added script")
        ctx.expect(process.poll() is None, "still watching")
    finally:
        process.terminate()
        process.wait(timeout=20)


SCENARIOS = [
    Scenario(id, title, "small", run, needs_studio=False)
    for id, title, run in (
        ("ROJO-001", "build every format", build_every_format),
        ("ROJO-002", "sourcemap for the language server", sourcemap_for_the_language_server),
        ("ROJO-003", "syncback takes a place", syncback_takes_a_place),
        ("ROJO-004", "new projects", new_projects),
        ("ROJO-005", "called as rojo", called_as_rojo),
        ("ROJO-006", "upload needs a key", upload_needs_a_key),
        ("ROJO-007", "watched sourcemap", watched_sourcemap),
    )
]
