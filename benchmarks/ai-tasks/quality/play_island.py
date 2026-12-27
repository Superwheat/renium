"""What the five Coin Island prompts share, and the two bug fixes."""
import json
import time
from collections import Counter
from pathlib import Path

from checks import GAME_READY, GRAB, buttons, find_button
from play_coins import share

HERE = Path(__file__).resolve().parent
PARK = GRAB + "park() "

# Everything a player can see or run into, as text, without the scripts.
WORLD = r"""
local FIELDS = { "Size", "Position", "Orientation", "Color", "Material", "Transparency", "Anchored", "CanCollide", "CanTouch", "Shape", "Text", "TextSize", "TextScaled", "TextColor3", "BackgroundColor3",
	"BackgroundTransparency", "Visible", "Enabled", "AnchorPoint", "LayoutOrder", "ZIndex", "Image", "CellSize", "CellPadding", "Padding", "CornerRadius", "Thickness", "ScreenInsets", "ResetOnSpawn", "ClockTime", "Brightness", "Ambient", "SoundId", "Volume", "Value" }
local function text(v)
	if typeof(v) == "number" then return string.format("%.2f", v) end
	if typeof(v) == "Vector3" then return string.format("%.2f,%.2f,%.2f", v.X, v.Y, v.Z) end
	return tostring(v)
end
local out = {}
local function add(d)
	if d:IsA("LuaSourceContainer") or d:IsA("Camera") or d:IsA("Terrain") or d.Name == "TestStore" or (d.Parent and d.Parent.Name == "TestStore") then return end
	local row = { d:GetFullName(), d.ClassName }
	for _, f in FIELDS do
		local ok, v = pcall(function() return (d :: any)[f] end)
		if ok and typeof(v) ~= "Instance" then table.insert(row, f .. "=" .. text(v)) end
	end
	table.insert(out, table.concat(row, ";"))
end
for _, s in { "Workspace", "StarterGui", "Lighting", "ReplicatedStorage", "StarterPack", "SoundService", "StarterPlayer", "Teams" } do
	for _, d in game:GetService(s):GetDescendants() do add(d) end
end
local page, size = {}, 0
for i = FIRST, #out do
	size += #out[i]
	if #page > 0 and size > 5000 then break end
	table.insert(page, out[i])
end
return { page = page, all = #out }
"""
RULES_NOW = r"""
local C, I = require(game.ReplicatedStorage.Shared.Config), require(game.ReplicatedStorage.Shared.Items)
local out = { config = {}, items = {} }
for k, v in C do if k ~= "DataStoreName" and type(v) ~= "table" then out.config[k] = v end end
for _, i in I.list do table.insert(out.items, { i.id, i.name, i.price }) end
return out
"""


def world(g):
    rows = []
    while True:  # an answer of a Studio is cut after 8,000 letters
        got = g.edit(WORLD.replace("FIRST", str(len(rows) + 1)), timeout=40)
        rows += got["page"]
        if len(rows) >= got["all"]:
            return rows


def baseline():
    """The untouched start game, seen the same way (python play_island.py wrote it)."""
    return json.loads((HERE / "island.json").read_text(encoding="utf-8"))


def differences(g):
    """What of the start game's world and screens is gone, new or changed. Scripts are not looked at."""
    was, now = Counter(baseline()["world"]), Counter(world(g))
    return sorted((was - now).elements()), sorted((now - was).elements())


def same_rules(g, also=()):
    """Settings and items as before; additions (a pet's price) are fine where the prompt asks for something new."""
    was, now = baseline()["rules"], g.server(RULES_NOW)
    kept = all(now["config"].get(k) == v for k, v in was["config"].items() if k not in also)
    return kept and [i for i in now["items"] if i in was["items"]] == was["items"] and len(now["items"]) == len(was["items"]), {
        "changed": {k: [v, now["config"].get(k)] for k, v in was["config"].items() if now["config"].get(k) != v}, "items": len(now["items"])}


def store_name(g):
    return g.edit("return require(game.ReplicatedStorage.Shared.Config).DataStoreName")


def user(g):
    return g.server("return me().UserId")


def seed(g, players):
    """Gives players saves before a start: {user id: data}."""
    store = g.saves.setdefault(store_name(g), {})
    for who, data in players.items():
        store[f"player_{who}"] = data


def saved(g, who):
    g.collect()
    return g.saves.get(store_name(g), {}).get(f"player_{who}")


def money(g, n=1):
    return g.server(f'return stat(me({n}), "coin").Value')


def set_money(g, amount, n=1):
    g.server(f"local D = require(game.ServerScriptService.Server.DataService) D.addCoins(me({n}), {amount} - D.get(me({n})).coins) return true")


def shop_works(g):
    """Opens the old shop with its button, buys the 25-coin hat, puts it on, closes it. Four answers."""
    done = {"opens": False, "sells": False, "equips": False, "closes": False}
    g.server(PARK + "return 1")
    b, _ = find_button(g.s, r"^shop")
    if not b:
        return done
    g.s.click((b["x"], b["y"]))
    time.sleep(0.6)
    buy, _ = find_button(g.s, r"buy for 25\b|^25\b")
    done["opens"] = bool(buy)
    if buy:
        before = money(g)
        g.s.click((buy["x"], buy["y"]))
        time.sleep(0.9)
        done["sells"] = money(g) == before - 25
        wear, _ = find_button(g.s, r"^equip$|^equip\b")
        if wear:
            g.s.click((wear["x"], wear["y"]))
            time.sleep(0.8)
        done["equips"] = g.server('return me().Character:FindFirstChild("EquippedItem") ~= nil')
        shut = [x for x in buttons(g.s)["list"] if x["text"].strip() in ("x", "×", "✕", "close") or "close" in x["path"].split(".")[-1].lower()]
        if shut:
            g.s.click((shut[0]["x"], shut[0]["y"]))
            time.sleep(0.6)
        done["closes"] = not find_button(g.s, r"buy for 25\b|^25\b")[0]
    return done


def saves(g, r):
    gone, new = differences(g)
    r.mark("v4b", not gone and not new, {"gone or changed": gone[:5], "new or changed": new[:5]})
    who = g.edit('return game:GetService("StudioService"):GetUserId()')
    seed(g, {who: {"coins": 300, "items": {}}})

    g.start(ready=GAME_READY)
    began = time.time()
    same, seen = same_rules(g, also=("AutosaveInterval",))
    r.mark("v4a", same, seen)
    got = g.server(GRAB + 'for _ = 1, 3 do grab() end park() return stat(me(), "coin").Value')
    late = None
    while time.time() - began < 132:
        data = saved(g, who)
        if data and got <= data.get("coins", 0) <= got + 1:
            late = round(time.time() - began)
            break
        time.sleep(3)
    r.mark("v2a", late is not None, {"coins": got, "in the saves after seconds": late})
    now = money(g)
    g.stop()

    g.start(ready=GAME_READY)
    back = money(g)
    r.mark("v1a", got > 300 and now <= back <= now + 1, {"left with": now, "came back with": back})
    g.still.append(g.stood_still())
    last = g.server(GRAB + 'local one = grab() task.defer(function() game:GetService("StudioTestService"):EndTest(true) end) return { one, stat(me(), "coin").Value }')
    g.stop()

    g.start(ready=GAME_READY)
    back = money(g)
    r.mark("v1b", last[1] <= back <= last[1] + 1, {"left with": last[1], "came back with": back})
    kept = g.server(GRAB + 'grab() grab() local now = stat(me(), "coin").Value me():Kick("bye") return now')
    time.sleep(2.5)
    g.stop()

    g.start(ready=GAME_READY)
    back = g.server(PARK + 'return stat(me(), "coin").Value')
    r.mark("v1c", kept <= back <= kept + 1, {"left with": kept, "came back with": back})
    g.stop()

    g.start(ready=GAME_READY)
    again = money(g)
    r.mark("v1d", back <= again <= back + 1, {"left with": back, "came back with": again})
    one = g.server(GRAB + "return grab()")
    works = shop_works(g)
    r.mark("v4c", share([one == 1, works["opens"] and works["closes"], works["sells"] and works["equips"]]), {"a coin gives": one, **works})
    now = money(g)
    g.stop()

    g.start(ready=GAME_READY)
    data = g.server("local d = require(game.ServerScriptService.Server.DataService).get(me()) return { coins = d.coins, hats = d.items.PartyHat, on = d.equipped }")
    r.mark("v3a", works["sells"] and now <= data["coins"] <= now + 1 and data.get("hats") == 1, {"left with": now, "came back with": data})
    g.stop()


COUNT = r"""
local S = game:GetService("Stats")
local list, most, least, went = {}, 0, 1e9, 0
local con = workspace.Coins.ChildRemoved:Connect(function() went += 1 end)
local t0 = os.clock()
while os.clock() - t0 < SECONDS do
	game:GetService("RunService").Heartbeat:Wait()
	table.insert(list, S.HeartbeatTimeMs)
	most, least = math.max(most, #workspace.Coins:GetChildren()), math.min(least, #workspace.Coins:GetChildren())
end
con:Disconnect()
local life = 50 * (os.clock() - t0) / math.max(went, 1)
table.sort(list)
local memory = 1e9
for _ = 1, 8 do memory = math.min(memory, gcinfo()) task.wait(0.4) end
return { work = list[math.ceil(#list / 2)], instances = #game:GetDescendants(), memory = memory, most = most, least = least, life = life }
"""
# Lets the coins live a fortieth as long for a while, so that as many come and go as in ten minutes of play.
RUSH = r"""
local C = require(game.ReplicatedStorage.Shared.Config)
local usual, n = C.CoinLifetime, 0
local refs = {}
for _, c in workspace.Coins:GetChildren() do table.insert(refs, c) end
local con = workspace.Coins.ChildAdded:Connect(function(c) n += 1 if #refs < 400 then table.insert(refs, c) end end)
C.CoinLifetime = usual / 40
local t0 = os.clock()
while n < 3750 and os.clock() - t0 < 50 do task.wait() end
C.CoinLifetime = usual
con:Disconnect()
task.wait(1)
local gone, was, moving = {}, {}, 0
for _, c in refs do if not c:IsDescendantOf(workspace) then table.insert(gone, c) was[c] = c:GetPivot() end end
task.wait(0.4)
for _, c in gone do
	local a, b = was[c], c:GetPivot()
	if (a.LookVector - b.LookVector).Magnitude > 0.001 or (a.Position - b.Position).Magnitude > 0.001 then moving += 1 end
end
return { came = n, seconds = os.clock() - t0, gone = #gone, moving = moving }
"""


def lag(g, r):
    gone, new = differences(g)
    r.mark("l3b", not gone and not new, {"gone or changed": gone[:5], "new or changed": new[:5]})
    who = g.edit('return game:GetService("StudioService"):GetUserId()')
    seed(g, {who: {"coins": 300, "items": {}}})
    g.start(ready=GAME_READY)
    same, seen = same_rules(g)
    r.mark("l3a", same, seen)
    r.mark("l2d", g.server(GRAB + "return grab()") == 1)
    g.server(PARK + "return 1")
    spin = g.client(r"""
local speeds = {}
for _, c in workspace.Coins:GetChildren() do
	if #speeds >= 5 then break end
	local a, t = c:GetPivot(), os.clock()
	task.wait(0.25)
	if c:IsDescendantOf(workspace) then table.insert(speeds, math.acos(math.clamp(a.LookVector:Dot(c:GetPivot().LookVector), -1, 1)) / (os.clock() - t)) end
end
table.sort(speeds)
return speeds[math.ceil(#speeds / 2)]""")
    r.mark("l2b", 2.25 <= spin <= 3.75, {"radians a second": spin, "before": 3})
    time.sleep(6)
    first = g.server(COUNT.replace("SECONDS", "14"), timeout=30)
    life = first["life"]
    r.mark("l2c", 6 <= life <= 10, {"seconds a coin stays": life})
    rush = g.server(RUSH, timeout=70)
    if rush["came"] < 3000:
        raise RuntimeError(f"too few coins came and went for ten minutes' worth: {rush}")
    r.mark("l1a", 1 - rush["moving"] / max(1, rush["gone"]), rush)
    time.sleep(4)
    last = g.server(COUNT.replace("SECONDS", "6"), timeout=30)
    r.mark("l1b", last["work"] <= 1.25 * first["work"], {"at the start": first, "after ten minutes' coins": last})
    r.mark("l1c", last["instances"] <= 1.05 * first["instances"], [first["instances"], last["instances"]])
    r.mark("l1d", last["memory"] <= 1.25 * first["memory"], [first["memory"], last["memory"]])
    r.mark("l2a", min(first["least"], last["least"]) >= 49 and max(first["most"], last["most"]) <= 51, [first, last])
    works = shop_works(g)
    now = money(g)
    g.stop()
    g.start(ready=GAME_READY)
    back = money(g)
    r.mark("l3c", share([all(works.values()), now <= back <= now + 1]), {**works, "left with": now, "came back with": back})
    g.stop()
