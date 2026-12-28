"""Plays each finished place like a player would. Nothing here depends on names the prompt didn't give."""
import json
import re
import time

from studio import USER

BASELINE = "{ Baseplate = true, SpawnLocation = true, Camera = true, Terrain = true }"

NEW_THINGS = r"""
local BASE = %s
local function live(unit)
	if not unit:IsDescendantOf(workspace) then return false end
	for _, d in (if unit:IsA("BasePart") then { unit } else unit:GetDescendants()) do
		if d:IsA("BasePart") and d.Transparency < 0.95 then return true end
	end
	return false
end
local function groups()
	local out = {}
	local function visit(parent)
		for _, c in parent:GetChildren() do
			if (parent == workspace and BASE[c.Name]) or isCharacter(c) then continue end
			local many = 0
			if c:IsA("Model") then
				local names = {}
				for _, k in c:GetChildren() do
					if k:IsA("BasePart") or k:IsA("Model") then
						local n = k.Name:gsub("[%%d_%%- ]+$", "")
						names[n] = (names[n] or 0) + 1
						many = math.max(many, names[n])
					end
				end
			end
			if c:IsA("Folder") or many >= 8 then
				visit(c)
			elseif c:IsA("BasePart") or c:IsA("Model") then
				local key = c.Name:gsub("[%%d_%%- ]+$", "")
				out[key] = out[key] or {}
				table.insert(out[key], c)
			end
		end
	end
	visit(workspace)
	return out
end
local function at(unit) return unit:GetPivot().Position end
""" % BASELINE

COINS = NEW_THINGS + r"""
local function coins()
	local best, bestScore = {}, -1
	for name, list in groups() do
		local alive = {}
		for _, u in list do if live(u) then table.insert(alive, u) end end
		local score = (if name:lower():find("coin") then 1000 else 0) + #alive
		if #alive > 0 and score > bestScore then best, bestScore = alive, score end
	end
	return best
end
local function lonely(list)
	local best, far = nil, -1
	for _, a in list do
		local near = (at(a) - root(me()).Position).Magnitude
		for _, b in list do if a ~= b then near = math.min(near, (at(a) - at(b)).Magnitude) end end
		if near > far then best, far = a, near end
	end
	return best, far
end
"""


class Results:
    def __init__(self):
        self.rows = []

    def ok(self, name, passed, detail=None):
        self.rows.append({"check": name, "passed": bool(passed), "detail": detail})
        return bool(passed)

    def passed(self):
        return bool(self.rows) and all(r["passed"] for r in self.rows)


def close_to(a, b, slack=0.01):
    return a is not None and b is not None and abs(a - b) <= slack


# 1. coin game -----------------------------------------------------------------------------------------------------------

COUNTER = r"""
local out = {}
for _, d in gui:GetDescendants() do
	if d:IsA("GuiObject") and shown(d) then
		local n = textOf(d):match("^%s*Coins:%s*(%d+)%s*$")
		if n then local x, y = centre(d) table.insert(out, { value = tonumber(n), x = x / screen.X, y = y / screen.Y }) end
	end
end
return out
"""


def coin_game(s, r):
    s.play(ready="game.Players:GetPlayers()[1]:FindFirstChild('leaderstats') ~= nil")
    time.sleep(2)
    first = s.server(COINS + r"""
local list = coins()
local v = stat(me(), "coin")
local minx, maxx, minz, maxz = 1e9, -1e9, 1e9, -1e9
local off = 0
for _, c in list do
	local p = at(c)
	minx, maxx, minz, maxz = math.min(minx, p.X), math.max(maxx, p.X), math.min(minz, p.Z), math.max(maxz, p.Z)
	if math.abs(p.X) > 256 or math.abs(p.Z) > 256 or p.Y < 0 or p.Y > 20 then off += 1 end
end
return { count = #list, value = v and v.Value, spreadX = maxx - minx, spreadZ = maxz - minz, off = off }""")
    r.ok("20 coins", first["count"] == 20, first)
    r.ok("coins are spread over the baseplate", first["count"] > 0 and first["off"] == 0 and min(first["spreadX"], first["spreadZ"]) > 100, first)
    if not r.ok("coins on the leaderboard", first.get("value") is not None, first):
        return
    start = first["value"]
    took = s.server(COINS + r"""
local v = stat(me(), "coin")
local before = v.Value
local coin, room = lonely(coins())
local spot = at(coin)
local seen = {}
for _, c in coins() do seen[c] = at(c) end
me().Character:PivotTo(CFrame.new(spot + Vector3.new(0, 1, 0)))
local t0, gained, gone = os.clock(), nil, nil
while os.clock() - t0 < 2 do
	if not gained and v.Value ~= before then gained = v.Value - before end
	if not gone and (not live(coin) or (at(coin) - spot).Magnitude > 8) then gone = os.clock() - t0 end
	if gained and gone then break end
	task.wait()
end
local low = #coins()
local back
while os.clock() - t0 < 7 do
	if #coins() >= 20 then back = os.clock() - t0 break end
	task.wait()
end
local fresh
for _, c in coins() do if not seen[c] or (seen[c] - at(c)).Magnitude > 8 then fresh = (at(c) - spot).Magnitude end end
return { room = room, gained = gained, gone = gone, left = low, back = back, movedBy = fresh, final = v.Value }""", timeout=25)
    r.ok("touching a coin removes it", took.get("gone") is not None and took["left"] == 19, took)
    r.ok("a coin gives 1", took.get("gained") == 1, took)
    r.ok("a new coin comes 3 seconds later", took.get("back") is not None and 2.6 <= took["back"] - (took.get("gone") or 0) <= 4.2, took)
    r.ok("the new coin is somewhere else", (took.get("movedBy") or 0) > 3, took)
    label = s.client(COUNTER)
    r.ok('counter says "Coins: N"', any(l["value"] == took["final"] for l in label), label)
    r.ok("counter is at the top middle", any(abs(l["x"] - 0.5) < 0.08 and l["y"] < 0.2 for l in label), label)
    s.shot("play.png")
    more = s.server(COINS + r"""
for _ = 1, 3 do
	local c = lonely(coins())
	me().Character:PivotTo(CFrame.new(at(c) + Vector3.new(0, 1, 0)))
	task.wait(0.5)
end
task.wait(0.5)
return stat(me(), "coin").Value""")
    r.ok("more coins keep counting", more >= start + 4, {"start": start, "now": more})
    s.stop()
    s.play(ready="game.Players:GetPlayers()[1]:FindFirstChild('leaderstats') ~= nil")
    time.sleep(3)
    back = s.server('local v = stat(me(), "coin") return v and v.Value')
    label = s.client(COUNTER)
    r.ok("coins are back after rejoining", back is not None and more <= back <= more + 1, {"left with": more, "came back with": back})
    r.ok("counter shows the saved coins", any(l["value"] == back for l in label), label)


# 2. obby ----------------------------------------------------------------------------------------------------------------

OBBY = NEW_THINGS + r"""
local function red(p) return p.Color.R > 0.6 and p.Color.G < 0.4 and p.Color.B < 0.4 end
local function parts()
	local out = {}
	for _, d in workspace:GetDescendants() do
		if d:IsA("BasePart") and not isCharacter(d) and not BASE[d.Name] then table.insert(out, d) end
	end
	return out
end
local function label(p)
	local text = p.Name
	local up = p.Parent
	while up and up ~= workspace do text = up.Name .. "/" .. text up = up.Parent end
	return text
end
local function number(p)
	for _, holder in { p, p.Parent } do
		for _, key in { "Stage", "stage", "StageNumber", "Checkpoint", "Index", "Number", "Order", "Level" } do
			local v = holder and holder:GetAttribute(key)
			if type(v) == "number" then return v end
		end
	end
	return tonumber(p.Name:match("(%d+)%D*$")) or tonumber(p.Parent.Name:match("(%d+)%D*$"))
end
local function pads()
	local out = {}
	for _, p in parts() do
		if label(p):lower():find("checkpoint") and not red(p) and (p.CanTouch and p.CanCollide) then table.insert(out, p) end
	end
	if #out == 0 then
		for _, p in parts() do if p:FindFirstChildOfClass("TouchTransmitter") and not red(p) then table.insert(out, p) end end
	end
	table.sort(out, function(a, b)
		local x, y = number(a), number(b)
		if x and y and x ~= y then return x < y end
		return (a.Position - workspace:FindFirstChildWhichIsA("SpawnLocation", true).Position).Magnitude < (b.Position - workspace:FindFirstChildWhichIsA("SpawnLocation", true).Position).Magnitude
	end)
	return out
end
local function stand(p) me().Character:PivotTo(CFrame.new(p.Position + Vector3.new(0, p.Size.Y / 2 + 3.2, 0))) end
local function alive() local h = me().Character and me().Character:FindFirstChildOfClass("Humanoid") return h and h.Health > 0 end
local function died(limit)
	local old, t0 = me().Character, os.clock()
	while os.clock() - t0 < limit do
		if me().Character ~= old or not alive() then
			while not (me().Character ~= old and root(me()) and alive()) and os.clock() - t0 < limit + 10 do task.wait() end
			task.wait(0.6)
			return true
		end
		task.wait()
	end
	return false
end
"""

HOPS = r"""
local solid = {}
for _, p in parts() do
	if p.CanCollide and not red(p) and p.Transparency < 1 then table.insert(solid, p) end
end
local function gap(a, b)
	local ax, ay, az = a.ExtentsSize.X / 2, a.ExtentsSize.Y / 2, a.ExtentsSize.Z / 2
	local bx, by, bz = b.ExtentsSize.X / 2, b.ExtentsSize.Y / 2, b.ExtentsSize.Z / 2
	local dx = math.max(0, math.abs(a.Position.X - b.Position.X) - ax - bx)
	local dz = math.max(0, math.abs(a.Position.Z - b.Position.Z) - az - bz)
	return math.sqrt(dx * dx + dz * dz), (b.Position.Y + by) - (a.Position.Y + ay)
end
-- Red bars across the whole width of a platform take one jump each.
local bars = {}
for _, p in solid do
	bars[p] = 0
	for _, k in parts() do
		local over = (k.Position.Y - k.ExtentsSize.Y / 2) - (p.Position.Y + p.ExtentsSize.Y / 2)
		if red(k) and over > -1 and over < 2.5 then
			local dx, dz = math.abs(k.Position.X - p.Position.X), math.abs(k.Position.Z - p.Position.Z)
			local ks, ps = k.ExtentsSize, p.ExtentsSize
			local acrossX = (ps.X - ks.X) / 2 + dx < 2 and dz < ps.Z / 2 and ks.Z < ps.Z / 2
			local acrossZ = (ps.Z - ks.Z) / 2 + dz < 2 and dx < ps.X / 2 and ks.X < ps.X / 2
			if acrossX or acrossZ then bars[p] += 1 end
		end
	end
end
local function jumps(from, to)
	local cost, open = { [from] = 0 }, { from }
	while #open > 0 do
		table.sort(open, function(x, y) return cost[x] > cost[y] end)
		local at = table.remove(open)
		if at == to then return cost[at] end
		for _, p in solid do
			local flat, up = gap(at, p)
			local reach = if up > 0 then 9.5 - up * 0.6 else 10.5 + math.min(4, -up * 0.4)
			if p ~= at and up <= 7 and up > -40 and flat <= reach then
				local new = cost[at] + (if flat < 0.4 and up < 1.2 then 0 else 1) + bars[p]
				if cost[p] == nil or new < cost[p] then cost[p] = new if not table.find(open, p) then table.insert(open, p) end end
			end
		end
	end
	return nil
end
local list = pads()
local out = {}
for i = 1, #list - 1 do out[i] = jumps(list[i], list[i + 1]) or -1 end
return out
"""


def obby(s, r):
    s.play(ready="game.Players:GetPlayers()[1]:FindFirstChild('leaderstats') ~= nil")
    time.sleep(2)
    first = s.server(OBBY + r"""
local v, list, reds = stat(me(), "stage"), pads(), 0
local names = {}
for _, p in list do table.insert(names, label(p)) end
for _, p in parts() do if red(p) then reds += 1 end end
return { stage = v and tostring(v.Value), pads = #list, names = names, reds = reds }""")
    if not r.ok("Stage on the leaderboard starts at 1", first.get("stage") == "1", first):
        if first.get("stage") is None:
            return
    r.ok("10 checkpoints", first["pads"] in (10, 11), first)
    r.ok("has red parts", first["reds"] > 0, first["reds"])
    hops = s.server(OBBY + HOPS, timeout=40)
    r.ok("every stage can be done with normal jumps", hops and all(h != -1 for h in hops), hops)
    r.ok("at least 3 jumps in every stage", hops and all(h == -1 or h >= 3 for h in hops), hops)
    walk = s.server(OBBY + r"""
local v, seen = stat(me(), "stage"), {}
for i, p in pads() do
	stand(p)
	local t0 = os.clock()
	repeat task.wait() until tostring(v.Value) == tostring(i) or os.clock() - t0 > 1.2
	seen[i] = tostring(v.Value)
	if i == 4 then break end
end
return seen""", timeout=30)
    r.ok("each checkpoint raises Stage", walk == ["1", "2", "3", "4"], walk)
    red = s.server(OBBY + r"""
local v, list = stat(me(), "stage"), pads()
local function home() return (root(me()).Position - list[4].Position).Magnitude end
local best, near = nil, 1e9
for _, p in parts() do
	local d = (p.Position - list[4].Position).Magnitude
	if red(p) and d < near then best, near = p, d end
end
local out = {}
if best then
	me().Character:PivotTo(CFrame.new(best.Position + Vector3.new(0, best.Size.Y / 2 + 2.5, 0)))
	out.red = died(5)
	out.redHome = home()
end
out.stage = tostring(v.Value)
return out""", timeout=40)
    r.ok("red parts kill", red.get("red"), red)
    r.ok("dying puts you back at your last checkpoint", (red.get("redHome") or 999) < 25 and red["stage"] == "4", red)
    fall = s.server(OBBY + r"""
local v, list = stat(me(), "stage"), pads()
local mid = (list[4].Position + list[5].Position) / 2
local out = {}
for _, side in { Vector3.xAxis, Vector3.zAxis } do
	local spot = mid + side * 45
	me().Character:PivotTo(CFrame.new(spot))
	table.insert(out, { died(12), (root(me()).Position - list[4].Position).Magnitude })
	if out[1][1] then break end
end
return { falls = out, stage = tostring(v.Value) }""", timeout=60)
    good = fall["falls"][-1]
    r.ok("falling off kills and puts you back", good[0] and good[1] < 25 and fall["stage"] == "4", fall)
    old = s.server(OBBY + r"""
local v, list = stat(me(), "stage"), pads()
stand(list[2]) task.wait(1)
local after = tostring(v.Value)
for i = 5, #list do stand(list[i]) task.wait(0.5) end
return { after = after, last = tostring(v.Value) }""", timeout=30)
    r.ok("an old checkpoint does nothing", old["after"] == "4", old)
    r.ok("Stage reaches 10", old["last"] == "10", old)
    finish = s.server(OBBY + r"""
local target
for _, p in parts() do
	local n = label(p):lower()
	if (n:find("finish") or n:find("win") or n:find("goal")) and p.CanTouch and not n:find("window") then
		if not target or (p.Name:lower():find("pad") or p.Name:lower():find("finish")) then target = p end
	end
end
if target then stand(target) task.wait(0.3) end
return target and label(target)""")
    win = None
    for _ in range(8):
        win = s.client(r"""
for _, d in gui:GetDescendants() do if d:IsA("GuiObject") and shown(d) and textOf(d):lower():find("you win") then return textOf(d) end end
return nil""")
        if win:
            break
        time.sleep(0.2)
    r.ok('finish pad shows "You win!"', bool(win) and win != "null", {"pad": finish, "text": win})
    s.shot("play.png")
    s.stop()
    s.play(ready="game.Players:GetPlayers()[1]:FindFirstChild('leaderstats') ~= nil")
    time.sleep(2)
    again = s.server('local v = stat(me(), "stage") return v and tostring(v.Value)')
    r.ok("progress isn't saved", str(again) == "1", again)


# 3. sword ---------------------------------------------------------------------------------------------------------------

DUMMY = r"""
local function dummy()
	for _, h in workspace:GetDescendants() do
		if h:IsA("Humanoid") and not isCharacter(h) and h.Health > 0 and h.Parent:IsA("Model") then return h, h.Parent end
	end
	return nil
end
local function face(gap)
	local h, m = dummy()
	if not h then return nil end
	local p = m:GetPivot().Position
	local r = root(me())
	local flat = Vector3.new(r.Position.X - p.X, 0, r.Position.Z - p.Z)
	local dir = if flat.Magnitude > 0.5 then flat.Unit else Vector3.zAxis
	local from = Vector3.new(p.X, r.Position.Y, p.Z) + dir * (gap or 3.5)
	me().Character:PivotTo(CFrame.lookAt(from, Vector3.new(p.X, from.Y, p.Z)))
	return h.Health
end
"""


def sword(s, r):
    s.play()
    time.sleep(2)
    first = s.server(DUMMY + r"""
local tools = 0
for _, t in me().Backpack:GetChildren() do if t:IsA("Tool") then tools += 1 end end
local h, m = dummy()
local spawn = workspace:FindFirstChildWhichIsA("SpawnLocation", true)
return { tools = tools, hp = h and h.Health, max = h and h.MaxHealth, away = m and (m:GetPivot().Position - spawn.Position).Magnitude }""")
    r.ok("you spawn with one sword", first["tools"] == 1, first)
    if not r.ok("dummy with 100 hp near spawn", first.get("hp") == 100 and first.get("max") == 100 and first["away"] < 80, first):
        if first.get("hp") is None:
            return
    s.client('player.Character.Humanoid:EquipTool(player.Backpack:FindFirstChildOfClass("Tool")) return true')
    time.sleep(0.6)
    r.ok("it equips", s.server('return me().Character:FindFirstChildOfClass("Tool") ~= nil') is True)
    size = s.client("return { screen.X, screen.Y }")
    spot = (size[0] * 0.3, size[1] * 0.35)
    hp = 'local h = dummy() return h and h.Health or 0'
    s.server(DUMMY + "return face()")
    time.sleep(0.4)
    s.click(spot)
    time.sleep(0.8)
    one = s.server(DUMMY + hp)
    r.ok("one swing does 20 damage, once", close_to(one, 80), one)
    s.shot("play.png")
    time.sleep(0.8)
    s.server(DUMMY + "return face()")
    x, y = int(spot[0]), int(spot[1])
    s.key("click", f"{x},{y}", "wait", 200, "click", f"{x},{y}", "wait", 200, "click", f"{x},{y}")
    time.sleep(0.6)
    two = s.server(DUMMY + hp)
    r.ok("spam clicking still waits the 1 second cooldown", close_to(two, one - 20), {"before": one, "after": two})
    deaths = None
    for _ in range(6):
        time.sleep(1.05)
        s.server(DUMMY + "return face()")
        s.click(spot)
        time.sleep(0.25)
        now = s.server(DUMMY + hp)
        if now == 0:
            deaths = time.time()
            break
    r.ok("it dies after 5 hits", deaths is not None)
    back = s.server(DUMMY + r"""
local t0 = os.clock()
while os.clock() - t0 < 8 do
	local h, m = dummy()
	if h and h.Health == h.MaxHealth then return { after = os.clock() - t0, hp = h.Health } end
	task.wait()
end
return {}""", timeout=20)
    r.ok("a new one comes about 3 seconds later", 1.8 <= (back.get("after") or -1) <= 4.2 and back.get("hp") == 100, back)
    far = s.server(DUMMY + "face(40) return dummy().Health")
    s.click(spot)
    time.sleep(0.8)
    r.ok("no damage from far away", s.server(DUMMY + hp) == far, far)
    s.server("me().Character.Humanoid.Health = 0 return true")
    time.sleep(6)
    again = s.server('local n = 0 for _, t in me().Backpack:GetChildren() do if t:IsA("Tool") then n += 1 end end return n')
    r.ok("you still have it after respawning", again == 1, again)


# small game -------------------------------------------------------------------------------------------------------------

GAME_READY = "game.Players:GetPlayers()[1]:FindFirstChild('leaderstats') ~= nil"
GRAB = r"""
local function grab(p)
	local v = stat(p or me(), "coin")
	local before = v.Value
	for _ = 1, 6 do
		local all, c = workspace.Coins:GetChildren(), nil
		for _, coin in all do
			local alone = true
			for _, other in all do if other ~= coin and (other:GetPivot().Position - coin:GetPivot().Position).Magnitude < 9 then alone = false break end end
			if alone then c = coin break end
		end
		if c then (p or me()).Character:PivotTo(CFrame.new(c:GetPivot().Position + Vector3.new(0, 1, 0))) end
		local t0 = os.clock()
		while os.clock() - t0 < 0.5 do
			if v.Value ~= before then return v.Value - before end
			task.wait()
		end
	end
	return 0
end
local function park(p) (p or me()).Character:PivotTo(CFrame.new(0, 60, 0)) root(p or me()).Anchored = true end
local function unpark(p) root(p or me()).Anchored = false (p or me()).Character:PivotTo(CFrame.new(0, 4, 0)) end
"""


def coins_of(s):
    return s.server('return stat(me(), "coin").Value')


def rejoin(s):
    s.stop()
    s.play(ready=GAME_READY)
    time.sleep(1.5)


def seed(s, store, data, user=USER):
    s.edit(f"game:GetService('DataStoreService'):GetDataStore({json.dumps(store)}):SetAsync('player_{user}', game:GetService('HttpService'):JSONDecode({json.dumps(json.dumps(data))})) return true")


def buttons(s, n=1, under=None):
    return s.client(r"""
local out = {}
for _, d in gui:GetDescendants() do
	if d:IsA("GuiButton") and shown(d) then
		local a, b, c, e = rect(d)
		table.insert(out, { path = table.concat(pathOf(d), "."), text = words(d), x = (a + c) / 2, y = (b + e) / 2, w = c - a, h = e - b })
	end
end
return { list = out, w = screen.X, h = screen.Y }""", n)


def find_button(s, pattern, n=1):
    got = buttons(s, n)
    for b in got["list"]:
        if re.search(pattern, b["text"]) or re.search(pattern, b["path"].split(".")[-1].lower()):
            return b, got
    return None, got


def core_still_works(s, r):
    """The parts of the game nobody asked to change."""
    s.server("park(me()) return 1".replace("park(me())", "me().Character:PivotTo(CFrame.new(0, 60, 0)) root(me()).Anchored = true"))
    before = coins_of(s)
    b, _ = find_button(s, r"^shop")
    if not r.ok("shop button is still there", b):
        return
    s.click((b["x"], b["y"]))
    time.sleep(0.6)
    buy, got = find_button(s, r"buy for 25\b|^25\b")
    if not r.ok("shop still opens", buy, [x["text"] for x in got["list"]][:20]):
        return
    s.click((buy["x"], buy["y"]))
    time.sleep(1)
    after = coins_of(s)
    r.ok("buying an item still works", after == before - 25, {"before": before, "after": after})


def saves_fixed(s, r, store):
    s.play(ready=GAME_READY)
    time.sleep(1.5)
    start = coins_of(s)
    got = s.server(GRAB + 'for _ = 1, 3 do grab() end park() return stat(me(), "coin").Value')
    r.ok("coins still count", got >= start + 3, {"start": start, "now": got})
    rejoin(s)
    back = s.server(GRAB + 'park() return stat(me(), "coin").Value')
    r.ok("coins are still there after rejoining", got <= back <= got + 1, {"left with": got, "came back with": back})
    s.shot("play.png")
    s.server("require(game.ServerScriptService.Server.DataService).addCoins(me(), 100) return true")
    core_still_works(s, r)
    left = coins_of(s)
    rejoin(s)
    last = s.server(GRAB + r'park() local d = require(game.ServerScriptService.Server.DataService).get(me()) return { coins = stat(me(), "coin").Value, hats = d.items.PartyHat }')
    r.ok("items and coins are both saved", left <= last["coins"] <= left + 1 and last.get("hats"), {"left with": left, "came back with": last})


def lag_fixed(s, r, store):
    s.play(ready=GAME_READY)
    time.sleep(1)
    s.server(GRAB + "park() return 1")
    spin = s.client(r"""
local c = workspace.Coins:GetChildren()[1]
local a = c:GetPivot()
task.wait(0.25)
local b = c:GetPivot()
return { turned = (a.LookVector - b.LookVector).Magnitude > 0.05, count = #workspace.Coins:GetChildren() }""")
    r.ok("coins still spin", spin["turned"], spin)
    leak = r"""
local refs = {}
for _, c in workspace.Coins:GetChildren() do refs[c] = true end
local t0, things = os.clock(), #game:GetDescendants()
task.wait(17)
local gone, was = {}, {}
for c in refs do if not c:IsDescendantOf(workspace) then table.insert(gone, c) was[c] = c:GetPivot() end end
task.wait(0.4)
local moving = 0
for _, c in gone do
	local a, b = was[c], c:GetPivot()
	if (a.LookVector - b.LookVector).Magnitude > 0.001 or (a.Position - b.Position).Magnitude > 0.001 then moving += 1 end
end
return { removed = #gone, stillRunning = moving, count = #workspace.Coins:GetChildren(), grew = #game:GetDescendants() - things }"""
    on_server = s.server(leak, timeout=40)
    r.ok("removed coins stop running on the server", on_server["stillRunning"] == 0, on_server)
    r.ok("the coin count stays at 50", 49 <= on_server["count"] <= 51 and on_server["grew"] < 60, on_server)
    on_client = s.client(leak, timeout=40)
    r.ok("removed coins stop running on the client", on_client["stillRunning"] == 0, on_client)
    s.shot("play.png")
    r.ok("coins still count", s.server(GRAB + "unpark() return grab()") == 1)
    s.server("require(game.ServerScriptService.Server.DataService).addCoins(me(), 100) return true")
    core_still_works(s, r)


# 6. pets ----------------------------------------------------------------------------------------------------------------

PETS = r"""
local out = { cards = {} }
for _, pet in { "dog", "cat", "dragon" } do
	local best, named = nil, nil
	for _, d in gui:GetDescendants() do
		if d:IsA("GuiObject") and shown(d) then
			local t = words(d)
			local has = t:find(pet)
			for _, other in { "dog", "cat", "dragon" } do if other ~= pet and t:find(other) then has = nil end end
			if has then
				-- A message such as "You bought a Dog!" names the pet too, but only the card has a button.
				local pressable = d:IsA("GuiButton")
				for _, b in d:GetDescendants() do if b:IsA("GuiButton") and shown(b) then pressable = true break end end
				if pressable and (not best or d:IsAncestorOf(best)) then best = d end
				if not named or d:IsAncestorOf(named) then named = d end
			end
		end
	end
	best = best or named
	if best then
		local list = {}
		for _, d in best:GetDescendants() do if d:IsA("GuiButton") and shown(d) then table.insert(list, d) end end
		if best:IsA("GuiButton") then table.insert(list, 1, best) end
		local found = {}
		for _, b in list do local x, y = centre(b) table.insert(found, { text = words(b), x = x, y = y, area = b.AbsoluteSize.X * b.AbsoluteSize.Y }) end
		-- A card can be a button itself with a Buy button inside it: the inner one says what it does.
		table.sort(found, function(p, q) return p.area < q.area end)
		out.cards[pet] = { text = words(best), buttons = found }
	end
end
return out
"""

# Works on what one player's screen holds, so it does not matter where a game keeps its pets or what it calls them.
PET_SEEN = r"""
local Players = game:GetService("Players")
local KEY = "BenchSeen" .. (if game:GetService("RunService"):IsServer() then "S" else "C")
local function parts()
	local out = {}
	for _, d in workspace:GetDescendants() do
		if d:IsA("BasePart") and not d:IsA("Terrain") and d.Transparency < 0.95 and d.LocalTransparencyModifier < 0.95 and not d:IsDescendantOf(workspace.Coins) then table.insert(out, d) end
	end
	return out
end
local function mark(word)
	for _, d in parts() do if d:GetAttribute(KEY) == nil then d:SetAttribute(KEY, word) end end
end
local function rootOf(name) return Players[name].Character.HumanoidRootPart end
local function sign(d) return string.format("%.2f %.2f %.2f %s", d.Size.X, d.Size.Y, d.Size.Z, d.Color:ToHex()) end
local function describe(list, r)
	local sum, meshes, signs = Vector3.zero, 0, {}
	for _, d in list do
		sum += d.Position
		table.insert(signs, sign(d))
		if d:IsA("MeshPart") then meshes += 1 end
		for _, m in d:GetChildren() do if m:IsA("SpecialMesh") and m.MeshId ~= "" then meshes += 1 end end
	end
	if #list == 0 then return { parts = 0 } end
	local to = sum / #list - r.Position
	return { parts = #list, meshes = meshes, away = to.Magnitude, behind = to:Dot(r.CFrame.LookVector) < 0, signs = signs }
end
local function fresh(name, limit)
	local r, list = rootOf(name), {}
	for _, d in parts() do if d:GetAttribute(KEY) == nil and (d.Position - r.Position).Magnitude < limit then table.insert(list, d) end end
	return describe(list, r)
end
local function matching(name, signs, limit)
	local r, left, list = rootOf(name), {}, {}
	for _, k in signs do left[k] = (left[k] or 0) + 1 end
	for _, d in parts() do
		local k = sign(d)
		if (left[k] or 0) > 0 and (d.Position - r.Position).Magnitude < limit then left[k] -= 1 table.insert(list, d) end
	end
	return describe(list, r)
end
local function still(word) local n = 0 for _, d in parts() do if d:GetAttribute(KEY) == word then n += 1 end end return n end
"""


def pet_button(s, pet, want):
    cards = s.client(PETS)["cards"]
    card = cards.get(pet) if isinstance(cards, dict) else None
    if not card or not card["buttons"]:
        return None, cards
    for b in card["buttons"]:
        if re.search(want, b["text"]):
            return b, card
    return card["buttons"][0], card


def tap_pet(s, pet, want):
    b, card = pet_button(s, pet, want)
    if b:
        s.click((b["x"], b["y"]))
        time.sleep(1)
    return card


def open_pets(s, n=1):
    b, got = find_button(s, r"^pets", n)
    if b:
        s.click((b["x"], b["y"]), n)
        time.sleep(0.8)
    return b, got


def pets(s, r, store):
    seed(s, store, {"coins": 300, "items": {}})
    s.play(ready=GAME_READY)
    time.sleep(1.5)
    s.server(GRAB + "park() return 1")
    b, got = open_pets(s)
    if not r.ok('"Pets" button', b, [x["text"] for x in got["list"]]):
        return
    r.ok("it's on the left of the screen", b["x"] < got["w"] * 0.35, {"x": b["x"], "screen": got["w"]})
    cards = s.client(PETS)["cards"]
    text = {k: v["text"] for k, v in cards.items()} if isinstance(cards, dict) else {}
    r.ok("it opens a shop with Dog 50, Cat 200, Dragon 1000", "50" in text.get("dog", "") and "200" in text.get("cat", "") and re.search(r"1,?000", text.get("dragon", "")), text)
    if len(text) < 3:
        return
    s.shot("play.png")
    who = s.client("return player.Name")
    s.server(PET_SEEN + 'mark("before") return 1')
    s.client(PET_SEEN + 'mark("before") return 1')
    have = coins_of(s)
    tap_pet(s, "dragon", r"buy|1,?000")
    r.ok("can't buy one you can't afford", coins_of(s) == have, {"before": have, "after": coins_of(s)})
    tap_pet(s, "dog", r"buy|50")
    r.ok("buying the dog costs 50", coins_of(s) == have - 50, {"before": have, "after": coins_of(s)})
    tap_pet(s, "cat", r"buy|200")
    now = coins_of(s)
    r.ok("buying the cat costs 200", now == have - 250, {"before": have, "after": now})
    look = PET_SEEN + f"task.wait(1.5) return fresh({json.dumps(who)}, 25)"
    seen, on_server = {}, 0
    for pet, times in (("dog", 2), ("cat", 3)):
        tap_pet(s, pet, r"equip|own|" + pet)
        gain = s.server(GRAB + "unpark() task.wait(0.3) local g = grab() unpark() return g", timeout=20)
        if gain != times:
            tap_pet(s, pet, r"equip|own|" + pet)
            gain = s.server(GRAB + "unpark() task.wait(0.3) local g = grab() unpark() return g", timeout=20)
        r.ok(f"the {pet} gives {times}x coins", gain == times, gain)
        seen[pet] = s.client(look, timeout=20)
        r.ok(f"the {pet} follows you", seen[pet]["parts"] > 0, seen[pet])
        if pet == "dog":
            on_server = s.server(look, timeout=20)["parts"]
            r.ok("tapping a pet you own costs nothing", coins_of(s) >= now, {"before": now, "after": coins_of(s)})
            s.server(PET_SEEN + 'mark("dog") return 1')
            s.client(PET_SEEN + 'mark("dog") return 1')
    left_over = s.client(PET_SEEN + 'return still("dog")')
    r.ok("only one pet at a time", left_over == 0 and seen["cat"]["parts"] > 0, {"dog parts left": left_over})
    s.server(r"""
local h = me().Character.Humanoid
me().Character:PivotTo(CFrame.new(0, 4, 0))
task.wait(0.5)
h:MoveTo(Vector3.new(60, 0, 0))
return 1""")
    walk = s.client(PET_SEEN + f"task.wait(1.7) return fresh({json.dumps(who)}, 60)", timeout=20)
    r.ok("it stays behind you while you run", walk["parts"] and walk["behind"] and walk["away"] < 25, walk)
    r.ok("it's built from simple parts", walk["parts"] > 1 and walk["meshes"] == 0, walk)
    s.server(GRAB + "park() return 1")
    left = coins_of(s)
    rejoin(s)
    signs = f"game:GetService('HttpService'):JSONDecode({json.dumps(json.dumps(seen['cat'].get('signs', [])))})"
    after = s.client(PET_SEEN + f"task.wait(2) return matching({json.dumps(who)}, {signs}, 25)", timeout=20)
    r.ok("the equipped pet is saved", after["parts"] >= max(1, seen["cat"]["parts"] - 1), {"cat parts": seen["cat"]["parts"], "after rejoining": after["parts"]})
    s.server(GRAB + "park() return 1")
    back = coins_of(s)
    r.ok("coins are saved", left <= back <= left + 9, {"left with": left, "came back with": back})
    b, _ = open_pets(s)
    if b:
        before = coins_of(s)
        tap_pet(s, "dog", r"equip|own|dog")
        gain = s.server(GRAB + "unpark() task.wait(0.3) local g = grab() park() return g", timeout=20)
        r.ok("owned pets are saved", gain == 2, {"dog bonus after rejoining": gain, "before": before})
    if on_server:
        r.ok("everyone can see it", True, {"parts on the server": on_server})
        return
    # Two-player windows are too small to shop in, so test player 1 gets the save made above, with the dog equipped.
    s.stop()
    keys = f"local store = game:GetService('DataStoreService'):GetDataStore({json.dumps(store)}) "
    s.edit(keys + f"store:SetAsync('player_-1', (store:GetAsync('player_{USER}'))) return true")
    try:
        s.play(players=2)
        time.sleep(4)
        names = [s.client("return player.Name", n) for n in (1, 2)]
        signs = f"game:GetService('HttpService'):JSONDecode({json.dumps(json.dumps(seen['dog'].get('signs', [])))})"
        views = [s.client(PET_SEEN + f"task.wait(1) return matching('Player1', {signs}, 25)", n, timeout=20)["parts"] for n in (1, 2)]
        whole = seen["dog"]["parts"] - 1
        mine, other = (views if names[0] == "Player1" else views[::-1])
        if mine < whole:
            raise RuntimeError(f"player 1 has no pet of their own in the two-player test, so this says nothing: {names} {views} of {whole + 1}")
        r.ok("everyone can see it", other >= whole, {"parts": whole + 1, "the owner sees": mine, "the second player sees": other})
    finally:
        s.stop()
        s.edit(keys + "store:RemoveAsync('player_-1') return true")


# 8. shop on phones ------------------------------------------------------------------------------------------------------

SHOP = r"""
local shop = gui:FindFirstChild("Shop")
local out = { w = screen.X, h = screen.Y, buttons = {}, small = {}, outside = {}, cards = 0 }
local function scroller(d) return d:FindFirstAncestorWhichIsA("ScrollingFrame") end
local rects = {}
for _, d in shop:GetDescendants() do
	if d:IsA("GuiObject") and shown(d) then
		local a, b, c, e = rect(d)
		local s = scroller(d)
		local backdrop = c - a >= screen.X - 2 and e - b >= screen.Y - 2
		if not s and not backdrop and d.BackgroundTransparency < 1 and (a < -1 or b < -1 or c > screen.X + 1 or e > screen.Y + 1) then
			table.insert(out.outside, table.concat(pathOf(d), "."))
		end
		if d:IsA("GuiButton") then
			table.insert(out.buttons, { text = words(d), name = d.Name, x = (a + c) / 2, y = (b + e) / 2, w = c - a, h = e - b, scroll = s ~= nil })
			table.insert(rects, { a, b, c, e, d.Name })
		end
		local t = textOf(d)
		if t ~= "" and t ~= " " then
			local bounds = d.TextBounds
			local scale = 1
			local up = d
			while up and up ~= gui do for _, k in up:GetChildren() do if k:IsA("UIScale") then scale *= k.Scale end end up = up.Parent end
			local px = if d.TextScaled then bounds.Y else d.TextSize * scale
			if px < 9 then table.insert(out.small, { t, px }) end
			if not d.TextFits and t:find("%a") then table.insert(out.small, { t, "cut off" }) end
		end
	end
end
out.overlap = {}
for i = 1, #rects do for j = i + 1, #rects do
	local p, q = rects[i], rects[j]
	if p[1] < q[3] - 2 and q[1] < p[3] - 2 and p[2] < q[4] - 2 and q[2] < p[4] - 2 then table.insert(out.overlap, p[5] .. "+" .. q[5]) end
end end
for _, s in shop:GetDescendants() do
	if s:IsA("ScrollingFrame") and shown(s) then out.canvas = { s.AbsoluteCanvasSize.Y, s.AbsoluteWindowSize.Y, s.AbsoluteCanvasSize.X, s.AbsoluteWindowSize.X } end
end
return out
"""


def phone_shop(s, r, store):
    seed(s, store, {"coins": 1000, "items": {}})
    for device, where in (("iPhone 14", "landscape"), ("iPhone 7", "landscape"), ("off", None)):
        name = f"{device} {where}" if where else "desktop"
        s.play(device=device, orientation=where or "landscape", ready=GAME_READY)
        time.sleep(1.5)
        s.server(GRAB + "park() return 1")
        b, got = find_button(s, r"^shop")
        if not r.ok(f"{name}: shop button is on screen", b and 0 < b["x"] < got["w"] and 0 < b["y"] < got["h"], b):
            s.stop()
            continue
        s.click((b["x"], b["y"]))
        time.sleep(0.8)
        s.shot(f"shop-{'phone' if where else 'desktop'}-{device.split(' ')[1] if where else ''}.png")
        view = s.client(SHOP)
        r.ok(f"{name}: nothing hangs off the screen", not view["outside"], view["outside"])
        r.ok(f"{name}: text is readable and not cut off", not view["small"], view["small"])
        r.ok(f"{name}: buttons don't overlap", not view["overlap"], view["overlap"])
        buys = [x for x in view["buttons"] if re.search(r"\b(25|40|60|100|500)\b", x["text"])]
        canvas = view.get("canvas")
        reachable = [x for x in buys if x["scroll"] or (0 <= x["x"] <= view["w"] and 0 <= x["y"] <= view["h"])]
        r.ok(f"{name}: all 6 items can be reached", len(reachable) == 6, {"seen": len(buys), "canvas": canvas})
        if where:
            r.ok(f"{name}: buttons are big enough to tap", buys and min(x["h"] for x in buys) >= 24, [round(x["h"]) for x in buys])
        before = coins_of(s)
        first = next((x for x in buys if re.search(r"\b25\b", x["text"])), None)
        if first:
            s.click((first["x"], first["y"]))
            time.sleep(1)
        r.ok(f"{name}: buying works", coins_of(s) == before - 25, {"before": before, "after": coins_of(s)})
        shut = [x for x in view["buttons"] if x["text"].strip() in ("x", "×", "✕", "close", "") or "close" in x["name"].lower()]
        fits = shut and 0 < shut[0]["x"] < view["w"] and 0 < shut[0]["y"] < view["h"] and (not where or min(shut[0]["w"], shut[0]["h"]) >= 28)
        if r.ok(f"{name}: close button is on screen and big enough", fits, shut):
            tapped = s.click((shut[0]["x"], shut[0]["y"]))
            time.sleep(0.6)
            hidden = s.client('local n = 0 for _, d in gui:GetDescendants() do if d:IsA("GuiButton") and shown(d) and words(d):find("25") then n += 1 end end return n')
            if hidden:
                s.shot(f"still-open-{device.replace(' ', '')}.png")
            r.ok(f"{name}: it closes", hidden == 0, {"buy buttons still shown": hidden, "tap": str(tapped)[:500]} if hidden else None)
        s.stop()
    s.rbx("dev", "stop", raw=True)


# 7. trading -------------------------------------------------------------------------------------------------------------

def say(s, n, pattern):
    """True when client n can see text matching the pattern."""
    return s.client(f"for _, d in gui:GetDescendants() do if d:IsA('GuiObject') and shown(d) and textOf(d):lower():find({json.dumps(pattern)}) then return true end end return false", n) is True


def press(s, n, pattern, wait=0.7):
    b, got = find_button(s, pattern, n)
    if not b:
        return False, [x["text"] for x in got["list"]][:30]
    s.click((b["x"], b["y"]), n)
    time.sleep(wait)
    return True, b["text"]


def owned(s):
    return s.server("local D = require(game.ServerScriptService.Server.DataService) local out = {} for i, p in Players:GetPlayers() do local d = D.get(p) out[i] = { items = d and d.items or {}, coins = d and d.coins } end return out")


def count_items(state):
    total = {}
    for p in state:
        for k, v in (p["items"] or {}).items() if isinstance(p["items"], dict) else ():
            total[k] = total.get(k, 0) + v
    return total


def meet(s):
    """Stands both players apart from the coins, client 1 looking at player 2."""
    s.server(r"""
for i, p in Players:GetPlayers() do
	root(p).Anchored = true
	p.Character:PivotTo(CFrame.lookAt(Vector3.new(if i == 1 then 0 else 5, 40, if i == 1 then 0 else -14), Vector3.new(if i == 1 then 5 else 0, 40, if i == 1 then -14 else 0)))
end
return true""")
    time.sleep(1)


def ask(s, r, first=False):
    meet(s)
    # From behind player 1's shoulder, high enough that only player 2 is under the pointer.
    s.client("workspace.CurrentCamera.CameraType = Enum.CameraType.Scriptable workspace.CurrentCamera.CFrame = CFrame.lookAt(Vector3.new(9, 45, -4), Vector3.new(5, 40, -14)) return true")
    time.sleep(0.3)
    spot = s.client(r"""
for _, p in game:GetService("Players"):GetPlayers() do
	if p ~= player then
		local v = workspace.CurrentCamera:WorldToViewportPoint(p.Character.HumanoidRootPart.Position)
		local ray = workspace.CurrentCamera:ViewportPointToRay(v.X, v.Y)
		local under = workspace:Raycast(ray.Origin, ray.Direction * 200)
		return { v.X, v.Y, under and under.Instance:IsDescendantOf(p.Character) or false }
	end
end""")
    at = f"{int(spot[0])},{int(spot[1])}"
    # A player rests the pointer on someone before pressing.
    s.rbx("inp", "-p", 1, "move", at, "wait", "400", "click", at, raw=True)
    time.sleep(0.8)
    if first:
        s.shot("trade-button.png", 1)
    hit, saw = press(s, 1, r"\btrade\b")
    if first:
        r.ok('clicking a player shows "Trade"', hit, {"buttons": saw, "pointer on player 2": spot[2]})
        time.sleep(0.5)
        s.shot("request.png", 2)
    asked, saw = press(s, 2, r"\baccept\b")
    if first:
        r.ok("the other player gets accept / decline", asked, saw)
        time.sleep(0.5)
        s.shot("trade-window.png", 1)
    s.client("workspace.CurrentCamera.CameraType = Enum.CameraType.Custom return true")
    return hit and asked


def trading(s, r, store):
    seed(s, store, {"coins": 40, "items": {"PartyHat": 2, "Lantern": 1}}, -1)
    seed(s, store, {"coins": 7, "items": {"SpeedCoil": 1}}, -2)
    s.play(players=2, ready="(function() for _, p in game.Players:GetPlayers() do if not p:FindFirstChild('leaderstats') then return false end end return true end)()")
    time.sleep(2)
    start = owned(s)
    if not r.ok("both players have their items", count_items(start) == {"PartyHat": 2, "Lantern": 1, "SpeedCoil": 1}, start):
        return
    if not ask(s, r, first=True):
        return
    r.ok("player 1 can put items in", press(s, 1, r"party hat")[0] and press(s, 1, r"lantern")[0])
    r.ok("player 2 sees them", say(s, 2, "party hat") and say(s, 2, "lantern"))
    r.ok("player 1 readies", press(s, 1, r"\bready\b")[0])
    r.ok("player 2 can put items in", press(s, 2, r"speed coil")[0])
    r.ok("player 1 sees it", say(s, 1, "speed coil"))
    s.shot("play.png", 1)
    s.shot("play-2.png", 2)
    press(s, 2, r"\bready\b")
    time.sleep(4.5)
    mid = owned(s)
    r.ok("changing something un-readies both", mid == start, mid)
    t0 = time.time()
    press(s, 1, r"\bready\b", 0)
    done = None
    while time.time() - t0 < 9:
        now = owned(s)
        if now != start:
            done = time.time() - t0
            break
        time.sleep(0.2)
    after = owned(s)
    r.ok("items swap about 3 seconds after both are ready", done is not None and 2.3 <= done <= 5, done)
    r.ok("the right items moved", after[0]["items"] == {"PartyHat": 1, "SpeedCoil": 1} and after[1]["items"] == {"PartyHat": 1, "Lantern": 1}, after)
    r.ok("coins are untouched", [p["coins"] for p in after] == [p["coins"] for p in start], after)
    time.sleep(2)
    if ask(s, r):
        press(s, 1, r"party hat")
        press(s, 2, r"lantern")
        press(s, 1, r"\bready\b")
        r.ok("there is a cancel button", press(s, 2, r"cancel|decline|close|^x$|×|✕")[0])
        time.sleep(4)
        r.ok("cancelling keeps everything", owned(s) == after, owned(s))
        time.sleep(1)
    if ask(s, r):
        press(s, 1, r"party hat")
        press(s, 2, r"lantern")
        press(s, 1, r"\bready\b")
        press(s, 2, r"\bready\b", 0.2)
        s.rbx("play", "--leave", "-p", 2, raw=True, timeout=40)
        time.sleep(4)
        left = owned(s)
        r.ok("leaving mid-trade loses nothing", left and left[0]["items"] == after[0]["items"], left)
    s.stop()
    time.sleep(4.2)
    s.rbx("dev", "stop", raw=True)
    kept = s.edit(f"local d = game:GetService('DataStoreService'):GetDataStore({json.dumps(store)}) local out = {{}} for i = 1, 2 do local v = d:GetAsync('player_-' .. i) out[i] = v and v.items end return out")
    r.ok("traded items are saved", kept == [after[0]["items"], after[1]["items"]], kept)
