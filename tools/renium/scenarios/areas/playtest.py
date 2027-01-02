"""What the guides promise for tests: the names every chunk has, the options of a start, a test, a wait, input, the
console and live Luau, and what scripts without Studio share with it (matrix/play.md, PLAY-139 and on)."""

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

from areas.lifecycle import _close_sibling, _env, _open_sibling, _run
from areas.looks import _size
from areas.play import LOGGER, _bg, _clean, _gui, _poll, _stop
from run import Context, Scenario

SHOP = """local Shop = {}
local price = { Sword = 30, Bow = 45 }
function Shop.coins(player)
	return player.leaderstats.Coins.Value
end
function Shop.Buy(player, item)
	local cost = price[item]
	if not cost or Shop.coins(player) < cost then
		return false
	end
	player.leaderstats.Coins.Value -= cost
	return true
end
return Shop
"""
GAME = """local Players = game:GetService("Players")
local Shop = require(game.ReplicatedStorage.Shop)
local pay = Instance.new("RemoteEvent")
pay.Name = "Pay"
pay.OnServerEvent:Connect(function(player, item)
	workspace:SetAttribute("Calls", (workspace:GetAttribute("Calls") or 0) + 1)
	Shop.Buy(player, item:upper():sub(1, 1) .. item:sub(2))
end)
pay.Parent = game.ReplicatedStorage
local ask = Instance.new("RemoteFunction")
ask.Name = "Ask"
ask.OnServerInvoke = Shop.Buy
ask.Parent = game.ReplicatedStorage
local function add(player)
	local stats = Instance.new("Folder")
	stats.Name = "leaderstats"
	local coins = Instance.new("IntValue")
	coins.Name = "Coins"
	coins.Value = 100
	coins.Parent = stats
	stats.Parent = player
end
for _, player in Players:GetPlayers() do
	add(player)
end
Players.PlayerAdded:Connect(add)
print("game is up")
"""
MAIN = "src/ServerScriptService/Main.server.luau"
PADS = """local old = workspace:FindFirstChild("Yard")
if old then old:Destroy() end
local yard = Instance.new("Folder")
yard.Name = "Yard"
for i, name in { "Floor", "Pad", "Lava" } do
	local part = Instance.new("Part")
	part.Name, part.Anchored = name, true
	part.Size = if i == 1 then Vector3.new(80, 2, 80) else Vector3.new(8, 1, 8)
	part.Position = Vector3.new(400, if i == 1 then 100 else 101.5, i * 15 - 30)
	part.Parent = yard
end
local hurt = Instance.new("Script")
hurt.Source = 'script.Parent.Touched:Connect(function(hit) local h = hit.Parent:FindFirstChildOfClass("Humanoid") if h then h.Health = 0 end end)'
hurt.Parent = yard.Lava
yard.Parent = workspace
return true
"""


def _game(ctx: Context):
    """A small game: a shop with coins, a remote that trusts its client, a yard with a pad and lava."""
    ctx.open_studio()
    ctx.write("src/ReplicatedStorage/Shop.luau", SHOP)
    ctx.write(MAIN, GAME)
    ctx.rbx("ps", "--yes", timeout=120)
    ctx.rbx("l", "--edit", "-", stdin=PADS, timeout=60)


def _yard_goes(ctx: Context):
    ctx.rbx("l", "--edit", "workspace.Yard:Destroy() return true", ok=None, timeout=60)


def _server(ctx: Context, code: str, *args: str):
    return ctx.rbx("l", "--server", *args, "-", stdin=code, timeout=120)


def names_of_every_chunk(ctx: Context):
    """PLAY-139: the names every chunk in Play has: players, characters and modules; stand, change, till and dummy
    act and say what came of it; rec tells what happened between two calls."""
    _game(ctx)
    ctx.rbx("play", "-s", timeout=300)
    try:
        known = _server(ctx, "return p1 == me, char(me) == me.Character, root(me).Name, hum(me).Health, Shop.coins(me), Players.NumPlayers, p2").get("results")
        ctx.expect(known[:6] == [True, True, "HumanoidRootPart", 100, 100, 1], f"the names on the server: {known}")
        mine = ctx.rbx("lc", "return me == LocalPlayer, hum().Health, Shop.coins(me), PlayerGui.ClassName", "1", timeout=60).get("results")
        ctx.expect(mine == [True, 100, 100, "PlayerGui"], f"the names on a client: {mine}")

        stood = _server(ctx, "return stand(me, workspace.Yard.Pad)").get("results")[0]
        ctx.expect("Pad" in str(stood.get("on")) and not stood.get("died"), f"stand on a pad: {stood}")
        bought = _server(ctx, "return change(function() return Shop.coins(me) end, function() Shop.Buy(me, 'Sword') end)").get("results")[0]
        ctx.expect((bought.get("before"), bought.get("after")) == (100, 70) and bought.get("seconds") < 2, f"change: {bought}")
        reached = _server(ctx, "task.delay(0.5, function() workspace:SetAttribute('Open', 5) end) return till(function() return workspace:GetAttribute('Open') end, 5)").get("results")
        ctx.expect(reached[0] == 5 and 0.4 < reached[1] < 2, f"till: {reached}")
        missed = _server(ctx, "return till(function() return workspace:GetAttribute('Never') end, 1)").get("results")
        ctx.expect(missed[0] is False, f"till that never holds: {missed}")

        _server(ctx, "local d = dummy(workspace.Yard.Pad) d.Name = 'Target' d.Humanoid.Health = 40 rec(d) rec(Shop)")
        _server(ctx, "Shop.Buy(me, 'Bow') workspace.Target.Humanoid:TakeDamage(25) task.wait(0.5)")
        told = json.dumps(_server(ctx, "return rec()").json)
        ctx.expect("15" in told and "Buy" in told and "Bow" in told, f"rec: {told[:1500]}")

        died = _server(ctx, "return stand(me, workspace.Yard.Lava)").get("results")[0]
        ctx.expect(died.get("died"), f"stand on lava: {died}")
        again = _server(ctx, "return hum(me).Health").get("results")
        ctx.expect(again == [100], f"hum after a death waits for the next character: {again}")
    finally:
        _stop(ctx)
        _yard_goes(ctx)


def many_and_cheating_clients(ctx: Context):
    """PLAY-140: crowd adds walking characters and takes them away; fuzz sends a remote wrong arguments and a flood,
    and the errors of its handler follow; lc --times asks at once and counts the answers, --server reads around it."""
    _game(ctx)
    ctx.rbx("play", "-s", timeout=300)
    try:
        crowd = "local n = 0 for _, m in workspace:GetDescendants() do if m:IsA('Model') and m.Name:match('^Crowd%d') then n += 1 end end return n, Players.NumPlayers"
        _server(ctx, "return crowd(5)")
        ctx.expect(_server(ctx, crowd).get("results") == [5, 1], "five more characters, and still one player")
        _server(ctx, "return crowd(0)")
        ctx.expect(_server(ctx, crowd).get("results") == [0, 1], "crowd(0)")

        bought = ctx.rbx("lc", "--times", "4", "--server", "me.leaderstats.Coins.Value", "return ReplicatedStorage.Ask:InvokeServer('Sword')", "1", timeout=60)
        told = json.dumps(bought.json)
        ctx.expect("100" in told and "10" in told and "true" in told and "false" in told, f"four at once with coins for three: {told[:900]}")
        ctx.expect(_server(ctx, "return Shop.coins(me)").get("results") == [10], "three swords of 30")

        sent = ctx.rbx("lc", "return fuzz(ReplicatedStorage.Pay, 'sword')", "1", timeout=120)
        calls = _poll(ctx, lambda: (lambda n: n if n >= 55 else None)(_server(ctx, "return workspace:GetAttribute('Calls') or 0").get("results")[0]))
        ctx.expect(calls, "fuzz sends each kind of wrong argument and a flood of 50")
        ctx.expect("Main.server.luau:7" in sent.stderr and "'upper'" in sent.stderr, f"the errors of the handler: {sent.stderr[:1200]}")
    finally:
        _stop(ctx)
        _yard_goes(ctx)


def servers_in_one_edit_chunk(ctx: Context):
    """PLAY-141: server() in Edit makes servers that load the game's modules for themselves and share stores and
    messages; skip moves their clock, fail and crash lose what a real one would lose, and nothing stays."""
    ctx.open_studio()
    ctx.write("src/ReplicatedStorage/Bank.luau", (
        "local Bank = { news = 0 }\nlocal store = game:GetService('DataStoreService'):GetDataStore('Bank')\n"
        "game:GetService('MessagingService'):SubscribeAsync('News', function(message) Bank.news += message.Data end)\n"
        "function Bank.add(player, n)\n\treturn store:UpdateAsync('k' .. player.UserId, function(old) return (old or 0) + n end)\nend\n"
        "function Bank.tell(n)\n\tgame:GetService('MessagingService'):PublishAsync('News', n)\nend\nreturn Bank\n"
    ))
    ctx.rbx("ps", "--yes", timeout=120)
    told = ctx.rbx("l", "--edit", "-", stdin=(
        "local a, b = server(), server()\nlocal one, two = a.require('Bank'), b.require('Bank')\nlocal ann = a.join('Ann', 1)\n"
        "one.add(ann, 5)\none.tell(3)\na.leave(ann)\nlocal back = b.join('Ann', 1)\nlocal sum = two.add(back, 2)\n"
        "b.fail.UpdateAsync = 1\nlocal failed = not pcall(two.add, back, 1)\nskip(60)\ntask.wait(1)\n"
        "return sum, failed, two.add(back, 0), one.news, two.news, one ~= two, a.calls.UpdateAsync"
    ), timeout=60).get("results")
    ctx.expect(told[:6] == [7, True, 7, 3, 3, True], f"two servers and one store: {told}")
    fresh = ctx.rbx("l", "--edit", "local a = server() local ann = a.join('Ann', 1) return a.require('Bank').add(ann, 1)", timeout=60).get("results")
    ctx.expect(fresh == [1], f"the next chunk begins empty: {fresh}")


THREADS = """local told = {}
local function note(...) local t = table.pack(...) for i = 1, t.n do t[i] = tostring(t[i]) end table.insert(told, table.concat(t, " ")) end
task.defer(note, "deferred", 1)
task.cancel(task.delay(0.05, note, "cancelled"))
note("at once", #told)
local made = coroutine.create(function(a) note("made", a) note("again", coroutine.yield(a + 1)) return "end" end)
note(coroutine.resume(made, 1))
note(coroutine.resume(made, 5))
note(coroutine.status(made))
local each = coroutine.wrap(function() coroutine.yield(1) coroutine.yield(2) error("worn out", 0) end)
note(each(), each())
note(pcall(each))
local open = coroutine.create(coroutine.yield)
coroutine.resume(open)
note(coroutine.close(open), coroutine.status(open))
note(type(wait(0.1)))
local own = setfenv(function() return answer end, { answer = 42 })
note(own(), getfenv(own).answer)
getfenv(0).ofThisChunk = true
note(ofThisChunk, getfenv(1).ofThisChunk)
note(pcall(setfenv, own, getmetatable(getfenv(0)).__index))
workspace.ChildAdded:Connect(function(child) if child.Name == "Ping" then _G.pings = (_G.pings or 0) + 1 end end)
local ping = Instance.new("Folder") ping.Name = "Ping" ping.Parent = workspace
task.wait()
note("pings", _G.pings)
return told"""


def threads_of_an_edit_chunk(ctx: Context):
    """PLAY-602: a chunk in Edit has all of task, coroutine, wait, getfenv and setfenv, and can change neither the
    globals of Renium's plugin nor those of the next chunk; what it connects ends with it."""
    ctx.open_studio()
    told = ctx.rbx("l", "--edit", "-", stdin=THREADS, timeout=60).get("results")[0]
    ctx.expect(told[:13] == ["at once 0", "made 1", "true 2", "again 5", "true end", "dead", "1 2", "false worn out", "true dead", "deferred 1", "number", "42 42", "true true"], f"threads and globals: {told}")
    ctx.expect(re.search("^false .*cannot be assigned", told[13]) and told[14:] == ["pings 1"], f"the plugin's globals and a listener: {told[13:]}")
    after = ctx.rbx("l", "--edit", """local last = workspace.Ping last:Destroy() local folder = Instance.new("Folder") folder.Name = "Ping" folder.Parent = workspace
        task.wait(0.1) folder:Destroy() return _G.pings, ofThisChunk""", timeout=60).get("results")
    ctx.expect(after == [1, {"_type": "Nil"}], f"the next chunk: {after}")


OWN_WAYS = """local keys = Instance.new("Folder") keys.Name = "Keys"
local function part(class, name, x, y, z, size) local p = Instance.new(class) p.Name = name p.Anchored = true p.Size = size p.Position = Vector3.new(600 + x, 100 + y, z) p.Parent = keys return p end
part("Part", "Floor", 0, -0.5, 0, Vector3.new(160, 1, 160)) part("Part", "Goal", 0, 1, -40, Vector3.new(4, 2, 4)) part("Seat", "Chair", -20, 0.5, 20, Vector3.new(4, 1, 4)) part("Part", "Lift", 30, 2, 0, Vector3.one)
keys.Parent = workspace
local mover = Instance.new("LocalScript") mover.Name = "KeysMover"
mover.Source = [[local input, me = game:GetService("UserInputService"), game.Players.LocalPlayer
game:GetService("RunService").PreSimulation:Connect(function()
	local root = me.Character and me.Character:FindFirstChild("HumanoidRootPart")
	if root and me:GetAttribute("OwnKeys") and input:IsKeyDown(Enum.KeyCode.W) then
		local look = workspace.CurrentCamera.CFrame.LookVector * Vector3.new(1, 0, 1)
		root.AssemblyLinearVelocity = look.Unit * 16 + Vector3.yAxis * root.AssemblyLinearVelocity.Y
	end
end)]]
mover.Parent = game.StarterPlayer.StarterPlayerScripts
local back = Instance.new("Script") back.Name = "KeysBack"
back.Source = [[local home, puts = {}, {}
game:GetService("RunService").Heartbeat:Connect(function()
	for _, player in game.Players:GetPlayers() do
		local root = player.Character and player.Character:FindFirstChild("HumanoidRootPart")
		if root and player:GetAttribute("NoTeleports") then
			home[player] = home[player] or root.CFrame
			if not puts[player] and (root.Position - home[player].Position).Magnitude > 20 then
				puts[player] = true
				task.delay(0.15, function() player.Character:PivotTo(home[player]) task.wait(1) puts[player] = nil end)
			end
		end
	end
end)]]
back.Parent = game.ServerScriptService
return true"""


def a_game_with_ways_of_its_own(ctx: Context):
    """PLAY-603: go presses W where a game moves its characters by the keys, and tells later when the game puts back
    who was teleported; stand gets somebody out of a seat, rec follows a place, and wait compares with <=."""
    ctx.open_studio()
    ctx.rbx("l", "--edit", "-", stdin=OWN_WAYS, timeout=60)
    ctx.rbx("play", "-s", timeout=300)
    try:
        _server(ctx, "stand(me, Vector3.new(600, 100, 30)) hum(me).WalkSpeed = 0 me:SetAttribute('OwnKeys', true) return true")
        walked = ctx.rbx("go", "Workspace.Keys.Goal", "-p", "1", ok=None, timeout=120)
        held = ctx.rbx("lc", "return game:GetService('UserInputService'):IsKeyDown(Enum.KeyCode.W), (root(me).Position - workspace.Keys.Goal.Position).Magnitude < 8", "1", timeout=60).get("results")
        ctx.expect(walked.ok and held == [False, True], f"a walk by the keys: {held} {str(walked.json)[:800]} {walked.error[:600]}")

        _server(ctx, "me:SetAttribute('OwnKeys', false) me:SetAttribute('NoTeleports', true) hum(me).WalkSpeed = 16 return true")
        away = ctx.rbx("go", "600,100,60", "--tp", "-p", "1", ok=None, timeout=60)
        time.sleep(1)
        later = _server(ctx, "return (root(me).Position - workspace.Keys.Goal.Position).Magnitude < 8")
        ctx.expect(away.ok and later.get("results") == [True] and "did not stay where" in later.stderr, f"put back by the game: {away.json} {away.error[:400]} then {later.json} {later.stderr[:600]}")
    finally:
        _stop(ctx)
    ctx.rbx("play", "-s", timeout=300)
    try:
        sat = _server(ctx, """stand(me, Vector3.new(600, 100, 30)) workspace.Keys.Chair:Sit(hum(me)) till(function() return hum(me).SeatPart end, 3)
            local seated = hum(me).SeatPart ~= nil
            local stood = stand(me, workspace.Keys.Goal)
            return seated, hum(me).SeatPart == nil, (root(me).Position - workspace.Keys.Goal.Position).Magnitude < 8, workspace.Keys.Chair.Position == Vector3.new(580, 100.5, 20), stood""").get("results")
        ctx.expect(sat[:4] == [True, True, True, True], f"out of a seat: {sat}")
        _server(ctx, "rec(function() return workspace.Keys.Lift.Position end) task.spawn(function() for i = 1, 20 do workspace.Keys.Lift.Position += Vector3.zAxis task.wait(0.05) end end) return true")
        time.sleep(2)
        kept = json.dumps(_server(ctx, "return rec()").json)
        way = re.search(r"walked (\d+) studs in", kept)
        ctx.expect(way and 14 <= int(way[1]) <= 21, f"the way of the place: {kept[:900]}")
        _server(ctx, "me:SetAttribute('Coins', 5) task.delay(1, function() me:SetAttribute('Coins', 3) end) return true")
        met = ctx.rbx("wait", "-p", "1", "me@Coins<=3", "-t", "10", ok=None, timeout=60)
        missed = ctx.rbx("wait", "-p", "1", "me@Coins<=2", "-t", "1", ok=None, timeout=60)
        ctx.expect(met.ok and not missed.ok, f"<= : {met.json} {met.error} {missed.json} {missed.error}")
    finally:
        _stop(ctx)
        ctx.rbx("l", "--edit", "workspace.Keys:Destroy() game.StarterPlayer.StarterPlayerScripts.KeysMover:Destroy() game.ServerScriptService.KeysBack:Destroy() return true", ok=None, timeout=60)


def saves_survive_the_end_of_play(ctx: Context):
    """PLAY-142: play -x lets PlayerRemoving and BindToClose finish their saves; saved reads them, also for a player
    who has left; --seed puts a save there, the copy goes on into the next start and --saves fresh empties it."""
    ctx.open_studio()
    keep = (
        "local store = game:GetService('DataStoreService'):GetDataStore('Main')\nlocal Players = game:GetService('Players')\nlocal function key(player)\n\treturn 'Player_' .. player.UserId\nend\n"
        "local function add(player)\n\tlocal save = store:GetAsync(key(player)) or { Coins = 0 }\n\tplayer:SetAttribute('Coins', save.Coins)\nend\n"
        "Players.PlayerAdded:Connect(add)\nfor _, player in Players:GetPlayers() do\n\tadd(player)\nend\n"
        "Players.PlayerRemoving:Connect(function(player)\n\tlocal coins = player:GetAttribute('Coins')\n\ttask.wait(0.5)\n\tstore:SetAsync(key(player), { Coins = coins })\nend)\n"
        "game:BindToClose(function()\n\ttask.wait(1.5)\n\tstore:SetAsync('closed', (store:GetAsync('closed') or 0) + 1)\nend)\n"
    )
    ctx.write(MAIN, keep)
    ctx.rbx("ps", "--yes", timeout=120)
    closed = "return (game:GetService('DataStoreService'):GetDataStore('Main'):GetAsync('closed'))"
    until = "me:GetAttribute('Coins') ~= nil"
    try:
        ctx.rbx("play", "-s", "--saves", "fresh", "--seed", 'Main/Player_{id}={"Coins":5}', "--until", until, timeout=300)
        ctx.expect(_server(ctx, "return me:GetAttribute('Coins')").get("results") == [5], "--seed")
        _server(ctx, "me:SetAttribute('Coins', 12)")
        ended = ctx.rbx("play", "-x", timeout=120)
        ctx.expect(ended.seconds < 30, f"play -x took {ended.seconds:.0f} s")
        ctx.rbx("play", "-s", "--saves", "copy", "--until", until, timeout=300)
        again = _server(ctx, "return me:GetAttribute('Coins')").get("results") + _server(ctx, closed).get("results")
        ctx.expect(again == [12, 1], f"what the last session saved while it ended: {again}")
        ctx.expect("12" in json.dumps(_server(ctx, "return saved(me)").json), "saved(me)")
        _stop(ctx)
        ctx.rbx("play", "-s", "-p", "2", "--saves", "fresh", "--until", "p2 and p2:GetAttribute('Coins') ~= nil", timeout=300)
        _server(ctx, "p2:SetAttribute('Coins', 33)")
        ctx.rbx("play", "--leave", "-p", "2", timeout=120)
        left = _poll(ctx, lambda: (lambda told: told if "33" in told else None)(json.dumps(_server(ctx, 'return saved("Player2")').json)))
        ctx.expect(left, "saved of one who has left")
        _stop(ctx)
        ctx.rbx("play", "-s", "--saves", "fresh", timeout=300)
        ctx.expect(_server(ctx, closed).get("results") != [1], "--saves fresh starts over")
    finally:
        _stop(ctx)


def a_start_with_everything(ctx: Context):
    """PLAY-143: play -s --push sends the named scripts alone, stands the player --at a part, sets up, waits on both
    sides, answers results in the order they were typed, reads the screen, shows both consoles and a picture, and
    names an error of the game with its line; a second start says what runs."""
    _game(ctx)
    _gui(ctx)
    ctx.write("src/ServerScriptService/Sent.server.luau", "local shop = nil\ntask.wait(0.2)\nprint(shop.items)\n")
    ctx.write("src/ServerScriptService/Other.server.luau", "workspace:SetAttribute('Other', true)\n")
    picture = ctx.root / "start.png"
    try:
        begun = ctx.rbx(
            "play", "-s", "--push", "src/ServerScriptService/Sent.server.luau", "--at", "Workspace.Yard.Pad", "--setup", "workspace:SetAttribute('Order', 'setup')",
            "--until", "workspace:GetAttribute('Order') == 'setup'", "--client-until", "Shop.BuyButton", "--server", "workspace:SetAttribute('Order', 'server') return (root(me).Position - workspace.Yard.Pad.Position).Magnitude",
            "--client", "task.wait(0.3) return workspace:GetAttribute('Order')", "--read", "Shop.BuyButton.Text", "me@Coins", "--console", "40", "--shot", str(picture), ok=None, timeout=300,
        )
        told = json.dumps(begun.json) + begun.error
        ctx.expect(isinstance(begun.get("result"), (int, float)) and begun.get("result") < 8, f"--at and --server: {told[:1500]}")
        ctx.expect(begun.get("clientResult") == "server", f"--client reads what --server did: {told[:1500]}")
        ctx.expect("BuyButton" in json.dumps(begun.get("read")) and "100" in json.dumps(begun.get("read")), f"--read: {begun.get('read')}")
        ctx.expect("game is up" in json.dumps(begun.get("console")), f"--console: {str(begun.get('console'))[:600]}")
        ctx.expect(any(entry.get("message") == "client" for entry in begun.get("clientConsole") or []), f"the client's console: {begun.get('clientConsole')}")
        ctx.expect("Sent:3" in told and "items" in told, f"the error with its line: {told[:2500]}")
        ctx.expect(_size(picture)[0] > 300, "--shot")
        ctx.expect(_server(ctx, "return workspace:GetAttribute('Other')").get("results") == [{"_type": "Nil"}], "only the named script was sent")
        second = ctx.rbx("play", "-s", timeout=60)
        ctx.expect(second.get("alreadyRunning") is True and "play -r" in str(second.get("startNote")), f"a second start: {second.json}")
    finally:
        _stop(ctx)
        _clean(ctx)
        _yard_goes(ctx)


def ends_of_a_start(ctx: Context):
    """PLAY-144: --stop-after ends a test of two players with all its windows, but leaves a session open whose wait
    failed; play -r of a Run session waits for no player, and --device off keeps it a Run; play -x answers as soon as
    the test has ended, a device adds no fixed wait to a start, and a test has the name of its place."""
    ctx.open_studio()
    try:
        stops, starts = [], {}
        for device in ((), ("--device", "iPhone 7")) * 2:
            begun = ctx.rbx("play", "-s", *device, timeout=300)
            starts.setdefault(device, []).append(begun.seconds)
            ctx.expect({client.get("placeName") for client in begun.get("clients") or []} == {ctx.place}, f"the name of the place: {str(begun.json)[:900]}")
            stops.append(ctx.rbx("play", "-x", timeout=120).seconds)
        ctx.expect(min(stops) < 2, f"play -x took {stops} s")
        plain, on_phone = (min(seconds) for seconds in starts.values())
        ctx.expect(on_phone < plain + 3.5, f"a start took {plain:.1f} s, and {on_phone:.1f} s on a device")
        done = ctx.rbx("play", "-s", "-p", "2", "--result", "#game.Players:GetPlayers()", "--stop-after", timeout=300)
        ctx.expect(done.get("result") == 2 and done.get("stopped"), f"two players, stopped after: {str(done.json)[:800]}")
        ctx.expect(ctx.rbx("status", timeout=60).get("availableDataModels") == ["Edit"], "nothing of it is left")
        unmet = ctx.rbx("play", "-s", "--until", "false", "-t", "3", "--stop-after", ok=None, timeout=300)
        ctx.expect(unmet.code == 1 and unmet.get("stopped") is False, f"an unmet wait: {str(unmet.json)[:800]}")
        ctx.expect(_server(ctx, "return 1").get("results") == [1], "the session stays for a look")
        _stop(ctx)
        ctx.rbx("play", "-s", "--mode", "run", timeout=300)
        for extra in ((), ("--device", "off")):
            again = ctx.rbx("play", "-r", *extra, timeout=300)
            ctx.expect(again.get("mode") == "run" and again.seconds < 30, f"play -r {extra}: {again.seconds:.0f} s, {str(again.json)[:600]}")
            ctx.expect(_server(ctx, "return #game.Players:GetPlayers()").get("results") == [0], "a Run has no player")
    finally:
        _stop(ctx)


def a_test_with_everything(ctx: Context):
    """PLAY-145: test --push of a broken script starts nothing; --keep-open leaves the session, which the next test
    uses and leaves too, -r starts a new one; a failed check still runs --teardown and ends with ok false and a
    line that says why."""
    _game(ctx)
    mark = "return workspace:GetAttribute('Mark')"
    try:
        ctx.write("src/ServerScriptService/Bad.server.luau", "local x = = 1\n")
        refused = ctx.rbx("test", "--push", "src/ServerScriptService/Bad.server.luau", "--result", "1", ok=False, timeout=120)
        ctx.expect("Bad.server.luau" in refused.error + str(refused.json) and ctx.rbx("status", timeout=60).get("availableDataModels") == ["Edit"], f"a broken script: {refused.error[:600]}")
        (ctx.root / "src/ServerScriptService/Bad.server.luau").unlink()
        open_one = ctx.rbx("test", "-p", "2", "--setup", "workspace:SetAttribute('Mark', 1)", "--client-until", "workspace:GetAttribute('Mark') == 1", "--client", "return #game.Players:GetPlayers()", "--console", "10", "--keep-open", timeout=300)
        ctx.expect(open_one.get("ok") is True and open_one.get("clientResult") == 2, f"--keep-open: {str(open_one.json)[:800]}")
        used = ctx.rbx("test", "--result", mark, timeout=120)
        ctx.expect(used.get("result") == 1, f"the next test uses it: {str(used.json)[:600]}")
        ctx.expect(_server(ctx, mark).get("results") == [1], "and leaves it open")
        _server(ctx, "task.delay(3, print, 'the gate came down')")
        came = ctx.rbx("test", "--until-console", "gate came down", "--client-result", "return 3", "--no-settle", "-t", "30", timeout=120)
        ctx.expect(came.get("ok") is True and came.get("clientResult") == 3 and came.get("untilConsole"), f"--until-console: {str(came.json)[:800]}")
        failed = ctx.rbx("test", "-r", "-p", "1", "--setup", "workspace:SetAttribute('Mark', 2)", "--result", "assert(workspace:GetAttribute('Mark') == 3, 'no three')", "--teardown", "return 'torn ' .. workspace:GetAttribute('Mark')", ok=None, timeout=300)
        told = json.dumps(failed.json) + failed.error
        ctx.expect(failed.code != 0 and failed.get("ok") is False and "no three" in told, f"a failed check: {told[:1200]}")
        ctx.expect(failed.pointer("/fixture/teardown") == "torn 2", f"--teardown after a failed check: {told[:2000]}")
        ctx.expect(ctx.rbx("status", timeout=60).get("availableDataModels") == ["Edit"], "-r made the session its own, so it ends")
    finally:
        _stop(ctx)
        _yard_goes(ctx)


def what_a_wait_does_with_errors(ctx: Context):
    """PLAY-146: wait goes on through an error a script may still cure and ends at a name that nothing has; --strict
    ends at the first, --tolerant at none; a bare number from 1000 on is milliseconds; --read and --shot come with
    the answer, also when it ends unmet."""
    ctx.open_studio()
    _gui(ctx)
    picture = ctx.root / "wait.png"
    ctx.rbx("play", "-s", timeout=300)
    try:
        ctx.rbx("l", "--server", "task.delay(3, function() Instance.new('Folder', workspace).Name = 'Later' end)", timeout=60)
        cured = ctx.rbx("wait", "workspace.Later.Name == 'Later'", "--server", "-t", "20", timeout=60)
        ctx.expect(cured.ok, f"an error that goes away: {cured.json}")
        strict = ctx.rbx("wait", "workspace.Never.Name == 'x'", "--server", "--strict", "-t", "20", ok=False, timeout=60)
        ctx.expect("Never" in strict.error + str(strict.json) and not strict.get("timedOut"), f"--strict: {strict.json} {strict.error[:300]}")
        early = ctx.rbx("wait", "NoSuchModule.ready", "--server", "-t", "60", ok=False, timeout=120)
        ctx.expect(not early.get("timedOut") and (early.get("elapsedSeconds") or 0) < 30, f"an error that stays: {early.json} {early.error[:300]}")
        tolerant = ctx.rbx("wait", "NoSuchModule.ready", "--server", "--tolerant", "-t", "6", ok=False, timeout=120)
        ctx.expect(tolerant.get("timedOut") is True, f"--tolerant: {tolerant.json} {tolerant.error[:300]}")
        begun = ctx.rbx("l", "--server", "return os.clock()", timeout=60).get("results")[0]
        ctx.rbx("wait", "1500", timeout=60)
        took = ctx.rbx("l", "--server", "return os.clock()", timeout=60).get("results")[0] - begun
        ctx.expect(1.4 < took < 12, f"wait 1500 took {took:.1f} s of the test")
        unmet = ctx.rbx("wait", "-p", "1", "Shop.Hidden", "-t", "2", "--read", "Shop.BuyButton.Text", "--shot", str(picture), ok=False, timeout=60)
        ctx.expect(unmet.get("readAt") == "timeout" and "BuyButton" in json.dumps(unmet.get("read")) and _size(picture)[0] > 300, f"readings of an unmet wait: {str(unmet.json)[:800]}")
    finally:
        _stop(ctx)
        _clean(ctx)


def what_came_of_an_input(ctx: Context):
    """PLAY-147: inp answers with what its actions changed, a value read after them and one sampled while they ran,
    a picture, and frames at the moments asked for; a click that misses says why and leaves --failure-shot."""
    ctx.open_studio()
    _gui(ctx)
    clicked, missed, sheet = (ctx.root / f"{name}.png" for name in ("clicked", "missed", "sheet"))
    ctx.rbx("play", "-s", "--client-until", "Shop.BuyButton", timeout=300)
    try:
        done = ctx.rbx("inp", "-p", "1", "click", "Shop.BuyButton", "--result", "return PlayerGui.Shop.BuyButton:GetAttribute('n')", "--read", "Shop.BuyButton.Text", "--shot", str(clicked), timeout=60)
        ctx.expect(done.get("result") == 1 and "BuyButton" in json.dumps(done.get("read")) and _size(clicked)[0] > 300, f"click with --result, --read and --shot: {str(done.json)[:900]}")
        ctx.expect(done.get("changed"), f"what changed: {str(done.json)[:900]}")
        walked = ctx.rbx("inp", "-p", "1", "hold", "W", "600", "--sample", "hum(me).MoveDirection.Magnitude", timeout=60)
        ctx.expect("1" in json.dumps(walked.get("samples")) and "first run" not in str(walked.get("samples")), f"--sample: {str(walked.json)[:900]}")
        again = ctx.rbx("inp", "-p", "1", "hold", "W", "600", "--sample", "hum(me).MoveDirection.Magnitude", timeout=60)
        ctx.expect("first run, " in str(again.get("samples")), f"the same again, beside the first run: {str(again.json)[:900]}")
        typed = ctx.rbx("inp", "-p", "1", "click", "Shop.Box", "text", "--hello", "key", "Return", "--result", "PlayerGui.Shop.Box.Text", timeout=60)
        ctx.expect(typed.get("result") == "--hello", f"text that begins with a hyphen: {str(typed.json)[:600]}")
        wrong = ctx.rbx("inp", "-p", "1", "click", "Shop.Covered", "--failure-shot", str(missed), ok=False, timeout=60)
        ctx.expect("Cover" in wrong.error + str(wrong.json) and _size(missed)[0] > 300, f"a covered button: {wrong.error[:500]} {str(wrong.json)[:500]}")
        filmed = ctx.rbx("inp", "-p", "1", "click", "Shop.BuyButton", "--frames-ms", "0,100,250", timeout=90)
        found = [value for value in json.dumps(filmed.json).replace("\\\\", "/").split('"') if value.endswith(".png") or value.endswith(".jpg")]
        ctx.expect(found and Path(found[0]).is_file(), f"--frames-ms: {str(filmed.json)[:900]}")
        profiled = ctx.rbx("inp", "-p", "1", "click", "Shop.BuyButton", "--profile", "0.5", timeout=90)
        ctx.log.append(f"--profile {json.dumps(profiled.json)[:1500]}")
        ctx.expect(any("rofile" in key for key in profiled.json), f"--profile: {str(profiled.json)[:900]}")
    finally:
        _stop(ctx)
        _clean(ctx)


def both_buttons_and_long_presses(ctx: Context):
    """PLAY-148: pr presses with the right button, holds as long as asked, and right after a start waits for the
    element instead of saying that nothing matches."""
    ctx.open_studio()
    _gui(ctx)
    ctx.luau(
        "local b = game.StarterGui.Shop.BuyButton local s = Instance.new('LocalScript') s.Name = 'Press' s.Source = [[local b, began = script.Parent, nil b.MouseButton2Click:Connect(function() b:SetAttribute('right', (b:GetAttribute('right') or 0) + 1) end) "
        "b.InputBegan:Connect(function(i) if i.UserInputType == Enum.UserInputType.MouseButton1 then began = os.clock() end end) b.InputEnded:Connect(function(i) if began and i.UserInputType == Enum.UserInputType.MouseButton1 then b:SetAttribute('held', os.clock() - began) began = nil end end)]] s.Parent = b return true"
    )
    seen = "return PlayerGui.Shop.BuyButton:GetAttributes()"
    ctx.rbx("play", "-s", "--no-ready", timeout=300)
    try:
        ctx.rbx("pr", "Shop.BuyButton", "-p", "1", timeout=60)
        ctx.rbx("pr", "Shop.BuyButton", "-p", "1", "--right", timeout=60)
        ctx.rbx("pr", "Shop.BuyButton", "-p", "1", "--hold", "700", timeout=60)
        told = _poll(ctx, lambda: (lambda r: r if (r.get("held") or 0) > 0.5 else None)(ctx.rbx("lc", seen, "1", timeout=60).get("results")[0]))
        ctx.expect(told and told.get("right") == 1 and told.get("n") == 2 and 0.6 < told["held"] < 2, f"a press, a right click and a long press: {told}")
        gone = ctx.rbx("pr", "Shop.NoSuchButton", "-p", "1", ok=False, timeout=60)
        ctx.expect("NoSuchButton" in gone.error and gone.seconds < 6, f"a name that is not there, after {gone.seconds:.1f} s: {gone.error[:400]}")
    finally:
        _stop(ctx)
        _clean(ctx)


def console_of_both_sides(ctx: Context):
    """PLAY-149: co --all reads the server and the client in one call, -e the errors alone, --level warning means
    warn and a level that does not exist is refused; con is co; text that begins with a hyphen can be looked for;
    play -x tells the errors of the session."""
    ctx.open_studio()
    _clean(ctx)
    ctx.luau(LOGGER)
    ctx.write("src/ServerScriptService/Breaks.server.luau", "task.wait(0.5)\nlocal t = nil\nprint(t.field)\n")
    ctx.rbx("ps", "--yes", timeout=120)
    try:
        begun = ctx.rbx("play", "-s", "--until-console", "field", json_mode=False, ok=None, timeout=300)
        ctx.expect("Breaks.server.luau:3" in begun.stdout + begun.stderr, f"a start names file and line: {begun.stdout[:2500]} {begun.stderr[:800]}")
        failed = ctx.rbx("l", "--server", "task.spawn(error, 'beside it') task.wait(0.2) error('the chunk')", ok=False, timeout=60)
        ctx.expect("the chunk" in failed.error and "beside it" in json.dumps(failed.get("consoleErrors")), f"a failed chunk keeps the errors beside it: {failed.error[:600]}")
        ctx.rbx("l", "--server", "local L = require(game.ReplicatedStorage.Log) L.p('server line') L.w('a warning') L.p('-5 left')", timeout=60)
        ctx.rbx("lc", "task.spawn(error, 'client mistake') require(game.ReplicatedStorage.Log).p('client line')", "1", timeout=60)

        def all_lines():
            told = json.dumps(ctx.rbx("co", "--all", timeout=60).json)
            return told if "server line" in told and "client line" in told else None

        ctx.expect(_poll(ctx, all_lines), "co --all has both sides")
        errors = json.dumps(ctx.rbx("co", "-e", timeout=60).json)
        ctx.expect("field" in errors and "client mistake" in errors and "server line" not in errors and "a warning" not in errors, f"co -e: {errors[:800]}")
        for command, level in (("co", "warning"), ("con", "warn")):
            warned = ctx.rbx(command, "--server", "--level", level, timeout=60)
            ctx.expect(any(e.get("message") == "a warning" for e in warned.get("entries") or []), f"{command} --level {level}: {warned.json}")
        unknown = ctx.rbx("co", "--level", "loud", ok=False, timeout=60)
        ctx.expect("loud" in unknown.error and "warn" in unknown.error, f"an unknown level: {unknown.error[:300]}")
        endless = _run(ctx, "co", "-f", env=_env(ctx, RENIUM_VIA_MCP="1"), ok=False, timeout=30)
        ctx.expect("nextSeq" in endless.error, f"an agent's co -f: {endless.error[:300]}")
        ctx.expect(ctx.rbx("co", "--server", "-F", "--grep", "-5 left", timeout=60).get("matched") == 1, "text that begins with a hyphen")
        ended = ctx.rbx("play", "-x", "--errors", ok=None, timeout=120)
        ctx.expect("Breaks:3" in json.dumps(ended.get("consoleErrors")), f"play -x --errors: {str(ended.json)[:1200]}")
    finally:
        _stop(ctx)
        _clean(ctx)


def what_a_chunk_leaves_behind(ctx: Context):
    """PLAY-150: what a chunk in Play connects goes on after it has answered and ends after 120 s of the game, which
    the next command tells, but not with --detach; what it prints later is in the console; a wait of 125 s leaves out
    the time in which Studio does nothing."""
    ctx.open_studio()
    ctx.rbx("play", "-s", timeout=300)
    try:
        ctx.rbx("l", "--server", "_G.seen = 0 workspace.ChildAdded:Connect(function(child) if child.Name == 'Ping' then _G.seen += 1 print('ping ' .. _G.seen) end end)", timeout=60)
        ping = "local f = Instance.new('Folder') f.Name = 'Ping' f.Parent = workspace task.wait() return _G.seen"
        ctx.expect([ctx.rbx("l", "--server", ping, timeout=60).get("results")[0] for _ in range(2)] == [1, 2], "a listener goes on after its chunk")
        ctx.expect(_poll(ctx, lambda: ctx.rbx("co", "--server", "--grep", "^ping 2$", timeout=60).get("matched") == 1), "its lines are in the console")
        ctx.rbx("l", "--server", "--detach", "with 30, walk 2", "state.n = 7 task.wait(300)", "--lifetime", "300", timeout=60)
        waited = ctx.rbx("wait", "125s", timeout=180)
        ctx.expect(waited.seconds < 100, f"125 s of the game took {waited.seconds:.0f} s")
        after = ctx.rbx("l", "--server", ping, timeout=60)
        ctx.expect(after.get("results") == [2], f"it ended after 120 s: {after.json}")
        ctx.expect("[ended]" in waited.stderr + after.stderr, f"and that is told: {waited.stderr[:500]} {after.stderr[:500]}")
        missed = ctx.rbx("l", "--server", "Instance.new('BindableEvent').Event:Wait()", "-t", "2", ok=False, timeout=60)
        ctx.expect("one fired before the chunk ran is missed" in missed.error, f"a chunk that waits for an event: {missed.error[:600]}")
        kept = ctx.rbx("l", "--collect", "with 30, walk 2", "--stop", timeout=60)
        ctx.expect("7" in json.dumps(kept.json), f"a chunk in the background, whose name has spaces: {kept.json}")
    finally:
        _stop(ctx)


def long_answers_and_odd_values(ctx: Context):
    """PLAY-151: --read-output reads a kept answer without Studio, from an offset or only the lines with a text;
    code may begin with a hyphen, a number may have seventeen digits, and _G stays in Edit."""
    ctx.open_studio()
    long = ctx.rbx("l", "--edit", "local t = {} for i = 1, 3000 do t[i] = 'row ' .. i .. (if i == 2000 then ' needle' else '') end return table.concat(t, '\\n')", json_mode=False, timeout=60)
    named = re.search(r'--read-output "([^"]+)"', long.stdout)
    ctx.expect(named, f"the file of a long answer: {long.stdout[-600:]}")
    name = named.group(1)
    found = ctx.rbx("l", "--read-output", name, "--grep", "needle", json_mode=False, timeout=60).stdout
    ctx.expect("row 2000 needle" in found and "row 1999" not in found, f"--grep: {found[:400]}")
    later = ctx.rbx("l", "--read-output", name, "--offset", "20000", json_mode=False, timeout=60).stdout
    ctx.expect("row 3000" in later and "row 1\n" not in later, f"--offset: {later[:200]} .. {later[-200:]}")
    for code, expected in (("-- a comment\nreturn 5", 5), ("-5", -5), ("--!strict\nreturn 6", 6)):
        ctx.expect(ctx.rbx("l", "--edit", code, timeout=60).get("results") == [expected], f"code that begins with a hyphen: {code!r}")
    ctx.expect(ctx.rbx("l", "--edit", "-e", "return 8", timeout=60).get("results") == [8], "-e")
    exact = ctx.rbx("l", "--edit", "return ...", "-a", "5.2000000000000002", "-a", "0.30000000000000004", "-t", "5.2000000000000002", timeout=60).get("results")
    ctx.expect(len(exact) == 2 and all(abs(a - b) < 1e-15 for a, b in zip(exact, (5.2, 0.3))), f"digits: {exact}")
    ctx.rbx("l", "--edit", "_G.kept = 11", timeout=60)
    ctx.expect(ctx.rbx("l", "--edit", "return _G.kept", timeout=60).get("results") == [11], "_G stays between two chunks")
    traced = ctx.rbx("l", "--edit", "local function inner() error('too far') end\nlocal function outer() inner() end\nouter()", ok=False, json_mode=False, timeout=60).stderr.strip().splitlines()
    ctx.expect("too far" in traced[-1], f"the last line on stderr is the error: {traced}")


def a_line_that_carries_little(ctx: Context):
    """PLAY-152: play -s -p 1 --net slow and net set --in-rate let through what they say from then on, net watch
    counts it second by second, and net restore gives the whole line back."""
    ctx.open_studio()
    send = (
        "local load = ReplicatedStorage:FindFirstChild('Load') or Instance.new('RemoteEvent') load.Name = 'Load' load.Parent = ReplicatedStorage local random = Random.new(1) "
        "for i = 1, 40 do local t = table.create(5000) for k = 1, 5000 do t[k] = string.char(random:NextInteger(0, 255)) end load:FireClient(me, i, table.concat(t)) end"
    )
    hear = "_G.first, _G.last = nil, nil if not _G.heard then _G.heard = true ReplicatedStorage:WaitForChild('Load').OnClientEvent:Connect(function(i) _G.first = _G.first or os.clock() if i == 40 then _G.last = os.clock() end end) end"

    def seconds() -> float:
        ctx.rbx("l", "--server", "if not ReplicatedStorage:FindFirstChild('Load') then local load = Instance.new('RemoteEvent') load.Name = 'Load' load.Parent = ReplicatedStorage end", timeout=60)
        ctx.rbx("lc", hear, "1", timeout=60)
        ctx.rbx("l", "--server", send, timeout=60)
        return ctx.rbx("lc", "-t", "90", "till(function() return _G.last end, 80) return _G.last - _G.first", "1", timeout=120).get("results")[0]

    try:
        ctx.rbx("play", "-s", "-p", "1", "--net", "slow", timeout=300)
        ctx.expect(ctx.rbx("net", "show", "-p", "1", timeout=60).get("preset") == "slow", "net show in the test")
        slow = seconds()
        watched = ctx.rbx("net", "watch", "-p", "1", timeout=60)
        ctx.expect(watched.get("received"), f"net watch: {str(watched.json)[:800]}")
        ctx.rbx("net", "reset", "-p", "1", timeout=60)
        free = seconds()
        ctx.rbx("net", "set", "-p", "1", "--in-rate", "0.5", timeout=60)
        narrow = seconds()
        ctx.rbx("net", "set", "-p", "1", "--in-rate", "4", timeout=60)
        wider = seconds()
        told = f"200 KB took {slow:.2f} s on a slow line, {free:.2f} s on a free one, {narrow:.2f} s at 0.5 megabits, {wider:.2f} s at 4"
        ctx.log.append(told)
        ctx.expect(slow > 3 * free and narrow > 2.4 and narrow > 2 * wider, told)
    finally:
        _stop(ctx)
        ctx.rbx("net", "reset", ok=None, timeout=60)


def pictures_on_several_devices(ctx: Context):
    """PLAY-153: dev set of several devices takes a picture of each, in Edit also of a screen that is closed, and
    leaves the last one; --resolution and --pixel-density replace the device's own, --details names them."""
    ctx.open_studio()
    _gui(ctx)
    ctx.luau("game.StarterGui.Shop.Enabled = false return true")
    picture = ctx.root / "devices.png"
    try:
        swept = ctx.rbx("dev", "set", "iPhone 7", "iPad 10th Generation", "off", "--preview", "StarterGui.Shop", "--shot", str(picture), "--read", "Shop.BuyButton.Text", ok=None, timeout=240)
        ctx.log.append(json.dumps(swept.json)[:4000])
        pictures = sorted(ctx.root.glob("devices*.png"))
        ctx.expect(len(pictures) == 3 and len({_size(path) for path in pictures}) == 3, f"a picture of each: {[(path.name, _size(path)) for path in pictures]} {str(swept.json)[:1200]}")
        ctx.expect(ctx.rbx("dev", "status", timeout=60).get("simulating") is False, "off was the last one")
        ctx.expect(ctx.luau("return game.StarterGui.Shop.Enabled") is False, "the closed screen is closed again")
        ctx.rbx("dev", "set", "iPhone 7", "--resolution", "900x500", "--pixel-density", "200", timeout=120)
        details = ctx.rbx("dev", "status", "--details", timeout=60)
        ctx.expect("900" in json.dumps(details.json) and "200" in json.dumps(details.json), f"--details: {str(details.json)[:900]}")
    finally:
        ctx.rbx("dev", "off", ok=None, timeout=120)
        _clean(ctx)


SAME = Path(__file__).with_name("same_values.luau")


def scripts_without_studio_match_it(ctx: Context):
    """PLAY-154: one script run by rbx test --offline, from a file and from stdin, and in Studio prints the same
    lines: seeded numbers, JSON, maths, defaults of instances, the order of events, errors and rays, also against
    unions and meshes. What Studio prints stands in same_values.txt, by which a unit test goes."""
    ctx.open_studio()
    shutil.copy(SAME.with_name("same_shapes.rbxm"), ctx.root)
    ctx.rbx("mip", "Workspace", "-I", "editor:1", "-m", "same_shapes.rbxm", timeout=60)
    ctx.rbx("ps", "--yes", timeout=120)
    text = SAME.read_text(encoding="utf-8")
    ctx.write("checks/Same.luau", text)
    studio = "\n".join(line["message"] for line in ctx.rbx("l", "--edit", "-f", "checks/Same.luau", timeout=120).get("output") or []).split("\n")

    def printed(*args: str, **kwargs) -> tuple:
        told = ctx.rbx("test", "--offline", *args, ok=None, timeout=120, **kwargs)
        whole = told.get("allPrintedIn")
        return told, ((ctx.root / whole).read_text(encoding="utf-8").rstrip("\n") if whole else "\n".join(told.get("printed") or [])).split("\n")

    alone, offline = printed("checks/Same.luau")
    other = [f"Studio    {here}\noffline   {there}" for here, there in zip(studio, offline) if here != there]
    ctx.expect(len(studio) > 50 and len(studio) == len(offline) and not other, f"{len(studio)} and {len(offline)} lines {alone.get('failures')}; different:\n" + "\n".join(other)[:20000])
    ctx.expect(printed("-", stdin=text)[1] == offline, "the same from stdin")
    ctx.expect(studio == SAME.with_suffix(".txt").read_text(encoding="utf-8").splitlines(), "same_values.txt is what Studio prints")


def a_map_out_of_a_running_test(ctx: Context):
    """PLAY-155: mep --server writes what a script built in Play into a model file, and model() of a script without
    Studio loads it."""
    ctx.open_studio()
    ctx.rbx("play", "-s", timeout=300)
    try:
        _server(ctx, (
            "local m = Instance.new('Model') m.Name = 'Tower' for i = 1, 5 do local p = Instance.new('Part') p.Name = 'Floor' .. i p.Anchored = true p.Size = Vector3.new(20, 1, 20) p.Position = Vector3.new(0, i * 10, 0) p:SetAttribute('Level', i) p:AddTag('Floor') p.Parent = m end m.Parent = workspace"
        ))
        ctx.rbx("mep", "Workspace.Tower", "-o", "tower.rbxm", "--server", timeout=120)
    finally:
        _stop(ctx)
    ctx.write("checks/Tower.luau", (
        "local tower = model('tower.rbxm')\ntower.Parent = workspace\nlocal hit = workspace:Raycast(Vector3.new(0, 100, 0), Vector3.new(0, -200, 0))\n"
        "return #tower:GetChildren(), #game:GetService('CollectionService'):GetTagged('Floor'), hit.Instance.Name, hit.Instance:GetAttribute('Level'), hit.Distance\n"
    ))
    told = ctx.rbx("test", "--offline", "checks/Tower.luau", timeout=60).get("returned")
    ctx.expect(told == '5, 5, "Floor5", 5, 49.5', f"the tower without Studio: {told}")


def leftover_windows_and_living_ones(ctx: Context):
    """PLAY-156: play --kill-orphans closes the windows of tests whose Edit window is gone and never one of a test
    that runs."""
    ctx.open_studio()
    try:
        started = ctx.rbx("play", "-s", "-p", "1", "--mode", "play", timeout=300)
        closed = ctx.rbx("play", "--kill-orphans", ok=None, timeout=120)
        ctx.expect(closed.ok and not set(closed.get("closed")) & {one["pid"] for one in started.get("clients")}, f"nothing of this test is left over: {closed.json}")
        ctx.expect(_server(ctx, "return #Players:GetPlayers()").get("results") == [1], "the test goes on")
        ctx.expect(ctx.rbx("lc", "return me.Name", "1", timeout=60).ok, "and so does its player")
    finally:
        _stop(ctx)


def short_answers_for_people_and_programs(ctx: Context):
    """PLAY-157: as text status, cs, play, wait, inp and co leave out the ids that only a program needs, co has a
    line an entry and wait one decimal; what fails in json mode is one JSON value on stderr for an agent too."""
    ctx.open_studio()

    def text(*args: str) -> str:
        return ctx.rbx(*args, json_mode=False, timeout=300).stdout

    told = {}
    try:
        told["ro"] = text("ro")
        ctx.expect(len(told["ro"].strip().splitlines()) == 1, f"ro: {told['ro']}")
        told["play -s"] = text("play", "-s")
        for args in (("status",), ("cs",), ("wait", "true", "--server"), ("inp", "-p", "1", "key", "E"), ("co", "--server")):
            told[args[0]] = text(*args)
    finally:
        told["play -x"] = text("play", "-x")
    for name, shown in told.items():
        found = [word for word in ("runtimeId", "launchNonce", "launchEditRuntimeId", "epoch", "inputMethod", "serverReady", "availableDataModels", "attempts") if word in shown]
        ctx.expect(not found, f"{name} shows {found}: {shown[:900]}")
    ctx.expect("[output] main" in told["co"] or "[print] main" in told["co"], f"co: {told['co'][:600]}")
    ctx.expect(len(told["play -s"]) < 700 and len(told["play -x"]) < 400, f"{told['play -s']!r} {told['play -x']!r}")
    ctx.expect(ctx.rbx("f", "is:ModuleScript", json_mode=False, timeout=60).stderr == "", "a good command says nothing on stderr")
    agent = _env(ctx, CLAUDECODE="1")
    for args in (("l", "error('no')"), ("bg", "Workspace", "Nope.Nope"), ("wait", "false", "-t", "1")):
        failed = _run(ctx, *args, env=agent, ok=False, timeout=60)
        for stream in (failed.stdout, failed.stderr):
            ctx.expect(not stream.strip() or isinstance(json.loads(stream), dict), f"{args}: {stream[:600]}")


def what_a_joining_player_waits_for(ctx: Context):
    """PLAY-158: play -s --join tells the phases of a join until the condition holds and the script that made the
    player wait."""
    ctx.open_studio()
    ctx.write("src/ReplicatedFirst/Loads.client.luau", "local gui = Instance.new('ScreenGui')\ntask.wait(1.5)\ngui.Name = 'Ready'\ngui.Parent = game.Players.LocalPlayer:WaitForChild('PlayerGui')\n")
    ctx.rbx("ps", "--yes", timeout=120)
    try:
        begun = ctx.rbx("play", "-s", "--join", "--client-until", "PlayerGui:FindFirstChild('Ready') ~= nil", timeout=300)
        join = begun.get("join") or {}
        ctx.log.append(json.dumps(join)[:3000])
        ctx.expect(len(join.get("phases") or []) >= 2 and "Loads" in json.dumps(join), f"--join: {json.dumps(begun.json)[:2500]}")
    finally:
        _stop(ctx)


WALL = """local field = Instance.new("Folder") field.Name = "Field"
local function part(name, size, at) local p = Instance.new("Part") p.Name, p.Anchored, p.Size, p.Position, p.Parent = name, true, size, at, field return p end
part("Ground", Vector3.new(200, 2, 60), Vector3.new(600, 99, 0)) part("Wall", Vector3.new(2, 30, 60), Vector3.new(620, 115, 0))
local lift = part("Lift", Vector3.new(8, 1, 8), Vector3.new(560, 101, 0))
field.Parent = workspace return true"""


def units_that_got_stuck(ctx: Context):
    """PLAY-159: rec of a folder of NPCs names the one that walked against a wall and not the one that arrived; rec
    of a part that moves tells how it went."""
    ctx.open_studio()
    ctx.rbx("l", "--edit", "-", stdin=WALL, timeout=60)
    ctx.rbx("play", "-s", timeout=300)
    try:
        _server(ctx, (
            "local units = Instance.new('Folder', workspace) units.Name = 'Units' for i, name in { 'Free', 'Stuck' } do local d = dummy(Vector3.new(600, 104, if i == 1 then -15 else 15)) d.Name = name d.Parent = units end "
            "rec(units) rec(workspace.Field.Lift) task.spawn(function() for _ = 1, 20 do units.Free.Humanoid:MoveTo(Vector3.new(570, 100, -15)) units.Stuck.Humanoid:MoveTo(Vector3.new(660, 100, 15)) task.wait(1) end end) "
            "local lift = workspace.Field.Lift for i = 1, 60 do lift.CFrame += Vector3.new(0, 0.25, 0) task.wait() end"
        ), "-t", "60")
        ctx.rbx("wait", "15s", timeout=60)
        told = json.dumps(_server(ctx, "return rec()").json)
        ctx.log.append(told[:3000])
        ctx.expect(re.search(r"1 of 2 walked on the spot[^\"]*Stuck for \d+[^\"]*Field\.Wall", told), f"who got stuck, and at what: {told[:2500]}")
        ctx.expect(re.search(r"Lift: [^\"]*height 10\d[^\"]* 11\d", told), f"the lift: {told[:2500]}")
    finally:
        _stop(ctx)
        ctx.rbx("l", "--edit", "workspace.Field:Destroy() return true", ok=None, timeout=60)


def streamed_out_and_back(ctx: Context):
    """PLAY-160: restream walks so far that a part streams out on the client, and comes back to it."""
    ctx.open_studio()
    before = ctx.luau("local was = { workspace.StreamingEnabled, workspace.StreamOutBehavior.Name } workspace.StreamingEnabled = true workspace.StreamOutBehavior = Enum.StreamOutBehavior.Opportunistic local p = Instance.new('Part') p.Name = 'Chest' p.Anchored = true p.Position = Vector3.new(30, 5, 0) p.Parent = workspace return was")
    ctx.rbx("play", "-s", timeout=300)
    try:
        ctx.rbx("lc", "_G.out, _G.back = 0, 0 workspace.ChildRemoved:Connect(function(c) if c.Name == 'Chest' then _G.out += 1 end end) workspace.ChildAdded:Connect(function(c) if c.Name == 'Chest' then _G.back += 1 end end)", "1", timeout=60)
        told = ctx.rbx("lc", "-t", "120", "local r = restream(workspace:WaitForChild('Chest', 10)) return _G.out, _G.back, workspace:FindFirstChild('Chest') ~= nil, r", "1", timeout=180).get("results")
        ctx.expect(told[:3] == [1, 1, True], f"out and back once: {told}")
    finally:
        _stop(ctx)
        ctx.rbx("l", "--edit", f"workspace.Chest:Destroy() workspace.StreamingEnabled = {str(bool(before[0])).lower()} workspace.StreamOutBehavior = Enum.StreamOutBehavior.{before[1]} return true", ok=None, timeout=60)


def screens_as_a_tree(ctx: Context):
    """PLAY-161: ui NAME prints the screen with what differs from the defaults, --depth cuts it; in Play --limit
    ends the list and --include overlaps names what lies over a button."""
    ctx.open_studio()
    _gui(ctx)
    ctx.rbx("pl", "-s", "StarterGui", ok=None, timeout=120)
    tree = ctx.rbx("ui", "Shop", json_mode=False, timeout=60).stdout
    ctx.expect("BuyButton" in tree and "200" in tree and "Counter" not in tree, f"the tree: {tree[:1500]}")
    flat = ctx.rbx("ui", "Shop", "--depth", "0", json_mode=False, timeout=60).stdout
    ctx.expect("Shop" in flat and "Box" not in flat, f"--depth 0: {flat[:600]}")
    ctx.rbx("play", "-s", "--client-until", "Shop.BuyButton", timeout=300)
    try:
        few = ctx.rbx("ui", "-p", "1", "-l", "1", timeout=60)
        ctx.expect(len(few.get("items") or []) == 1, f"--limit 1: {str(few.json)[:600]}")
        over = ctx.rbx("ui", "Shop.Covered", "-p", "1", "--include", "overlaps", timeout=60)
        ctx.expect("Cover" in json.dumps(over.json).replace("Covered", ""), f"--include overlaps: {str(over.json)[:1200]}")
    finally:
        _stop(ctx)
        _clean(ctx)


def edits_of_the_screen_while_it_plays(ctx: Context):
    """PLAY-162: a value that bs --push gives an element of StarterGui, and an element ba --push adds, show at once in
    the running test; prop and del, which change Edit, are refused there at once."""
    ctx.open_studio()
    ctx.rbx("ba", "--batch", "-", stdin=json.dumps([
        {"op": "add", "parent": "StarterGui", "name": "Hud", "class": "ScreenGui"},
        {"op": "add", "parent": "StarterGui.Hud", "name": "Title", "class": "TextLabel", "props": {"Text": "Old", "Size": [0, 200, 0, 50]}},
    ]), timeout=60)
    ctx.rbx("ps", "--yes", timeout=120)
    ctx.rbx("play", "-s", "--client-until", "Hud.Title", timeout=300)
    try:
        edited = ctx.rbx("bs", "StarterGui", "Hud.Title", "-p", "Text", "--str", "New", "--push", timeout=120)
        ctx.expect(edited.pointer("/push/play"), f"play in the reply: {str(edited.json)[:900]}")
        ctx.rbx("wait", "-p", "1", 'Hud.Title.Text=="New"', "-t", "5", timeout=60)
        ctx.rbx("ba", "StarterGui", "Hud", "-n", "Added", "-c", "TextLabel", "--push", timeout=120)
        ctx.rbx("wait", "-p", "1", "PlayerGui.Hud:FindFirstChild('Added') ~= nil", "-t", "5", timeout=60)
        ctx.rbx("ba", "ServerStorage", "-n", "Fresh", "-c", "Script", "-p", 'Source="return 77"', "--push", timeout=120)
        sent = ctx.rbx("l", "--edit", "return game.ServerStorage.Fresh.Source", timeout=60).get("results")
        ctx.expect("return 77" in str(sent), f"a new script comes with its text: {sent}")
        for args in (("prop", "-s", "Workspace", "-c", "StringValue", "-p", '["Props","Sign"]', "-n", "Value", "-j", '"x"', "--yes"), ("del", "-s", "Workspace", "-c", "StringValue", "-p", '["Props","Sign"]', "--yes")):
            refused = ctx.rbx(*args, ok=False, timeout=60)
            ctx.expect("play -x" in refused.error and refused.seconds < 10, f"{args[0]} in Play after {refused.seconds:.0f} s: {refused.error[:400]}")
    finally:
        _stop(ctx)


def players_by_name_and_their_deaths(ctx: Context):
    """PLAY-163: Workspace.p2 is a player's character for go and sc; inp says that the player died, also where the
    game takes the character away at once."""
    _game(ctx)
    ctx.rbx("play", "-s", "-p", "2", timeout=300)
    try:
        _server(ctx, "stand(p1, workspace.Yard.Pad) stand(p2, workspace.Yard.Pad.Position + Vector3.new(0, 1, -25))")
        ctx.rbx("go", "Workspace.p2", "-p", "1", timeout=120)
        near = _server(ctx, "return (root(p1).Position - root(p2).Position).Magnitude").get("results")[0]
        ctx.expect(near < 10, f"go Workspace.p2 ended {near:.0f} studs away")
        picture = ctx.root / "two.png"
        ctx.rbx("sc", "-p", "1", "--look-at", "Workspace.Player2", "-o", str(picture), timeout=120)
        ctx.expect(_size(picture)[0] > 300, "sc --look-at a player")
        ctx.rbx("l", "--server", "local h = hum(p1) h.Died:Connect(function() char(p1):Destroy() end) task.delay(1, function() h.Health = 0 end)", timeout=60)
        walked = ctx.rbx("inp", "-p", "1", "hold", "W", "2500", ok=None, timeout=60)
        ctx.expect("died" in json.dumps(walked.json) + walked.error, f"inp names the death: {str(walked.json)[:900]} {walked.error[:300]}")
    finally:
        _stop(ctx)
        _yard_goes(ctx)


def paths_and_keys_of_a_screen(ctx: Context):
    """PLAY-164: StarterGui.Shop.BuyButton is the player's own copy for inp and wait; a key that a text box takes is
    told; a click finds a button by its text."""
    ctx.open_studio()
    _gui(ctx)
    ctx.luau("game.StarterGui.Shop.BuyButton.Text = 'Get it now' return true")
    ctx.rbx("play", "-s", "--client-until", "Shop.BuyButton", timeout=300)
    count = "return PlayerGui.Shop.BuyButton:GetAttribute('n')"
    try:
        ctx.rbx("wait", "-p", "1", "StarterGui.Shop.BuyButton", "-t", "5", timeout=60)
        ctx.rbx("inp", "-p", "1", "click", "StarterGui.Shop.BuyButton", timeout=60)
        ctx.rbx("inp", "-p", "1", "click", "Shop::Get it now", timeout=60)
        ctx.expect(ctx.rbx("lc", count, "1", timeout=60).get("results") == [2], "both clicks arrived")
        taken = ctx.rbx("inp", "-p", "1", "click", "Shop.Box", "key", "E", timeout=60)
        ctx.expect("Box" in json.dumps({k: v for k, v in taken.json.items() if k != "actions"}), f"the box took the key: {str(taken.json)[:900]}")
    finally:
        _stop(ctx)
        _clean(ctx)


def nothing_answers_for_a_player_who_is_gone(ctx: Context):
    """PLAY-165: when Studio is closed in Play, a picture, Luau and input for the player or the server fail; none is
    answered by the Edit window that opens after it."""
    ctx.open_studio()
    ctx.rbx("play", "-s", timeout=300)
    ctx.rbx("sx", "--terminate", ok=None, timeout=60)
    asks = (("sc", "-p", "1"), ("lc", "return 1", "1"), ("l", "--server", "return 1"), ("inp", "-p", "1", "key", "E"), ("co", "--server"))
    for args in asks[:3]:
        gone = ctx.rbx(*args, ok=None, timeout=60)
        ctx.expect(not gone.ok, f"{args} with Studio closed: {gone.json}")
    ctx.reopen_studio()
    for args in asks:
        gone = ctx.rbx(*args, ok=None, timeout=60)
        ctx.expect(not gone.ok and gone.error, f"{args} without Play: {str(gone.json)[:500]}")


def walk_look_and_use_in_one_call(ctx: Context):
    """PLAY-166: inp takes go and look among its actions: the player walks up, uses the prompt, turns to a sign, and
    the picture is of what is seen then."""
    _game(ctx)
    ctx.luau(
        "local pad, sign = workspace.Yard.Pad, Instance.new('Part') sign.Name, sign.Anchored, sign.Size, sign.Position, sign.Parent = 'Sign', true, Vector3.new(6, 4, 1), Vector3.new(400, 108, -30), workspace.Yard "
        "local p = Instance.new('ProximityPrompt') p.Parent = pad local s = Instance.new('Script') s.Source = 'script.Parent.ProximityPrompt.Triggered:Connect(function() workspace:SetAttribute(\"Used\", (workspace:GetAttribute(\"Used\") or 0) + 1) end)' s.Parent = pad return true"
    )
    picture = ctx.root / "sign.png"
    ctx.rbx("play", "-s", "--at", "400,105,22", timeout=300)
    try:
        done = ctx.rbx("inp", "-p", "1", "go", "Workspace.Yard.Pad", "key", "E", "look", "Workspace.Yard.Sign", "--shot", str(picture), timeout=120)
        ctx.expect(_poll(ctx, lambda: _server(ctx, "return workspace:GetAttribute('Used')").get("results") == [1]), f"the prompt was used once: {str(done.json)[:1200]}")
        seen = ctx.rbx("lc", "local c = workspace.CurrentCamera return (workspace.Yard.Sign.Position - c.CFrame.Position).Unit:Dot(c.CFrame.LookVector)", "1", timeout=60).get("results")[0]
        ctx.expect(seen > 0.95 and _size(picture)[0] > 300, f"the camera looks at the sign: {seen}")
    finally:
        _stop(ctx)
        _yard_goes(ctx)


def nothing_watches_a_running_game(ctx: Context):
    """PLAY-167: in Play a changed property costs the game what it costs without Renium, whose watcher of changes works
    in Edit alone."""
    ctx.open_studio()
    change = (
        "local folder, parts = Instance.new('Folder', workspace), {} for i = 1, 200 do local p = Instance.new('Part') p.Anchored, p.Parent = true, folder parts[i] = p end task.wait(0.2) "
        "local best = math.huge for _ = 1, 5 do local began = os.clock() for round = 1, 100 do for _, p in parts do p.Transparency = round % 2 / 2 end end task.wait() best = math.min(best, os.clock() - began) task.wait(0.1) end folder:Destroy() return best * 1000"
    )
    edit = ctx.rbx("l", "--edit", change, timeout=60).get("results")[0]
    ctx.rbx("play", "-s", timeout=300)
    try:
        play = _server(ctx, change).get("results")[0]
    finally:
        _stop(ctx)
    told = f"20,000 changes took {edit:.1f} ms in Edit and {play:.1f} ms in Play"
    ctx.log.append(told)
    ctx.expect(play < edit / 2, told)


def a_script_of_commands_is_checked_first(ctx: Context):
    """PLAY-168: ck -- PROGRAM runs a script whose rbx commands are only checked: it names each one with a mistake,
    answers the ones that read files, and changes nothing."""
    ctx.write("src/ReplicatedStorage/Shop.luau", SHOP)
    ctx.write("turn.py", (
        "import subprocess\ndef rbx(*words):\n    return subprocess.run(['rbx', *words], capture_output=True, text=True).stdout\n"
        "rbx('l', '--server', 'return Shopp.coins(me)')\nrbx('bs', 'Workspace', 'Props.Crate', '--colour', 'red')\nrbx('bs', 'Workspace', 'Props.Crate[1]', '-p', 'Transparency=0.5')\n"
        "rbx('wait', 'Shop.coins(me) > 5', '--server')\nopen('found.txt', 'w').write(rbx('f', 'Workspace', 'Props.Sign'))\n"
    ))
    few = ctx.rbx("sg", "return", "--max", "1", timeout=60)
    ctx.expect(few.get("totalMatches") > 1 and sum(len(file["hits"]) for file in few.get("results")) == 1 and few.get("truncated"), f"sg --max 1: {few.json}")
    before = (ctx.root / "instances" / "Workspace.renium").read_bytes()
    told = ctx.rbx("ck", "--", sys.executable, "turn.py", ok=False, timeout=120)
    wrong = told.get("wrong") or []
    ctx.expect(told.get("commands") == 5 and len(wrong) == 2, f"five commands, two with a mistake: {told.json}")
    ctx.expect("Shopp" in wrong[0] and "--colour" in wrong[1], f"each with its mistake: {wrong}")
    ctx.expect("Sign" in (ctx.root / "found.txt").read_text(encoding="utf-8"), "what reads files is answered")
    ctx.expect((ctx.root / "instances" / "Workspace.renium").read_bytes() == before, "nothing was changed")


def _test_windows(task: str) -> dict[int, str]:
    """The windows of every test on this computer that run `task`, each with the session that opened it."""
    listing = subprocess.run(["ps", "-axo", "pid=,command="], capture_output=True, text=True, timeout=30).stdout
    found = (re.match(rf"\s*(\d+) .*{task}.*-parentSessionGuid\W+([\w-]+)", line) for line in listing.splitlines())
    return {int(one[1]): one[2] for one in found if one}


def _hold_the_next(task: str, session: str, before: dict) -> int | None:
    """Stops the next window that `session` opens for `task`, half a second after its start: Wine lets whoever starts a
    program wait until that runs."""
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        for pid, opener in _test_windows(task).items():
            if pid not in before and opener == session:
                time.sleep(0.5)
                os.kill(pid, signal.SIGSTOP)
                return pid
        time.sleep(0.05)
    return None


def _opener(ctx: Context, task: str, before=()) -> str:
    """The session that opened this Studio's own window for `task`, of those that were not there `before`."""
    own = {client.get("pid") for client in ctx.rbx("cs", timeout=60).get("clients") or []}
    windows = _test_windows(task)
    mine = {windows[pid] for pid in own & windows.keys() - set(before)}
    ctx.expect(len(mine) == 1, f"who opened the windows of this test: {windows}, {own}")
    return mine.pop()


def a_window_that_never_opens_is_replaced(ctx: Context):
    """PLAY-169: when the window of a test stands still while it opens, play -s closes it and starts the test again by
    itself."""
    ctx.open_studio()
    ctx.rbx("play", "-s", "-p", "1", "--mode", "play", timeout=300)
    edit = _opener(ctx, "StartServer")
    _stop(ctx)
    before, held = _test_windows("StartServer"), None
    try:
        starting = _bg(ctx, "play", "-s", "-p", "1", "--mode", "play", ok=None, timeout=300)
        held = _hold_the_next("StartServer", edit, before)
        ctx.expect(held, "a window to hold")
        begun = starting.result()
        ctx.log.append(f"held {held}; {begun.seconds:.0f} s")
        ctx.expect(begun.ok and begun.seconds < 90, f"the start after {begun.seconds:.0f} s: {str(begun.json)[:900]} {begun.stderr[:600]}")
        ctx.expect(_server(ctx, "return #Players:GetPlayers()").get("results") == [1], "the test runs with its player")
        ctx.expect(held not in _test_windows("StartServer"), "the one that stood still is closed")
    finally:
        if held in _test_windows("StartServer"):
            os.kill(held, signal.SIGKILL)
        _stop(ctx)


def an_added_player_who_never_comes(ctx: Context):
    """PLAY-171: play --add-players ends when a window does not come in time and names the players who are there."""
    ctx.open_studio()
    ctx.rbx("play", "-s", "-p", "1", "--mode", "play", timeout=300)
    held = None
    try:
        before = _test_windows("StartClient")
        ctx.rbx("play", "--add-players", "1", timeout=150)
        server, before = _opener(ctx, "StartClient", before), _test_windows("StartClient")
        adding = _bg(ctx, "play", "--add-players", "1", ok=None, timeout=300)
        held = _hold_the_next("StartClient", server, before)
        ctx.expect(held, "a window to hold")
        added = adding.result()
        ctx.expect(not added.ok and "0/1 new clients" in added.error and "Player1" in added.error and added.seconds < 130, f"after {added.seconds:.0f} s: {added.error[:900]}")
        ctx.expect(_server(ctx, "return #Players:GetPlayers()").get("results") == [2], "the test goes on")
    finally:
        if held in _test_windows("StartClient"):
            os.kill(held, signal.SIGKILL)
        _stop(ctx)


def _requests(ctx: Context, allowed: str):
    asked = ctx.rbx("access", "write", "HttpService", "HttpEnabled", allowed, timeout=60)
    ctx.rbx("access", "approve", asked.get("requestId"), timeout=60)


def nothing_is_sent_out_of_a_test(ctx: Context):
    """PLAY-170: play -s --saves copy refuses a game that sends to the web, and with --block-http that game reads from
    there and what it would send is not sent."""
    ctx.open_studio()
    ctx.write("src/ServerScriptService/Sends.server.luau", "function _G.send(url)\n\treturn game:GetService('HttpService'):PostAsync(url, 'x')\nend\n")
    ctx.rbx("ps", "--yes", timeout=120)
    _requests(ctx, "true")
    ask = (
        "local http, url = game:GetService('HttpService'), 'http://example.com/' local sent = http:RequestAsync({ Url = url, Method = 'POST', Body = 'x' }) "
        "return http:GetAsync(url, true), sent.StatusCode, sent.Body"
    )
    try:
        refused = ctx.rbx("play", "-s", "--saves", "copy", ok=False, timeout=300)
        ctx.expect("add --block-http" in refused.error, f"a game that sends: {refused.error[:600]}")
        ctx.rbx("play", "-s", "--saves", "copy", "--block-http", timeout=300)
        page, status, answer = _server(ctx, ask).get("results")
        ctx.expect("Example Domain" in page and status == 400 and "it was not sent" in answer, f"read {page[:200]}, sent {status} {answer[:300]}")
    finally:
        _stop(ctx)
        _requests(ctx, "false")


def a_test_of_other_scripts(ctx: Context):
    """PLAY-172: test --with runs another Shop in this test alone, and --random has the game's scripts draw the same
    numbers each time; the project and the next test have what they had."""
    _game(ctx)
    ctx.write(MAIN, GAME + "workspace:SetAttribute('Drawn', `{math.random(1e9)} {Random.new():NextInteger(1, 1e9)}`)\n")
    ctx.rbx("ps", "--yes", timeout=120)
    ctx.write("try/Shop.luau", SHOP.replace("Sword = 30", "Sword = 99"))
    asks = ("--until-console", "game is up", "--result", "Shop.Buy(me, 'Sword') return Shop.coins(me), workspace:GetAttribute('Drawn')")
    try:
        tried = [ctx.rbx("test", "--with", "Shop=try/Shop.luau", "--random", "7", *asks, timeout=300).get("result") for _ in range(2)]
        ctx.expect(tried[0][0] == 1 and tried[0] == tried[1], f"another price and the same numbers: {tried}")
        usual = ctx.rbx("test", *asks, timeout=300).get("result")
        ctx.expect(usual[0] == 70 and usual[1] != tried[0][1], f"without them: {usual}")
        ctx.expect("Sword = 30" in (ctx.root / "src/ReplicatedStorage/Shop.luau").read_text(encoding="utf-8"), "the project is as it was")
    finally:
        _stop(ctx)
        _yard_goes(ctx)


def a_test_on_a_phone_with_lag(ctx: Context):
    """PLAY-173: test takes a device with its orientation, a network, a place to stand, readings and a picture, and
    gives all of it back at its end."""
    _game(ctx)
    _gui(ctx)
    picture = ctx.root / "phone.png"
    try:
        done = ctx.rbx(
            "test", "-p", "1", "--mode", "play", "--device", "iPhone 7", "--orientation", "portrait", "--scaling", "fit", "--net", "high", "--at", "Workspace.Yard.Pad", "--client-until", "Shop.BuyButton",
            "--client", "local size = workspace.CurrentCamera.ViewportSize return { size.X < size.Y, game.Players.LocalPlayer:GetNetworkPing(), (root(me).Position - workspace.Yard.Pad.Position).Magnitude }", "--read", "Shop.BuyButton.Text", "--shot", str(picture), timeout=300,
        )
        tall, ping, away = done.get("clientResult")
        ctx.expect(tall is True and ping > 0.05 and away < 8, f"portrait, lag and the pad: {done.get('clientResult')}")
        width, height = _size(picture)
        ctx.expect("BuyButton" in json.dumps(done.get("read")) and height > width, f"--read and --shot: {done.get('read')}, {width}x{height}")
        plain = ctx.rbx("test", "--client", "local size = workspace.CurrentCamera.ViewportSize return { size.X > size.Y, game.Players.LocalPlayer:GetNetworkPing() }", timeout=300).get("clientResult")
        ctx.expect(plain[0] is True and plain[1] < 0.05, f"the next test has neither: {plain}")
    finally:
        _stop(ctx)
        _clean(ctx)
        _yard_goes(ctx)


def a_network_by_its_numbers(ctx: Context):
    """PLAY-174: net set takes delay, jitter, loss and rate for each way by itself, show names them, and the client's
    ping follows."""
    ctx.open_studio()
    ctx.rbx("play", "-s", "-p", "1", "--mode", "play", timeout=300)
    ping = "task.wait(4) return game.Players.LocalPlayer:GetNetworkPing() * 1000"
    try:
        free = ctx.rbx("lc", ping, "1", timeout=60).get("results")[0]
        ctx.rbx("net", "set", "-p", "1", "--out-delay", "120", "--in-delay", "80", "--in-jitter", "5", "--out-jitter", "5", "--in-loss", "0.01", "--out-rate", "2", timeout=60)
        shown = json.dumps({name: round(value, 4) for name, value in ctx.rbx("net", "show", "-p", "1", timeout=60).get("settings").items()})
        ctx.log.append(shown[:1500])
        ctx.expect(all(re.search(rf"\b{number}(\.0)?\b", shown) for number in (120, 80, 5, 0.01, 2)), f"net show: {shown[:1500]}")
        slow = ctx.rbx("lc", ping, "1", timeout=60).get("results")[0]
        ctx.expect(slow > free + 70, f"a ping of {free:.0f} ms became {slow:.0f} ms")
        ctx.rbx("net", "reset", "-p", "1", timeout=60)
        back = ctx.rbx("lc", ping, "1", timeout=60).get("results")[0]
        ctx.expect(back < slow - 50, f"and {back:.0f} ms after net reset")
    finally:
        _stop(ctx)
        ctx.rbx("net", "reset", ok=None, timeout=60)


def what_luau_takes_and_writes(ctx: Context):
    """PLAY-175: lc takes its player with -p and values with -a, writes its answer to a file, and counts equal answers
    of several calls at once; a chunk in the background ends with its --lifetime."""
    ctx.open_studio()
    ctx.rbx("play", "-s", timeout=300)
    written = ctx.root / "answer.json"
    try:
        told = ctx.rbx("lc", "-p", "1", "-a", "20", "-a", '{"deep": [1, 2]}', "-o", str(written), "local n, t = ... return { n + 1, t.deep[2], me.Name }", json_mode=False, timeout=60)
        saved = json.loads(written.read_text(encoding="utf-8"))
        ctx.expect(saved[:2] == [21, 2] and "answer.json" in told.stdout, f"-p, -a and -o: {saved}, {told.stdout[:300]}")
        both = json.dumps(ctx.rbx("l", "--server", "--times", "3", "workspace:SetAttribute('N', (workspace:GetAttribute('N') or 0) + 1) task.wait(0.2) return 'same'", timeout=60).json)
        ctx.expect("same" in both and "3" in both and both.count("same") == 1, f"three equal answers: {both[:600]}")
        ctx.expect(_server(ctx, "return workspace:GetAttribute('N')").get("results") == [3], "each of the three ran")
        ctx.rbx("lc", "--detach", "short", "--lifetime", "2", "while true do state.n = (state.n or 0) + 1 task.wait(0.1) end", "1", timeout=60)
        ctx.rbx("wait", "4s", timeout=60)
        gone = json.dumps(ctx.rbx("lc", "--collect", "short", "1", ok=None, timeout=60).json)
        ctx.expect(re.search(r'No detached runner named ..short', gone), f"a chunk after its lifetime: {gone[:600]}")
    finally:
        _stop(ctx)


def keys_held_and_let_go(ctx: Context):
    """PLAY-176: down W and up W hold the key where no element has that name; what inp reads is read while it is
    held; a list that stops in the middle says what ran and what did not and lets go of every key."""
    ctx.open_studio()
    ctx.rbx("play", "-s", timeout=300)
    moves = "hum(me).MoveDirection.Magnitude"
    try:
        held = ctx.rbx("inp", "-p", "1", "down", "W", "wait", "400", "up", "W", "--result", moves, timeout=60)
        ctx.expect(held.get("result") == 1, f"read while W is held: {str(held.json)[:600]}")
        ctx.expect(_poll(ctx, lambda: ctx.rbx("lc", f"return {moves}", "1", timeout=60).get("results") == [0], 5, 0.2), "W is let go at the end")
        broken = ctx.rbx("inp", "-p", "1", "down", "W", "wait", "200", "click", "Nope.Button", "up", "W", "key", "E", ok=False, timeout=60)
        ctx.expect(re.search(r"1-2 ran, actions 4-5 did not", broken.error), f"what ran and what did not: {broken.error[:600]}")
        ctx.expect(_poll(ctx, lambda: ctx.rbx("lc", f"return {moves}", "1", timeout=60).get("results") == [0], 5, 0.2), "W is let go after a failure")
    finally:
        _stop(ctx)


PAD_HEARD = """local input, me = game:GetService("UserInputService"), game.Players.LocalPlayer
local lasted = {}
for kind, event in { down = input.InputBegan, up = input.InputEnded, moved = input.InputChanged } do
	event:Connect(function(object)
		local name = object.KeyCode.Name
		if not object.UserInputType.Name:find("Gamepad") then
			return
		end
		if kind == "down" then
			lasted[name] = os.clock()
		end
		local more = if name:find("2$") then string.format(" %.1f", object.Position.Z) elseif kind == "up" and lasted[name] then ` after {if os.clock() - lasted[name] > 0.35 then "long" else "short"}` else ""
		me:SetAttribute("Heard", (me:GetAttribute("Heard") or "") .. `{kind} {name}{more}, `)
	end)
end
return true"""


def everything_on_a_controller(ctx: Context):
    """PLAY-178: a controller's buttons go down and up in the order asked, one is held as long as asked, a trigger is
    pressed as far as asked, and it is the named player who plays with it."""
    ctx.open_studio()
    ctx.rbx("play", "-s", "-p", "2", timeout=300)

    def heard(player: str) -> str:
        code = "local me = game.Players.LocalPlayer local heard = me:GetAttribute('Heard') or '' me:SetAttribute('Heard', '') return heard"
        return ctx.rbx("lc", code, player, timeout=60).get("results")[0]

    try:
        ctx.rbx("inp", "-p", "2", "key", "ButtonA", timeout=90)
        for player in "12":
            ctx.rbx("lc", PAD_HEARD, player, timeout=60)
        wrong = []
        for steps, expected in (
            ("key ButtonA", "down ButtonA, up ButtonA after short, "),
            ("key ButtonY key ButtonY", "down ButtonY, up ButtonY after short, down ButtonY, up ButtonY after short, "),
            ("down ButtonB key ButtonX up ButtonB", "down ButtonB, down ButtonX, up ButtonX after short, up ButtonB after "),
            ("hold ButtonR1 500", "down ButtonR1, up ButtonR1 after long, "),
            ("key DPadUp key DPadLeft", "down DPadUp, up DPadUp after short, down DPadLeft, up DPadLeft after short, "),
            ("trigger R2 0.7 wait 200 trigger R2 0", "ButtonR2 0.7"),
        ):
            ctx.rbx("inp", "-p", "2", *steps.split(), timeout=60)
            told = heard("2")
            if expected not in told:
                wrong.append(f"{steps}: {told}")
        ctx.expect(not wrong, "\n".join(wrong))
        ctx.expect(heard("1") == "", "the other player has no controller")
    finally:
        _stop(ctx)


def two_tests_side_by_side(ctx: Context):
    """PLAY-177: of two Studios with a test of two players each, the one whose test ends leaves the other's running,
    with its server and players, and that one still ends with its own play -x."""
    ctx.open_studio()
    other, _, env = _open_sibling(ctx, "beside")
    there = "return workspace:GetAttribute('Whose'), #game.Players:GetPlayers()"
    try:
        ctx.rbx("play", "-s", "-p", "2", "--setup", "workspace:SetAttribute('Whose', 'first')", timeout=300)
        _run(ctx, "play", "-s", "-p", "2", "--setup", "workspace:SetAttribute('Whose', 'second')", env=env, cwd=other, timeout=300)
        ctx.expect(_server(ctx, there).get("results") == ["first", 2], "the first has its own test")
        _run(ctx, "play", "-x", env=env, cwd=other, timeout=120)
        ctx.expect(_server(ctx, there).get("results") == ["first", 2], "the first test goes on")
        known = ctx.rbx("play", timeout=60)
        ctx.expect(known.get("running") is True and known.get("players") == 2, f"and is told as running: {str(known.json)[:800]}")
        ctx.expect(_run(ctx, "status", env=env, cwd=other, timeout=60).get("availableDataModels") == ["Edit"], "the second has ended")
        ctx.rbx("play", "-x", timeout=120)
        ctx.expect(ctx.rbx("status", timeout=60).get("availableDataModels") == ["Edit"], "the first ends with its own play -x")
    finally:
        _stop(ctx)
        _run(ctx, "play", "-x", env=env, cwd=other, ok=None, timeout=120)
        _close_sibling(ctx, other, env)


SCENARIOS = [
    Scenario("PLAY-139", "names of every chunk", "small", names_of_every_chunk),
    Scenario("PLAY-140", "many and cheating clients", "small", many_and_cheating_clients),
    Scenario("PLAY-141", "servers in one Edit chunk", "small", servers_in_one_edit_chunk),
    Scenario("PLAY-602", "threads of an Edit chunk", "small", threads_of_an_edit_chunk),
    Scenario("PLAY-603", "a game with ways of its own", "small", a_game_with_ways_of_its_own, exclusive=True),
    Scenario("PLAY-142", "saves survive the end of Play", "small", saves_survive_the_end_of_play),
    Scenario("PLAY-143", "a start with everything", "small", a_start_with_everything),
    Scenario("PLAY-144", "ends of a start", "small", ends_of_a_start, exclusive=True),
    Scenario("PLAY-145", "a test with everything", "small", a_test_with_everything),
    Scenario("PLAY-146", "what a wait does with errors", "small", what_a_wait_does_with_errors),
    Scenario("PLAY-147", "what came of an input", "small", what_came_of_an_input, exclusive=True),
    Scenario("PLAY-148", "both buttons and long presses", "small", both_buttons_and_long_presses, exclusive=True),
    Scenario("PLAY-149", "console of both sides", "small", console_of_both_sides),
    Scenario("PLAY-150", "what a chunk leaves behind", "small", what_a_chunk_leaves_behind),
    Scenario("PLAY-151", "long answers and odd values", "small", long_answers_and_odd_values),
    Scenario("PLAY-152", "a line that carries little", "small", a_line_that_carries_little, exclusive=True),
    Scenario("PLAY-153", "pictures on several devices", "small", pictures_on_several_devices, exclusive=True),
    Scenario("PLAY-154", "scripts without Studio match it", "small", scripts_without_studio_match_it),
    Scenario("PLAY-155", "a map out of a running test", "small", a_map_out_of_a_running_test),
    Scenario("PLAY-156", "leftover windows and living ones", "small", leftover_windows_and_living_ones, exclusive=True),
    Scenario("PLAY-157", "short answers for people and programs", "small", short_answers_for_people_and_programs),
    Scenario("PLAY-158", "what a joining player waits for", "small", what_a_joining_player_waits_for),
    Scenario("PLAY-159", "units that got stuck", "small", units_that_got_stuck),
    Scenario("PLAY-160", "streamed out and back", "small", streamed_out_and_back),
    Scenario("PLAY-161", "screens as a tree", "small", screens_as_a_tree),
    Scenario("PLAY-162", "edits of the screen while it plays", "small", edits_of_the_screen_while_it_plays),
    Scenario("PLAY-163", "players by name and their deaths", "small", players_by_name_and_their_deaths),
    Scenario("PLAY-164", "paths and keys of a screen", "small", paths_and_keys_of_a_screen, exclusive=True),
    Scenario("PLAY-165", "nothing answers for a player who is gone", "small", nothing_answers_for_a_player_who_is_gone),
    Scenario("PLAY-166", "walk, look and use in one call", "small", walk_look_and_use_in_one_call, exclusive=True),
    Scenario("PLAY-167", "nothing watches a running game", "small", nothing_watches_a_running_game, exclusive=True),
    Scenario("PLAY-168", "a script of commands is checked first", "small", a_script_of_commands_is_checked_first, needs_studio=False),
    Scenario("PLAY-169", "a window that never opens is replaced", "small", a_window_that_never_opens_is_replaced, platforms=("posix",)),
    Scenario("PLAY-170", "nothing is sent out of a test", "small", nothing_is_sent_out_of_a_test),
    Scenario("PLAY-171", "an added player who never comes", "small", an_added_player_who_never_comes, platforms=("posix",), long=True),
    Scenario("PLAY-172", "a test of other scripts", "small", a_test_of_other_scripts),
    Scenario("PLAY-173", "a test on a phone with lag", "small", a_test_on_a_phone_with_lag, exclusive=True),
    Scenario("PLAY-174", "a network by its numbers", "small", a_network_by_its_numbers, exclusive=True),
    Scenario("PLAY-175", "what Luau takes and writes", "small", what_luau_takes_and_writes),
    Scenario("PLAY-176", "keys held and let go", "small", keys_held_and_let_go, exclusive=True),
    Scenario("PLAY-177", "two tests side by side", "small", two_tests_side_by_side, exclusive=True),
    Scenario("PLAY-178", "everything on a controller", "small", everything_on_a_controller, exclusive=True),
]
