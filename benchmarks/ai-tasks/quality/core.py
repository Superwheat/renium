"""One finished game in one Studio: opened as a copy, with empty saves of its own, played, looked at."""
import importlib
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
sys.path.insert(0, str(HERE))
Studio = importlib.import_module(os.environ.get("BENCH_DRIVER", "studio")).Studio
Studio.connect_saves = lambda self: None  # the test store takes the place of an experience of one's own
LUAU = HERE / "luau"
PC = "HD 1080"
SCREEN = (LUAU / "screen.luau").read_text(encoding="utf-8").replace('local player = game:GetService("Players").LocalPlayer\nlocal gui = player:WaitForChild("PlayerGui")\n', "")
LOGS = Path(os.environ["LOCALAPPDATA"]) / "Roblox/logs" if os.name == "nt" else Path.home() / "Library/Logs/Roblox"
if sys.platform == "linux":  # Studio runs in Vinegar there
    LOGS = Path.home() / ".var/app/org.vinegarhq.Vinegar/data/vinegar/appdata/Roblox/logs"
LOGS = Path(os.environ.get("BENCH_LOGS", LOGS))


# Notes every time the game stood still for longer than a third of a second: where a computer is busy, a clock in the game measures that and not the game.
PULSE = r"""
local H, log, was = game:GetService("HttpService"), {}, workspace:GetServerTimeNow()
HOLDER:SetAttribute("QualityStill", "[]")
game:GetService("RunService").Heartbeat:Connect(function()
	local now = workspace:GetServerTimeNow()
	if now - was > 0.35 then
		table.insert(log, { math.round(was * 100) / 100, math.round((now - was) * 100) / 100 })
		HOLDER:SetAttribute("QualityStill", H:JSONEncode(log))
	end
	was = now
end)
return true
"""


# Pictures leave out floating labels and buttons that are always on top. For the moment of a picture they stand right before the camera instead,
# at the same spot of the picture and in the same size, so nothing covers them. Returns how many there are.
TOP = r"""
local eye, n = EYE or workspace.CurrentCamera.CFrame, 0
for _, root in { gui, workspace } do
	for _, b in root:GetDescendants() do
		local on = b:IsA("BillboardGui") and b.Enabled and b.AlwaysOnTop and (b.Adornee or b.Parent)
		if not on or not (on:IsA("PVInstance") or on:IsA("Attachment")) or not on:IsDescendantOf(workspace) then continue end
		local box, size
		if on:IsA("Model") then box, size = on:GetBoundingBox() elseif on:IsA("Attachment") then box, size = on.WorldCFrame, Vector3.zero else box, size = on.CFrame, on.Size end
		local seen = eye:ToObjectSpace(box)
		local extents = (seen.XVector * size.X):Abs() + (seen.YVector * size.Y):Abs() + (seen.ZVector * size.Z):Abs()
		local spot = box * (b.StudsOffsetWorldSpace + b.ExtentsOffsetWorldSpace * size / 2) + eye:VectorToWorldSpace(b.StudsOffset + b.ExtentsOffset * extents / 2)
		local deep = -eye:PointToObjectSpace(spot).Z
		if deep < 1 then continue end
		local near = eye.Position + (spot - eye.Position) / deep
		for _, name in { "Size", "StudsOffset", "StudsOffsetWorldSpace", "ExtentsOffset", "ExtentsOffsetWorldSpace" } do b:SetAttribute("QualityOld" .. name, (b :: any)[name]) end
		local held, still = Instance.new("ObjectValue"), Instance.new("Attachment")
		held.Name, held.Value, held.Parent = "QualityOldAdornee", b.Adornee, b
		still.Name, still.Parent = "QualityStill", workspace.Terrain
		still.WorldPosition = near
		b.Size = UDim2.new(b.Size.X.Scale / deep, b.Size.X.Offset, b.Size.Y.Scale / deep, b.Size.Y.Offset)
		b.StudsOffset, b.StudsOffsetWorldSpace, b.ExtentsOffset, b.ExtentsOffsetWorldSpace = Vector3.zero, Vector3.zero, Vector3.zero, Vector3.zero
		b.Adornee = still
		b.AlwaysOnTop = false
		n += 1
	end
end
return n
"""
TOP_BACK = r"""
for _, root in { gui, workspace } do
	for _, b in root:GetDescendants() do
		if b:IsA("BillboardGui") and b:GetAttribute("QualityOldSize") then
			for _, name in { "Size", "StudsOffset", "StudsOffsetWorldSpace", "ExtentsOffset", "ExtentsOffsetWorldSpace" } do (b :: any)[name] = b:GetAttribute("QualityOld" .. name) b:SetAttribute("QualityOld" .. name, nil) end
			b.Adornee = b.QualityOldAdornee.Value
			b.QualityOldAdornee:Destroy()
			b.AlwaysOnTop = true
		end
	end
end
for _, d in workspace.Terrain:GetChildren() do if d.Name == "QualityStill" then d:Destroy() end end
return true
"""


def lua(value):
    """A Python value as a Luau expression."""
    text = json.dumps(json.dumps(value))
    return f"game:GetService('HttpService'):JSONDecode({text})"


class Impossible(Exception):
    """The game itself does not let a player get any further, although the script's click arrived. Everything after it counts 0."""


class Game:
    def __init__(self, file, out):
        self.file, self.out = Path(file), Path(out)
        self.out.mkdir(parents=True, exist_ok=True)
        work = self.out / "work"
        work.mkdir(exist_ok=True)
        self.s = Studio(work, work / "game.rbxl", "quality")
        self.saves, self.still, self.playing = {}, [], False

    def open(self):
        """Opens a copy of the game and gives it the test store."""
        self.s.place.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(self.file, self.s.place)
        self.s.open()
        source = json.dumps((LUAU / "TestStore.luau").read_text(encoding="utf-8"))
        done = self.s.edit("local STORE_SOURCE = " + lua(json.loads(source)) + "\n" + (LUAU / "prepare.luau").read_text(encoding="utf-8"))
        if done["left"]:
            raise RuntimeError(f"scripts reach the saves in a way the test store does not know: {done['left']}")
        damage = self.file.with_suffix(".luau")
        if damage.exists():  # only control games have one: known faults the checks have to notice
            self.s.edit(damage.read_text(encoding="utf-8"))
        return done

    def start(self, players=None, device=PC, orientation="landscape", ready=None, wait=1.5):
        held = json.dumps(self.saves) if self.saves else ""
        self.run = f"{time.time():.3f}"
        self.s.edit(f"local store = game.ServerStorage.TestStore store.Held.Value = {lua([held])}[1] store:SetAttribute('Run', '{self.run}') return true")
        self.s.play(players=players, device=device, orientation=orientation, ready=ready)
        self.playing = True
        if device:  # the same size for the game, drawn as large as the window
            self.s.rbx("dev", "set", device, "--scaling", "fit", *(("--orientation", orientation) if device != PC else ()), raw=True)
        time.sleep(wait)
        self.players = players or 1
        self.server(PULSE.replace("HOLDER", "workspace"))
        for n in range(1, self.players + 1):
            self.client(PULSE.replace("HOLDER", "player"), n)

    def stood_still(self):
        """Since the start: when the server or a player's window stood still, and for how many seconds."""
        found = {}
        for who in ["server", *range(1, self.players + 1)]:
            try:
                text = self.server('return workspace:GetAttribute("QualityStill")') if who == "server" else self.client('return player:GetAttribute("QualityStill")', who)
                if json.loads(text or "[]"):
                    found[str(who)] = json.loads(text)
            except (RuntimeError, subprocess.TimeoutExpired):
                pass  # that player has left, or the test ended itself
        return found

    def stop(self):
        """Ends Play as Studio does (the game's own saving runs) and takes over what the game saved."""
        if self.playing:
            self.still.append(self.stood_still())
            self.collect()
            self.s.stop()
            self.playing = False
            time.sleep(0.5)  # for the last lines of the log
        self.collect()

    def collect(self):
        """What this start wrote stands in Studio's own log, also what it wrote while it shut down."""
        writes = {}
        for file in LOGS.glob("*.log"):
            if file.stat().st_mtime > float(self.run) - 1:
                for line in file.read_text(encoding="utf-8", errors="replace").splitlines():
                    if "TESTSTORE {" in line and self.run in line:
                        row = json.loads(line[line.index("TESTSTORE {") + 10:])
                        writes[row["n"]] = row
        for _, row in sorted(writes.items()):
            store = self.saves.setdefault(row["s"], {})
            if row["gone"]:
                store.pop(row["k"], None)
            else:
                store[row["k"]] = row["v"]
        return self.saves

    def close(self):
        self.s.close(save=False)

    def shot(self, name, *args, n=1):
        """A picture for the panel, always of the same moment and size."""
        file = self.out / f"{name}.png"
        file.unlink(missing_ok=True)
        told = dict(zip(args, args[1:]))
        eye = f"CFrame.lookAt(Vector3.new({told['--from']}), Vector3.new({told['--look-at']}))" if "--from" in told else "nil"
        moved = self.client(TOP.replace("EYE", eye), n)
        code, text, err = self.s.rbx("sc", "-p", n, "-o", file, *args, raw=True, timeout=60)
        if moved:
            self.client(TOP_BACK, n)
        if not file.exists():
            raise RuntimeError(f"no picture {name}: {(text + err)[-300:]}")
        return file

    def film(self, name, *actions, n=1):
        """What a real click or key does, as moments side by side."""
        code, text, err = self.s.rbx("inp", "-p", n, *actions, raw=True, timeout=60)
        sheets = [Path(x) for x in re.findall(r'"([^"]+\.png)"', text.replace("\\\\", "/")) if Path(x).exists()]
        if code or not sheets:
            raise RuntimeError(f"no film {name}: {(text + err)[-300:]}")
        shutil.copyfile(sheets[0], self.out / f"{name}.png")

    def screen(self, name, n=1):
        """Keeps what is on client n's screen right now, to be drawn and photographed later (luau/screen.luau)."""
        size = self.s.client(SCREEN + f"return take({json.dumps(name)})", n)
        return name, n, size

    def fetch(self, taken):
        name, n, size = taken
        text = ""
        while len(text) < size:  # an answer of a Studio is cut after 8,000 letters
            text += self.s.client(f"return gui[{json.dumps('QualityScreen ' + name)}].Value:sub({len(text) + 1}, {len(text) + 4000})", n)
        return text

    def draw(self, text):
        """Puts a kept screen on client 1's screen."""
        self.s.client("local held = Instance.new('StringValue') held.Name = 'QualityDraw' if gui:FindFirstChild('QualityDraw') then gui.QualityDraw:Destroy() end held.Parent = gui return true")
        for i in range(0, len(text), 20_000):
            self.s.client(f"gui.QualityDraw.Value ..= {lua([text[i:i + 20_000]])}[1] return true")
        return self.s.client(SCREEN + "return draw(gui.QualityDraw.Value)")

    def edit(self, code, **kw):
        return self.s.edit(code, **kw)

    def server(self, code, **kw):
        return self.s.server(code, **kw)

    def client(self, code, n=1, **kw):
        return self.s.client(code, n, **kw)
