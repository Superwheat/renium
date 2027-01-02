"""What earlier versions announced of pushes and only a real Studio can show:
edits that push themselves, and the values the engine keeps in its own way
(matrix/sync.md, SYNC-401 on)."""

from __future__ import annotations

import json
import os
import re
import shutil
import sys
import time

from run import FIXTURES, HEADLESS, Context, Scenario, ScenarioSkip

WORKSPACE = "instances/Workspace.renium"
SERVER = "instances/ServerScriptService.renium"


def _pushed(ctx: Context, *args: str):
    """An edit with --push: it reached Studio and was read back there."""
    told = ctx.rbx(*args, "--push", "--yes", timeout=120)
    ctx.expect(told.get("verified") is True, f"{' '.join(args)} --push: {told.json}")
    return told


def _children(ctx: Context, path: str):
    return ctx.luau(f"local t = {{}} for _, c in {path}:GetChildren() do t[#t + 1] = c.Name end table.sort(t) return table.concat(t, ',')")


def edits_push_themselves(ctx: Context):
    """SYNC-401: a copy with its name, a rename, a move within a service and into another one, tags and a script
    made for a file that was there each reach Studio in the call that edits the files, read back."""
    ctx.open_studio()
    _pushed(ctx, "cp", "Workspace", "-i", "Props.Crate[1]", "-I", "Props", "-n", "Chest")
    ctx.expect(_children(ctx, "workspace.Props") == "Chest,Crate,Crate,Sign", f"after cp -n: {_children(ctx, 'workspace.Props')}")
    _pushed(ctx, "rn", "Workspace", "Coffer", "-i", "Props.Chest")
    _pushed(ctx, "mv", "Workspace", "-i", "Props.Coffer", "-I", "Workspace")
    ctx.expect(ctx.luau("return workspace:FindFirstChild('Coffer') ~= nil and workspace.Props:FindFirstChild('Coffer') == nil") is True, "Coffer stands in Workspace")
    _pushed(ctx, "mv", "Workspace", "-i", "Coffer", "--to-service", "ReplicatedStorage")
    ctx.expect(ctx.luau("return game.ReplicatedStorage:FindFirstChild('Coffer') ~= nil and workspace:FindFirstChild('Coffer') == nil") is True, "Coffer stands in ReplicatedStorage")
    _pushed(ctx, "bs", "-f", WORKSPACE, "Props.Sign", "-p", 'Tags=["Shop","Sale"]')
    tags = ctx.luau("local t = game:GetService('CollectionService'):GetTags(workspace.Props.Sign) table.sort(t) return table.concat(t, ',')")
    ctx.expect(tags == "Sale,Shop", f"tags: {tags}")
    ctx.write("src/ServerScriptService/Adopted.luau", "return 'kept'\n")
    _pushed(ctx, "ba", "-f", SERVER, "-n", "Adopted", "-c", "ModuleScript")
    ctx.expect(ctx.luau("return require(game.ServerScriptService.Adopted)") == "kept", "the text of the file that was there")


def values_the_engine_keeps_its_way(ctx: Context):
    """SYNC-402: a part color that is no whole byte and a text that Studio wraps because it scales are no lost values:
    the push goes through, the next one finds nothing to send, and a pull of a change beside it brings a color that is the
    same for both."""
    ctx.open_studio()
    color = 'Color={"_type":"Color3","r":0.3,"g":0.7,"b":0.1}'
    _pushed(ctx, "bs", "-f", WORKSPACE, "Props.Crate[1]", "-p", color)
    _pushed(ctx, "ba", "-f", WORKSPACE, "-n", "Board", "-c", "Part", "-p", color, "-p", "Anchored=true")
    _pushed(ctx, "ba", "-f", WORKSPACE, "-I", "Board", "-n", "Face", "-c", "SurfaceGui")
    label = ctx.rbx("ba", "-f", WORKSPACE, "-I", "Board.Face", "-n", "Price", "-c", "TextLabel", "-p", "TextScaled=true", "-p", "TextWrapped=false", "-p", "Text=5", "--push", "--yes", timeout=120)
    ctx.expect(label.pointer("/push/ok") is True and label.pointer("/studio/TextWrapped") is True, f"the edit tells what Studio made of it: {label.json}")
    held = ctx.luau("local p = workspace.Board.Face.Price return tostring(p.TextScaled) .. tostring(p.TextWrapped) .. p.Text .. math.round(workspace.Board.Color.R * 255)")
    ctx.expect(held == "truetrue577", f"what Studio holds: {held}")
    ctx.expect(ctx.luau("return math.round(workspace.Props.Crate.Color.R * 255)") == 77, "the color a push changes is the nearest byte too")
    again = ctx.rbx("ps", WORKSPACE, "--yes", timeout=120)
    ctx.expect(again.get("unchanged") is True, f"a second push has nothing to send: {again.json}")
    ctx.luau("workspace.Props.Crate.Transparency = 0.5 return true")
    ctx.rbx("pl", timeout=120)
    kept = [ctx.rbx("bg", "-f", WORKSPACE, "Props.Crate[1]", name, timeout=60).json for name in ("Color", "Transparency")]
    ctx.expect(abs(kept[0]["r"] - 0.3) < 1 / 255 and kept[1] == 0.5, f"the files after the pull: {kept}")
    again = ctx.rbx("ps", WORKSPACE, "--yes", timeout=120)
    ctx.expect(again.get("unchanged") is True, f"a push after the pull has nothing to send: {again.json}")


def a_name_studio_would_cut(ctx: Context):
    """SYNC-403: a name of more than the 100 bytes Studio keeps is refused with its length, and nothing of the push
    stays in Studio; one of exactly 100 bytes is kept whole."""
    ctx.open_studio()
    fits, long = "f" * 100, "n" * 101
    _pushed(ctx, "ba", "-f", WORKSPACE, "-n", fits, "-c", "Folder")
    ctx.expect(ctx.luau(f"return workspace:FindFirstChild('{fits}') ~= nil") is True, "a name of 100 bytes")
    made = ctx.rbx("ba", "-f", WORKSPACE, "-n", long, "-c", "Folder", ok=None, timeout=60)
    refused = made if not made.ok else ctx.rbx("ps", WORKSPACE, "--yes", ok=False, timeout=120)
    ctx.expect_in("101 bytes", refused.error, "the refusal tells the length")
    left = ctx.luau("for _, c in workspace:GetChildren() do if string.sub(c.Name, 1, 50) == string.rep('n', 50) then return c.Name end end return 'none'")
    ctx.expect(left == "none", f"left in Studio: {left}")


def a_push_reads_its_scripts_back(ctx: Context):
    """SYNC-404: 25 changed scripts are read back without a flag, `ps -s SERVICE` sends that service's store, and the
    status of the place says whether it is a Team Create session and which version was saved."""
    ctx.open_studio()
    for index in range(25):
        ctx.write(f"src/ServerScriptService/Many{index:02}.luau", f"return {index}\n")
    first = ctx.rbx("ps", "src", "--yes", timeout=180)
    ctx.expect(first.get("verified") is True, f"25 new scripts: {first.json}")
    for index in range(25):
        ctx.write(f"src/ServerScriptService/Many{index:02}.luau", f"return {index + 100}\n")
    second = ctx.rbx("ps", "src", "--yes", timeout=180)
    ctx.expect(second.get("verified") is True and second.pointer("/scripts/updated") == 25, f"25 changed scripts: {second.json}")
    ctx.expect(ctx.luau("return require(game.ServerScriptService.Many24)") == 124, "the last script")
    ctx.rbx("ba", "-f", WORKSPACE, "-n", "ByService", "-c", "Folder", timeout=60)
    ctx.rbx("bs", "-f", "instances/ReplicatedStorage.renium", "Shared", "-p", "Later", "--scope", "attribute", "--str", "x", timeout=60)
    ctx.rbx("ps", "-s", "Workspace", "--yes", timeout=120)
    state = ctx.luau("return tostring(workspace:FindFirstChild('ByService') ~= nil) .. tostring(game.ReplicatedStorage.Shared:GetAttribute('Later'))")
    ctx.expect(state == "truenil", f"only Workspace was sent: {state}")
    status = ctx.rbx("status", timeout=60)
    edit = next((client for client in status.get("clients") or [] if client.get("role") == "edit"), {})
    told = {key: status.get(key, edit.get(key)) for key in ("teamCreate", "placeVersion")}
    ctx.expect(told["teamCreate"] is False and told["placeVersion"] == 0, f"status: {told} in {status.json}")


def what_the_files_leave_out_is_the_default(ctx: Context):
    """SYNC-405: a script that is off in Studio runs again after a push of files that say nothing of it, and a service
    takes the attributes of the files together with new instances."""
    ctx.open_studio()
    ctx.luau("game.ServerScriptService.Main.Disabled = true return true")
    ctx.rbx("ps", SERVER, "--yes", "--replace-studio", timeout=120)
    ctx.expect(ctx.luau("return game.ServerScriptService.Main.Disabled") is False, "Main runs again")
    ctx.rbx("bs", "-f", "instances/ReplicatedStorage.renium", "-p", "Season", "--scope", "attribute", "--str", "winter", timeout=60)
    ctx.rbx("ba", "-f", "instances/ReplicatedStorage.renium", "-n", "Fresh", "-c", "Model", timeout=60)
    pushed = ctx.rbx("ps", "instances/ReplicatedStorage.renium", "--yes", timeout=120)
    ctx.expect(pushed.get("verified") is True, f"push: {pushed.json}")
    state = ctx.luau("return tostring(game.ReplicatedStorage:GetAttribute('Season')) .. tostring(game.ReplicatedStorage:FindFirstChild('Fresh') ~= nil)")
    ctx.expect(state == "wintertrue", f"the service and its new model: {state}")


def the_selection_follows_a_new_class(ctx: Context):
    """SYNC-406: what is selected in the Explorer stays selected through a push, also a script whose file took on
    another form, which Studio holds as a new instance afterwards, beside another value of its service, sent or not, and
    a setting that no plugin may write."""
    ctx.open_studio()
    shared = ctx.root / "src/ReplicatedStorage/Shared"
    store = "instances/ReplicatedStorage.renium"
    for old, new, holds, sets, sent in (
        ("Util.luau", "Util.server.luau", "Script", (), ()),
        ("Util.server.luau", "Util.luau", "ModuleScript", ("-p", "StreamingMinRadius=128"), (store,)),
    ):
        ctx.luau("game:GetService('Selection'):Set({ game.ReplicatedStorage.Shared.Util, workspace.Props.Sign }) return true")
        ctx.rbx("bs", "-f", store, "Shared", "-p", "Kind", "--scope", "attribute", "--str", holds, timeout=60)
        os.rename(shared / old, shared / new)
        ctx.rbx("bs", "-f", WORKSPACE, "Props.Sign", "-p", "Value", "--str", holds, timeout=60)
        if sets:
            ctx.rbx("bs", "Workspace", *sets, timeout=60)
        ctx.rbx("ps", "src", WORKSPACE, *sent, "--yes", timeout=120)
        state = ctx.luau("local t = {} for _, one in game:GetService('Selection'):Get() do t[#t + 1] = one:GetFullName() .. ':' .. one.ClassName end table.sort(t) return table.concat(t, ' ')")
        ctx.expect(state == f"ReplicatedStorage.Shared.Util:{holds} Workspace.Props.Sign:StringValue", f"selected after {new}: {state}")
        ctx.expect(ctx.luau("return workspace.Props.Sign.Value") == holds, "the push went through")


def a_filter_holds_both_ways(ctx: Context):
    """SYNC-407: what a filter of the project names stays where it is: an instance by its tag, one attribute, one
    property and a class with all that inherit from it. What no filter names goes as the files say, and a pull of one
    change in Studio brings that and nothing a filter names."""
    filters = [{"tag": "StudioOnly"}, {"attribute": "Held"}, {"property": "Transparency"}, {"isA": "Light", "direction": "files-to-studio"}, {"name": "Inbox", "direction": "studio-to-files"}]
    ctx.write("renium.project.jsonc", json.dumps({"schemaVersion": 1, "filters": filters}))
    ctx.open_studio()
    ctx.luau("""local props = workspace.Props local crate = props.Crate crate.Name = 'Box' crate.Transparency = 0.4 crate.Reflectance = 0.25 crate:SetAttribute('Held', 'studio') crate:SetAttribute('Given', 'studio')
local guarded = Instance.new('Part') guarded.Name = 'Guarded' guarded:AddTag('StudioOnly') guarded.Parent = props
Instance.new('Folder', props).Name = 'Inbox' return true""")
    ctx.rbx("pl", timeout=120)
    files = ctx.rbx("in", "Workspace", "Props.Box", "-F", "props,attrs", timeout=60).stdout
    ctx.expect("0.25" in files and "Given" in files and "Held" not in files and "Transparency" not in files, f"Box in the files: {files}")
    tree = ctx.rbx("tr", "Workspace", "--depth", "3", timeout=60).stdout
    ctx.expect("Sign" in tree and "Guarded" not in tree and "Inbox" not in tree, f"the tree of the files: {tree}")
    made = "local part = Instance.new('Part') part.Name = 'NAME' part.Parent = workspace.Props"
    for step, comes in (
        ("workspace.Props.Sign.Value = 'alone'", "alone"),
        ("workspace.Props.Box.Reflectance = 0.125", "0.125"),
        (made.replace("NAME", "Came"), "Came"),
        (made.replace("NAME", "Secret") + " part:AddTag('StudioOnly') workspace.Props.Sign.Value = 'beside'", "beside"),
        ("workspace.Props.Guarded.Reflectance = 0.75 workspace.Props.Came.Name = 'Named'", "Named"),
        ("workspace.Props.Named:AddTag('StudioOnly') workspace.Props.Sign.Value = 'last'", "last"),
    ):
        ctx.luau(step + " return true")
        ctx.rbx("pl", timeout=120)
        files = ctx.rbx("tr", "Workspace", "--depth", "3", timeout=60).stdout
        for name in ("Box", "Sign"):
            files += ctx.rbx("in", "Workspace", f"Props.{name}", "-F", "props,attrs", timeout=60).stdout
        ctx.expect(comes in files and not any(held in files for held in ("Guarded", "Secret", "Inbox", "Held", "Transparency", "StudioOnly")), f"the files after {step}: {files}")
    ctx.rbx("bs", "-f", WORKSPACE, "Props.Box", "-p", "Reflectance=0.5", "-p", "@Given=files", timeout=60)
    ctx.rbx("ba", "-f", WORKSPACE, "-I", "Props.Box", "-n", "Lamp", "-c", "PointLight", timeout=60)
    ctx.luau("Instance.new('Folder', workspace.Props).Name = 'Plain' return true")
    pushed = ctx.rbx("ps", "--yes", "--replace-studio", timeout=180)
    ctx.expect(pushed.get("verified") is True and not pushed.get("unsupportedProperties"), f"push: {pushed.json}")
    state = ctx.luau("""local props = workspace.Props local box = props.Box
return table.concat({ tostring(props:FindFirstChild('Guarded') ~= nil), tostring(props:FindFirstChild('Plain') ~= nil), tostring(box:FindFirstChild('Lamp') ~= nil), box:GetAttribute('Held'), box:GetAttribute('Given'), math.round(box.Transparency * 100), box.Reflectance, #workspace:QueryDescendants('#Props') }, ' ')""")
    ctx.expect(state == "true false false studio files 40 0.5 1", f"Studio after the push: {state}")


def fields_no_script_can_set(ctx: Context):
    """SYNC-408: settings of the place that no plugin may write reach Studio with a push like any other value: a pull
    right after it brings nothing else, twice with other values. One that Studio does not take is named and holds up no push."""
    try:
        _sets_what_no_script_can(ctx)
    finally:
        ctx.close_studio()  # no push turns the last one off again


def _sets_what_no_script_can(ctx: Context):
    ctx.open_studio()
    fields = {
        "Workspace": [("StreamingEnabled", "false", "true"), ("StreamingMinRadius", "128", "96"), ("StreamingTargetRadius", "512", "640"), ("PhysicsSteppingMethod", "Fixed", "Adaptive"), ("TouchesUseCollisionGroups", "true", "true")],
        "Lighting": [("LightingStyle", "Soft", "Realistic"), ("PrioritizeLightingQuality", "true", "false")],
    }
    ctx.rbx("pl", timeout=120)
    for turn in (1, 2):
        for service, values in fields.items():
            sets = [word for row in values for word in ("-p", f"{row[0]}={row[turn]}")]
            ctx.rbx("bs", service, *sets, timeout=60)
        pushed = ctx.rbx("ps", "--yes", timeout=240)
        ctx.expect(pushed.get("ok") is True and not pushed.get("unverified") and not pushed.get("unsupportedProperties"), f"push {turn}: {pushed.json}")
        radius = ctx.luau("return `{workspace.StreamingMinRadius} {workspace.StreamingTargetRadius}`")
        ctx.expect(radius == ("128 512", "96 640")[turn - 1], f"radius in Studio: {radius}")
        ctx.luau("workspace.Gravity += 1 game.Lighting.Brightness += 1 return true")
        ctx.rbx("pl", timeout=120)
        held = {row[0]: ctx.rbx("bg", service, row[0], timeout=60).stdout for service, values in fields.items() for row in values}
        lost = {row[0]: held[row[0]] for values in fields.values() for row in values if row[turn] not in held[row[0]]}
        ctx.expect(not lost, f"after push {turn} a pull brought other values: {lost}")
    # Once it is on, Studio does not turn this one off.
    ctx.rbx("bs", "Workspace", "-p", "TouchesUseCollisionGroups=false", timeout=60)
    pushed = ctx.rbx("ps", "--yes", timeout=240)
    ctx.rbx("pl", "--replace-local", timeout=120)
    off = "false" in ctx.rbx("bg", "Workspace", "TouchesUseCollisionGroups", timeout=60).stdout
    named = "TouchesUseCollisionGroups" in json.dumps(pushed.get("unsupportedProperties"))
    ctx.expect(off != named and pushed.seconds < 10, f"off {off} after {pushed.seconds:.1f} s: {pushed.json}")


def a_push_leaves_the_view_and_the_undo_of_studio(ctx: Context):
    """SYNC-409: whoever works in Studio keeps the view they have while a push comes in, also one that replaces all,
    and Undo there takes back what they did last, not the push."""
    ctx.open_studio()
    history = "local history = game:GetService('ChangeHistoryService') history:SetEnabled(false) "
    if not HEADLESS:
        return _keeps_view_and_undo(ctx)
    ctx.luau(history + "history:SetEnabled(true) return true")  # no Studio without a window keeps steps of itself
    try:
        _keeps_view_and_undo(ctx)
    finally:
        ctx.luau(history + "history:ResetWaypoints() return true")


def _keeps_view_and_undo(ctx: Context):
    ctx.luau("workspace.CurrentCamera.CFrame = CFrame.lookAt(Vector3.new(11, 22, 33), Vector3.new(1, 2, 3)) return true")
    view = "local c = workspace.CurrentCamera local t = { c.CFrame:GetComponents() } for i, v in t do t[i] = math.round(v * 100) end return table.concat(t, ',') .. c.Name"
    before = ctx.luau(view)
    state = """local sign = workspace.Props:FindFirstChild("Sign")
return tostring(sign and sign.Value) .. " " .. tostring(workspace:FindFirstChild("Fresh") ~= nil) .. " " .. tostring(#game.ServerScriptService.Main.Source)"""
    held = ctx.luau(state)
    ctx.luau(
        "local history = game:GetService('ChangeHistoryService') history:SetWaypoint('Before') "
        "Instance.new('Folder', workspace).Name = 'Mine' history:SetWaypoint('Mine') return true"
    )
    main = ctx.read("src/ServerScriptService/Main.server.luau")
    ctx.write("src/ServerScriptService/Main.server.luau", main + "-- more\n")
    ctx.rbx("ba", "-f", WORKSPACE, "-n", "Fresh", "-c", "Folder")
    ctx.rbx("bs", "-f", WORKSPACE, "Props.Sign", "-p", "Value=pushed")
    ctx.rbx("ps", "--yes", timeout=120)
    pushed = ctx.luau(state)
    ctx.expect(pushed.startswith("pushed true ") and pushed != held, f"what the push brought: {pushed}")
    ctx.expect(ctx.luau(view) == before, f"the view after the push: {ctx.luau(view)}, was {before}")
    mine = "return workspace:FindFirstChild('Mine') ~= nil"
    ctx.expect(ctx.luau(mine) is True, "what was made in Studio stays")
    ctx.luau("game:GetService('ChangeHistoryService'):Undo() return true")
    ctx.expect(ctx.luau(mine) is False, "Undo takes back what was made in Studio")
    ctx.expect(ctx.luau(state) == pushed, f"Undo leaves the push: {ctx.luau(state)}, was {pushed}")
    ctx.rbx("ps", "--yes", "--replace-studio", timeout=240)
    ctx.expect(ctx.luau(state) == pushed, f"a push that replaces all: {ctx.luau(state)}")
    ctx.expect(ctx.luau(view) == before, f"the view after a push that replaces all: {ctx.luau(view)}, was {before}")


OLDER_FORMAT = b"RBSSET\0\x0b"


def an_older_store_keeps_its_values(ctx: Context):
    """SYNC-421: a store from before today's format, as those of the fixture are, loses nothing when a pull takes in
    only the instance that came to Studio, got another name or went."""
    if sys.platform == "darwin":
        raise ScenarioSkip("on the Mac Studio tells the UniqueId of each service, so the first pull writes every older store in today's format")
    ctx.close_studio()
    # A place with the UniqueIds of the files, so that the first pull finds them alike and leaves them as they are.
    (ctx.root / ctx.place).unlink()
    ctx.rbx("bep", "-o", ctx.place, timeout=120)
    store, before = ctx.root / WORKSPACE, ctx.root / ".before.renium"
    shutil.copyfile(FIXTURES["small"] / WORKSPACE, before)
    wrong = []
    try:
        for step, differs in (
            ("Instance.new('Folder', workspace).Name = 'Fresh'", [1, 0, 0]),
            ("workspace.Props.Sign.Name = 'Named'", [0, 0, 1]),
            ("workspace.Props.Sign:Destroy()", [0, 1, 0]),
        ):
            shutil.copyfile(before, store)
            ctx.open_studio()
            ctx.rbx("pl", timeout=120)
            ctx.expect(store.read_bytes()[:8] == OLDER_FORMAT, "the store is no longer one of the older format")
            ctx.luau(step + " return true")
            ctx.rbx("pl", timeout=120)
            told = ctx.rbx("cmp", before.name, WORKSPACE, "--full", ok=None)
            counts = [told.get(key) for key in ("added", "removed", "changed")]
            wrong += [f"after {step}: {counts} {told.stdout[:1500]}"] * (counts != differs)
            ctx.close_studio()
    finally:
        ctx.close_studio()  # the next row has the place of the fixture
    ctx.expect(not wrong, "\n".join(wrong))


def what_an_older_store_cannot_tell(ctx: Context):
    """SYNC-423: a value that the store does not hold, as an older Renium did not know it, stays in Studio with a push
    that replaces Studio, and the next pull brings it."""
    ctx.open_studio()
    held = lambda: ctx.rbx("in", "StarterGui", "-F", "props", timeout=60).json["props"].get("InteractionMode")
    ctx.luau("game.StarterGui.InteractionMode = Enum.UIInteractionMode.FocusSelection return true")
    ctx.expect(not held(), "the store of the fixture holds the value")
    ctx.rbx("ps", "--yes", "--replace-studio", timeout=240)
    now = ctx.luau("return game.StarterGui.InteractionMode.Name")
    ctx.expect(now == "FocusSelection", f"after the push Studio has {now}")
    ctx.rbx("pl", timeout=120)
    ctx.expect("FocusSelection" in str(held()), f"the files hold {held()}")


def lists_name_what_a_push_takes(ctx: Context):
    """SYNC-418: a push takes the files and the instances that lists name and leaves the rest waiting for
    the next plain push."""
    ctx.open_studio()
    made = {}
    for name in ("Named", "Waiting"):
        told = ctx.rbx("ba", "-f", WORKSPACE, "-n", name, "-c", "Folder", timeout=60)
        made[name] = told.get("settingsId") or told.get("instance", {}).get("settingsId")
    ctx.expect(all(made.values()), f"no ID in {told.json}")
    ctx.write("src/ServerStorage/Left.luau", "return 1\n")
    ctx.write("src/ServerStorage/Taken.luau", "return 2\n")
    ctx.write("ids.txt", f"# one\n{made['Named']}\n")
    ctx.write("paths.txt", "# a script\n\nsrc/ServerStorage/Taken.luau\n")
    ctx.rbx("ps", WORKSPACE, "--target-settings-ids-file", "ids.txt", "--yes", timeout=120)
    ctx.rbx("ps", "--changed-paths-file", "paths.txt", "--yes", timeout=120)
    state = ctx.luau(
        "local out = {} for _, name in { 'Named', 'Waiting' } do out[#out + 1] = tostring(workspace:FindFirstChild(name) ~= nil) end "
        "for _, name in { 'Taken', 'Left' } do out[#out + 1] = tostring(game.ServerStorage:FindFirstChild(name) ~= nil) end return table.concat(out, ' ')"
    )
    ctx.expect(state == "true false true false", f"Named, Waiting, Taken and Left stand in Studio: {state}")
    rest = ctx.rbx("ps", "--yes", timeout=180)
    ctx.expect((rest.get("instances") or {}).get("created") == 2, f"the rest comes with the plain push: {rest.json}")


ODD_NAMES = [
    "a/b", "a\\b", "What?", "10:30", "<tag>", 'the "best"', "star*", "pipe|", "CON", "nul.txt", "end.", " lead", "trail ",
    "100%", "%2F", "init", "init.server", "Main.server", "Main.client", "data.json", "data.meta", "Über 日本 🚀", "Twin", "twin", "TWIN",
    "Same", "Same", "Same.1", "..", ".hidden", "~", "-dash", "tab\there", "line\nbreak", "x" * 90,
]


def scripts_whose_names_no_file_can_have(ctx: Context):
    """SYNC-419: scripts, and folders with a script in them, whose names a file system refuses, changes or takes for
    something else get a file each by a pull; a later pull finds nothing, an edit of each file reaches the script
    it came from, and no name changes on the way."""
    ctx.open_studio()
    names = json.dumps(ODD_NAMES)
    ctx.luau(
        f"local names = game:GetService('HttpService'):JSONDecode([==[{names}]==]) "
        "for _, class in { 'ModuleScript', 'Folder' } do local all = Instance.new('Folder') all.Name = class "
        "for i, name in names do local one = Instance.new(class) one.Name = name one.Parent = all "
        "local script = if class == 'Folder' then Instance.new('ModuleScript') else one "
        "if class == 'Folder' then script.Name = 'Inside' script.Parent = one end "
        "script.Source = string.format('return \"%s %d\"', class, i) end all.Parent = game.ServerStorage end return true",
        timeout=120,
    )
    shown = (
        "local out = {} for _, class in { 'ModuleScript', 'Folder' } do for _, one in game.ServerStorage[class]:GetChildren() do "
        "local script = if class == 'Folder' then one:FindFirstChildOfClass('ModuleScript') else one "
        "out[#out + 1] = { one.Name, one.ClassName, if script then script.Source else 'none' } end end return out"
    )

    def texts() -> dict:
        found = {}
        for path in (ctx.root / "src/ServerStorage").rglob("*.luau"):
            found.setdefault(path.read_text(encoding="utf-8").strip(), []).append(path)
        return found

    ctx.rbx("pl", timeout=180)
    wanted = [[name, class_name, f'return "{class_name} {i}"'] for class_name in ("ModuleScript", "Folder") for i, name in enumerate(ODD_NAMES, 1)]
    files = texts()
    wrong = [f"{name!r} ({class_name}) has {len(files.get(text, []))} files" for name, class_name, text in wanted if len(files.get(text, [])) != 1]
    ctx.expect(not wrong, f"{wrong} in {sorted(str(path.relative_to(ctx.root)) for paths in files.values() for path in paths)}")
    again = ctx.rbx("pl", timeout=180)
    ctx.expect(not again.get("changedPaths"), f"a later pull changed {again.get('changedPaths')}")
    ctx.expect(sorted(ctx.luau(shown)) == sorted(wanted), "Studio is as it was")
    for text, [path] in files.items():
        path.write_text(text.replace('"', '"now ', 1) + "\n", encoding="utf-8", newline="\n")
    ctx.rbx("ps", "--yes", timeout=240)
    held = sorted([name, class_name, source.strip()] for name, class_name, source in ctx.luau(shown))
    edited = sorted([name, class_name, text.replace('"', '"now ', 1)] for name, class_name, text in wanted)
    wrong = [f"{one} became {other}" for one, other in zip(edited, held) if one != other]
    ctx.expect(len(held) == len(edited) and not wrong, f"{len(held)} of {len(edited)}: {wrong[:8]}")
    ctx.expect(not ctx.rbx("pl", timeout=180).get("changedPaths"), "a pull after the push finds nothing")


def studios_ids_come_with_the_next_pull(ctx: Context):
    """SYNC-422: files from before, whose instances Studio has made anew since, go back by a push that sends
    one value; the next pull brings Studio's UniqueIds of all of them and another finds nothing."""
    store = "instances/ReplicatedStorage.renium"
    ctx.open_studio()

    def ids() -> dict:
        told = ctx.rbx("vc-textconv", store, timeout=60).stdout
        return {line.split(" [")[0]: line.split()[-1] for line in told.splitlines() if re.match(r"ReplicatedStorage\S* \[", line)}

    older = {path: path.read_bytes() for path in (ctx.root / "instances").glob("*.renium")}
    first = ids()
    ctx.luau("game.ReplicatedStorage.Shared:Destroy() return true")
    ctx.rbx("ps", "--yes", "--replace-studio", timeout=120)
    ctx.rbx("pl", timeout=120)
    made = ids()
    shared = "ReplicatedStorage/Shared"
    ctx.expect(made.get(shared, first[shared]) != first[shared], f"Studio made it anew: {first}, {made}")
    for name, args in {"One": ["--replace-studio"], "Two": []}.items():
        ctx.luau("game.Lighting.Brightness = 3.5 return true")
        ctx.rbx("pl", timeout=120)
        for path, held in older.items():
            path.write_bytes(held)
        ctx.rbx("ps", "--yes", *args, timeout=120)
        ctx.expect(ctx.luau("return game.Lighting.Brightness") != 3.5 and ids()[shared] == first[shared], f"the push {args} sent the value and left the files theirs")
        ctx.luau(f"Instance.new('Folder', game.ReplicatedStorage).Name = '{name}' return true")
        ctx.rbx("pl", timeout=120)
        now = ids()
        wrong = {path: [now.get(path), was] for path, was in made.items() if now.get(path) != was}
        ctx.expect(not wrong and f"ReplicatedStorage/{name}" in now, f"after the push {args} the pull left {wrong} in {now}")
        ctx.expect(not ctx.rbx("pl", timeout=120).get("changedPaths"), f"after the push {args} a later pull finds nothing")


SCENARIOS = [
    Scenario("SYNC-401", "edits push themselves", "small", edits_push_themselves),
    Scenario("SYNC-402", "values the engine keeps its way", "small", values_the_engine_keeps_its_way),
    Scenario("SYNC-403", "a name Studio would cut", "small", a_name_studio_would_cut),
    Scenario("SYNC-404", "a push reads its scripts back", "small", a_push_reads_its_scripts_back),
    Scenario("SYNC-405", "what the files leave out is the default", "small", what_the_files_leave_out_is_the_default),
    Scenario("SYNC-406", "the selection follows a new class", "small", the_selection_follows_a_new_class),
    Scenario("SYNC-407", "a filter holds both ways", "small", a_filter_holds_both_ways),
    Scenario("SYNC-408", "fields no script can set", "small", fields_no_script_can_set),
    Scenario("SYNC-409", "a push leaves the view and the undo of Studio", "small", a_push_leaves_the_view_and_the_undo_of_studio),
    Scenario("SYNC-419", "scripts whose names no file can have", "small", scripts_whose_names_no_file_can_have),
    Scenario("SYNC-421", "an older store keeps its values", "small", an_older_store_keeps_its_values),
    Scenario("SYNC-423", "what an older store cannot tell", "small", what_an_older_store_cannot_tell),
    Scenario("SYNC-422", "Studio's ids come with the next pull", "small", studios_ids_come_with_the_next_pull),
    Scenario("SYNC-418", "lists name what a push takes", "small", lists_name_what_a_push_takes),
]
