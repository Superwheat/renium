"""Drives one Studio through Renium for the checks. The agents never see this file."""
import ctypes
import json
import os
import subprocess
import time
from ctypes import wintypes
from pathlib import Path

import psutil

NO_WINDOW = 0x08000000
# A published test experience of your own, whose saves the local places use, and the id of the user signed in to Studio.
UNIVERSE, PLACE, USER = (int(os.environ[f"BENCH_{name}"]) for name in ("UNIVERSE", "PLACE", "USER"))
RBX = os.environ.get("BENCH_RBX", "rbx")

SERVER_LIB = r"""
local Players = game:GetService("Players")
local function me(n) return Players:GetPlayers()[n or 1] end
local function stat(p, word)
	local ls = p:FindFirstChild("leaderstats")
	for _, v in (if ls then ls:GetChildren() else {}) do
		if v:IsA("ValueBase") and v.Name:lower():find(word) then return v end
	end
	return nil
end
local function root(p) return p.Character and p.Character:FindFirstChild("HumanoidRootPart") end
local function isCharacter(inst)
	for _, p in Players:GetPlayers() do
		if p.Character and (inst == p.Character or inst:IsDescendantOf(p.Character)) then return true end
	end
	return false
end
local function pathOf(inst) return inst:GetFullName() end
"""

CLIENT_LIB = r"""
local player = game:GetService("Players").LocalPlayer
local gui = player:WaitForChild("PlayerGui")
-- The whole screen and where its corner lies for GUI positions: the top bar shifts them down, a notch shifts them right.
-- The camera's ViewportSize leaves the notch out, so it is not the screen.
local probe = Instance.new("ScreenGui")
probe.ScreenInsets = Enum.ScreenInsets.None
probe.ResetOnSpawn = false
local corner = Instance.new("Frame")
corner.BackgroundTransparency = 1
corner.Size = UDim2.fromScale(1, 1)
corner.Parent = probe
probe.Parent = gui
game:GetService("RunService").RenderStepped:Wait()
task.wait()
local inset, screen = -corner.AbsolutePosition, corner.AbsoluteSize
probe:Destroy()
local function shown(obj)
	local at = obj
	while at and at ~= gui do
		if at:IsA("GuiObject") and not at.Visible then return false end
		if at:IsA("LayerCollector") and not at.Enabled then return false end
		at = at.Parent
	end
	return at == gui and obj.AbsoluteSize.X > 1 and obj.AbsoluteSize.Y > 1
end
local function rect(obj)
	local a = obj.AbsolutePosition + inset
	local board = obj:FindFirstAncestorWhichIsA("BillboardGui")
	local on = board and (board.Adornee or board.Parent)
	if on and (on:IsA("PVInstance") or on:IsA("Attachment")) then
		-- Positions inside a floating GUI count from its own corner, so its place on screen comes from the camera.
		local cam = workspace.CurrentCamera
		-- The offset "in world space" turns with the thing it hangs on: a head that is tilted carries its button to the side.
		local box, size
		if on:IsA("Attachment") then box, size = on.WorldCFrame, Vector3.zero elseif on:IsA("BasePart") then box, size = on.CFrame, on.Size else box, size = on:GetBoundingBox() end
		local seen = cam.CFrame:ToObjectSpace(box)
		local extents = (seen.XVector * size.X):Abs() + (seen.YVector * size.Y):Abs() + (seen.ZVector * size.Z):Abs()
		local spot = box * (board.StudsOffsetWorldSpace + board.ExtentsOffsetWorldSpace * size / 2) + cam.CFrame:VectorToWorldSpace(board.StudsOffset + board.ExtentsOffset * extents / 2)
		local v = cam:WorldToViewportPoint(spot)
		a = Vector2.new(v.X, v.Y) + board.AbsoluteSize * Vector2.new(board.SizeOffset.X - 0.5, -board.SizeOffset.Y - 0.5) + obj.AbsolutePosition
	end
	return a.X, a.Y, a.X + obj.AbsoluteSize.X, a.Y + obj.AbsoluteSize.Y
end
local function textOf(obj)
	if obj:IsA("TextLabel") or obj:IsA("TextButton") or obj:IsA("TextBox") then
		return (obj.ContentText ~= "" and obj.ContentText or obj.Text)
	end
	return ""
end
local function pathOf(obj)
	local names = {}
	local at = obj
	while at and at ~= gui do table.insert(names, 1, at.Name) at = at.Parent end
	return names
end
local function centre(obj) local a, b, c, d = rect(obj) return (a + c) / 2, (b + d) / 2 end
local function words(obj)
	local out = { textOf(obj) }
	for _, d in obj:GetDescendants() do if d:IsA("GuiObject") and shown(d) then local t = textOf(d) if t ~= "" then table.insert(out, t) end end end
	return table.concat(out, " | "):lower()
end
"""


def roomy(place):
    """Gives the test players' windows of this place a normal size, behind everything else. Returns the old sizes."""
    user = ctypes.windll.user32
    user.SetThreadDpiAwarenessContext(ctypes.c_void_p(-4))
    pids = set()
    for p in psutil.process_iter(["name", "cmdline"]):
        line = " ".join(p.info["cmdline"] or ()) if p.info["name"] == "RobloxStudioBeta.exe" else ""
        if "StartClient" in line and place.as_posix().lower() in line.replace("\\", "/").lower():
            pids.add(p.pid)
    old = {}

    @ctypes.WINFUNCTYPE(ctypes.c_bool, wintypes.HWND, wintypes.LPARAM)
    def each(window, _):
        pid = wintypes.DWORD()
        user.GetWindowThreadProcessId(window, ctypes.byref(pid))
        box = wintypes.RECT()
        user.GetWindowRect(window, ctypes.byref(box))
        size = (box.right - box.left, box.bottom - box.top)
        if pid.value in pids and user.IsWindowVisible(window) and not user.GetWindow(window, 4) and min(size) > 300:
            old[window] = size
        return True

    user.EnumWindows(each, 0)
    restore(dict.fromkeys(old, (1700, 1150)))
    return old


def restore(sizes):
    for window, (width, height) in sizes.items():
        ctypes.windll.user32.SetWindowPos(window, None, 0, 0, width, height, 0x0002 | 0x0004 | 0x0010)


class Studio:
    def __init__(self, folder, place, daemon):
        self.folder, self.place, self.daemon = Path(folder), Path(place), daemon
        self.folder.mkdir(parents=True, exist_ok=True)
        project = self.folder / "renium.project.jsonc"
        if not project.exists():
            project.write_text('{\n  "schemaVersion": 1\n}\n', encoding="utf-8")
        self.log = []
        self.sizes = {}

    def rbx(self, *args, stdin=None, timeout=60, raw=False):
        env = {k: v for k, v in os.environ.items() if not k.startswith(("CLAUDE", "RENIUM"))}
        env.update(RENIUM_DAEMON_NAME=self.daemon, RENIUM_PLACE=self.place.as_posix())
        done = subprocess.run([RBX, *map(str, args)], cwd=self.folder, env=env, input=stdin, capture_output=True, text=True,
                              encoding="utf-8", errors="replace", timeout=timeout, creationflags=NO_WINDOW)
        self.log.append((args[:3], done.stdout[-1500:], done.stderr[-500:]))
        text = done.stdout.strip()
        if raw:
            return done.returncode, text, done.stderr.strip()
        if done.returncode:
            raise RuntimeError(f"rbx {' '.join(map(str, args[:3]))}: {(text + done.stderr)[-500:]}")
        try:
            return json.JSONDecoder().raw_decode(text)[0]
        except ValueError:
            return text

    def open(self):
        self.rbx("so", self.place, timeout=240)
        self.rbx("cs", "--wait", "60", timeout=70)
        self.connect_saves()

    def connect_saves(self):
        """Gives a local file the test experience's DataStores."""
        got = self.edit(f"game:SetUniverseId({UNIVERSE}) game:SetPlaceId({PLACE}) return game.GameId")
        if got != UNIVERSE:
            raise RuntimeError(f"Studio did not take the test experience: {got}")

    def close(self, save=True):
        done = self.rbx("sx", "--save" if save else "--terminate", timeout=90)
        self.rbx("dm", "stop", self.daemon, raw=True)
        return done

    def luau(self, where, code, timeout):
        # The leading @ keeps Renium from reprinting the answer as a compact table.
        wrapped = f"local function main(...)\n{code}\nend\nreturn '@' .. game:GetService('HttpService'):JSONEncode({{ value = main() }})"
        _, text, err = done = self.rbx("l", *where, "-t", timeout, "-", stdin=wrapped, timeout=timeout + 15, raw=True)
        if done[0] or "@" not in text:
            raise RuntimeError(f"rbx l failed: {(text + err)[-500:]}")
        got = json.JSONDecoder().raw_decode(text[text.index("@") + 1:])[0]
        return got.get("value") if isinstance(got, dict) else None

    def edit(self, code, timeout=30):
        return self.luau(["--edit"], code, timeout)

    def server(self, code, timeout=30):
        return self.luau(["--server"], SERVER_LIB + code, timeout)

    def client(self, code, n=1, timeout=30):
        return self.luau(["-p", n], CLIENT_LIB + code, timeout)

    def roles(self):
        return [c["role"] for c in self.rbx("cs")["clients"]]

    def play(self, players=None, device=None, orientation="landscape", ready=None):
        args = ["play", "-s"]
        if players:
            args += ["--players", players]
        if device:
            args += ["--device", device]
            if device != "off" and orientation:
                args += ["--orientation", orientation]
        for tries in (1, 2):
            code, text, err = self.rbx(*args, timeout=150, raw=True)
            if code == 0:
                break
            self.rbx("play", "-x", raw=True)
            time.sleep(3)
        else:
            raise RuntimeError(f"Play did not start twice: {(text + err)[-500:]}")
        want = players or 1
        here = "(p.Character and p.Character:FindFirstChild('HumanoidRootPart') and p.Character:FindFirstChildOfClass('Humanoid'))"
        self.rbx("wait", "--tolerant", "-t", 40, "--server",
                 f"(function() local ps = game.Players:GetPlayers() if #ps < {want} then return false end for _, p in ps do if not {here} then return false end end return true end)()", timeout=60)
        if players:
            self.sizes = roomy(self.place)
            time.sleep(1)
        if ready:
            self.rbx("wait", "--tolerant", "-t", 15, "--server", ready, timeout=30, raw=True)

    def stop(self):
        """Ends Play the way Studio does, so the game's own saving on leave always runs."""
        restore(self.sizes)
        self.sizes = {}
        if "play-server" not in self.roles():
            self.rbx("play", "-x", raw=True)
            return
        self.server('task.delay(0.1, function() game:GetService("StudioTestService"):EndTest(true) end) return true')
        for _ in range(140):
            time.sleep(0.3)
            if self.roles() == ["edit"]:
                break
        self.rbx("play", "-x", raw=True)

    def click(self, target, n=1, **kw):
        """target: a list of names under PlayerGui, or an (x, y) point."""
        where = json.dumps(target) if isinstance(target, list) else f"{int(target[0])},{int(target[1])}"
        return self.rbx("inp", "-p", n, "click", where, raw=True, **kw)

    def key(self, *actions, n=1):
        return self.rbx("inp", "-p", n, *actions, raw=True)

    def shot(self, file, n=1):
        return self.rbx("sc", "-p", n, file, raw=True)

    def errors(self):
        code, text, _ = self.rbx("co", "--server", "--level", "error", "-n", 20, raw=True)
        code2, text2, _ = self.rbx("co", "--client", "-p", 1, "--level", "error", "-n", 20, raw=True)
        return [line for line in (text + "\n" + text2).splitlines() if line.strip() and "nextSeq" not in line][:20]
