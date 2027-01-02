"""What somebody at Studio has selected, sees and writes stays theirs while agents work in the same Studio
(matrix/person.md, PERS rows)."""

from __future__ import annotations

import ctypes
import json
import struct
import threading
import time
from ctypes import wintypes

from areas.lifecycle import _env, _run
from areas.play import _own_test_windows, _poll
from areas.windows import POINTER, OwnWork, _edit as edit_pid, _hand
from run import HEADLESS, Context, Scenario, ScenarioSkip

UTIL = "src/ReplicatedStorage/Shared/Util.luau"
LINES = [f"local line{number} = {number}" for number in range(1, 81)] + ["return line1", ""]

# What an Edit chunk connects ends with it, and what loadstring runs does not.
WATCH = """loadstring([[
    local run, seen = game:GetService("RunService"), { selected = 0, views = {} }
    local selected = game:GetService("Selection").SelectionChanged:Connect(function() seen.selected += 1 end)
    run:BindToRenderStep("person", Enum.RenderPriority.Input.Value, function()
        local camera = workspace.CurrentCamera
        local at = camera.CFrame.Position
        seen.views[`{math.round(at.X)},{math.round(at.Y)},{math.round(at.Z)} {math.round(camera.FieldOfView)} {camera.CameraType.Name}`] = true
    end)
    _G.person = function()
        selected:Disconnect()
        run:UnbindFromRenderStep("person")
        local views = {}
        for view in seen.views do table.insert(views, view) end
        return { selected = seen.selected, views = views }
    end
]])() task.wait(0.2) return true"""
SEEN = 'return loadstring("return _G.person()")()'

# The cursor in line 40, a selection, a tool and a step to undo.
WORKS = """local editor, util = game:GetService("ScriptEditorService"), game.ReplicatedStorage.Shared.Util
editor:OpenScriptDocumentAsync(util)
editor:FindScriptDocument(util):ForceSetSelectionAsync(40, 7, 40, 3)
local part = Instance.new("Part") part.Name = "Theirs" part.Anchored = true part.Position = Vector3.new(0, 503, 0) part.Parent = workspace
game.Selection:Set({ part, game.ReplicatedStorage.Shared })
workspace.CurrentCamera.CFrame = CFrame.lookAt(Vector3.new(30, 520, 30), part.Position)
game.ChangeHistoryService:SetWaypoint("theirs") return true"""
HOW = """local editor, selected = game:GetService("ScriptEditorService"), {}
for _, instance in game.Selection:Get() do table.insert(selected, instance.Name) end
local document, at = editor:FindScriptDocument(game.ReplicatedStorage.Shared.Util), workspace.CurrentCamera.CFrame.Position
local undo, step = game.ChangeHistoryService:GetCanUndo()
return { cursor = document and { document:GetSelection() }, lines = document and document:GetLineCount(), selected = selected, step = `{undo} {step}`, camera = { math.round(at.X), math.round(at.Y), math.round(at.Z) } }"""


FRONT = "local front = game:GetService('StudioService').ActiveScript return front and front.Name or 'the 3D view'"


def _edit(ctx: Context, code: str):
    """What the Edit window answers, also while a test runs."""
    return (ctx.rbx("l", "--edit", code, timeout=60).get("results") or [None])[0]


def _begin(ctx: Context) -> dict:
    ctx.open_studio()
    ctx.write(UTIL, "\n".join(LINES))
    ctx.rbx("ps", "--yes", timeout=120)
    ctx.luau(WORKS)
    begun = ctx.luau(HOW)
    ctx.expect(begun["cursor"] == [40, 7, 40, 3] and begun["selected"] == ["Theirs", "Shared"], f"before the agent: {begun}")
    # A Studio without a window records no steps.
    ctx.expect(HEADLESS or begun["step"].startswith("true "), f"a step to undo: {begun}")
    return begun


def _same(ctx: Context, before: dict, after: dict, what: str, *names: str):
    for name in names:
        ctx.expect(before[name] == after[name], f"{what}: {name} was {json.dumps(before[name])} and is {json.dumps(after[name])}")


def pushes_leave_who_works_in_studio(ctx: Context):
    """PERS-001: pushes, also of the script somebody writes in, leave their cursor in its line, their selection
    without an event, their view and their step to undo."""
    before = _begin(ctx)
    ctx.luau(WATCH)
    text = list(LINES)
    text.insert(9, "local new = 1")
    ctx.write(UTIL, "\n".join(text))
    ctx.rbx("ps", UTIL, "--yes", timeout=120)
    above = ctx.luau(HOW)
    ctx.expect(above["cursor"] == [41, 7, 41, 3], f"a new line above moves the cursor with its line: {above}")
    ctx.expect(above["lines"] == before["lines"] + 1, f"the open tab has the new line: {above}")
    text[4], text[70] = "local line5 = 'five'", "local line70 = 'seventy'"
    del text[9]
    ctx.write(UTIL, "\n".join(text))
    ctx.write("src/ReplicatedStorage/Shared/New.luau", "return 1\n")
    ctx.rbx("ps", "--yes", timeout=120)
    after = ctx.luau(HOW)
    ctx.expect(after["cursor"] == [40, 7, 40, 3], f"changes on both sides leave it in its line: {after}")
    _same(ctx, before, after, "after the pushes", "selected", "step", "camera", "lines")
    seen = ctx.luau(SEEN)
    ctx.expect(seen["selected"] == 0, f"nothing set their selection: {seen}")
    ctx.expect(len(seen["views"]) <= 1, f"nor moved their view: {seen}")


def pictures_leave_the_view(ctx: Context):
    """PERS-002: a picture of something else never moves the view of who works in Studio, nor its selection
    and steps to undo."""
    before = _begin(ctx)
    ctx.luau("game:GetService('ScriptEditorService'):FindScriptDocument(game.ReplicatedStorage.Shared.Util):CloseAsync() return true")
    ctx.luau(WATCH)
    picture = str(ctx.root.parent / f"{ctx.root.name}-person.png")
    for asked in (["--look-at", "Workspace.Theirs"], ["--look-at", "Workspace.Theirs", "--around"], ["--look-at", "Workspace.Theirs", "--fov", "20", "--levels", "1,10"]):
        told = ctx.rbx("sc", *asked, "-o", picture, timeout=180)
        ctx.expect(told.ok, f"sc {asked}: {told.json}")
    seen = ctx.luau(SEEN)
    ctx.expect(len(seen["views"]) == 1, f"the view between the frames: {seen}")
    ctx.expect(seen["selected"] == 0, f"nothing set their selection: {seen}")
    _same(ctx, before, ctx.luau(HOW), "after the pictures", "selected", "step", "camera")


def first_pictures_leave_the_undo(ctx: Context):
    """PERS-009: pictures add nothing to what somebody can undo, also in a Studio that nothing was pushed to yet."""
    ctx.open_studio()
    if HEADLESS:
        return
    ctx.reopen_studio()
    ctx.luau("""local part = Instance.new("Part") part.Name = "Theirs" part.Anchored = true part.Position = Vector3.new(0, 503, 0) part.Parent = workspace
game.ChangeHistoryService:SetWaypoint("theirs") return true""")
    step = "local undo, step = game.ChangeHistoryService:GetCanUndo() return `{undo} {step}`"
    before, picture = ctx.luau(step), str(ctx.root.parent / f"{ctx.root.name}-person.png")
    ctx.expect(before == "true theirs", f"a step to undo: {before}")
    for asked in ([], ["--around"]):
        ctx.rbx("sc", "--look-at", "Workspace.Theirs", *asked, "-o", picture, timeout=180)
        ctx.expect(ctx.luau(step) == before, f"sc --look-at {' '.join(asked)}: {ctx.luau(step)}, before {before}")


def a_test_gives_the_script_back(ctx: Context):
    """PERS-003: after a test that an agent ends, starts again or that ends by itself, the script somebody
    was in is in front again, with the cursor where it was."""
    before = _begin(ctx)
    if HEADLESS:
        return
    if POINTER:
        # Behind another window Studio keeps the script in front by itself.
        work = OwnWork(ctx)
        _come(work, work.studio(edit_pid(ctx)))
    ctx.expect(_edit(ctx, FRONT) == "Util", "the script is in front before the test")

    def given_back(what: str):
        until = time.monotonic() + 10
        while _edit(ctx, FRONT) != "Util" and time.monotonic() < until:
            time.sleep(0.25)
        time.sleep(1)
        ctx.expect(_edit(ctx, FRONT) == "Util", f"{what}: in front is {_edit(ctx, FRONT)}")
        _same(ctx, before, _edit(ctx, HOW), what, "cursor", "lines", "selected", "camera")

    ctx.rbx("play", "-s", timeout=300)
    ctx.rbx("play", "-r", timeout=300)
    ctx.rbx("play", "-x", timeout=120)
    given_back("after the agent's stop")
    ctx.rbx("play", "-s", timeout=300)
    ctx.luau("task.delay(0.5, function() game:GetService('StudioTestService'):EndTest(true) end) return true", server=True)
    given_back("after a test that ended by itself")
    ctx.luau("game:GetService('ScriptEditorService'):FindScriptDocument(game.ReplicatedStorage.Shared.Util):CloseAsync() return true")
    ctx.rbx("play", "-s", timeout=300)
    ctx.rbx("play", "-x", timeout=120)
    time.sleep(3)
    ctx.expect(_edit(ctx, FRONT) == "the 3D view", "a script that was closed before the test stays closed")


def an_agent_leaves_the_users_play(ctx: Context):
    """PERS-004: a Play that somebody started in Studio goes on when an agent stops, restarts or tests in it, also
    with changed scripts; the agent can read in it, and ends it only where the user asked for that."""
    ctx.open_studio()
    agent = _env(ctx, CLAUDECODE="1")
    # A Play of the user's own takes the usual ports, which this row's background process may not have.
    ports = ",".join(map(str, ctx.rbx("dm", "status", timeout=60).get("bridgePorts")))
    ctx.luau(f"loadstring([[task.spawn(function() game:GetService('StudioTestService'):ExecutePlayModeAsync({{ __renium = {{ bridgePorts = {{ {ports} }} }} }}) end)]])() return true")
    try:
        players = lambda: ctx.rbx("l", "--server", "return #game.Players:GetPlayers()", ok=None, timeout=60).get("results")
        ctx.expect(_poll(ctx, lambda: players() == [1], 60, 0.5), f"their Play can be read: {players()}")
        ctx.luau("workspace:SetAttribute('Theirs', 7) return true", server=True)
        ctx.write("src/ServerScriptService/New.server.luau", "print('new')\n")
        for asked in (("play", "-x"), ("play", "-r"), ("play", "-s"), ("test", "--push", "src/ServerScriptService/New.server.luau", "--result", "return 1")):
            told = _run(ctx, *asked, env=agent, ok=None, timeout=120)
            ctx.expect("the user started this Play" in json.dumps(told.json).replace("The user", "the user"), f"{asked} says whose it is: {told.json}")
            read = _run(ctx, "l", "--server", "return workspace:GetAttribute('Theirs')", env=agent, timeout=60).get("results")
            ctx.expect(read == [7], f"the same Play runs after {asked}: {read}")
        _run(ctx, "play", "-x", "--users-play", env=agent, timeout=120)
        ctx.expect(ctx.rbx("play", "--probe", timeout=60).get("running") is not True, "ended where the user asked for it")
    finally:
        ctx.rbx("play", "-x", "--users-play", ok=None, timeout=120)


class Screen:
    """What a part of the screen shows, read again and again."""

    def __init__(self, left: int, top: int, right: int, bottom: int):
        self.left, self.top, self.size = left, top, (right - left, bottom - top)
        self.user, self.gdi = ctypes.WinDLL("user32"), ctypes.WinDLL("gdi32")
        for call in (self.user.GetDC, self.gdi.CreateCompatibleDC, self.gdi.CreateCompatibleBitmap, self.gdi.SelectObject):
            call.restype = ctypes.c_void_p
        self.screen = ctypes.c_void_p(self.user.GetDC(None))
        self.memory = ctypes.c_void_p(self.gdi.CreateCompatibleDC(self.screen))
        self.bitmap = ctypes.c_void_p(self.gdi.CreateCompatibleBitmap(self.screen, *self.size))
        self.gdi.SelectObject(self.memory, self.bitmap)

    def colors(self) -> list:
        """Its pixels as (blue, green, red)."""
        width, height = self.size
        self.gdi.BitBlt(self.memory, 0, 0, width, height, self.screen, self.left, self.top, 0x00CC0020)  # SRCCOPY
        # BITMAPINFOHEADER: 32 bits a pixel, the first row on top
        about = struct.pack("<IiiHHIIiiII", 40, width, -height, 1, 32, 0, 0, 0, 0, 0, 0)
        pixels = ctypes.create_string_buffer(width * height * 4)
        self.gdi.GetDIBits(self.memory, self.bitmap, 0, height, pixels, about, 0)
        raw = pixels.raw
        return [raw[at : at + 3] for at in range(0, len(raw) - 3, 4)]

    def close(self):
        self.gdi.DeleteDC(self.memory)
        self.gdi.DeleteObject(self.bitmap)
        self.user.ReleaseDC(None, self.screen)


def _has_hands() -> bool:
    if not HEADLESS and not POINTER:
        raise ScenarioSkip("uses the system's own pointer: RENIUM_SCENARIO_POINTER=1")
    return not HEADLESS


def _come(work, window) -> tuple:
    """Somebody brings this window to the front. Gives its place on the screen."""
    _hand(work.user, -1, window)
    in_front = _poll(work.ctx, lambda: work.user.GetForegroundWindow() == window, 5, 0.05)
    work.ctx.expect(in_front, "a hand brings a window to the front")
    time.sleep(0.5)
    area = wintypes.RECT()
    work.user.GetWindowRect(wintypes.HWND(window), ctypes.byref(area))
    return area.left, area.top, area.right - area.left, area.bottom - area.top


def the_window_keeps_their_view(ctx: Context):
    """PERS-005: Studio's window goes on showing the view of who works there in each of its frames while an agent
    takes pictures of something else."""
    ctx.open_studio()
    if not _has_hands():
        return
    ctx.luau("""local part = Instance.new("Part") part.Name = "Red" part.Anchored = true part.Size = Vector3.new(60, 60, 60)
part.Position = Vector3.new(0, 900, 0) part.Color = Color3.new(1, 0, 0) part.Material = Enum.Material.Neon part.Parent = workspace
workspace.CurrentCamera.CFrame = CFrame.lookAt(Vector3.new(0, 60, 0.1), Vector3.zero) return true""")
    picture = ctx.root.parent / f"{ctx.root.name}-person.png"
    with OwnWork(ctx) as work:
        left, top, width, height = _come(work, work.studio(edit_pid(ctx)))
        x, y = left + width * 2 // 5, top + height // 2
        view, over, seen = Screen(x - 8, y - 8, x + 8, y + 8), threading.Event(), []

        def look():
            while not over.is_set():
                seen.append(max(red - max(blue, green) for blue, green, red in view.colors()))

        watch = threading.Thread(target=look)
        watch.start()
        try:
            for asked in (["--look-at", "Workspace.Red"], ["--look-at", "Workspace.Red", "--around"], ["--look-at", "Workspace.Red", "--size", "800x600"]):
                seen.clear()
                ctx.rbx("sc", *asked, "-o", str(picture), timeout=180)
                time.sleep(0.3)
                ctx.expect(len(seen) > 10 and max(seen) < 100, f"sc {' '.join(asked)}: of {len(seen)} looks at the window {sum(red >= 100 for red in seen)} showed the agent's view")
        finally:
            over.set()
            watch.join()
            view.close()
            picture.unlink(missing_ok=True)


def panels_are_there_for_who_comes(ctx: Context):
    """PERS-006: a test starts without Studio's panels, in the open Studio and in a player's own window, and they are
    there soon once somebody comes to that window and moves the mouse; the test starts behind their own work."""
    ctx.open_studio()
    if not _has_hands():
        return
    with OwnWork(ctx) as work:
        studio = work.studio(edit_pid(ctx))
        left, top, width, height = _come(work, studio)
        explorer = Screen(left + width * 86 // 100, top + height * 20 // 100, left + width * 98 // 100, top + height * 50 // 100)

        def looks(window):
            left, top, width, height = _come(work, window)
            for step in range(4):
                _hand(work.user, 0, left + width * 2 // 5 + 9 * step, top + height // 2)
                time.sleep(0.05)

        try:
            before = len(set(explorer.colors()))
            if before < 12:
                raise ScenarioSkip("no panel stands on the right in this Studio")
            _come(work, work.window)
            ctx.rbx("play", "-s", timeout=300)
            looks(studio)
            shown = _poll(ctx, lambda: len(set(explorer.colors())) * 2 > before, 3, 0.1)
            ctx.expect(shown, f"the panel has {len(set(explorer.colors()))} colors after 3 s, {before} in Edit")
            ctx.rbx("play", "-x", timeout=120)
            _come(work, work.window)
            ctx.rbx("play", "-s", "-p", "2", timeout=300)
            test = _own_test_windows(ctx, ctx.rbx("cs", timeout=60))
            looks(work.studio(next(client["pid"] for client in test if client.get("role") == "play-client")))
            shown = _poll(ctx, lambda: len(set(explorer.colors())) > 100, 10, 0.1)
            ctx.expect(shown, f"the panels of a player's window have {len(set(explorer.colors()))} colors after 10 s")
        finally:
            explorer.close()
            ctx.rbx("play", "-x", ok=None, timeout=120)


TYPED = "somebody writes this line while an agent works"
RED = """local floor = workspace:FindFirstChild("Floor") or Instance.new("Part") floor.Name = "Floor" floor.Anchored = true
floor.Size = Vector3.new(200, 1, 200) floor.Position = Vector3.new(0, 499.5, 0) floor.Parent = workspace
local part = workspace:FindFirstChild("Red") or Instance.new("Part") part.Name = "Red" part.Anchored = true part.Size = Vector3.new(6, 6, 6)
part.Position = Vector3.new(0, 503, 0) part.Color = Color3.new(1, 0, 0) part.Material = Enum.Material.Neon part.Parent = workspace
local camera = workspace.CurrentCamera camera.CFrame, camera.Focus = CFrame.lookAt(Vector3.new(30, 525, 30), part.Position), CFrame.new(part.Position)
game.Selection:Set({}) game.ChangeHistoryService:SetWaypoint("red") return true"""
WHERE = "local at = workspace.Red.Position return { at.X, at.Y, at.Z }"


def _beside(ctx: Context, command, hand) -> int:
    """An agent runs `command` again and again while `hand` works. Gives how often."""
    over, ran, failed = threading.Event(), [], []

    def agent():
        try:
            while command and not over.is_set():
                ran.append(command(len(ran)))
        except Exception as error:
            failed.append(error)

    worker = threading.Thread(target=agent)
    worker.start()
    try:
        time.sleep(0.2)
        hand()
    finally:
        over.set()
        worker.join()
    if failed:
        raise failed[0]
    time.sleep(0.5)
    return len(ran)


def _push(ctx: Context, number: int):
    ctx.write("src/ReplicatedStorage/Shared/Other.luau", f"return {number}\n")
    ctx.rbx("ps", "--yes", timeout=120)


def typing_arrives_whole(ctx: Context):
    """PERS-007: what somebody types into a script arrives whole while an agent opens menus and panels and pushes."""
    _begin(ctx)
    if not _has_hands():
        return
    menu = lambda _: ctx.rbx("sp", "File", timeout=60)
    agents = [
        ("nobody", None),
        ("sp Explorer", lambda _: ctx.rbx("sp", "Explorer", timeout=60)),
        ("ps", lambda number: _push(ctx, number)),
        # A menu takes the focus at another letter each time.
        *[("sp File", menu)] * 3,
    ]
    document = "game:GetService('ScriptEditorService'):FindScriptDocument(game.ReplicatedStorage.Shared.Util)"
    with OwnWork(ctx) as work:
        left, top, width, height = _come(work, work.studio(edit_pid(ctx)))

        def types():
            for letter in TYPED.upper().encode():
                _hand(work.user, -3, letter, letter | 256)
                time.sleep(0.05)

        for name, command in agents:
            for move in ((0, left + width * 2 // 5, top + height // 2), (2,), (4,)):
                _hand(work.user, *move)
                time.sleep(0.05)
            ctx.luau(f"{document}:ForceSetSelectionAsync(40, 1, 40, 1) return true")
            _beside(ctx, command, types)
            line = ctx.luau(f"return {document}:GetLine(40)")
            ctx.expect(line == TYPED + LINES[39], f"typed beside {name}: {line}")
            ctx.luau(f"{document}:EditTextAsync('', 40, 1, 40, {len(TYPED) + 1}) return true")


def a_drag_goes_where_they_drag(ctx: Context):
    """PERS-008: a part that somebody drags goes where they drag it, in one step to undo, while an agent pushes and
    takes pictures."""
    ctx.open_studio()
    if not _has_hands():
        return
    picture = ctx.root.parent / f"{ctx.root.name}-person.png"
    agents = {
        "nobody": None,
        "ps": lambda number: _push(ctx, number),
        "sc --look-at": lambda _: ctx.rbx("sc", "--look-at", "Workspace.Red", "-o", str(picture), timeout=60),
    }
    with OwnWork(ctx) as work:
        left, top, width, height = _come(work, work.studio(edit_pid(ctx)))
        window = Screen(left, top, left + width, top + height)
        try:
            for name, command in agents.items():
                ctx.luau(RED)
                time.sleep(1)
                reds = [red - max(blue, green) for blue, green, red in window.colors()]
                red = [at for at, much in enumerate(reds) if much > 150]
                ctx.expect(len(red) > 50, f"the red part is in their view: {len(red)} pixels, the reddest {max(reds)}, in front is {ctx.luau(FRONT)}")
                y, x = divmod(red[len(red) // 2], width)
                begun = ctx.luau(WHERE)

                def drags():
                    _hand(work.user, 0, left + x, top + y)
                    time.sleep(0.1)
                    _hand(work.user, 2)
                    for step in range(40):
                        _hand(work.user, 0, left + x + 4 * step, top + y + step)
                        time.sleep(0.04)
                    _hand(work.user, 4)

                _beside(ctx, command, drags)
                dragged = ctx.luau(WHERE)
                ctx.expect(dragged != begun, f"dragged beside {name}: it stands at {dragged}")
                _hand(work.user, -3, 0x11, ord("Z"), ord("Z") | 256, 0x11 | 256)  # Ctrl+Z
                ctx.expect(_poll(ctx, lambda: ctx.luau(WHERE) == begun, 3, 0.2), f"one step undoes the drag beside {name}: {begun}, {dragged}, {ctx.luau(WHERE)}")
        finally:
            window.close()
            picture.unlink(missing_ok=True)


# Whether Studio takes the place for changed since it was saved: Renium's helper tells it as an error.
MARK = """local history = game.ChangeHistoryService
local _, mark = pcall(history.FinishRecording, history, "__ReniumMark:ask", Enum.FinishRecordingOperation.Cancel) return mark"""


def a_saved_place_stays_saved(ctx: Context):
    """PERS-010: an agent that only looks leaves a saved place saved, so that Studio does not ask to save it when
    somebody closes it, and what they changed stays to be saved."""
    ctx.open_studio()
    picture = str(ctx.root.parent / f"{ctx.root.name}-person.png")
    ctx.luau("""local part = Instance.new("Part") part.Name = "Mine" part.Anchored = true part.Position = Vector3.new(0, 503, 0) part.Parent = workspace
local stored = part:Clone() stored.Name = "Stored" stored.Parent = game.ReplicatedStorage
local rig = game.Players:CreateHumanoidModelFromDescription(Instance.new("HumanoidDescription"), Enum.HumanoidRigType.R15)
rig.Name = "Rig" rig:PivotTo(CFrame.new(20, 503, 0)) rig.Parent = workspace
local clip, frame = Instance.new("KeyframeSequence"), Instance.new("Keyframe") clip.Name = "Wave" frame.Time = 1
local root, torso = Instance.new("Pose"), Instance.new("Pose") root.Name, torso.Name = "HumanoidRootPart", "LowerTorso"
torso.CFrame = CFrame.Angles(0, 1, 0) torso.Parent = root root.Parent = frame frame.Parent = clip clip.Parent = game.ReplicatedStorage return true""")
    looks = {
        "sc --look-at": ["sc", "--look-at", "Workspace.Mine"],
        "sc --around": ["sc", "--look-at", "Workspace.Mine", "--around"],
        "sc of a stored part": ["sc", "--look-at", "ReplicatedStorage.Stored"],
        "sc --no-ui": ["sc", "--no-ui"],
        "sc --play": ["sc", "--look-at", "Workspace.Rig", "--play", "ReplicatedStorage.Wave"],
    }
    ctx.rbx("save", timeout=120)
    for name, asked in looks.items():
        ctx.rbx(*asked, "-o", picture, timeout=180)
        ctx.expect(ctx.luau(MARK) == "saved", f"after {name} the place is {ctx.luau(MARK)}")
    ctx.luau("workspace.Mine.Transparency = 0.5 return true")
    ctx.rbx(*looks["sc --around"], "-o", picture, timeout=180)
    ctx.expect(ctx.luau(MARK) == "changed", f"after a change of theirs and a picture the place is {ctx.luau(MARK)}")


def a_test_that_ends_types_nothing(ctx: Context):
    """PERS-011: somebody plays in an agent's test as it ends: what they hold is not typed into the script that was in
    front before. Where only the agent pressed keys that script is in front again."""
    _begin(ctx)
    if not _has_hands():
        return
    util = "game.ReplicatedStorage.Shared.Util"
    text = lambda: ctx.luau(f"return game:GetService('ScriptEditorService'):FindScriptDocument({util}):GetLine(40)")
    with OwnWork(ctx) as work:
        studio = work.studio(edit_pid(ctx))
        _come(work, studio)
        ctx.rbx("play", "-s", timeout=300)
        try:
            left, top, width, height = _come(work, studio)
            for move in ((0, left + width * 2 // 5, top + height // 2), (2,), (4,)):
                _hand(work.user, *move)
                time.sleep(0.05)
            over = threading.Event()

            def plays():
                while not over.wait(0.03):
                    _hand(work.user, -3, 87)
                _hand(work.user, -3, 87 | 256)

            hand = threading.Thread(target=plays)
            hand.start()
            try:
                time.sleep(0.5)
                ctx.rbx("play", "-x", timeout=120)
                time.sleep(3)
            finally:
                over.set()
                hand.join()
            ctx.expect(text() == LINES[39], f"typed as the test ended: {text()[:80]}")
            ctx.expect(_edit(ctx, FRONT) == "the 3D view", f"who plays stays in the 3D view: {_edit(ctx, FRONT)}")
            ctx.luau(f"game:GetService('ScriptEditorService'):OpenScriptDocumentAsync({util}) return true")
            ctx.expect(_poll(ctx, lambda: _edit(ctx, FRONT) == "Util", 5, 0.25), "the script is in front again")
            ctx.rbx("play", "-s", timeout=300)
            ctx.rbx("inp", "-p", "1", "key", "W", "click", "300,200", timeout=60)
            ctx.rbx("play", "-x", timeout=120)
            ctx.expect(_poll(ctx, lambda: _edit(ctx, FRONT) == "Util", 10, 0.25), f"in front after the agent's keys: {_edit(ctx, FRONT)}")
        finally:
            ctx.rbx("play", "-x", ok=None, timeout=120)


SCENARIOS = [
    Scenario("PERS-001", "pushes leave who works in Studio", "small", pushes_leave_who_works_in_studio),
    Scenario("PERS-002", "pictures leave the view", "small", pictures_leave_the_view),
    Scenario("PERS-003", "a test gives the script in front back", "small", a_test_gives_the_script_back, exclusive="hands"),
    Scenario("PERS-004", "an agent leaves the user's Play", "small", an_agent_leaves_the_users_play),
    Scenario("PERS-005", "the window keeps their view", "small", the_window_keeps_their_view, platforms=("nt",), exclusive="hands"),
    Scenario("PERS-006", "panels are there for who comes", "small", panels_are_there_for_who_comes, platforms=("nt",), exclusive="hands"),
    Scenario("PERS-007", "typing arrives whole beside agents", "small", typing_arrives_whole, platforms=("nt",), exclusive="hands"),
    Scenario("PERS-008", "a drag goes where they drag", "small", a_drag_goes_where_they_drag, platforms=("nt",), exclusive="hands"),
    Scenario("PERS-009", "first pictures leave the undo", "small", first_pictures_leave_the_undo),
    Scenario("PERS-010", "a saved place stays saved", "small", a_saved_place_stays_saved),
    Scenario("PERS-011", "a test that ends types nothing", "small", a_test_that_ends_types_nothing, platforms=("nt",), exclusive="hands"),
]
