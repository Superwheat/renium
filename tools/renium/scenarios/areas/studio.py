"""What Renium does with Studio itself and with Roblox through it: its native operations, which process a Studio
belongs to, publishing, Studio's own tools and requests without a key (matrix/studio.md)."""

from __future__ import annotations

import json
import os
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from areas.lifecycle import _close_sibling, _env, _outside, _run, _second_slot
from run import HEADLESS, Context, Scenario

# {"universe": ID, "place": ID}: a private experience of the account this Studio is signed in with, for the row
# that publishes. Without the file that row stays with what needs none.
OWN = Path.home() / ".renium-scenarios.json"


def _installed_studio() -> Path | None:
    """The program that starts the Studio installed here, as its user knows it."""
    if os.name == "nt":
        versions = Path(os.environ["LOCALAPPDATA"], "Roblox", "Versions").glob("*/RobloxStudioBeta.exe")
        return max(versions, key=lambda program: program.stat().st_mtime, default=None)
    program = Path("/Applications/RobloxStudio.app/Contents/MacOS/RobloxStudio")
    return program if program.is_file() else None


def every_native_operation_is_found(ctx: Context):
    """PLUG-101: in the Studio that is installed Renium finds every native operation this system has, in the open one
    and, where it lies on this system itself, in its files. Where the version of one of them is new, the search still
    goes on for a moment after the start."""
    opened = ctx.open_studio()
    studios = [("--pid", str(opened.get("pid")))]
    if program := _installed_studio():
        studios.append(("--studio", str(program)))
    for studio in studios:
        deadline = time.monotonic() + 60
        while True:
            probe = ctx.rbx("native-probe", *studio, ok=None, timeout=120)
            found = probe.get("operations") or []
            lacks = [f"{one.get('operation')}: {one.get('reason')}" for one in found if one.get("verdict") in ("degraded", "unprobed")]
            if not lacks or time.monotonic() > deadline:
                break
            time.sleep(2)
        ctx.expect(len(found) > 10 and probe.get("ok") is True and not lacks, f"{studio}: {len(found)} operations; {lacks}; {probe.error}")
    ctx.expect(len(studios) == 1 or (probe.get("build") or 0) > 700, f"its build: {probe.get('build')}")


def one_studio_for_many_opens(ctx: Context):
    """PLUG-102: three `so` of one place at the same moment end in one Studio, each of them says so, and pulls go
    through at once from then on."""
    ctx.close_studio()
    with ThreadPoolExecutor(3) as pool:
        opens = list(pool.map(lambda _: ctx.rbx("so", ctx.place, ok=None, timeout=200), range(3)))
    ctx.studio_open = True
    ctx.guard_binding()
    ctx.expect(all(one.ok and one.get("connected") is True for one in opens), f"{[one.json or one.error for one in opens]}")
    pids = {one.get("pid") for one in opens}
    ctx.expect(len(pids) == 1, f"one Studio, and all name it: {pids}")
    pulls = [ctx.rbx("pl", timeout=60).seconds for _ in range(2)]
    ctx.expect(sum(pulls) < 10, f"the first two pulls took {pulls} s")
    held = str((ctx.root / ctx.place).resolve())
    clients = [one for one in ctx.rbx("cs").get("clients") or [] if one.get("role") == "edit" and one.get("localFile") and str(Path(one["localFile"]).resolve()) == held]
    ctx.expect(len(clients) == 1, f"windows on the place: {clients}")


def a_place_another_daemon_has(ctx: Context):
    """PLUG-103: a place that is open for one background process is not opened for another one, which says at once
    whose it is, and its Studio stays where it was."""
    ctx.open_studio()
    other = f"row{os.getpid()}"
    try:
        ctx.rbx("--daemon", other, "status", "-w", "1", ok=None, timeout=90)
        started = time.monotonic()
        told = ctx.rbx("--daemon", other, "so", ctx.place, ok=False, timeout=150)
        ctx.expect(time.monotonic() - started < 30, f"told after {time.monotonic() - started:.0f} s")
        ctx.expect_in("has the place open for the Renium daemon", told.error, "whose the place is")
        ctx.expect(ctx.luau("return 1 + 1") == 2, "its Studio still answers")
    finally:
        ctx.rbx("dm", "stop", other, ok=None, timeout=60)


def publish_goes_where_it_went(ctx: Context):
    """PLUG-104: a file that was never published needs a destination; `--as` publishes it there as it is open, and
    from then on `publish` alone goes there again. What the players get holds the edits nobody saved."""
    ctx.open_studio()
    nowhere = ctx.rbx("publish", ok=False, timeout=120)
    ctx.expect_in("--as", nowhere.error, "how to name a destination")
    if not OWN.is_file():
        return
    own = json.loads(OWN.read_text(encoding="utf-8"))
    to = ["--as", str(own["place"]), "--universe", str(own["universe"])]
    tried = ctx.rbx("publish", *to, "--dry-run", timeout=300)
    ctx.expect(tried.get("published") is False and tried.get("dryRun") is True, f"dry run: {tried.json}")
    mark = uuid.uuid4().hex
    ctx.luau(f"local mark = Instance.new('StringValue') mark.Name = 'RowMark' mark.Value = '{mark}' mark.Parent = workspace return true")
    first = ctx.rbx("publish", *to, timeout=400)
    ctx.expect(first.get("published") is True and first.get("placeId") == own["place"], f"publish: {first.json}")
    again = ctx.rbx("publish", timeout=400)
    ctx.expect(again.get("published") is True and again.get("placeId") == own["place"], f"publish again: {again.json}")
    versions = [first.get("versionNumber"), again.get("versionNumber")]
    ctx.expect(all(versions) and versions[1] > versions[0], f"each publish is a version of its own: {versions}")


def requests_without_a_key(ctx: Context):
    """PLUG-105: without an API key `oc` asks Roblox through the open Studio: it lists the games of the account
    Studio is signed in with, says what the user allows there, and names the way where a key is needed."""
    ctx.open_studio()
    env = {name: value for name, value in _env(ctx).items() if "ROBLOX" not in name and "API_KEY" not in name}
    games = _run(ctx, "oc", "games", env=env, timeout=120)
    listed = games.get("experiences") or []
    ctx.expect(listed and games.get("count") == len(listed), f"games of the account: {games.json}")
    ctx.expect(all(game.get("source") == "login" and game.get("universeId") and game.get("rootPlaceId") for game in listed), f"each comes with its ids: {listed}")
    may = _run(ctx, "oc", "key", "--universe", str(listed[0]["universeId"]), env=env, ok=None, timeout=120)
    stores = _run(ctx, "oc", "data", "stores", "--universe", str(listed[0]["universeId"]), env=env, ok=False, timeout=120)
    ctx.expect_in("rbx oc key add NAME", stores.error, "the way to a key")
    if HEADLESS:
        # What the user allows is kept by the MCP program of Studio, which Rodium has none of.
        ctx.expect_in("There is no API key", may.error, "nothing to ask with")
        return
    ctx.expect(isinstance(may.get("allowed"), int) and isinstance(may.get("notAllowed"), list), f"what the user allows: {may.json or may.error}")


def tools_of_studio(ctx: Context):
    """PLUG-106: `tool` lists what Studio's own MCP server has beside Renium's commands and runs one of them."""
    ctx.open_studio()
    if HEADLESS:
        ctx.expect_in("--headless=false", ctx.rbx("tool", ok=False, timeout=120).error, "Rodium has no MCP program")
        return
    listed = ctx.rbx("tool", json_mode=False, timeout=120).stdout
    ctx.expect_in("list_roblox_skills", listed, "the tools")
    ctx.expect("request_permission_change" not in listed, f"asking for more rights is the user's: {listed[:800]}")
    skills = ctx.rbx("tool", "list_roblox_skills", json_mode=False, timeout=150).stdout
    ctx.expect(len(skills) > 200, f"what the tool answered: {skills[:800]}")


# A package that everybody may use, and the one of TopbarPlus, of which only its makers get the newest version.
PACKAGE, CLOSED = 11338113281, 102254594775361


def _packaged(name: str, asset: int, version: int) -> str:
    link = f'<Item class="PackageLink" referent="L{name}"><Properties><string name="Name">PackageLink</string><Content name="PackageIdSerialize"><url>rbxassetid://{asset}</url></Content><int64 name="VersionIdSerialize">{version}</int64><bool name="AutoUpdate">false</bool></Properties></Item>'
    code = f'<Item class="ModuleScript" referent="S{name}"><Properties><string name="Name">Code</string><ProtectedString name="Source">return 1</ProtectedString></Properties></Item>'
    return f'<Item class="Model" referent="M{name}"><Properties><string name="Name">{name}</string></Properties>{link}{code}</Item>'


def packages_of_roblox(ctx: Context):
    """PLUG-107: `pu` brings somebody else's package to its newest version, which `pd` and `pp` refuse to change,
    says why where Roblox refuses it, and a push edits inside a package of one's own. Nothing gets selected for it."""
    ctx.open_studio()
    games = ctx.rbx("oc", "games", ok=None, timeout=120).get("experiences") or []
    mine = next((game["rootPlaceId"] for game in games if game.get("rootPlaceId")), None)
    other = _outside(ctx, "packs")
    file = other / "Packs.rbxl"
    packs = _packaged("Icon", PACKAGE, 1) + _packaged("Closed", CLOSED, 1) + (_packaged("Mine", mine, 1) if mine else "")
    file.write_text(f'<roblox version="4"><Item class="Workspace" referent="W"><Properties><string name="Name">Workspace</string></Properties>{packs}</Item></roblox>', encoding="utf-8")
    env = _env(ctx, place=file)
    _second_slot(ctx, str(other))
    run = lambda *words, **more: _run(ctx, *words, **{"env": env, "cwd": other, "timeout": 150, **more})
    at = lambda name: run("l", "--edit", f"local pack = workspace.{name} local link = pack:FindFirstChildOfClass('PackageLink') return {{link.VersionNumber, #pack:GetDescendants(), #game:GetService('Selection'):Get()}}").get("results")[0]

    def state(name):
        asked = run("access", "read", f"Workspace.{name}.PackageLink", "Status", ok=None)
        return str(run("access", "approve", str(asked.get("requestId"))).json if asked.get("status") == "approval-required" else asked.json)

    try:
        run("init", timeout=60)
        run("so", file.name, timeout=200)
        # On a Mac the Lighting that Studio adds to such a place comes selected.
        run("l", "--edit", "game:GetService('Selection'):Set({}) return true")
        version, held, selected = at("Icon")
        ctx.expect((version, selected) == (1, 0), f"before: {version}, {selected} selected")
        ctx.expect_in("does not own", run("pd", "Workspace.Icon", ok=False).error, "a change to somebody else's package")
        ctx.expect_in("does not own", run("pp", "Workspace.Icon", ok=False).error, "a publish of somebody else's package")
        ctx.expect(at("Icon") == [1, held, 0], f"after the refusals: {at('Icon')}")
        run("pu", "Workspace.Icon")
        version, now, selected = at("Icon")
        status = state("Icon")
        ctx.expect(version > 1 and now != held and selected == 0 and "Up To Date" in status, f"after pu: version {version}, {held} -> {now} instances, {selected} selected, {status}")
        ctx.expect_in("Insufficient permissions", run("pu", "Workspace.Closed", ok=False).error, "an update that Roblox refuses")
        ctx.expect(at("Closed")[0] == 1, f"after that refusal: {at('Closed')}")
        ctx.expect(mine, f"the account of this Studio has no game: {games}")
        run("pd", "Workspace.Mine")
        ctx.expect_in("Changed", state("Mine"), "after pd")
        run("pl")
        code = next(one for one in other.rglob("Code*.luau") if "Mine" in str(one))
        code.write_text("return 2\n", encoding="utf-8")
        run("ps", "--yes")
        source = run("l", "--edit", "return workspace.Mine.Code.Source").get("results")
        ctx.expect("return 2" in str(source), f"the script in the package after a push: {source}")
    finally:
        _close_sibling(ctx, other, env)


def script_of_a_data_file_on_both_sides(ctx: Context):
    """PLUG-108: a script that a .json file makes, edited in Studio after the file's push, is not written over by
    the file's next one: the push tells of Studio's edit, and only the file's own push goes over it."""
    tree = {"$className": "DataModel", "ReplicatedStorage": {"Shop": {"$path": "shop"}}}
    ctx.write("default.project.json", json.dumps({"name": "shop", "tree": tree}) + "\n")
    ctx.write("renium.project.jsonc", '{"schemaVersion": 1, "rojoProject": "default.project.json"}\n')
    price = lambda: ctx.luau("return require(game.ReplicatedStorage.Shop.Prices:Clone()).axe")
    ctx.write("shop/Prices.json", '{"axe": 5}\n')
    ctx.open_studio()
    for at in (5, 6):
        ctx.write("shop/Prices.json", f'{{"axe": {at}}}\n')
        ctx.rbx("ps", "--yes", timeout=180)
        ctx.expect(price() == at, f"the file's {at} in Studio")
    ctx.luau('game.ReplicatedStorage.Shop.Prices.Source = "return { axe = 9 }" return true')
    ctx.write("shop/Prices.json", '{"axe": 7}\n')
    told = ctx.rbx("ps", "--yes", timeout=180).json
    ctx.expect_in("Studio changed ReplicatedStorage.Shop.Prices", told.get("note") or "", "the push tells of Studio's edit")
    ctx.expect(price() == 9, "Studio's edit stays")
    ctx.rbx("ps", "shop/Prices.json", "--yes", timeout=180)
    ctx.expect(price() == 7, "the file's 7, once it is named")


def a_package_unlinked_while_sync_waits(ctx: Context):
    """PLUG-109: `upl` while Live Sync waits for a decision unlinks in Studio and in the files and compares again: it
    says that the decision is still open, and once the two sides agree that Live Sync goes on."""
    other = _outside(ctx, "waits")
    file = other / "Packs.rbxl"
    own = '<Item class="ModuleScript" referent="Own"><Properties><string name="Name">Own</string><ProtectedString name="Source">return 1</ProtectedString></Properties></Item>'
    packs = _packaged("Icon", PACKAGE, 1) + _packaged("Closed", CLOSED, 1) + own
    file.write_text(f'<roblox version="4"><Item class="Workspace" referent="W"><Properties><string name="Name">Workspace</string></Properties>{packs}</Item></roblox>', encoding="utf-8")
    env = _env(ctx, place=file)
    _second_slot(ctx, str(other))
    run = lambda *words, **more: _run(ctx, *words, **{"env": env, "cwd": other, "timeout": 200, **more})
    studio = lambda code: run("l", "--edit", code).get("results")
    links = lambda name: [studio(f"return workspace.{name}:FindFirstChildOfClass('PackageLink') ~= nil")[0], len(run("f", "Workspace", "-c", "PackageLink", "--all").json or [])]

    def unlink(name: str, left: int) -> str:
        done = run("upl", "Workspace", "-i", name)
        ctx.expect(len(done.get("removedPackageLinks") or []) == 1 and links(name) == [False, left], f"upl of {name}: {done.json}, {links(name)}")
        return str(done.get("liveSync"))

    try:
        run("init", timeout=60)
        run("so", file.name)
        run("pl")
        run("lon", "--wait", "60")
        run("lof")
        ctx.expect(links("Icon") == [True, 2], f"before: {links('Icon')}")
        code = next(one for one in other.rglob("Own*.luau"))
        code.write_text("return 2\n", encoding="utf-8")
        studio("workspace.Own.Source = 'return 3' return true")
        ctx.expect_in("Sync needs review", run("lon", ok=False).error, "both sides changed a script")
        told = unlink("Icon", 1)
        ctx.expect(told.startswith("still waiting for a decision"), f"with the decision open: {told}")
        ctx.expect("return 2" in code.read_text(encoding="utf-8") and studio("return workspace.Own.Source") == ["return 3"], "nothing was decided")
        studio("workspace.Own.Source = 'return 2\\n' return true")
        told = unlink("Closed", 0)
        ctx.expect(told == "compared again; the review cleared and Live Sync resumed", f"with both sides alike: {told}")
        code.write_text("return 4\n", encoding="utf-8")
        ctx.expect(run("lst", "--wait", "60").pointer("/daemon/pendingCount", 0) == 0 and "return 4" in studio("return workspace.Own.Source")[0], "Live Sync goes on")
    finally:
        _close_sibling(ctx, other, env)


SCENARIOS = [
    Scenario("PLUG-101", "native operations found", "small", every_native_operation_is_found),
    Scenario("PLUG-102", "one Studio for many opens", "small", one_studio_for_many_opens),
    Scenario("PLUG-103", "place another daemon has", "small", a_place_another_daemon_has),
    Scenario("PLUG-104", "publish goes where it went", "small", publish_goes_where_it_went),
    Scenario("PLUG-105", "requests without a key", "small", requests_without_a_key),
    Scenario("PLUG-106", "tools of Studio", "small", tools_of_studio),
    Scenario("PLUG-107", "packages of Roblox", "small", packages_of_roblox),
    Scenario("PLUG-108", "script of a data file on both sides", "small", script_of_a_data_file_on_both_sides),
    Scenario("PLUG-109", "package unlinked while sync waits", "small", a_package_unlinked_while_sync_waits),
]
