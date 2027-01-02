"""Live Sync, pushes and pulls in a project made the way Rojo makes one, and what Live Sync leaves of the
work somebody does in Studio (matrix/sync.md, rows SYNC-501 upward)."""

from __future__ import annotations

import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

from areas.data_live import _luau_value, _restore_settings
from areas.lifecycle import NO_WINDOW, _kill_tree, _spawn
from run import HEADLESS, Context, Scenario

KIT = "game.ReplicatedStorage.RojoKit"
SERVER = "game.ServerScriptService.RojoServer"
PAD = "workspace.RojoPad"
TREE = {
    "name": "day",
    "tree": {
        "$className": "DataModel",
        "ReplicatedStorage": {"RojoKit": {"$path": "src/kit"}},
        "ServerScriptService": {"RojoServer": {"$path": "src/server"}},
        "Workspace": {"RojoPad": {"$className": "Part", "$properties": {"Anchored": True, "Size": [4, 1, 6]}}},
    },
}
FILES = {
    "src/kit/Tool.luau": "return 'tool 1'\n",
    "src/kit/Shop/init.luau": "return 'shop 1'\n",
    "src/kit/Shop/Price.luau": "return 1\n",
    "src/kit/Lamp.model.json": '{"ClassName": "PointLight", "Properties": {"Brightness": 3}}\n',
    "src/kit/Data.json": '{"rounds": 3}\n',
    "src/kit/Note.txt": "note 1\n",
    "src/server/Main.server.luau": "print('main 1')\n",
}


class Project:
    """A Rojo project in a folder of its own, for the Studio of the row."""

    def __init__(self, ctx: Context):
        self.ctx = ctx
        self.root = ctx.root / "rojo-day"
        ctx.open_studio()
        ctx.rbx("lof", ok=None, timeout=60)
        for path, text in {"default.project.json": json.dumps(TREE, indent=2), **FILES}.items():
            self.write(path, text)

    def rbx(self, *args: str, **more):
        return self.ctx.rbx(*args, cwd=self.root, **more)

    def write(self, relative: str, text: str):
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8", newline="\n")

    def read(self, relative: str) -> str:
        path = self.root / relative
        return path.read_text(encoding="utf-8") if path.is_file() else ""

    def tree(self, change):
        project = json.loads(self.read("default.project.json"))
        change(project["tree"])
        self.write("default.project.json", json.dumps(project, indent=2))

    def texts(self) -> dict:
        files = (path for path in self.root.rglob("*") if path.is_file() and ".renium" not in path.parts)
        return {path.relative_to(self.root).as_posix(): path.read_bytes() for path in files}

    def in_studio(self, what: str, expression: str, expected, seconds: float = 20):
        """Waits until `expression` has this value in Studio."""
        deadline = time.monotonic() + seconds
        while True:
            found = self.ctx.luau(f"local ok, value = pcall(function() return {expression} end) return if ok then value else 'not there'")
            if found == expected:
                return
            if time.monotonic() > deadline:
                status = self.rbx("lst", ok=None, timeout=60)
                raise AssertionError(f"{what}: {expression} is {found!r}, not {expected!r}; {status.stdout[:600]}")

    def in_files(self, what: str, holds, seconds: float = 20):
        """Waits until `holds` is true of the files."""
        deadline = time.monotonic() + seconds
        while not _found(holds):
            if time.monotonic() > deadline:
                status = self.rbx("lst", ok=None, timeout=60)
                raise AssertionError(f"{what}: {sorted(self.texts())}; {status.stdout[:600]}")
            time.sleep(0.05)

    def settled(self):
        status = self.rbx("lst", "--wait", "60", timeout=120)
        self.ctx.expect(not status.pointer("/daemon/error") and not status.pointer("/daemon/pendingCount"), f"Live Sync is settled: {status.stdout[:600]}")

    def alike(self, what: str):
        """Nothing is left to send or to take: a pull completes the stores with the values Studio has by default, and the next one changes nothing."""
        pushed = self.rbx("ps", "--yes", timeout=120)
        self.ctx.expect(pushed.get("unchanged") is True, f"{what}: a push finds nothing new: {pushed.stdout[:600]}")
        before = self.texts()
        for turn in ("first", "second"):
            self.rbx("pl", timeout=120)
            after = self.texts()
            changed = sorted(path for path in before.keys() | after.keys() if before.get(path) != after.get(path))
            if turn == "first":
                changed = [path for path in changed if not path.endswith(".renium") and path != "sourcemap.json"]
            self.ctx.expect(not changed, f"{what}: the {turn} pull changed {changed}")
            before = after
        self.ctx.expect(self.rbx("ps", "--yes", timeout=120).get("unchanged") is True, f"{what}: nothing is to send after the pulls")


def _rojo(run):
    """Ends Live Sync of the row's project and takes away what the row put into Studio."""
    def wrapped(ctx: Context):
        project = Project(ctx)
        try:
            run(ctx, project)
        finally:
            project.rbx("lof", ok=None, timeout=60)
            ctx.rbx("l", f"for _, at in {{ {{game.ReplicatedStorage, 'RojoKit'}}, {{game.ServerScriptService, 'RojoServer'}}, {{workspace, 'RojoPad'}} }} do local made = at[1]:FindFirstChild(at[2]) if made then made:Destroy() end end", ok=None, timeout=60)
            shutil.rmtree(project.root, ignore_errors=True)
    wrapped.__name__ = run.__name__
    wrapped.__doc__ = run.__doc__
    return wrapped


def file_edits_reach_studio(ctx: Context, project: Project):
    """SYNC-501: under Live Sync every kind of edit in a Rojo project reaches Studio, new, renamed and deleted files too, a renamed folder keeps its instances, and nothing is left over; the first start names the scripts only Studio had."""
    started = project.rbx("lon", "--wait", "60", timeout=200)
    ctx.expect_in("Only Studio had these scripts, and they are files now: src/", str(started.pointer("/daemon/note")), "the first start")
    project.in_studio("the first sync", f"{KIT}.Tool.Source .. {SERVER}.Main.Source .. {KIT}.Shop.Price.Source", "return 'tool 1'\nprint('main 1')\nreturn 1\n")
    project.in_studio("data", f"require({KIT}.Data).rounds + {KIT}.Lamp.Brightness", 6)
    project.in_studio("the tree's part", f"{PAD}.Size.Z", 6)

    project.write("src/kit/Tool.luau", "return 'tool 2'\n")
    project.in_studio("an edited script", f"{KIT}.Tool.Source", "return 'tool 2'\n")
    project.write("src/server/Main.server.luau", "print('main 2')\n")
    project.in_studio("an edit in another service", f"{SERVER}.Main.Source", "print('main 2')\n")
    project.write("src/kit/New.luau", "return 'new'\n")
    project.in_studio("a new script", f"{KIT}.New.ClassName .. {KIT}.New.Source", "ModuleScriptreturn 'new'\n")
    (project.root / "src/kit/New.luau").rename(project.root / "src/kit/Renamed.luau")
    project.in_studio("a renamed script", f"{KIT}.Renamed.Source .. tostring({KIT}:FindFirstChild('New'))", "return 'new'\nnil")
    (project.root / "src/kit/Renamed.luau").unlink()
    project.in_studio("a deleted script", f"{KIT}:FindFirstChild('Renamed') == nil", True)

    project.write("src/kit/Tool.meta.json", '{"properties": {"Tags": ["Sharp"]}, "attributes": {"Level": 3}}\n')
    project.in_studio("a new metadata file", f"{KIT}.Tool:GetAttribute('Level') + (if {KIT}.Tool:HasTag('Sharp') then 10 else 0)", 13)
    project.write("src/kit/Tool.meta.json", '{"attributes": {"Level": 4}}\n')
    project.in_studio("an edited metadata file", f"{KIT}.Tool:GetAttribute('Level') + (if {KIT}.Tool:HasTag('Sharp') then 10 else 0)", 4)
    (project.root / "src/kit/Tool.meta.json").unlink()
    project.in_studio("a deleted metadata file", f"{KIT}.Tool:GetAttribute('Level') == nil", True)
    project.write("src/kit/Lamp.model.json", '{"ClassName": "PointLight", "Properties": {"Brightness": 5}, "Children": [{"Name": "In", "ClassName": "Folder"}]}\n')
    project.in_studio("an edited model file", f"{KIT}.Lamp.Brightness + #{KIT}.Lamp:GetChildren()", 6)
    project.write("src/kit/Data.json", '{"rounds": 4}\n')
    project.in_studio("an edited data file", f"{KIT}.Data.Source:match('rounds%D+(%d)')", "4")
    project.write("src/kit/Note.txt", "note 2\n")
    project.in_studio("an edited text", f"{KIT}.Note.Value", "note 2\n")

    project.tree(lambda tree: tree["Workspace"]["RojoPad"]["$properties"].update(Size=[4, 1, 8], Transparency=0.5))
    project.in_studio("an edited project file", f"{PAD}.Size.Z + {PAD}.Transparency", 8.5)
    project.write("extra/Late.luau", "return 'late'\n")
    project.tree(lambda tree: tree["ReplicatedStorage"]["RojoKit"].update(Extra={"$path": "extra"}))
    project.in_studio("a folder the project maps since", f"{KIT}.Extra.Late.Source", "return 'late'\n")

    project.write("src/kit/Deep/Er/A.luau", "return 'a'\n")
    project.write("src/kit/Deep/Er/Words.txt", "words\n")
    project.in_studio("a new folder with a text", f"{KIT}.Deep.Er.A.Source .. {KIT}.Deep.Er.Words.Value", "return 'a'\nwords\n")
    project.settled()
    ctx.luau(f"_G.deep = {{{KIT}.Deep, {KIT}.Deep.Er, {KIT}.Deep.Er.A, {KIT}.Deep.Er.Words}}")
    (project.root / "src/kit/Deep").rename(project.root / "src/kit/Deeper")
    project.in_studio("a renamed folder", f"{KIT}.Deeper.Er.A.Source .. {KIT}.Deeper.Er.Words.Value .. tostring({KIT}:FindFirstChild('Deep'))", "return 'a'\nwords\nnil")
    project.settled()
    same = ctx.luau(f"local now = {{{KIT}.Deeper, {KIT}.Deeper.Er, {KIT}.Deeper.Er.A, {KIT}.Deeper.Er.Words}} for at, made in now do if made ~= _G.deep[at] then return made.Name end end return true")
    ctx.expect(same is True, f"a renamed folder keeps its instances: {same} is another one")
    shutil.rmtree(project.root / "src/kit/Deeper")
    project.in_studio("a deleted folder", f"{KIT}:FindFirstChild('Deeper') == nil", True)
    project.settled()
    names = ctx.luau(f"local names = {{}} for _, made in {KIT}:GetChildren() do table.insert(names, made.Name) end table.sort(names) return table.concat(names, ' ')")
    ctx.expect(names == "Data Extra Lamp Note Shop Tool", f"what is left in Studio: {names}")
    project.alike("after the edits")


def studio_edits_reach_the_files(ctx: Context, project: Project):
    """SYNC-502: under Live Sync what changes in Studio goes into the file that says it, also into metadata, model and project files, and `rbx lst` names the file to write where none can."""
    project.write("src/kit/Tool.meta.json", '{"attributes": {"Level": 3}}\n')
    project.rbx("lon", "--wait", "60", timeout=200)
    project.in_studio("the first sync", f"{SERVER}.Main.Source", "print('main 1')\n")
    project.settled()

    def change(code: str):
        ctx.luau(f"{code} return true")

    change(f"{KIT}.Tool.Source = \"return 'of Studio'\\n\"")
    project.in_files("an edited script", lambda: project.read("src/kit/Tool.luau") == "return 'of Studio'\n")
    change(f"local made = Instance.new('ModuleScript') made.Name = 'Made' made.Source = 'return 7\\n' made.Parent = {KIT}")
    project.in_files("a new script", lambda: project.read("src/kit/Made.luau") == "return 7\n")
    change(f"{KIT}.Made.Name = 'Named'")
    project.in_files("a renamed script", lambda: project.read("src/kit/Named.luau") == "return 7\n" and not (project.root / "src/kit/Made.luau").exists())
    change(f"{KIT}.Named:Destroy()")
    project.in_files("a deleted script", lambda: not (project.root / "src/kit/Named.luau").exists())
    change(f"{KIT}.Tool:SetAttribute('Level', 9)")
    project.in_files("an attribute of a script", lambda: '"Level": 9' in project.read("src/kit/Tool.meta.json"))
    change(f"{KIT}.Lamp.Brightness = 8")
    project.in_files("a value of a model file", lambda: "8" in project.read("src/kit/Lamp.model.json"))
    change(f"{KIT}.Note.Value = 'from Studio'")
    project.in_files("a text", lambda: project.read("src/kit/Note.txt").strip() == "from Studio")
    note = lambda: str(project.rbx("lst", ok=None, timeout=60).pointer("/daemon/note"))
    change(f"{KIT}.Note:SetAttribute('Own', 1)")
    project.in_files("an attribute of a text is told", lambda: "src/kit/Note.txt cannot say. Write it into src/kit/Note.meta.json" in note())
    project.write("src/kit/Note.meta.json", '{"attributes": {"Own": 1}}\n')
    project.in_files("an attribute of a text is kept", lambda: "Note" not in note())
    project.write("src/kit/Note.txt", "note 3\n")
    project.in_studio("a text with an attribute", f"{KIT}.Note.Value .. {KIT}.Note:GetAttribute('Own')", "note 3\n1")
    change(f"{PAD}.Size = Vector3.new(4, 1, 9)")
    size = lambda: json.loads(project.read("default.project.json"))["tree"]["Workspace"]["RojoPad"]["$properties"]["Size"]
    project.in_files("a value of the project file", lambda: size() == [4, 1, 9])
    project.settled()
    project.alike("after Studio's edits")
    (project.root / "src/kit/Tool.meta.json").unlink()
    project.in_studio("the attribute stood in the metadata file alone", f"{KIT}.Tool:GetAttribute('Level') == nil", True)


def edits_while_live_sync_is_off(ctx: Context, project: Project):
    """SYNC-503: edits of files and of Studio made while Live Sync is off both arrive once it starts again."""
    project.rbx("lon", "--wait", "60", timeout=200)
    project.in_studio("the first sync", f"{SERVER}.Main.Source", "print('main 1')\n")
    project.settled()
    project.rbx("lof", timeout=60)
    project.write("src/kit/Tool.luau", "return 'while off'\n")
    project.write("src/kit/Later.luau", "return 'later'\n")
    (project.root / "src/kit/Shop/Price.luau").unlink()
    project.write("src/kit/Lamp.model.json", '{"ClassName": "PointLight", "Properties": {"Brightness": 6}}\n')
    ctx.luau(f"{SERVER}.Main.Source = \"print('Studio meanwhile')\\n\" return true")
    project.rbx("lon", "--wait", "60", timeout=200)
    project.in_studio("edited and new scripts", f"{KIT}.Tool.Source .. {KIT}.Later.Source", "return 'while off'\nreturn 'later'\n")
    project.in_studio("the deleted script", f"{KIT}.Shop:FindFirstChild('Price') == nil", True)
    project.in_studio("the model file", f"{KIT}.Lamp.Brightness", 6)
    project.in_files("Studio's edit", lambda: "Studio meanwhile" in project.read("src/server/Main.server.luau"))
    project.settled()
    project.alike("after the start")


def many_scripts_renamed_at_once(ctx: Context, project: Project):
    """SYNC-504: 400 scripts that are new, renamed and deleted at once under Live Sync are each there once."""
    project.rbx("lon", "--wait", "60", timeout=200)
    count = f"local found = {{}} for _, made in {KIT}.Many:GetDescendants() do if made:IsA('ModuleScript') then found[made.Name] = (found[made.Name] or 0) + 1 end end local total, twice, other = 0, 0, 0 for name, times in found do total += times if times > 1 then twice += 1 end"
    numbers = range(400)
    for n in numbers:
        project.write(f"src/kit/Many/G{n % 8}/S{n}.luau", f"return {n}\n")
    told = f"(function() {count} if not string.match(name, '^S') then other += 1 end end return total * 1000000 + twice * 1000 + other end)()"
    project.in_studio("the new scripts", told, 400 * 1000000, 60)
    for n in numbers:
        (project.root / f"src/kit/Many/G{n % 8}/S{n}.luau").rename(project.root / f"src/kit/Many/G{n % 8}/R{n}.luau")
    told = told.replace("'^S'", "'^R'")
    project.in_studio("the renamed scripts", told, 400 * 1000000, 60)
    project.in_studio("the text of one", f"{KIT}.Many.G7.R399.Source", "return 399\n")
    (project.root / "src/kit/Many").rename(project.root / "src/kit/Lots")
    told = told.replace(f"{KIT}.Many", f"{KIT}.Lots")
    project.in_studio("the scripts below the renamed folder", told, 400 * 1000000, 60)
    project.in_studio("the old folder", f"{KIT}:FindFirstChild('Many') == nil", True)
    shutil.rmtree(project.root / "src/kit/Lots")
    project.in_studio("the deleted folder", f"{KIT}:FindFirstChild('Lots') == nil", True, 60)
    project.settled()
    project.alike("after the renames")


def mapped_folder_lost_in_studio(ctx: Context, project: Project):
    """SYNC-505: a mapped folder deleted or renamed in Studio comes back whole from the files, with its parts and values, and no second one stays."""
    project.write("src/kit/Plate.model.json", '{"ClassName": "Part", "Properties": {"Transparency": 0.5}}\n')
    project.write("src/kit/Tool.meta.json", '{"attributes": {"Level": 3}}\n')
    project.rbx("ps", "--yes", timeout=120)
    whole = f"{KIT}.Plate.Transparency * 10 + {KIT}.Tool:GetAttribute('Level') + #{KIT}:GetChildren()"
    project.in_studio("the first push", whole, 14)
    ctx.luau(f"{KIT}:Destroy() return true")
    project.rbx("ps", "--yes", "--replace-studio", timeout=120)
    project.in_studio("the deleted folder", whole, 14)
    ctx.luau(f"{KIT}.Name = 'Other' return true")
    project.rbx("ps", "--yes", "--replace-studio", timeout=120)
    project.in_studio("the renamed folder", whole, 14)
    project.in_studio("the folder of the other name", "game.ReplicatedStorage:FindFirstChild('Other') == nil", True)
    project.alike("after the pushes")
    # A script with a metadata file goes with its folder, and nobody is asked.
    shutil.rmtree(project.root / "src/kit/Shop")
    (project.root / "src/kit/Tool.luau").unlink()
    (project.root / "src/kit/Tool.meta.json").unlink()
    project.rbx("ps", "--yes", timeout=120)
    project.in_studio("the deleted script", f"{KIT}:FindFirstChild('Tool') == nil and {KIT}:FindFirstChild('Shop') == nil", True)


def clamped_value_stays_in_the_file(ctx: Context, project: Project):
    """SYNC-506: a value Studio clamps stays as the files have it, through a second push, a pull and Live Sync, and each push that sends it names it, also for an instance that is new. What has one goes where the files remove or rename it."""
    sized = lambda size: lambda tree: tree["Workspace"]["RojoPad"]["$properties"].update(Size=[size, 1, 6])

    def pushed(what: str, name: str):
        told = project.rbx("ps", "--yes", timeout=120)
        named = str(told.get("unsupportedProperties"))
        ctx.expect(f"{name}.Size" in named and "2048" in named, f"{what} names the clamped value: {told.stdout[:600]}")

    project.tree(sized(5000))
    pushed("the push of the new part", "RojoPad")
    pushed("a second push", "RojoPad")
    project.in_studio("the clamped size", f"{PAD}.Size.X", 2048)
    parts = lambda sizes: '{"ClassName": "Folder", "Children": [%s]}\n' % ", ".join(
        f'{{"Name": "{name}", "ClassName": "Part", "Properties": {{"Size": [{size}, 1, 1]}}}}' for name, size in sizes.items())
    wide = parts({"P0": 4, "P1": 5, "P2": 7000, "P3": 6})
    project.write("src/kit/Wide.model.json", wide)
    pushed("the push of a model file with one such part", "Wide.P2")
    project.tree(sized(5001))
    pushed("the push of another such value", "RojoPad")
    wrote = project.read("default.project.json")
    project.rbx("pl", timeout=120)
    project.rbx("lon", "--wait", "60", timeout=200)
    project.write("src/kit/Tool.luau", "return 'beside it'\n")
    project.in_studio("an edit under Live Sync", f"{KIT}.Tool.Source", "return 'beside it'\n")
    project.settled()
    ctx.expect(project.read("default.project.json") == wrote and project.read("src/kit/Wide.model.json") == wide, "the files keep their values")
    names = f"(function() local names = {{}} for _, part in {KIT}.Wide:GetChildren() do table.insert(names, part.Name) end table.sort(names) return table.concat(names, ' ') end)()"
    project.write("src/kit/Wide.model.json", parts({"P0": 4, "P1": 5, "Q2": 7000, "P3": 6}))
    project.in_studio("the renamed part under Live Sync", names, "P0 P1 P3 Q2")
    project.settled()
    project.rbx("lof", timeout=120)
    project.write("src/kit/Wide.model.json", parts({"P0": 4, "P1": 5, "P3": 6}))
    project.rbx("ps", "--yes", timeout=120)
    project.in_studio("the parts without the removed one", names, "P0 P1 P3")


def _keep_steps(ctx: Context):
    """A Studio without a window keeps no steps to undo until its history starts anew."""
    if HEADLESS:
        ctx.luau("local history = game:GetService('ChangeHistoryService') history:SetEnabled(false) history:SetEnabled(true) return true")


def own_undo_steps_stay(ctx: Context, project: Project):
    """SYNC-507: what Live Sync brings is no step of Studio's undo, and the steps somebody made before stay, also when much arrives at once; after an undo, chunks that only read leave the step to redo."""
    _keep_steps(ctx)
    project.rbx("lon", "--wait", "60", timeout=200)
    project.in_studio("the first sync", f"{PAD}.Size.Z", 6)
    project.settled()
    step = "local history = game:GetService('ChangeHistoryService') local id = history:TryBeginRecording('{0}') {1} history:FinishRecording(id, Enum.FinishRecordingOperation.Commit) return true"
    undo = "game:GetService('ChangeHistoryService'):Undo() return true"
    ctx.luau(step.format("move", f"{PAD}.Position = Vector3.new(0, 50, 0)"))
    project.write("src/kit/Tool.luau", "return 'beside the step'\n")
    project.in_studio("the script", f"{KIT}.Tool.Source", "return 'beside the step'\n")
    children = [{"Name": f"P{n}", "ClassName": "Part", "Properties": {"Anchored": True}} for n in range(600)]
    project.write("src/kit/Heap.model.json", json.dumps({"ClassName": "Folder", "Children": children}))
    project.in_studio("the parts", f"#{KIT}.Heap:GetChildren()", 600, 60)
    project.settled()
    ctx.luau(undo)
    project.in_studio("the undone move", f"{PAD}.Position.Y < 49", True)
    project.in_studio("what Live Sync brought", f"#{KIT}.Heap:GetChildren() + #{KIT}.Tool.Source", 600 + len("return 'beside the step'\n"))
    # Studio's own windows change while a chunk reads, and that is no edit.
    ctx.luau("local label = game:GetService('PluginGuiService'):FindFirstChildWhichIsA('TextLabel', true) local name = label.Name label.Name ..= ' ' label.Name = name task.wait() return 1")
    ctx.luau("game:GetService('ChangeHistoryService'):Redo() return true")
    project.in_studio("the move again", f"{PAD}.Position.Y > 49", True)


def mapping_changed_while_live_sync_is_off(ctx: Context, project: Project):
    """SYNC-514: a mapping taken out of the project file takes its folder from Studio under Live Sync. While Live Sync is off the next start does so where it knows that Studio has changed nothing, and else `lon`, `pl` and `ps` name the folder and how to go on."""
    main = f"(function() local at = {SERVER[:SERVER.rindex('.')]}:FindFirstChild('RojoServer') return if at then at.Main.Source else 'gone' end)()"
    project.rbx("lon", "--wait", "60", timeout=200)
    project.in_studio("the first sync", main, "print('main 1')\n")
    project.settled()
    mapping = {}
    unmap = lambda: project.tree(lambda tree: mapping.update(tree["ServerScriptService"].pop("RojoServer")))
    remap = lambda: project.tree(lambda tree: tree["ServerScriptService"].update(RojoServer=mapping))

    def named(told, what: str):
        ctx.expect_in("no longer maps src/server to ServerScriptService.RojoServer", told.stdout + told.stderr, what)
        ctx.expect_in("rbx ps -s ServerScriptService --replace-studio", told.stdout + told.stderr, f"how to go on after {what}")

    unmap()
    project.in_studio("the folder without a mapping under Live Sync", main, "gone")
    ctx.expect(project.read("src/server/Main.server.luau") == "print('main 1')\n", "its files stay")
    remap()
    project.in_studio("mapped again", main, "print('main 1')\n")
    project.settled()
    project.rbx("lof", timeout=60)
    unmap()
    started = project.rbx("lon", "--wait", "60", ok=None, timeout=200)
    if not started.ok:
        named(started, "lon without an edit")
        project.rbx("ps", "-s", "ServerScriptService", "--yes", "--replace-studio", timeout=120)
        project.rbx("lon", "--wait", "60", timeout=200)
    project.in_studio("the folder without a mapping", main, "gone")
    ctx.expect(project.read("src/server/Main.server.luau") == "print('main 1')\n", "its files stay")
    remap()
    project.in_studio("mapped once more", main, "print('main 1')\n")
    project.settled()
    project.rbx("lof", timeout=60)
    unmap()
    ctx.luau(f"{SERVER}.Main.Source = \"print('of Studio')\\n\" return true")
    before = project.texts()
    for command in (("pl",), ("ps", "--yes"), ("lon", "--wait", "60")):
        told = project.rbx(*command, ok=None, timeout=200)
        named(told, command[0])
    changed = [path for path, text in project.texts().items() if before.get(path) != text]
    ctx.expect(not changed and ctx.luau(f"return {main}") == "print('of Studio')\n", f"nothing was changed: {changed}")
    project.rbx("ps", "-s", "ServerScriptService", "--yes", "--replace-studio", timeout=120)
    project.in_studio("the folder after the push", main, "gone")


def duplicates_and_references_in_mapped_folders(ctx: Context, project: Project):
    """SYNC-515: a duplicate that Studio makes of a script with a metadata file gets files of its own, and references in and between mapped folders go through builds, pulls and pushes."""
    project.write("src/kit/Tool.meta.json", '{"attributes": {"Level": 3}}\n')
    project.rbx("lon", "--wait", "60", timeout=200)
    project.in_studio("the first sync", f"{KIT}.Tool:GetAttribute('Level')", 3)
    project.settled()
    ctx.luau(f"local copy = {KIT}.Tool:Clone() copy.Source = \"return 'copy'\\n\" copy:SetAttribute('Level', 5) copy.Parent = {KIT} return true")
    scripts = lambda: sorted(path.read_text(encoding="utf-8") for path in (project.root / "src/kit").glob("Tool*.luau"))
    project.in_files("the duplicate", lambda: scripts() == ["return 'copy'\n", "return 'tool 1'\n"])
    project.settled()
    project.write("src/kit/Tool.luau", "return 'tool 2'\n")
    both = f"(function() local found = {{}} for _, made in {KIT}:GetChildren() do if made.Name == 'Tool' then table.insert(found, made.Source .. made:GetAttribute('Level')) end end table.sort(found) return table.concat(found, ' ') end)()"
    project.in_studio("an edit of the first beside it", both, "return 'copy'\n5 return 'tool 2'\n3")
    ctx.luau(f"for _, made in {KIT}:GetChildren() do if made.Name == 'Tool' and made:GetAttribute('Level') == 5 then made:Destroy() end end return true")
    project.in_files("the deleted duplicate", lambda: scripts() == ["return 'tool 2'\n"])

    ctx.luau(f"for name, target in {{ Near = {KIT}.Shop.Price, Far = {SERVER}.Main }} do local made = Instance.new('ObjectValue') made.Name, made.Value, made.Parent = name, target, {KIT} end return true")
    project.in_files("the references", lambda: all(name in project.rbx("f", "ReplicatedStorage", "is:ObjectValue", "--all", ok=None, timeout=60).stdout for name in ("Near", "Far")))
    project.settled()
    project.rbx("lof", timeout=60)
    targets = f"{KIT}.Near.Value:GetFullName() .. ' ' .. {KIT}.Far.Value:GetFullName()"
    expected = "ReplicatedStorage.RojoKit.Shop.Price ServerScriptService.RojoServer.Main"
    project.rbx("pl", timeout=120)
    project.rbx("build", "-o", "day.rbxl", timeout=120)
    ctx.expect((project.root / "day.rbxl").stat().st_size > 0, "the build")
    ctx.expect(project.rbx("ps", "--yes", timeout=120).get("unchanged") is True, "nothing is left to send")
    ctx.luau(f"{KIT}:Destroy() return true")
    project.rbx("ps", "--yes", "--replace-studio", timeout=120)
    project.in_studio("the references after a push of all", targets, expected)


def edits_in_a_big_project_stay_quick(ctx: Context, project: Project):
    """SYNC-512: among 1,500 scripts every kind of edit reaches Studio in about the time of an edit of one script, in one service and in turns between two."""
    for n in range(1200):
        project.write(f"src/kit/Lib{n % 30}/M{n}.luau", f"return {n}\n")
    for n in range(300):
        project.write(f"src/server/Part{n % 10}/S{n}.server.luau", f"print({n})\n")
    project.write("src/kit/Tool.meta.json", '{"attributes": {"Level": 0}}\n')
    project.rbx("lon", "--wait", "120", timeout=300)
    project.in_studio("the first sync", f"#{KIT}:GetDescendants() >= 1230 and #{SERVER}:GetDescendants() >= 310", True, 60)
    project.settled()
    # A chunk in Edit has Studio for itself, so no look lasts.
    watch = """
        local until_ = os.clock() + 0.3
        while os.clock() < until_ do
            local ok, value = pcall(function() return {0} end)
            if ok and value then return true end
            task.wait()
        end
        return false
    """

    def taken(what: str, edit, expression) -> float:
        times = []
        for turn in range(1, 6):
            edit(turn)
            # Hundreds of files take a while to go on a busy Windows.
            began = time.monotonic()
            look = watch.replace("{0}", expression(turn))
            while ctx.luau(look) is not True:
                if time.monotonic() - began < 15:
                    continue
                raise AssertionError(f"{what}, turn {turn}, did not reach Studio: {project.rbx('lst', '--details', ok=None, timeout=60).stdout[:1500]}")
            times.append(time.monotonic() - began)
        ctx.log.append(f"# {what}: {' '.join(f'{one:.2f}' for one in times)}")
        return min(times)

    def rename(turn: int):
        (project.root / f"src/kit/New{turn}.luau").rename(project.root / f"src/kit/Old{turn}.luau")

    edit = lambda turn: project.write("src/kit/Tool.luau", f"return 'turn {turn}'\n")
    plain = taken("an edited script", edit, lambda turn: f"{KIT}.Tool.Source == \"return 'turn {turn}'\\n\"")
    kinds = {
        "a new script": (lambda turn: project.write(f"src/kit/New{turn}.luau", "return 1\n"), lambda turn: f"{KIT}.New{turn} ~= nil"),
        "a renamed script": (rename, lambda turn: f"{KIT}.Old{turn} ~= nil and not {KIT}:FindFirstChild('New{turn}')"),
        "a deleted script": (lambda turn: (project.root / f"src/kit/Old{turn}.luau").unlink(), lambda turn: f"not {KIT}:FindFirstChild('Old{turn}')"),
        "folders deleted together": (lambda turn: [shutil.rmtree(project.root / f"src/kit/Lib{at}") for at in range(turn * 6 - 6, turn * 6)], lambda turn: f"not {KIT}:FindFirstChild('Lib{turn * 6 - 1}') and not {KIT}:FindFirstChild('Lib{turn * 6 - 6}')"),
        "a metadata file": (lambda turn: project.write("src/kit/Tool.meta.json", f'{{"attributes": {{"Level": {turn}}}}}\n'), lambda turn: f"{KIT}.Tool:GetAttribute('Level') == {turn}"),
        "a model file": (lambda turn: project.write("src/kit/Lamp.model.json", f'{{"ClassName": "PointLight", "Properties": {{"Brightness": {turn + 10}}}}}\n'), lambda turn: f"{KIT}.Lamp.Brightness == {turn + 10}"),
        "the project file": (lambda turn: project.tree(lambda tree: tree["Workspace"]["RojoPad"]["$properties"].update(Size=[4, 1, 10 + turn])), lambda turn: f"{PAD}.Size.Z == {10 + turn}"),
        "the other service in turns": (
            lambda turn: project.write(*[("src/server/Main.server.luau", f"print('turn {turn}')\n"), ("src/kit/Shop/Price.luau", f"return 'turn {turn}'\n")][turn % 2]),
            lambda turn: [f"{SERVER}.Main.Source:find('turn {turn}')", f"{KIT}.Shop.Price.Source:find('turn {turn}')"][turn % 2],
        ),
    }
    times = {what: taken(what, change, expression) for what, (change, expression) in kinds.items()}
    # Taken one by one, six folders last at least as long as six scripts.
    limits = {"folders deleted together": 5 * times["a deleted script"]}
    slow = {what: round(time_taken, 2) for what, time_taken in times.items() if time_taken > max(0.9, limits.get(what, 4 * plain))}
    ctx.expect(not slow, f"an edited script takes {plain:.2f} s, but: {slow}")


def mounts_links_and_what_a_pull_leaves(ctx: Context, project: Project):
    """SYNC-518: what Studio changes below a read-only mount stays out of its files and is told, a linked folder syncs both ways, and `syncbackRules` keep an instance and a value of Studio out of the files, also where a new instance refers to it."""
    project.write("vendor/fixed/Fixed.luau", "return 'fixed 1'\n")
    project.write("vendor/linked/Linked.luau", "return 'linked 1'\n")
    subprocess.run(["git", "init", "-q", str(project.root)], check=True, capture_output=True, timeout=60)
    link, target = project.root / "src/kit/Link", project.root / "vendor/linked"
    if os.name == "nt":
        subprocess.run(["cmd", "/c", "mklink", "/J", str(link), str(target)], check=True, capture_output=True, timeout=30)
    else:
        link.symlink_to(target, target_is_directory=True)
    rojo = {**TREE, "syncbackRules": {"ignoreTrees": ["Workspace/RowScratch"], "ignoreProperties": {"PointLight": ["Color"]}}}
    project.write("default.project.json", json.dumps(rojo, indent=2))
    mount = {"source": "vendor/fixed", "target": "ReplicatedStorage.RojoKit.Fixed", "ownership": "read-only"}
    project.write("renium.project.jsonc", json.dumps({"schemaVersion": 1, "rojoProject": "default.project.json", "mounts": [mount]}))
    try:
        project.rbx("lon", "--wait", "60", timeout=200)
        project.in_studio("the first sync", f"{KIT}.Fixed.Fixed.Source .. {KIT}.Link.Linked.Source", "return 'fixed 1'\nreturn 'linked 1'\n")
        project.settled()
        project.write("vendor/linked/Linked.luau", "return 'linked 2'\n")
        project.in_studio("an edit behind the link", f"{KIT}.Link.Linked.Source", "return 'linked 2'\n")
        ctx.luau(f"{KIT}.Link.Linked.Source = \"return 'of Studio'\\n\" return true")
        project.in_files("Studio's edit behind the link", lambda: project.read("vendor/linked/Linked.luau") == "return 'of Studio'\n")
        ctx.expect(link.is_dir() and (link / "Linked.luau").samefile(target / "Linked.luau"), "the link is one still")

        ctx.luau(f"local made = Instance.new('Folder') made.Name = 'RowScratch' made.Parent = workspace {KIT}.Lamp.Color = Color3.new(1, 0, 0) {KIT}.Lamp.Brightness = 7 "
                 f"local points = Instance.new('ObjectValue') points.Name = 'Points' points.Value = made points.Parent = {KIT} return true")
        project.in_files("the value beside the one left out", lambda: '"Brightness": 7' in project.read("src/kit/Lamp.model.json"))
        project.settled()
        ctx.expect("Color" not in project.read("src/kit/Lamp.model.json"), f"the value that stays in Studio: {project.read('src/kit/Lamp.model.json')}")
        ctx.expect("RowScratch" not in ctx.rbx("f", "Workspace", "-n", "RowScratch", "--all", cwd=project.root, ok=None, timeout=60).stdout, "the instance that stays in Studio")
        pointed = f"(function() local at = {KIT}.Points.Value return at ~= nil and at == workspace:FindFirstChild('RowScratch') end)()"
        for command in (("ps", "--yes"), ("pl",), ("cmp", "studio"), ("build", "-o", "build/day.rbxlx")):
            told = project.rbx(*command, ok=None, timeout=120)
            ctx.expect(told.ok or command[0] == "cmp" and not told.error, f"{command[0]} with a reference to an instance that stays in Studio: {told.stdout[:300]} {told.stderr[:500]}")
        ctx.expect(ctx.luau(f"return {pointed}") is True, "the reference in Studio")

        ctx.luau(f"{KIT}.Fixed.Fixed.Source = \"return 'changed'\\n\" return true")
        _until(ctx, "the read-only mount is told", lambda: "read-only" in project.rbx("lst", ok=None, timeout=60).stdout)
        ctx.expect(project.read("vendor/fixed/Fixed.luau") == "return 'fixed 1'\n", "its file stays")
    finally:
        ctx.rbx("l", "local made = workspace:FindFirstChild('RowScratch') if made then made:Destroy() end", ok=None, timeout=60)
        if os.name == "nt":
            os.rmdir(link)


def a_commit_from_before_renium(ctx: Context, project: Project):
    """SYNC-524: where a Git checkout takes all stores away under Live Sync, scripts go on both ways, a part Studio has new stays there and in no file, `rbx lst` tells so, and all of it comes once the stores are back."""
    project.rbx("lon", "--wait", "60", timeout=200)
    project.in_studio("the first sync", f"{PAD}.Size.Z", 6)
    project.settled()
    stores, aside = project.root / "instances", ctx.root / "stores-aside"
    ctx.expect(stores.is_dir(), "a pull wrote stores")
    shutil.move(stores, aside)
    found = lambda: ctx.rbx("f", "Workspace", "-n", "RowScratch", "--all", cwd=project.root, ok=None, timeout=60).stdout
    try:
        _until(ctx, "the missing stores are told", lambda: "no stores of Renium now" in project.rbx("lst", ok=None, timeout=60).stdout, 20)
        project.write("src/kit/Tool.luau", "return 'without stores'\n")
        project.in_studio("an edit without stores", f"{KIT}.Tool.Source", "return 'without stores'\n")
        ctx.luau(f"{KIT}.Shop.Price.Source = 'return 9\\n' local made = Instance.new('Part') made.Name = 'RowScratch' made.Parent = workspace return true")
        project.in_files("Studio's edit without stores", lambda: project.read("src/kit/Shop/Price.luau") == "return 9\n")
        time.sleep(2)
        ctx.expect(not list(stores.rglob("*.renium")), f"no store comes back by itself: {sorted(project.texts())}")
        shutil.rmtree(stores, ignore_errors=True)
        shutil.move(aside, stores)
        _until(ctx, "the new part once the stores are back", lambda: "RowScratch" in found(), 30)
        project.settled()
        ctx.expect("no stores of Renium now" not in project.rbx("lst", timeout=60).stdout, "nothing more is told")
        ctx.expect(ctx.luau(f"return {KIT}.Tool.Source .. {KIT}.Shop.Price.Source") == "return 'without stores'\nreturn 9\n", "the edits stay")
    finally:
        ctx.rbx("l", "local made = workspace:FindFirstChild('RowScratch') if made then made:Destroy() end", ok=None, timeout=60)
        shutil.rmtree(aside, ignore_errors=True)


def files_that_cannot_be_read_yet(ctx: Context, project: Project):
    """SYNC-519: a project file caught in the middle of its save holds nothing up, one that stays broken is told by its name and Live Sync goes on by itself once it is right, and of two `init` files the module counts, as with Rojo, while all else goes on."""
    project.rbx("lon", "--wait", "60", timeout=200)
    project.in_studio("the first sync", f"{PAD}.Size.Z", 6)
    project.settled()

    def told(what: str, *parts: str):
        text = ""

        def says() -> bool:
            nonlocal text
            status = project.rbx("lst", ok=None, timeout=60)
            text = status.stdout + status.stderr
            return all(part in text for part in parts)
        _until(ctx, f"{what}: {parts}", says, 20)
        ctx.expect("Waiting for Studio" not in text and ".renium/" not in text.replace("\\", "/"), f"{what}: {text[:800]}")

    whole = project.read("default.project.json")
    larger = whole.replace("6", "7")
    project.write("default.project.json", larger[: len(larger) // 2])
    time.sleep(0.03)
    project.write("default.project.json", larger)
    project.in_studio("the save that was read halfway", f"{PAD}.Size.Z", 7, 5)
    project.settled()
    project.write("default.project.json", whole[: len(whole) // 2])
    told("a broken project file", "default.project.json")
    project.write("default.project.json", whole)
    project.in_studio("the repaired project file", f"{PAD}.Size.Z", 6)
    project.write("src/kit/Shop/init.server.luau", "print('second')\n")
    project.write("src/kit/Tool.luau", "return 'beside two files'\n")
    project.in_studio("an edit beside two files for one instance", f"{KIT}.Tool.Source", "return 'beside two files'\n")
    project.in_studio("the first of the two", f"{KIT}.Shop.ClassName .. {KIT}.Shop.Source", "ModuleScriptreturn 'shop 1'\n")
    (project.root / "src/kit/Shop/init.server.luau").unlink()
    project.write("src/kit/Shop/init.luau", "return 'shop 2'\n")
    project.in_studio("after the second file went", f"{KIT}.Shop.Source", "return 'shop 2'\n")
    project.settled()


def _library(name: str, source: str = "lib", **more: str) -> dict:
    """A folder with a project file of its own, as the packages of others come, and its script."""
    main = f"{source}/init.luau" if source == "lib" else source
    files = {"default.project.json": json.dumps({"name": name, "tree": {"$path": source}}), main: f"return '{name}'\n"}
    return {f"{name}/{path}": text for path, text in {**files, **more}.items()}


def _kinds(key: str, folder: str = "src/kit") -> dict:
    """Libraries and folders of every kind, by what they are: the files of each, and what Studio has of it."""
    data, script = {"lib/Data.json": '{"a": 1}'}, {"lib/In.luau": "return 1\n"}
    of = {
        "a library": (_library(f"{key}L"), "ModuleScript"),
        "a library with data": (_library(f"{key}D", **data), "ModuleScript Data"),
        "a library with a script": (_library(f"{key}S", **script), "ModuleScript In"),
        "a library of one file": (_library(f"{key}K", "main.luau"), "ModuleScript"),
        "a folder script": ({f"{key}I/init.luau": "return 1\n"}, "ModuleScript"),
        "a folder script with data": ({f"{key}J/init.luau": "return 1\n", f"{key}J/Data.json": "1"}, "ModuleScript Data"),
        "a folder script with a script": ({f"{key}N/init.luau": "return 1\n", f"{key}N/In.luau": "return 1\n"}, "ModuleScript In"),
        "data alone": ({f"{key}A.json": '{"a": 1}'}, "ModuleScript"),
        "a folder with data": ({f"{key}F/Data.json": '{"a": 1}'}, "Folder Data"),
        "a folder with a model": ({f"{key}M/Deep.model.json": '{"ClassName": "Folder"}'}, "Folder Deep"),
        "a folder with a class": ({f"{key}C/init.meta.json": '{"className": "Configuration"}'}, "Configuration"),
        "a folder with a class and data": ({f"{key}G/init.meta.json": '{"className": "Configuration"}', f"{key}G/Data.json": "1"}, "Configuration Data"),
        "a folder with a class and a script": ({f"{key}H/init.meta.json": '{"className": "Configuration"}', f"{key}H/In.luau": "return 1\n"}, "Configuration In"),
        "a folder with a library": ({f"{key}P/{path}": text for path, text in _library("In").items()}, "Folder In"),
    }
    return {kind: ({f"{folder}/{path}": text for path, text in files.items()}, held) for kind, (files, held) in of.items()}


def _top(files: dict) -> str:
    return next(iter(files)).split("/")[2]


def _held(ctx: Context, name: str, at: str = KIT) -> str:
    """The class of each `name` in the kit with what it holds and the scripts in it that are empty."""
    return ctx.luau(
        f"local all = {{}} for _, made in {at}:GetChildren() do if made.Name == '{name}' then local held = {{ made.ClassName }} "
        "for _, inner in made:GetChildren() do table.insert(held, inner.Name) end "
        "for _, script in { made, unpack(made:GetDescendants()) } do if script:IsA('LuaSourceContainer') and script.Source == '' then table.insert(held, `{script.Name}-is-empty`) end end "
        "table.insert(all, table.concat(held, ' ')) end end return table.concat(all, ', ')"
    )


def _held_soon(ctx: Context, name: str, meant: str, live: bool, at: str = KIT) -> str:
    """What Studio has of `name`, under Live Sync once it is as `meant` or some seconds went by."""
    deadline = time.monotonic() + (20 if live else 0)
    while True:
        held = _held(ctx, name, at)
        if held == meant or time.monotonic() > deadline:
            return held
        time.sleep(0.1)


WAYS = {"p": "ps", "e": "ps after an edit in Studio", "l": "Live Sync", "f": "Live Sync after an edit in Studio"}


def _deleted_things_go(ctx: Context, project: Project, beside: dict, folder: str = "src/kit", at: str = KIT):
    for path, text in beside.items():
        project.write(path, text)
    for key in WAYS:
        for files, _ in _kinds(key, folder).values():
            for path, text in files.items():
                project.write(path, text)
    project.rbx("ps", "--yes", timeout=200)
    wrong = [f"{kind} did not come: {held}" for key in WAYS for kind, (files, meant) in _kinds(key, folder).items() if (held := _held(ctx, _top(files).split(".")[0], at)) != meant]
    own = {name: _held(ctx, name, at) for name in {path.split("/")[2].split(".")[0] for path in beside}}
    for key, way in WAYS.items():
        if key == "l":
            project.rbx("lon", "--wait", "60", timeout=200)
        for turn, (kind, (files, _)) in enumerate(_kinds(key, folder).items()):
            if key in "ef":
                ctx.luau(f"{at}.{'Tool' if at == KIT else 'Stays'}:SetAttribute('Turn', {turn}) return true")
            gone = project.root / folder / _top(files)
            shutil.rmtree(gone) if gone.is_dir() else gone.unlink()
            if key in "pe":
                project.rbx("ps", "--yes", timeout=120)
            if held := _held_soon(ctx, gone.name.split(".")[0], "", key in "lf", at):
                wrong.append(f"{way}: of {kind} Studio has {held}")
    project.rbx("lof", timeout=60)
    wrong += [f"{name} beside them was {held} and is {now}" for name, held in own.items() if (now := _held(ctx, name, at)) != held]
    ctx.expect(not wrong, "; ".join(wrong))
    project.rbx("pl", timeout=120)
    project.alike("after the deletions")
    left = sorted(path.name for path in (project.root / folder).iterdir())
    ctx.expect(not any(name[0] in WAYS for name in left), f"a pull brought back {left}")


def deleted_libraries_go_in_studio(ctx: Context, project: Project):
    """SYNC-612: a library or folder deleted in the files is gone from Studio after the next push, whatever it holds and also where Studio changed something since, and no pull brings it back."""
    _deleted_things_go(ctx, project, {})


def deleted_libraries_go_beside_twins(ctx: Context, project: Project):
    """SYNC-613: the same in a project where a library stands beside a script of its name and kind; those two stay."""
    _deleted_things_go(ctx, project, {"src/kit/Twin.luau": "return 'script'\n", **{f"src/kit/{path}": text for path, text in _library("Twin").items()}})


def _new_things_come(ctx: Context, project: Project, folder: str = "src/kit", at: str = KIT):
    project.rbx("ps", "--yes", timeout=200)
    wrong = []
    for key, way in {"p": "ps", "l": "Live Sync"}.items():
        if key == "l":
            project.rbx("lon", "--wait", "60", timeout=200)
        for kind, (files, meant) in _kinds(key, folder).items():
            name = _top(files).split(".")[0]
            readme = {f"{folder}/{name}/README.md": "words\n"} if "data alone" != kind else {}
            for path, text in {**readme, **files}.items():
                project.write(path, text)
            for state in (meant, ""):
                sent = project.rbx("ps", "--yes", ok=None, timeout=120) if key == "p" else None
                if (held := _held_soon(ctx, name, state, key == "l", at)) != state:
                    wrong.append(f"{way}: of {kind} {'deleted again' if state == '' else 'with a README'} Studio has {held or 'nothing'}{f', {sent.error}' if sent and sent.error else ''}")
                if state:
                    gone = project.root / folder / _top(files)
                    shutil.rmtree(gone) if gone.is_dir() else gone.unlink()
    project.rbx("lof", timeout=60)
    ctx.expect(not wrong, "; ".join(wrong))
    project.alike("after they came and went")


def new_folders_with_a_readme_come(ctx: Context, project: Project):
    """SYNC-614: a new library or folder comes to Studio by a push and by Live Sync, also with a README beside what makes it, and goes again with its files."""
    _new_things_come(ctx, project)


def _in_a_service(run):
    """Maps ReplicatedFirst whole for the row, and takes away what it left there."""
    def wrapped(ctx: Context, project: Project):
        at, folder = "game.ReplicatedFirst", "src/ReplicatedFirst"
        project.write(f"{folder}/Stays.luau", "return 1\n")
        project.tree(lambda tree: tree.update(ReplicatedFirst={"$path": folder}))
        try:
            run(ctx, project, folder, at)
        finally:
            names = ["Stays", *(_top(files).split(".")[0] for key in WAYS for files, _ in _kinds(key, folder).values())]
            project.rbx("lof", ok=None, timeout=60)
            ctx.rbx("l", f"for _, name in {{ {', '.join(map(repr, names))} }} do local made = {at}:FindFirstChild(name) if made then made:Destroy() end end", ok=None, timeout=60)
    wrapped.__name__ = run.__name__
    wrapped.__doc__ = run.__doc__
    return wrapped


@_in_a_service
def deleted_things_go_in_a_whole_service(ctx: Context, project: Project, folder: str, at: str):
    """SYNC-615: SYNC-612 in a service that the project maps whole."""
    _deleted_things_go(ctx, project, {}, folder, at)


@_in_a_service
def new_things_come_in_a_whole_service(ctx: Context, project: Project, folder: str, at: str):
    """SYNC-616: SYNC-614 in a service that the project maps whole."""
    _new_things_come(ctx, project, folder, at)


def what_studio_put_in_deleted_folders_stays(ctx: Context, project: Project):
    """SYNC-617: a part that somebody put into a folder in Studio stays there where the files lose that folder: a push and Live Sync ask, and do as they are told."""
    held = {"F": {"Data.json": "1"}, "C": {"init.meta.json": '{"className": "Configuration"}'}, "S": {"In.luau": "return 1\n"}, "I": {"init.luau": "return 1\n"}}
    for name, files in held.items():
        for path, text in files.items():
            project.write(f"src/kit/{name}/{path}", text)
    project.rbx("ps", "--yes", timeout=200)
    for name in held:
        ctx.luau(f"local own = Instance.new('Part') own.Name = 'Own' own.Parent = {KIT}.{name} return true")
        shutil.rmtree(project.root / "src/kit" / name)
    for command in (("ps", "--yes"), ("lon", "--wait", "60")):
        asked = project.rbx(*command, ok=None, timeout=200)
        wrong = [name for name in held if f"RojoKit/{name}/Own: Studio put it under a parent the files removed" not in asked.stdout or "Own" not in _held(ctx, name)]
        ctx.expect(asked.code != 0 and not wrong, f"{command[0]} asks about the part in each folder: {wrong} {asked.stdout[:900]}")
    project.rbx("lof", timeout=60)
    project.rbx("lon", "--prefer", "studio", "--wait", "60", timeout=200)
    left = {name: _held(ctx, name) for name in held}
    ctx.expect(all("Own" in now for now in left.values()), f"Studio's side was chosen, and it has {left}")
    project.settled()


def libraries_go_file_by_file(ctx: Context, project: Project):
    """SYNC-618: a library or folder of which one file goes before the others is at each push what the files then say, and nothing of it is left at the end."""
    parts = {"its project file": ("default.project.json", {
        "a library": "Folder lib", "a library with data": "Folder lib", "a library with a script": "Folder lib", "a library of one file": "Folder main", "a folder with a library": "Folder In",
    }), "what gives its class": ("init.meta.json", {
        "a folder with a class and data": "Folder Data", "a folder with a class and a script": "Folder In",
    }), "its script": ("lib/init.luau", {"a library with data": "Folder Data", "a library with a script": "Folder In"})}
    project.rbx("ps", "--yes", timeout=200)
    wrong = []
    for key, edits in {"p": False, "e": True}.items():
        for part, (file, kinds) in parts.items():
            for kind, meant in kinds.items():
                files, whole = _kinds(key)[kind]
                name = _top(files)
                for path, text in files.items():
                    project.write(path, text)
                project.rbx("ps", "--yes", timeout=120)
                came = _held(ctx, name)
                gone = project.root / "src/kit" / name
                (gone / ("In" if kind == "a folder with a library" else "") / file).unlink()
                told = []
                for _ in range(2):
                    if edits:
                        ctx.luau(f"{KIT}.Tool:SetAttribute('Turn', os.clock()) return true")
                    sent = project.rbx("ps", "--yes", ok=None, timeout=120)
                    told.append(f"{_held(ctx, name)}{'' if sent.code == 0 else f' ({sent.error})'}")
                    shutil.rmtree(gone, ignore_errors=True)
                if [came, *told] != [whole, meant, ""]:
                    wrong.append(f"{WAYS[key]}: {kind} without {part}: came as {came}, then {told}, not {meant}")
    ctx.expect(not wrong, "; ".join(wrong))
    project.rbx("pl", timeout=120)
    project.alike("after the libraries went")


def _held_by_the_daemon(ctx: Context) -> float:
    """The megabytes of memory that the daemon has in use."""
    pid = ctx.rbx("dm", "status", timeout=60).get("pid")
    if os.name == "nt":
        row = subprocess.run(["tasklist", "/FI", f"PID eq {pid}", "/FO", "CSV", "/NH"], capture_output=True, text=True, timeout=30, creationflags=subprocess.CREATE_NO_WINDOW).stdout
        return int(re.sub(r"\D", "", row.rsplit('","', 1)[-1])) / 1024
    if sys.platform == "darwin":
        # ps counts freed memory there until another program takes it.
        told = subprocess.run(["footprint", "-f", "bytes", "-p", str(pid)], capture_output=True, text=True, timeout=30).stdout
        return int(re.search(r"Footprint: (\d+) B", told)[1]) / (1 << 20)
    return int(subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True, timeout=30).stdout) / 1024


def small_edits_in_a_big_place_stay_quick(ctx: Context, project: Project):
    """SYNC-513: beside 60,000 parts in a mapped service a push or a pull of one edit takes a small part of the time that reading the service whole takes, and the daemon gives the memory of both back."""
    project.write("src/parts/Main.server.luau", "print('parts 1')\n")
    project.tree(lambda tree: tree["Workspace"].update(RojoParts={"$path": "src/parts"}))
    ctx.luau("""
        local heap = Instance.new("Folder")
        heap.Name = "RowHeap"
        for index = 1, 60000 do
            local part = Instance.new("Part")
            part.Name, part.Anchored, part.Position = `P{index}`, true, Vector3.new(index % 250, 200, index // 250)
            part.Parent = heap
        end
        heap.Parent = workspace
        return true
    """)
    try:
        project.rbx("ps", "--yes", timeout=300)
        shutil.rmtree(project.root / ".renium")
        began = time.monotonic()
        project.rbx("pl", timeout=300)
        whole = time.monotonic() - began
        busy = _held_by_the_daemon(ctx)

        def taken(what: str, change, *command: str) -> float:
            times = []
            for turn in range(1, 4):
                change(turn)
                began = time.monotonic()
                project.rbx(*command, timeout=300)
                times.append(time.monotonic() - began)
            ctx.log.append(f"# {what}: {' '.join(f'{one:.2f}' for one in times)}, whole {whole:.2f}")
            return min(times)

        edits = {
            "a push of a mapped script": (lambda turn: project.write("src/parts/Main.server.luau", f"print('parts {turn + 1}')\n"), "ps", "--yes"),
            "a push of a new mapped script": (lambda turn: project.write(f"src/parts/New{turn}.luau", "return 1\n"), "ps", "--yes"),
            "a pull after an edit in Studio": (lambda turn: ctx.luau(f"workspace.RojoParts.New1.Source = 'return {turn + 5}\\n' return true"), "pl"),
            "a pull of a value": (lambda turn: ctx.luau(f"workspace.RowHeap.P7.Transparency = {turn / 10} return true"), "pl"),
            "a pull with nothing new": (lambda turn: None, "pl"),
        }
        slow = {}
        for what, edit in edits.items():
            time_taken = taken(what, *edit)
            # The first new script of a service still has the push read all of it.
            if time_taken > max(1.0, whole * (3 if "new mapped" in what else 0.5)):
                slow[what] = round(time_taken, 2)
        ctx.expect(not slow, f"a whole pull takes {whole:.2f} s, and: {slow}")
        ctx.expect("return 8" in project.read("src/parts/New1.luau") and abs(project.rbx("bg", "Workspace", "RowHeap.P7", "Transparency", timeout=60).json - 0.3) < 0.001, "the pulls took the edits")
        deadline = time.monotonic() + 30
        while (idle := _held_by_the_daemon(ctx)) > 400 and time.monotonic() < deadline:
            time.sleep(1)
        ctx.log.append(f"# the daemon held {busy:.0f} MB after the whole pull and {idle:.0f} MB at rest")
        ctx.expect(busy < 1500 and idle <= 400, f"the daemon held {busy:.0f} MB after the whole pull and {idle:.0f} MB at rest")
    finally:
        ctx.rbx("l", "for _, name in { 'RowHeap', 'RojoParts' } do local made = workspace:FindFirstChild(name) if made then made:Destroy() end end", ok=None, timeout=120)


def _found(holds) -> bool:
    try:
        return holds()
    except PermissionError:  # Windows, at the moment in which the file is replaced
        return False


def _until(ctx: Context, what: str, holds, seconds: float = 60, pause: float = 0.1):
    deadline = time.monotonic() + seconds
    while not _found(holds):
        if time.monotonic() > deadline:
            raise AssertionError(f"{what}: {ctx.rbx('lst', ok=None, timeout=60).stdout[:600]}")
        time.sleep(pause)


def live_sync_tells_why_it_is_off(ctx: Context):
    """SYNC-508: Live Sync that could not go on after a restart names the reason until it is started again, and `lof` switches it off while Studio is closed."""
    ctx.open_studio()
    ctx.rbx("lon", "--wait", "60", timeout=200)
    project = ctx.read("renium.project.jsonc")
    ctx.write("renium.project.jsonc", '{"schemaVersion": 1, "mounts": [{"source": 7}]}\n')
    try:
        ctx.rbx("dm", "stop", ok=None, timeout=60)
        for _ in range(2):
            told = ctx.rbx("lst", ok=None, timeout=120)
            ctx.expect_in("Invalid Renium project schema", told.stdout + told.stderr, "the reason")
    finally:
        ctx.write("renium.project.jsonc", project)
    ctx.rbx("lon", "--wait", "60", timeout=200)
    status = ctx.rbx("lst", timeout=60)
    ctx.expect(status.pointer("/daemon/running") is True and not status.pointer("/daemon/error"), f"on again: {status.stdout[:600]}")
    ctx.close_studio(save=True)
    ctx.rbx("lof", timeout=60)
    ctx.reopen_studio()
    status = ctx.rbx("lst", ok=None, timeout=60)
    ctx.expect(status.pointer("/daemon/running") is not True, f"off after the place opened again: {status.stdout[:600]}")


def conflict_details_and_short_status(ctx: Context):
    """SYNC-516: `lst --details` shows a value that both sides changed with both values and how to decide, `lst` stays short, and a push of named paths before the first comparison settled says how to settle it."""
    ctx.open_studio()
    ctx.rbx("lon", "--wait", "60", timeout=200)
    short = ctx.rbx("lst", json_mode=False, timeout=60)
    ctx.expect(len(short.stdout.splitlines()) <= 12 and "nativeOperations" not in short.stdout, f"a short status: {short.stdout[:1500]}")
    ctx.rbx("lof", timeout=60)
    ctx.rbx("bs", "Workspace", "Props.Sign", "-p", "Value", "--str", "of the files", timeout=60)
    ctx.luau("workspace.Props.Sign.Value = 'of Studio' return true")
    try:
        ctx.rbx("lon", "--wait", "20", ok=None, timeout=200)
        told = ctx.rbx("lst", "--details", ok=None, timeout=60)
        text = f"{told.stdout} {told.stderr}"
        for part in ("Sign", "Value", "of the files", "of Studio", "--prefer", "--resolve"):
            ctx.expect_in(part, text, "the details of the conflict")
        ctx.write("src/ServerScriptService/Main.server.luau", "print('beside a conflict')\n")
        status = {}

        def lacks() -> bool:
            status.update(ctx.rbx("status", timeout=60).json)
            return "Main.server.luau" in str((status.get("liveSync") or {}).get("notInStudio"))
        _until(ctx, "status names the file Studio lacks", lacks, 20)
        shown = ctx.rbx("status", json_mode=False, timeout=60).stdout
        ctx.log.append(f"# {shown[:1500]}")
        ctx.expect(shown and not re.search(r"(?m)^\W*(teamCreate|placeVersion)\b", shown), f"status leaves out what says nothing: {shown[:1500]}")
        connected = [ctx.rbx(*command, json_mode=False, timeout=60).stdout for command in (("status", "--all"), ("cs",))]
        ctx.expect(connected[0] == connected[1], f"`status --all` is `cs`: {connected}")
        pushed = ctx.rbx("ps", "src/ServerScriptService/Main.server.luau", "--yes", ok=None, timeout=120)
        there = ctx.luau("return game.ServerScriptService.Main.Source")
        ctx.expect("beside a conflict" in there or "rbx lon" in f"{pushed.stdout} {pushed.stderr}", f"a push of another file goes through or says how to settle it: {pushed.stdout[:600]} {pushed.stderr[:600]}")
        found = re.search(r"\b([0-9a-f]{8})\b[^\n]*Sign", text)
        ctx.expect(found, f"the conflict has an id: {text[:1200]}")
        ctx.rbx("lon", "--resolve", f"{found[1]}=studio", "--wait", "60", timeout=200)
        ctx.expect(ctx.rbx("bg", "Workspace", "Props.Sign", "Value", timeout=60).json == "of Studio", "the files have the side that was chosen")
        ctx.expect(ctx.luau("return workspace.Props.Sign.Value") == "of Studio", "Studio keeps it")
    finally:
        ctx.rbx("lof", ok=None, timeout=60)


VOXELS = """(function()
    local terrain, region = workspace.Terrain, Region3.new(Vector3.new(-64, 200, -64), Vector3.new(64, 264, 64))
    local materials, filled = terrain:ReadVoxels(region, 4)
    local counts = {}
    for x = 1, materials.Size.X do
        for y = 1, materials.Size.Y do
            for z = 1, materials.Size.Z do
                if filled[x][y][z] > 0.5 then
                    local name = materials[x][y][z].Name
                    counts[name] = (counts[name] or 0) + 1
                end
            end
        end
    end
    local told = {}
    for name, count in counts do table.insert(told, `{name} {count}`) end
    table.sort(told)
    return table.concat(told, ", ")
end)()"""


def terrain_both_ways(ctx: Context):
    """SYNC-517: terrain that somebody paints in Studio reaches the files under Live Sync, its undo and redo too, and a push brings the same materials and water back."""
    ctx.open_studio()
    ctx.rbx("lof", ok=None, timeout=60)
    _keep_steps(ctx)
    store = ctx.root / "instances/Workspace.renium"
    voxels = lambda: ctx.luau(f"return {VOXELS}")
    ctx.rbx("lon", "--wait", "60", timeout=200)
    try:
        ctx.expect(voxels() == "", f"an empty region: {voxels()}")
        ctx.rbx("lst", "--wait", "60", timeout=120)
        states = [store.read_bytes()]

        def reaches_the_files(what: str):
            _until(ctx, what, lambda: store.read_bytes() != states[-1], 30)
            ctx.rbx("lst", "--wait", "60", timeout=120)
            states.append(store.read_bytes())

        ctx.luau("local history = game:GetService('ChangeHistoryService') local id = history:TryBeginRecording('paint') workspace.Terrain:FillBlock(CFrame.new(0, 216, 0), Vector3.new(64, 16, 64), Enum.Material.Basalt) workspace.Terrain:FillBlock(CFrame.new(0, 232, 0), Vector3.new(32, 16, 32), Enum.Material.Water) history:FinishRecording(id, Enum.FinishRecordingOperation.Commit) return true")
        painted = voxels()
        ctx.expect("Basalt" in painted and "Water" in painted, f"painted: {painted}")
        reaches_the_files("the painted terrain")
        ctx.luau("game:GetService('ChangeHistoryService'):Undo() return true")
        ctx.expect(voxels() == "", "undone in Studio")
        reaches_the_files("the undo")
        ctx.luau("game:GetService('ChangeHistoryService'):Redo() return true")
        ctx.expect(voxels() == painted, "redone in Studio")
        reaches_the_files("the redo")
        ctx.rbx("lof", timeout=60)
        ctx.luau("workspace.Terrain:Clear() return true")
        ctx.rbx("ps", "--yes", "--replace-studio", timeout=120)
        ctx.expect(voxels() == painted, f"the push brought {voxels()}, not {painted}")
        ctx.expect(ctx.rbx("ps", "--yes", timeout=120).get("unchanged") is True, "both sides are alike")
    finally:
        ctx.rbx("lof", ok=None, timeout=60)
        ctx.rbx("l", "workspace.Terrain:Clear()", ok=None, timeout=60)


GROUPS = "(function() local names = {} for _, group in game:GetService('PhysicsService'):GetRegisteredCollisionGroups() do table.insert(names, group.name) end table.sort(names) return table.concat(names, ' ') end)()"


def collision_groups_both_ways(ctx: Context):
    """SYNC-509: a collision group added in Studio shows in `cmp` and comes with a pull and under Live Sync, and one the files lack goes with a push."""
    store = "instances/Workspace.renium"
    ctx.open_studio()
    ctx.rbx("lof", ok=None, timeout=60)
    ctx.rbx("pl", timeout=120)
    before = (ctx.root / store).read_bytes()
    add = "local physics = game:GetService('PhysicsService') physics:RegisterCollisionGroup('{0}') physics:CollisionGroupSetCollidable('{0}', 'Default', false) return true"
    try:
        ctx.luau(add.format("RowOne"))
        told = ctx.rbx("cmp", "studio", json_mode=False, ok=None, timeout=120)
        ctx.expect_in("RowOne", told.stdout, "the comparison")
        ctx.rbx("pl", timeout=120)
        ctx.expect((ctx.root / store).read_bytes() != before, "the pull took the group")
        ctx.expect(ctx.rbx("ps", "--yes", timeout=120).get("unchanged") is True, "both sides are alike after the pull")
        (ctx.root / store).write_bytes(before)
        ctx.rbx("ps", "--yes", timeout=120)
        ctx.expect("RowOne" not in ctx.luau(f"return {GROUPS}"), "the push took the group out of Studio")
        ctx.rbx("lon", "--wait", "60", timeout=200)
        known = (ctx.root / store).read_bytes()
        ctx.luau(add.format("RowTwo"))
        _until(ctx, "the group under Live Sync", lambda: (ctx.root / store).read_bytes() != known)
    finally:
        ctx.rbx("lof", ok=None, timeout=60)
        ctx.rbx("l", "local physics = game:GetService('PhysicsService') for _, name in {'RowOne', 'RowTwo'} do if physics:IsCollisionGroupRegistered(name) then physics:UnregisterCollisionGroup(name) end end", ok=None, timeout=60)


def rigs_with_what_studio_adds_itself(ctx: Context):
    """SYNC-510: a rig whose Humanoid has a status object of Studio and whose constraints place their attachments goes both ways, and Live Sync starts with it."""
    made = """
        local rig = Instance.new("Model")
        rig.Name = "RowRig"
        local parts = {}
        for index, name in { "HumanoidRootPart", "UpperTorso", "Head" } do
            local part = Instance.new("Part")
            part.Name, part.Position = name, Vector3.new(0, 20 + index * 3, 0)
            part.Anchored = index == 1
            part.Parent = rig
            parts[index] = part
        end
        for index = 2, 3 do
            local joint = Instance.new(if index == 2 then "BallSocketConstraint" else "RigidConstraint")
            for side, part in { parts[index - 1], parts[index] } do
                local at = Instance.new("Attachment")
                at.Name, at.Parent = `Joint{index}`, part
                joint[`Attachment{side - 1}`] = at
            end
            joint.Parent = parts[index]
        end
        local humanoid = Instance.new("Humanoid")
        humanoid.RigType = Enum.HumanoidRigType.R15
        humanoid.Parent = rig
        rig.PrimaryPart = parts[1]
        rig.Parent = workspace
        humanoid:AddStatus(Enum.Status.Poison)
        local status = rig:FindFirstChildWhichIsA("Status", true)
        return if status then status:GetFullName() else "none"
    """
    ctx.open_studio()
    ctx.rbx("lof", ok=None, timeout=60)
    ctx.log.append(f"# status object: {ctx.luau(made)}")
    store = ctx.root / "instances/Workspace.renium"
    try:
        ctx.rbx("pl", timeout=120)
        found = ctx.rbx("f", "Workspace", "is:Humanoid", "--all", timeout=60)
        ctx.expect("Humanoid" in found.stdout, f"the rig in the store: {found.stdout[:400]}")
        ctx.expect("Status" not in ctx.rbx("tr", "Workspace.RowRig", json_mode=False, timeout=60).stdout, "Studio's own object stays out")
        whole = store.read_bytes()
        ctx.luau("workspace.RowRig:Destroy() return true")
        ctx.rbx("pl", timeout=120)
        ctx.expect(store.read_bytes() != whole, "the rig is gone")
        store.write_bytes(whole)
        ctx.rbx("lon", "--prefer", "editor", "--wait", "60", timeout=200)
        ctx.expect(ctx.luau("local rig = workspace:FindFirstChild('RowRig') return rig and #rig:GetDescendants() >= 10 and rig.Head.RigidConstraint.Attachment0.Parent.Name") == "UpperTorso", "the rig of the files")
        status = ctx.rbx("lst", "--wait", "60", timeout=120)
        ctx.expect(not status.pointer("/daemon/error"), f"settled with it: {status.stdout[:600]}")
    finally:
        ctx.rbx("lof", ok=None, timeout=60)
        ctx.rbx("l", "local rig = workspace:FindFirstChild('RowRig') if rig then rig:Destroy() end", ok=None, timeout=60)


def content_of_the_session(ctx: Context):
    """SYNC-511: an instance that shows content Studio made for this session alone breaks neither pull, push, comparison nor Live Sync."""
    made = """
        local service = game:GetService("AssetService")
        local image = service:CreateEditableImage({ Size = Vector2.new(4, 4) })
        local _, content = service:CreateDataModelContentAsync(Content.fromObject(image))
        local shown = Instance.new("Decal")
        shown.Name = "RowShown"
        shown.ColorMapContent = content
        shown.Parent = workspace.Props
        return tostring(content.SourceType)
    """
    ctx.open_studio()
    ctx.rbx("lof", ok=None, timeout=60)
    try:
        ctx.log.append(f"# content: {ctx.luau(made)}")
        ctx.rbx("pl", timeout=120)
        ctx.rbx("cmp", "studio", timeout=120)
        ctx.expect(ctx.rbx("ps", "--yes", timeout=120).get("unchanged") is True, "nothing is left to send")
        ctx.rbx("lon", "--wait", "60", timeout=200)
        ctx.luau("workspace.Props.RowShown.Transparency = 0.5 return true")
        _until(ctx, "its next change", lambda: ctx.rbx("bg", "Workspace", "Props.RowShown", "-p", "Transparency", ok=None).json == 0.5)
    finally:
        ctx.rbx("lof", ok=None, timeout=60)
        ctx.rbx("l", "local shown = workspace.Props:FindFirstChild('RowShown') if shown then shown:Destroy() end", ok=None, timeout=60)


# Speaks like rbxtsc: every save is a cycle of its own, and an error leaves the last output as it is.
COMPILER = """
import os, pathlib, re, sys, time
watch = "--watch" in sys.argv
pathlib.Path("compiler.pid").write_text(str(os.getpid()))
say = lambda text: print(text, flush=True)
def compile():
    texts = {path: path.read_text() for path in pathlib.Path("src").rglob("*.ts")}
    errors = [path for path, text in texts.items() if "wrong" in text]
    for path in errors:
        say(f"{path}:1:1 - error TS2304: Cannot find name 'wrong'.")
    out = pathlib.Path(re.search('"outDir": "(.*?)"', pathlib.Path("tsconfig.json").read_text())[1])
    for path, text in {} if errors else texts.items():
        out.mkdir(exist_ok=True)
        (out / path.with_suffix(".luau").name).write_text("-- compiled " + text)
    say(f"Found {len(errors)} error{'' if len(errors) == 1 else 's'}. Watching for file changes.")
    return texts, len(errors)
if watch:
    say("Starting compilation in watch mode...")
known, errors = compile()
while watch and not pathlib.Path("crash").exists():
    time.sleep(0.1)
    if {path: path.read_text() for path in pathlib.Path("src").rglob("*.ts")} != known:
        say("File change detected. Starting incremental compilation...")
        known, errors = compile()
pathlib.Path("crash").unlink(missing_ok=True)
sys.exit(1 if watch or errors else 0)
"""


def _alive(pid: int) -> bool:
    if os.name == "nt":
        listed = subprocess.run(["tasklist", "/FI", f"PID eq {pid}", "/NH"], capture_output=True, text=True, creationflags=NO_WINDOW)
        return str(pid) in listed.stdout
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def watched_roblox_ts_build(ctx: Context):
    """SYNC-520: in a Rojo project `rbx build` names the missing output of roblox-ts, with `--ts always` it compiles first and fails where that fails, and `--watch` runs the compiler beside it: what it compiles comes into the place,
    an error keeps the last place until it is repaired, a compiler that ends is started again, a new `outDir` is
    followed, and the compiler ends with the build, also on Ctrl+C."""
    root = ctx.root / "roblox-ts"

    def write(path: str, text: str):
        (root / path).parent.mkdir(parents=True, exist_ok=True)
        (root / path).write_text(text, encoding="utf-8", newline="\n")

    def project(out: str):
        tree = {"$className": "DataModel", "ReplicatedStorage": {"TS": {"$path": out}, "Plain": {"$path": "plain"}}}
        write("default.project.json", json.dumps({"name": "ts", "tree": tree}))

    write("compiler.py", COMPILER)
    write("package.json", '{"devDependencies": {"roblox-ts": "3"}}')
    write("tsconfig.json", '{"compilerOptions": {"outDir": "out"}}')
    write("src/main.ts", "text 1")
    write("plain/Other.luau", "return 'plain 1'")
    project("out")
    if os.name == "nt":
        write("node_modules/.bin/rbxtsc.cmd", f'@"{sys.executable}" "{root / "compiler.py"}" %*\n')
    else:
        write("node_modules/.bin/rbxtsc", f'#!/bin/sh\nexec "{sys.executable}" "{root / "compiler.py"}" "$@"\n')
        (root / "node_modules/.bin/rbxtsc").chmod(0o755)

    place = root / "place.rbxlx"

    def holds(text: str) -> bool:
        try:
            return text in place.read_text(encoding="utf-8")
        except OSError:
            return False

    def comes(text: str, seconds: float = 15):
        _until(ctx, f"{text!r} in the place", lambda: holds(text), seconds)

    unasked = ctx.rbx("build", "-o", "place.rbxlx", cwd=root, ok=False, timeout=120)
    ctx.expect_in("`npx rbxtsc` compiles it", unasked.error, "a Rojo project is compiled only when asked")
    ctx.rbx("build", "--ts", "always", "-o", "place.rbxlx", cwd=root, timeout=120)
    ctx.expect(holds("compiled text 1") and holds("plain 1"), "a build compiles first")
    write("src/main.ts", "wrong text")
    failed = ctx.rbx("build", "--ts", "always", "-o", "place.rbxlx", cwd=root, ok=False, timeout=120)
    ctx.expect("roblox-ts" in failed.error, f"the failed compile is named: {failed.error[:300]}")
    write("src/main.ts", "text 1b")

    compiler = lambda: int((root / "compiler.pid").read_text())
    build = _spawn(ctx, ["build", "--watch", "--ts", "always", "-o", "place.rbxlx"], ctx.root / "roblox-ts.log", cwd=root)
    try:
        comes("compiled text 1b", 60)
        write("src/main.ts", "text 2")
        comes("compiled text 2")
        write("src/main.ts", "wrong text 3")
        time.sleep(1.5)
        write("plain/Other.luau", "return 'plain 2'")
        time.sleep(2)
        ctx.expect(holds("compiled text 2") and holds("plain 1"), "an error leaves the last place as it is")
        write("src/main.ts", "text 4")
        comes("compiled text 4")
        comes("plain 2")
        first = compiler()
        write("crash", "")
        _until(ctx, "another compiler", lambda: compiler() != first, 20)
        write("src/main.ts", "text 5")
        comes("compiled text 5", 30)
        write("tsconfig.json", '{"compilerOptions": {"outDir": "lib"}}')
        _until(ctx, "the new output folder", lambda: (root / "lib/main.luau").is_file(), 20)
        project("lib")
        write("src/main.ts", "text 6")
        comes("compiled text 6", 30)
        last = compiler()
        if os.name == "nt":
            build.kill()
        else:
            build.send_signal(signal.SIGINT)
        build.wait(timeout=15)
        _until(ctx, "the end of the compiler", lambda: not _alive(last), 10)
    finally:
        ctx.log.append("# build --watch: " + (ctx.root / "roblox-ts.log").read_text(encoding="utf-8", errors="replace")[-3000:])
        _kill_tree(build)
        write("crash", "")
        time.sleep(0.5)


def watched_adapters(ctx: Context):
    """SYNC-523: `rbx ad watch` writes the modules again after each edit of a source, also one saved by way of another
    file, tells of a source or a project file that is broken and goes on with the modules as they were, and follows a
    new adapter in the project file. It and `rbx build --watch` miss no edit that is saved as the build before ends."""
    root = ctx.root / "adapters"
    (root / "data").mkdir(parents=True)

    def write(path: str, text: str):
        (root / path).write_text(text, encoding="utf-8", newline="\n")

    def project(*names: str):
        adapters = [{"source": f"data/{name}.json", "target": f"ReplicatedStorage.{name}", "format": "json", "generated": True} for name in names]
        write("renium.project.jsonc", json.dumps({"schemaVersion": 1, "adapters": adapters}))

    def module(name: str) -> str:
        path = root / f"src/ReplicatedStorage/{name}.luau"
        return path.read_text(encoding="utf-8") if path.is_file() else ""

    write("data/A.json", '{"rounds": 11}')
    write("data/B.json", '{"rounds": 12}')
    project("A")
    log = ctx.root / "adapters.log"
    watch = _spawn(ctx, ["ad", "watch"], log, cwd=root)
    told = lambda: log.read_text(encoding="utf-8", errors="replace")
    try:
        _until(ctx, "the first build", lambda: "Watching" in told() and "11" in module("A"), 30)
        write("data/A.json", '{"rounds": 21}')
        _until(ctx, "an edit", lambda: "21" in module("A"), 15)
        write("data/A.new", '{"rounds": 31}')
        os.replace(root / "data/A.new", root / "data/A.json")
        _until(ctx, "a save by way of another file", lambda: "31" in module("A"), 15)
        write("data/A.json", '{"rounds": ')
        _until(ctx, "the broken source is told", lambda: "Adapter build failed" in told() and "A.json" in told(), 15)
        ctx.expect("31" in module("A"), f"the module stays: {module('A')}")
        write("data/A.json", '{"rounds": 41}')
        _until(ctx, "the repaired source", lambda: "41" in module("A"), 15)
        write("renium.project.jsonc", '{"schemaVersion": 1, "adapters": [')
        _until(ctx, "the broken project file is told", lambda: "renium.project.jsonc" in told(), 15)
        project("A", "B")
        _until(ctx, "the new adapter", lambda: "12" in module("B"), 15)
        write("data/B.json", '{"rounds": 52}')
        _until(ctx, "an edit of the new source", lambda: "52" in module("B"), 15)
        for turn in range(101, 121):
            write("data/A.json", f'{{"rounds": {turn}}}')
            _until(ctx, f"edit {turn}, right after the build before", lambda: str(turn) in module("A"), 15, 0.001)
        ctx.expect(watch.poll() is None, "it watches still")
    finally:
        ctx.log.append("# ad watch: " + told()[-3000:])
        _kill_tree(watch)
    script, place = "src/ServerScriptService/Main.server.luau", root / "place.rbxlx"
    (root / script).parent.mkdir(parents=True)
    for turn in range(1, 6):
        write(script, f"print('before {turn}')\n")
        place.unlink(missing_ok=True)
        build = _spawn(ctx, ["build", "--watch", "-o", "place.rbxlx"], ctx.root / "build-at-once.log", cwd=root)
        try:
            _until(ctx, "the first place", place.is_file, 60, 0.001)
            write(script, f"print('after {turn}')\n")
            _until(ctx, f"start {turn}: the edit as the first build ended", lambda: f"after {turn}" in place.read_text(encoding="utf-8"), 15)
        finally:
            _kill_tree(build)


SWITCHED = "workspace.Props"


def switches_of_the_panel(ctx: Context):
    """SYNC-521: the panel's switches hold for Live Sync: without "Syncback properties" a value somebody sets in Studio
    stays there and a script comes, "Only code mode" leaves a new part in Studio and takes a script with its folder,
    without "Two-way sync" nothing of Studio comes and a file still goes there; with all as they were, everything
    comes again."""
    names = ("syncbackProperties", "onlyCodeMode", "twoWaySync")
    ctx.open_studio()
    previous = {name: ctx.luau(f"return plugin:GetSetting('Renium_{name}')") for name in names}
    script = ctx.root / "src/ReplicatedStorage/Switch.luau"

    def switch(**values):
        ctx.rbx("lof", ok=None, timeout=60)
        ctx.luau(" ".join(f"plugin:SetSetting('Renium_{name}', {_luau_value(value)})" for name, value in values.items()) + " return true")
        ctx.close_studio(save=True)
        ctx.reopen_studio()
        ctx.rbx("lon", "--wait", "60", "--prefer", "studio", timeout=200)

    def says(number: int):
        return lambda: script.is_file() and f"switch {number}" in script.read_text(encoding="utf-8")

    def part(name: str):
        found = ctx.rbx("bg", "Workspace", f"Props.{name}", "-p", "Transparency", ok=None).json
        return None if isinstance(found, dict) else found

    def studio(number: int):
        ctx.luau(
            f"local part = {SWITCHED}:FindFirstChild('Switched') or Instance.new('Part') part.Name = 'Switched' "
            f"part.Transparency = {number / 8} part.Parent = {SWITCHED} "
            f"local new = Instance.new('Part') new.Name = 'New{number}' new.Parent = {SWITCHED} "
            "local code = game.ReplicatedStorage:FindFirstChild('Switch') or Instance.new('ModuleScript') "
            f"code.Name = 'Switch' code.Source = \"return 'switch {number}'\" code.Parent = game.ReplicatedStorage return true"
        )

    try:
        switch(syncbackProperties=True, onlyCodeMode=False, twoWaySync=True)
        studio(1)
        _until(ctx, "the script of turn 1", says(1))
        _until(ctx, "the part of turn 1", lambda: part("Switched") == 0.125)

        switch(syncbackProperties=False)
        studio(2)
        _until(ctx, "the script without values", says(2))
        time.sleep(1)
        ctx.expect(part("Switched") == 0.125, f"a value stays in Studio: {part('Switched')}")

        switch(syncbackProperties=True, onlyCodeMode=True)
        studio(3)
        _until(ctx, "the script in only code mode", says(3))
        time.sleep(1)
        ctx.expect(part("New3") is None, f"a new part stays in Studio: {part('New3')}")

        switch(onlyCodeMode=False, twoWaySync=False)
        studio(4)
        time.sleep(3)
        ctx.expect(not says(4)() and part("New4") is None, "nothing of Studio comes")
        script.write_text("return 'from the files'\n", encoding="utf-8", newline="\n")
        _until(ctx, "the file in Studio", lambda: "from the files" in str(ctx.luau("return game.ReplicatedStorage.Switch.Source")))

        switch(twoWaySync=True)
        studio(5)
        _until(ctx, "the script with all as it was", says(5))
        _until(ctx, "the part with all as it was", lambda: part("Switched") == 0.625 and part("New5") is not None)
    finally:
        ctx.rbx("lof", ok=None, timeout=60)
        _restore_settings(ctx, " ".join(f"plugin:SetSetting('Renium_{name}', {_luau_value(value)})" for name, value in previous.items()) + " return true")
        ctx.close_studio()


def what_a_switch_holds_back_stays_in_studio(ctx: Context):
    """LINK-106: without "Syncback properties" the values that Studio gave a script and a part of a folder it moved
    stay there after a push, also where the files get a new script beside them, and a value that Studio does not keep, while Live Sync takes the move."""
    ctx.open_studio()
    setting, tries = "Renium_syncbackProperties", 8
    previous = ctx.luau(f"return plugin:GetSetting('{setting}')")
    try:
        ctx.luau(
            "local function make(class, name, parent) local made = Instance.new(class) made.Name = name made.Parent = parent return made end "
            f"plugin:SetSetting('{setting}', true) for number = 1, {tries} do local kit = make('Folder', `Kit{{number}}`, game.ReplicatedStorage) "
            "local run = make('Script', 'Run', kit) run.RunContext = Enum.RunContext.Server run.Source = \"return 'run'\" "
            "make('Part', 'Deco', kit).Transparency = 0.25 end make('IntConstrainedValue', 'Light', game.ReplicatedStorage) return true"
        )
        ctx.close_studio(save=True)
        ctx.reopen_studio()
        ctx.rbx("pl", "--replace-local", timeout=120)
        ctx.luau(f"plugin:SetSetting('{setting}', false) return true")
        ctx.close_studio(save=True)
        ctx.reopen_studio()
        ctx.rbx("lon", "--wait", "60", timeout=200)
        for number in range(1, tries + 1):
            ctx.luau(
                f"local kit = game.ReplicatedStorage.Kit{number} kit.Run.RunContext = Enum.RunContext.Client kit.Deco.Transparency = 0.5 "
                "kit.Parent = game.ServerScriptService return true"
            )
            time.sleep(0.05 * number - 0.05)
            ctx.write(f"src/ServerScriptService/Fresh{number}.luau", "return 'fresh'\n")
            ctx.rbx("bs", "ReplicatedStorage", "Light", "-p", f"Value={49 + number}", timeout=60)
            sent = f"return game.ServerScriptService:FindFirstChild('Fresh{number}') ~= nil and game.ReplicatedStorage.Light.Value == 10"
            _until(ctx, "the files' edits in Studio", lambda: ctx.luau(sent) is True)
            _until(ctx, "the folder in the files", lambda: any((ctx.root / f"src/ServerScriptService/Kit{number}").glob("Run*")))
            ctx.rbx("lst", "--wait", "60", ok=None, timeout=120)
        ctx.rbx("lof", timeout=60)
        for command in ((), ("pl",), ("ps", "--yes")):
            if command:
                ctx.rbx(*command, timeout=120)
            held = ctx.luau(
                f"local lost = {{}} for number = 1, {tries} do local kit = game.ServerScriptService[`Kit{{number}}`] "
                "if kit.Run.RunContext ~= Enum.RunContext.Client or kit.Deco.Transparency ~= 0.5 then table.insert(lost, number) end end return table.concat(lost, ' ')"
            )
            ctx.expect(held == "", f"{' '.join(command) or 'Live Sync'} took Studio's values: {held}")
    finally:
        ctx.rbx("lof", ok=None, timeout=60)
        _restore_settings(ctx, f"plugin:SetSetting('{setting}', {_luau_value(previous)}) return true")
        ctx.close_studio()


LIBRARY = """<roblox version="4">
	<Item class="Folder" referent="A">
		<Properties><string name="Name">lib</string></Properties>
		<Item class="StringValue" referent="B">
			<Properties><string name="Name">Word</string><string name="Value">of the file</string></Properties>
		</Item>
		<Item class="ModuleScript" referent="C">
			<Properties><string name="Name">Code</string><ProtectedString name="Source">return 1</ProtectedString></Properties>
		</Item>
	</Item>
</roblox>
"""


def library_of_one_model_file(ctx: Context, project: Project):
    """SYNC-529: where a mapped folder has a project file of its own that names a model file, what Studio changes below it goes into that model file, by Live Sync and by a pull, and a value beside it into the store."""
    project.write("npm/default.project.json", json.dumps({"name": "lib", "tree": {"$path": "lib.rbxmx"}}))
    project.write("npm/lib.rbxmx", LIBRARY)
    project.tree(lambda tree: tree["ReplicatedStorage"].update(RojoKit={"$path": "npm"}))
    ctx.luau("local beside = Instance.new('StringValue') beside.Name = 'RowBeside' beside.Parent = game.ReplicatedStorage return true")
    store = project.root / "instances/ReplicatedStorage.renium"

    def arrives(what: str, take):
        was = store.read_bytes()
        ctx.luau(f"{KIT}.Word.Value = 'word of {what}' {KIT}.Code.Source = \"return 'code of {what}'\" return true")
        take()
        project.in_files(f"{what}, in the model file", lambda: all(text in project.read("npm/lib.rbxmx") for text in (f"word of {what}", f"code of {what}")))
        for step, code, there, gone in (
            ("a new one", f"local made = Instance.new('StringValue') made.Name = 'Made' made.Value = 'of {what}' made.Parent = {KIT}", "Made", "Named"),
            ("another name", f"{KIT}.Made.Name = 'Named'", "Named", "Made"),
            ("its removal", f"{KIT}.Named:Destroy()", "Word", "Named"),
        ):
            ctx.luau(f"{code} return true")
            take()
            project.in_files(f"{what}, {step}", lambda: f">{there}<" in project.read("npm/lib.rbxmx") and f">{gone}<" not in project.read("npm/lib.rbxmx"))
        project.settled() if what == "Live Sync" else None
        ctx.expect(store.read_bytes() == was, f"{what}: the store changed with the model file")
        ctx.luau(f"game.ReplicatedStorage.RowBeside.Value = 'beside of {what}' return true")
        take()
        project.in_files(f"{what}, beside it", lambda: store.read_bytes() != was)
        beside = project.rbx("bg", "ReplicatedStorage", "RowBeside", "Value", timeout=60).json
        ctx.expect(beside == f"beside of {what}", f"{what}: the value beside it is {beside!r}")

    try:
        project.rbx("lon", "--wait", "60", timeout=200)
        project.in_studio("the first sync", f"{KIT}.Word.Value", "of the file")
        project.settled()
        arrives("Live Sync", lambda: None)
        project.rbx("lof", timeout=60)
        arrives("a pull", lambda: project.rbx("pl", timeout=120))
        ctx.expect(project.rbx("ps", "--yes", timeout=120).get("unchanged") is True, "nothing is left to send")
    finally:
        ctx.rbx("l", "local made = game.ReplicatedStorage:FindFirstChild('RowBeside') if made then made:Destroy() end", ok=None, timeout=60)


SCENARIOS = [
    Scenario("SYNC-520", "a watched roblox-ts build", "small", watched_roblox_ts_build, needs_studio=False),
    Scenario("SYNC-523", "watched adapters", "small", watched_adapters, needs_studio=False),
    Scenario("SYNC-521", "the panel's switches hold for Live Sync", "small", switches_of_the_panel, exclusive=True),
    Scenario("LINK-106", "what a switch holds back stays in Studio", "small", what_a_switch_holds_back_stays_in_studio, exclusive=True),
] + [
    Scenario(id, title, "small", run)
    for id, title, run in (
        ("SYNC-508", "Live Sync tells why it is off", live_sync_tells_why_it_is_off),
        ("SYNC-509", "collision groups both ways", collision_groups_both_ways),
        ("SYNC-510", "rigs with what Studio adds itself", rigs_with_what_studio_adds_itself),
        ("SYNC-511", "content of the session", content_of_the_session),
        ("SYNC-516", "conflict details and a short status", conflict_details_and_short_status),
        ("SYNC-517", "terrain both ways", terrain_both_ways),
    )
] + [
    Scenario(id, title, "small", _rojo(run))
    for id, title, run in (
        ("SYNC-501", "file edits of a Rojo project reach Studio", file_edits_reach_studio),
        ("SYNC-502", "Studio's edits reach the files of a Rojo project", studio_edits_reach_the_files),
        ("SYNC-503", "edits while Live Sync is off", edits_while_live_sync_is_off),
        ("SYNC-504", "many scripts renamed at once", many_scripts_renamed_at_once),
        ("SYNC-505", "a mapped folder lost in Studio", mapped_folder_lost_in_studio),
        ("SYNC-506", "a clamped value stays in the file", clamped_value_stays_in_the_file),
        ("SYNC-612", "deleted libraries go in Studio", deleted_libraries_go_in_studio),
        ("SYNC-613", "deleted libraries go beside twins", deleted_libraries_go_beside_twins),
        ("SYNC-614", "new folders with a README come", new_folders_with_a_readme_come),
        ("SYNC-615", "deleted things go in a whole service", deleted_things_go_in_a_whole_service),
        ("SYNC-616", "new things come in a whole service", new_things_come_in_a_whole_service),
        ("SYNC-617", "what Studio put in deleted folders stays", what_studio_put_in_deleted_folders_stays),
        ("SYNC-618", "libraries go file by file", libraries_go_file_by_file),
        ("SYNC-507", "own undo steps stay beside Live Sync", own_undo_steps_stay),
        ("SYNC-512", "edits in a big project stay quick", edits_in_a_big_project_stay_quick),
        ("SYNC-513", "small edits in a big place stay quick", small_edits_in_a_big_place_stay_quick),
        ("SYNC-514", "a mapping changed while Live Sync is off", mapping_changed_while_live_sync_is_off),
        ("SYNC-515", "duplicates and references in mapped folders", duplicates_and_references_in_mapped_folders),
        ("SYNC-518", "mounts, links and what a pull leaves", mounts_links_and_what_a_pull_leaves),
        ("SYNC-524", "a commit from before Renium", a_commit_from_before_renium),
        ("SYNC-519", "files that cannot be read yet", files_that_cannot_be_read_yet),
        ("SYNC-529", "a library of one model file", library_of_one_model_file),
    )
]
