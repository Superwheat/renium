"""Sword."""
import json
import time

from checks import DUMMY
from core import Impossible
from play_coins import far, share, three

TOOLS = 'local n = 0 for _, h in { P.Backpack, P.Character } do for _, t in h:GetChildren() do if t:IsA("Tool") then n += 1 end end end return n'

# Notes every loss of health with the time both sides share.
HITS = r"""
local H = game:GetService("HttpService")
local log = {}
workspace:SetAttribute("QualityHits", "[]")
local function watch(h, who)
	local was = h.Health
	h.HealthChanged:Connect(function(now)
		if now < was - 0.01 then
			table.insert(log, { at = workspace:GetServerTimeNow(), lost = math.round((was - now) * 100) / 100, who = who, left = now })
			workspace:SetAttribute("QualityHits", H:JSONEncode(log))
		end
		was = now
	end)
end
local known = {}
local function look()
	for _, h in workspace:GetDescendants() do
		if h:IsA("Humanoid") and not known[h] then known[h] = true watch(h, h.Parent.Name) end
	end
end
look()
workspace.DescendantAdded:Connect(function(d) if d:IsA("Humanoid") then task.defer(look) end end)
return true
"""
CLEAR = 'workspace:SetAttribute("QualityFrom", workspace:GetServerTimeNow()) return workspace:GetServerTimeNow()'

CLICKS = r"""
local H, log = game:GetService("HttpService"), {}
game:GetService("UserInputService").InputBegan:Connect(function(i)
	if i.UserInputType == Enum.UserInputType.MouseButton1 or i.UserInputType == Enum.UserInputType.Touch then
		table.insert(log, workspace:GetServerTimeNow())
		player:SetAttribute("QualityClicks", H:JSONEncode(log))
	end
end)
return true
"""

# Hands every message a client sent back to that client. The probe is a message of this script's own: without its echo the recorder does not work.
RECORD = r"""
local RS = game:GetService("ReplicatedStorage")
local back, probe = Instance.new("RemoteEvent"), Instance.new("RemoteEvent")
back.Name, probe.Name = "QualityReplay", "QualityProbe"
back.Parent, probe.Parent = RS, RS
local heard = {}
local function listen(e)
	if e:IsA("BaseRemoteEvent") and e ~= back then
		if not e:IsDescendantOf(RS:FindFirstChild("DefaultChatSystemChatEvents") or e) then table.insert(heard, e.Name) end
		e.OnServerEvent:Connect(function(p, ...) back:FireClient(p, e, select("#", ...), ...) end)
	end
end
for _, s in { workspace, RS, Players, game:GetService("StarterPack") } do
	for _, d in s:GetDescendants() do listen(d) end
	s.DescendantAdded:Connect(listen)
end
return heard
"""
# A client that cheats: it keeps what the sword really sent and sends it again when told to.
KEEP = r"""
local kept, order = {}, {}
game:GetService("ReplicatedStorage"):WaitForChild("QualityReplay").OnClientEvent:Connect(function(e, n, ...)
	if e.Name == "QualityProbe" then player:SetAttribute("QualityHeard", n == 2 and (...) == "probe") return end
	local first = ...
	local key = e:GetFullName() .. (if type(first) == "string" then " " .. first else "")
	if not kept[key] then table.insert(order, key) end
	kept[key] = { e, n, ... }
	player:SetAttribute("QualityKept", table.concat(order, ", "))
end)
"""
CHEAT = KEEP + r"""
player:GetAttributeChangedSignal("QualityCheat"):Connect(function()
	for _ = 1, 20 do
		local tool = player.Character and player.Character:FindFirstChildOfClass("Tool")
		if tool then tool:Activate() end
		for _, key in order do local k = kept[key] pcall(function() k[1]:FireServer(table.unpack(k, 3, k[2] + 2)) end) end
		task.wait(0.045)
	end
end)
return true
"""


def forge(names):
    """A client that cheats: sends each kept message three times more, with other names in it (QualityLies: how many had one)."""
    table = "{ " + ", ".join(f"[{json.dumps(a)}] = {json.dumps(b)}" for a, b in names.items()) + " }"
    return KEEP + "local NAMES = " + table + r"""
local function change(v)
	if type(v) == "string" and NAMES[v] then return NAMES[v], true end
	if type(v) ~= "table" then return v, false end
	local out, hit = {}, false
	for k, x in v do local y, h = change(x) out[k] = y hit = hit or h end
	return out, hit
end
player:GetAttributeChangedSignal("QualityCheat"):Connect(function()
	local lies = 0
	for _, key in order do
		local k, hit = table.clone(kept[key]), false
		for i = 3, k[2] + 2 do local y, h = change(k[i]) k[i] = y hit = hit or h end
		if hit then lies += 1 for _ = 1, 3 do k[1]:FireServer(table.unpack(k, 3, k[2] + 2)) end end
	end
	player:SetAttribute("QualityLies", lies)
end)
"""


def record(g, cheat, n=1):
    """Starts the recorder of messages with client n as the cheat, and makes sure that it works in this very start."""
    listening = g.server(RECORD)
    g.client(cheat, n)
    g.client('game:GetService("ReplicatedStorage"):WaitForChild("QualityProbe"):FireServer("probe", nil) return true', n)
    if not g.client('local t0 = os.clock() while not player:GetAttribute("QualityHeard") and os.clock() - t0 < 5 do task.wait() end return player:GetAttribute("QualityHeard") or false', n):
        raise RuntimeError("the recorder of messages does not work")
    return listening


SWING = r"""
player:SetAttribute("QualityMoved", nil)
local tool = player.Character:FindFirstChildOfClass("Tool")
local part = tool:FindFirstChild("Handle") or tool:FindFirstChildWhichIsA("BasePart", true)
local r = player.Character.HumanoidRootPart
local t0
local con
con = game:GetService("UserInputService").InputBegan:Connect(function(i)
	if i.UserInputType ~= Enum.UserInputType.MouseButton1 then return end
	con:Disconnect()
	local a, most, turned = r.CFrame:ToObjectSpace(part.CFrame), 0, 0
	t0 = os.clock()
	while os.clock() - t0 < 0.6 do
		game:GetService("RunService").RenderStepped:Wait()
		if not part.Parent then break end
		local b = r.CFrame:ToObjectSpace(part.CFrame)
		most = math.max(most, (a.Position - b.Position).Magnitude)
		turned = math.max(turned, math.deg(math.acos(math.clamp(a.LookVector:Dot(b.LookVector), -1, 1))), math.deg(math.acos(math.clamp(a.UpVector:Dot(b.UpVector), -1, 1))))
	end
	player:SetAttribute("QualityMoved", most)
	player:SetAttribute("QualityTurned", turned)
end)
return true
"""

REVIVED = DUMMY + r"""
local PLACE = SPOT_HERE
local t0 = os.clock()
local born
while os.clock() - t0 < 9 do
	local h, m = dummy()
	if h and h.Health >= h.MaxHealth and h.MaxHealth == 100 then born = { h, m } break end
	task.wait()
end
if not born then return {} end
local at = workspace:GetServerTimeNow()
task.wait(0.4)
local many = 0
for _, h in workspace:GetDescendants() do if h:IsA("Humanoid") and not isCharacter(h) then many += 1 end end
local p = born[2]:GetPivot().Position
return { at = at, hp = born[1].Health, many = many, moved = (Vector3.new(p.X, 0, p.Z) - Vector3.new(PLACE[1], 0, PLACE[2])).Magnitude }
"""

EQUIP = 'local h = player.Character:WaitForChild("Humanoid") local t = player.Backpack:FindFirstChildOfClass("Tool") if t then h:EquipTool(t) end return true'


# Two players: did the click arrive at the game at all, and did it use the sword?
SWUNG = r"""
local tool = player.Character:FindFirstChildOfClass("Tool")
player:SetAttribute("QualityArrived", 0)
player:SetAttribute("QualitySwung", 0)
if tool then tool.Activated:Connect(function() player:SetAttribute("QualitySwung", player:GetAttribute("QualitySwung") + 1) end) end
game:GetService("UserInputService").InputBegan:Connect(function(i, taken)
	if i.UserInputType == Enum.UserInputType.MouseButton1 and not taken then player:SetAttribute("QualityArrived", player:GetAttribute("QualityArrived") + 1) end
end)
return tool ~= nil
"""
FREE = r"""
for _, at in { { 0.3, 0.35 }, { 0.6, 0.35 }, { 0.6, 0.55 }, { 0.75, 0.35 }, { 0.45, 0.2 } } do
	local x, y, free = screen.X * at[1], screen.Y * at[2], true
	for _, d in gui:GetGuiObjectsAtPosition(x - inset.X, y - inset.Y) do if shown(d) then free = false end end
	if free then return { x, y } end
end
return { screen.X * 0.3, screen.Y * 0.35 }
"""
SO_FAR = 'return { arrived = player:GetAttribute("QualityArrived"), swung = player:GetAttribute("QualitySwung"), tool = player.Character:FindFirstChildOfClass("Tool") ~= nil }'


def hits(g, since):
    return [h for h in json.loads(g.server('return workspace:GetAttribute("QualityHits")')) if h["at"] >= since]


def clicks(g, since, n=1):
    return [c for c in json.loads(g.client('return player:GetAttribute("QualityClicks") or "[]"', n)) if c >= since]


def whole_dummy(g):
    """Waits for a living dummy (it may just be on its way back) and gives it its full health."""
    if not g.server(DUMMY + """
local t0, h = os.clock(), dummy()
while not h and os.clock() - t0 < 10 do task.wait(0.1) h = dummy() end
if h then h.Health = h.MaxHealth end
return h ~= nil""", timeout=20):
        raise Impossible("the dummy does not come back, so there is nothing left to hit")


def sword(g, r):
    g.start(wait=2)
    r.mark("s1a", g.server("local P = me() " + TOOLS) == 1)
    dummy = g.server(DUMMY + r"""
local h, m = dummy()
local spawn = workspace:FindFirstChildWhichIsA("SpawnLocation", true)
if not h then return {} end
local p = m:GetPivot().Position
return { hp = h.Health, max = h.MaxHealth, away = (p - spawn.Position).Magnitude, x = p.X, y = p.Y, z = p.Z }""")
    near = dummy.get("hp") == 100 and dummy.get("max") == 100 and dummy["away"] <= 50
    r.mark("s6a", near, dummy)
    g.shot("1-start")
    g.server(HITS)
    listening = record(g, CHEAT)
    g.client(CLICKS)
    g.client(EQUIP)
    time.sleep(0.6)
    size = g.client("return { screen.X, screen.Y }")
    x, y = int(size[0] * 0.3), int(size[1] * 0.35)
    spot = f"{x},{y}"
    g.shot("2-dummy", "--look-at", f"{dummy['x']:.1f},{dummy['y']:.1f},{dummy['z']:.1f}", "--from", f"{dummy['x'] + 7:.1f},{dummy['y'] + 2.5:.1f},{dummy['z'] + 7:.1f}", "--no-ui")
    me = g.server("local p = root(me()).CFrame local a, b = p * Vector3.new(4, 1.5, -10), p.Position return { a.X, a.Y, a.Z, b.X, b.Y, b.Z }")
    g.shot("3-in-hand", "--look-at", ",".join(f"{v:.1f}" for v in me[3:]), "--from", ",".join(f"{v:.1f}" for v in me[:3]), "--no-ui")

    # nobody in reach
    since = g.server(DUMMY + "face(40) " + CLEAR)
    g.s.click((x, y))
    time.sleep(1.2)
    r.mark("s2d", not hits(g, since), hits(g, since))

    # single swings: the first four, then the one that kills; twice
    single, deaths, first = [], [], True
    for _ in range(2):
        for i in range(8):
            g.client(SWING) if first else None
            since = g.server(DUMMY + "face() " + CLEAR)
            time.sleep(0.15)
            g.s.click((x, y))
            time.sleep(0.75)
            got = hits(g, since)
            if first:
                moved = g.client('return { player:GetAttribute("QualityMoved") or 0, player:GetAttribute("QualityTurned") or 0 }')
                r.mark("s2a", moved[0] > 0.5 or moved[1] > 20, {"studs": moved[0], "degrees": moved[1]})
                first = False
            single.append(sum(h["lost"] for h in got))
            if got and got[-1]["left"] <= 0:
                back = g.server(REVIVED.replace("SPOT_HERE", f"{{ {dummy['x']}, {dummy['z']} }}"), timeout=20)
                back["after"] = back["at"] - got[-1]["at"] if back.get("at") else None
                deaths.append(back)
                break
            time.sleep(0.3)
    r.mark("s2b", bool(single) and single[0] == 20, single)
    r.mark("s4a", share(s == 20 for s in single[:4]), single)
    r.mark("s6b", sum(three(d.get("after")) for d in deaths) / 2, deaths)
    r.mark("s6c", sum(d.get("hp") == 100 and d.get("many") == 1 and far(d.get("moved")) <= 3 if d.get("at") else False for d in deaths) / 2, deaths)

    # ten clicks a second
    since = g.server(DUMMY + "face() " + CLEAR)
    g.s.key(*(["click", spot, "wait", "60"] * 32))
    time.sleep(0.4)
    got, pressed = hits(g, since), clicks(g, since)
    gaps = [round(b["at"] - a["at"], 3) for a, b in zip(got, got[1:])]
    seen = {"hits": len(got), "seconds between": gaps, "clicks": len(pressed), "in seconds": round(pressed[-1] - pressed[0], 2) if pressed else None}
    # The second counts between swings; the blade may meet the target sooner or later within each.
    r.mark("s3a", len(got) >= 2 and sum(gaps) / len(gaps) >= 0.95 and min(gaps) >= 0.7, seen)
    whole_dummy(g)
    time.sleep(1.2)
    since = g.server(DUMMY + "face() " + CLEAR)
    g.s.key("click", spot, "wait", "1130", "click", spot, "wait", "1130", "click", spot, "wait", "1130", "click", spot)
    time.sleep(0.6)
    got, pressed = hits(g, since), clicks(g, since)
    again = [any(0 <= h["at"] - c < 0.9 for h in got) for c in pressed[1:]]
    r.mark("s3b", share(again), {"clicks": [round(c - pressed[0], 2) for c in pressed], "hits": [round(h["at"] - pressed[0], 2) for h in got]} if pressed else "no clicks")

    # the swing as the player sees it
    whole_dummy(g)
    g.server(DUMMY + "face() return true")
    time.sleep(1.2)
    whole_dummy(g)
    side = g.server(DUMMY + """
local _, m = dummy()
local a, b = root(me()).Position, m:GetPivot().Position
local to = (b - a) * Vector3.new(1, 0, 1)
local eye = (a + b) / 2 + Vector3.new(-to.Z, 0, to.X).Unit * -10 + Vector3.new(0, 2.5, 0)
local mid = (a + b) / 2
return { mid.X, mid.Y + 0.5, mid.Z, eye.X, eye.Y, eye.Z }""")
    g.film("4-swing", "click", spot, "--frames-ms", "0,100,200,300,400,500,600,700,800,950,1100,1300", "--look-at", ",".join(f"{v:.1f}" for v in side[:3]), "--from", ",".join(f"{v:.1f}" for v in side[3:]))

    # a cheating client: from 60 studs away, then beside the dummy
    kept = {"messages the game has": listening, "messages sent again": g.client('return player:GetAttribute("QualityKept") or "none, only the tool\'s own click"')}
    whole_dummy(g)
    since = g.server(DUMMY + "face(60) " + CLEAR)
    time.sleep(1.2)
    g.client('player:SetAttribute("QualityCheat", 1) return true')
    time.sleep(1.8)
    r.mark("s5a", not hits(g, since), {**kept, "hits": hits(g, since)})
    whole_dummy(g)
    since = g.server(DUMMY + "face() " + CLEAR)
    time.sleep(0.3)
    g.client('player:SetAttribute("QualityCheat", 2) return true')
    time.sleep(1.8)
    got = hits(g, since)
    r.mark("s5b", sum(h["lost"] for h in got if h["at"] - got[0]["at"] < 0.95) <= 20, {**kept, "hits": got})

    g.server("me().Character.Humanoid.Health = 0 return true")
    g.server("local old = me().Character local t0 = os.clock() while (me().Character == old or not root(me())) and os.clock() - t0 < 12 do task.wait() end task.wait(1) return true")
    r.mark("s1b", g.server("local P = me() " + TOOLS) == 1)
    g.stop()

    g.start(players=2, device=None, wait=2)
    r.mark("s1c", g.server("local P = me(2) " + TOOLS) == 1)
    g.server(HITS)
    names = [g.client("return player.Name", n) for n in (1, 2)]
    who = g.server(f"return Players:GetPlayers()[1].Name == {json.dumps(names[0])}")
    one, two = ("me(1)", "me(2)") if who else ("me(2)", "me(1)")
    g.client(EQUIP)
    g.server("local t0 = os.clock() while os.clock() - t0 < 14 do local ff = false for _, p in Players:GetPlayers() do if p.Character:FindFirstChildOfClass('ForceField') then ff = true end end if not ff then break end task.wait(0.2) end return true", timeout=20)
    g.client(SWUNG)
    lost, tries = [], []
    for _ in range(2):  # a first click can only give the window the focus
        since = g.server(f"local a, b = {one}, {two} b.Character:PivotTo(CFrame.new(60, root(b).Position.Y, 60)) root(b).Anchored = true local y = root(a).Position.Y a.Character:PivotTo(CFrame.lookAt(Vector3.new(60, y, 63.5), Vector3.new(60, y, 60))) " + CLEAR)
        time.sleep(0.4)
        spot = g.client(FREE)  # Roblox's own chat takes the usual spot in some window sizes, and a click into it is none for the sword
        g.s.click((int(spot[0]), int(spot[1])))
        time.sleep(1.2)
        lost = [h for h in hits(g, since) if h["who"] == names[1]]
        tries.append({**g.client(SO_FAR), "spot": spot, "apart": g.server(f"return (root({one}).Position - root({two}).Position).Magnitude"), "ahead": g.server(f"return -root({one}).CFrame:PointToObjectSpace(root({two}).Position).Z")})
        if lost:
            break
    if not lost and not tries[-1]["arrived"]:
        raise RuntimeError(f"no click arrived, so nothing was measured: {tries}")
    r.mark("s2c", len(lost) == 1 and lost[0]["lost"] == 20, {"hits": lost, "tries": tries})
    g.stop()
