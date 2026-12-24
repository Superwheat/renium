local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")
local serde = require("@lune/serde")

local FRAME = 1 / 60
local clock, waiting = 0, {}

local function resume(thread, ...)
	local ok, problem = coroutine.resume(thread, ...)
	assert(ok, problem)
end
local task = {
	wait = function(seconds)
		table.insert(waiting, { at = clock + math.max(seconds or 0, FRAME), thread = coroutine.running() })
		return coroutine.yield()
	end,
	spawn = function(callback, ...)
		local thread = if type(callback) == "thread" then callback else coroutine.create(callback)
		resume(thread, ...)
		return thread
	end,
}
local function during(callback)
	local result = nil
	task.spawn(function()
		result = table.pack(pcall(callback))
	end)
	while result == nil do
		clock += FRAME
		local due = waiting
		waiting = {}
		for _, entry in due do
			if entry.at <= clock + 1e-6 then
				resume(entry.thread)
			else
				table.insert(waiting, entry)
			end
		end
		assert(clock < 10000, "the chunk does not end")
	end
	assert(result[1], result[2])
	return table.unpack(result, 2, result.n)
end
local function refused(callback, part)
	local ok, problem = during(function()
		return pcall(callback)
	end)
	assert(not ok and string.find(tostring(problem), part, 1, true), `"{part}" is not in {problem}`)
end

local real = {
	Players = { MaxPlayers = 4 },
	RunService = {},
	HttpService = {
		JSONEncode = function(_, value) return serde.encode("json", value) end,
		JSONDecode = function(_, value) return serde.decode("json", value) end,
	},
}
local game = { PlaceId = 7, GetService = function(_, name) return real[name] end }
local source = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeServers.module.luau"), {
	environment = {
		game = game,
		Enum = roblox.Enum,
		os = { clock = function() return clock end, time = function() return 1000 + math.floor(clock) end },
		Random = { new = function() return { NextNumber = function(_, low, high) return low + (high - low) * 0.5 end } end },
		Instance = { new = function()
			local attributes = {}
			return {
				SetAttribute = function(_, name, value) attributes[name] = value end,
				GetAttribute = function(_, name) return attributes[name] end,
			}
		end },
	},
})()

-- A queue every server works on: two tickets are one match, whichever server
-- takes them, in a server of its own.
local function matchmaking(game)
	local queue = game:GetService("MemoryStoreService"):GetSortedMap("Queue")
	local messages = game:GetService("MessagingService")
	local Match = { arrived = {}, move = nil :: any }
	function Match.enqueue(player)
		queue:SetAsync(tostring(player.UserId), { name = player.Name }, 30, player.UserId)
	end
	function Match.pair()
		local items = queue:GetRangeAsync(roblox.Enum.SortDirection.Ascending, 2)
		if #items < 2 then
			return false
		end
		local taken = {}
		for _, item in items do
			local mine = false
			queue:UpdateAsync(item.key, function(value)
				mine = value ~= nil and value.by == nil
				return if mine then { name = value.name, by = game.JobId } else nil
			end, 30)
			if mine then
				table.insert(taken, item.key)
			end
		end
		if #taken == 2 then
			messages:PublishAsync("Match", { ids = taken, code = `match of {game.JobId}` })
		end
		return #taken == 2
	end
	game:GetService("Players").PlayerAdded:Connect(function(player)
		table.insert(Match.arrived, `{player.Name} {player:GetJoinData().TeleportData}`)
	end)
	if game.PrivateServerId ~= "" then
		return Match
	end
	messages:SubscribeAsync("Match", function(message)
		for _, player in game:GetService("Players"):GetPlayers() do
			if table.find(message.Data.ids, tostring(player.UserId)) then
				Match.move(player, message.Data.code)
			end
		end
	end)
	return Match
end

local function cloud()
	return source({
		task = task,
		load = function(globals)
			local loaded = {}
			return function(module)
				loaded[module] = loaded[module] or module(globals.game, globals.os)
				return loaded[module]
			end
		end,
		module = function(name, load)
			assert(name == "Match", `no ModuleScript is called {name}`)
			return load(matchmaking)
		end,
	})
end

during(function()
	local server = cloud()
	local a, b, match = server(), server(), server({ PrivateServerId = "match" })
	local first, second = a.require("Match"), b.require("Match")
	local codes = {}
	for _, from in { a, b } do
		from.require("Match").move = function(player, code)
			codes[code] = true
			from.leave(player)
			match.join(player.Name, player.UserId, { TeleportData = code })
		end
	end
	match.require("Match")
	assert(first ~= second and first == a.require("Match"), "each server loads its own modules")
	local ann, bob = a.join("Ann"), b.join("Bob")
	first.enqueue(ann)
	second.enqueue(bob)
	-- Both servers want the same two tickets at once.
	local won, open = 0, 2
	for _, one in { first, second } do
		task.spawn(function()
			won += if one.pair() then 1 else 0
			open -= 1
		end)
	end
	while open > 0 do
		task.wait()
	end
	assert(won == 1, `{won} servers made the match`)
	task.wait(1)
	local code = next(codes)
	assert(next(codes, code) == nil and match.game.PrivateServerId == "match", "one match for both")
	assert(#match.Players:GetPlayers() == 2 and #a.Players:GetPlayers() == 0 and ann.Parent == nil, "they left and arrived")
	local arrived = match.require("Match").arrived
	table.sort(arrived)
	assert(arrived[1] == `Ann {code}` and arrived[2] == `Bob {code}`, "the data comes along")
	assert(#first.arrived == 1 and a.calls.UpdateAsync == 2, "calls are counted")
	refused(function() return a.game:GetService("TeleportService").TeleportAsync end, "hand the module the function that moves players")
end)

during(function()
	local server, skip = cloud()
	local a, b = server(), server()
	local memory = a.game:GetService("MemoryStoreService")
	local mine, theirs = memory:GetHashMap("Party"), b.game:GetService("MemoryStoreService"):GetHashMap("Party")
	mine:SetAsync("one", { leader = 5 }, 60)
	local value = theirs:GetAsync("one")
	value.leader = 6
	assert(mine:GetAsync("one").leader == 5, "a value read is a copy")
	-- Two updates that overlap both count.
	local open = 2
	for _, map in { mine, theirs } do
		task.spawn(function()
			map:UpdateAsync("count", function(count) return (count or 0) + 1 end, 60)
			open -= 1
		end)
	end
	while open > 0 do
		task.wait()
	end
	assert(mine:GetAsync("count") == 2, "an update that lost the race runs again")
	skip(61)
	assert(theirs:GetAsync("one") == nil, "items expire")
	refused(function() mine:SetAsync("one", 1) end, "the expiration is nil")
	refused(function() mine:SetAsync("one", { [3] = "x" }, 5) end, "would not come back as it is")
	refused(function() a.game:GetService("MessagingService"):PublishAsync("t", string.rep("x", 1100)) end, "at most 1024 bytes")

	local queue = memory:GetQueue("Q", 5)
	for index, priority in { 0, 2, 2, 1 } do
		queue:AddAsync(index, 60, priority)
	end
	local items, id = queue:ReadAsync(2, true, 0)
	assert(items[1] == 2 and items[2] == 3 and queue:GetSizeAsync(true) == 2, "higher priority first, then hidden")
	queue:RemoveAsync(id)
	assert(#queue:ReadAsync(3, true, 0) == 0 and queue:GetSizeAsync() == 2)

	local ranks = memory:GetSortedMap("Rank")
	for key, sortKey in { x = 3, y = 1, z = 2 } do
		ranks:SetAsync(key, true, 60, sortKey)
	end
	local range = ranks:GetRangeAsync(roblox.Enum.SortDirection.Descending, 2, { sortKey = 1 })
	assert(range[1].key == "x" and range[2].key == "z" and #range == 2, "a range is sorted and its bounds are left out")

	-- What goes wrong: a call that fails, a server that is gone, and a full one.
	a.fail.GetAsync = 1
	refused(function() mine:GetAsync("one") end, "the test made this call fail")
	assert(mine:GetAsync("one") == nil, "only as often as asked")
	local heard = 0
	b.game:GetService("MessagingService"):SubscribeAsync("t", function() heard += 1 end)
	a.game:GetService("MessagingService"):PublishAsync("t", 1)
	task.wait(1)
	b.crash()
	a.game:GetService("MessagingService"):PublishAsync("t", 1)
	task.wait(1)
	assert(heard == 1, "a crashed server hears nothing")
	local closed = false
	a.game:BindToClose(function()
		task.wait(1)
		closed = true
	end)
	local carl = a.join("Carl")
	a.close()
	assert(closed and carl.Parent == nil and a.gone, "a server that closes runs BindToClose")
end)
print("Edit chunks run several servers that share memory stores and messages")
