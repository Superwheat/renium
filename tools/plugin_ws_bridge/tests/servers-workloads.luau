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
	RunService = { Name = "Run Service", Pause = function(self) return self end },
	HttpService = {
		JSONEncode = function(_, value) return serde.encode("json", value) end,
		JSONDecode = function(_, value) return serde.decode("json", value) end,
	},
}
local game = { PlaceId = 7, GameId = 70, GetService = function(_, name) return real[name] end }
local Enum = roblox.Enum
local Instance = { new = function()
	local attributes, data = {}, nil
	return {
		SetAttribute = function(_, name, value) attributes[name] = value end,
		GetAttribute = function(_, name) return attributes[name] end,
		SetTeleportData = function(_, value) data = value end,
		GetTeleportData = function() return data end,
	}
end }
local plainInstance = Instance.new
local function utc() return 1000 + math.floor(clock) end
local function moment(millis) return { UnixTimestampMillis = millis, UnixTimestamp = millis // 1000 } end
local source = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeServers.module.luau"), {
	environment = {
		game = game,
		Enum = Enum,
		os = {
			clock = function() return clock end,
			time = utc,
			date = function(_, time) return time // 86400 end,
		},
		DateTime = { now = function() return moment(utc() * 1000) end, fromUnixTimestampMillis = moment },
		Random = { new = function() return { NextNumber = function(_, low, high) return low + (high - low) * 0.5 end } end },
		Instance = Instance,
		tick = utc,
	},
})()

-- A queue every server works on: two tickets are one match, whichever server
-- takes them, in a server of its own.
local function matchmaking(env)
	local game = env.game
	local queue = game:GetService("MemoryStoreService"):GetSortedMap("Queue")
	local messages, teleports = game:GetService("MessagingService"), game:GetService("TeleportService")
	local Match = { arrived = {} }
	function Match.enqueue(player)
		queue:SetAsync(tostring(player.UserId), { name = player.Name }, 30, player.UserId)
	end
	function Match.pair()
		local items = queue:GetRangeAsync(Enum.SortDirection.Ascending, 2)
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
				local options = Instance.new()
				options.ReservedServerId = message.Data.code
				options:SetTeleportData(message.Data.code)
				teleports:TeleportAsync(game.PlaceId, { player }, options)
			end
		end
	end)
	return Match
end

-- The party goes to a server of its own; who stays behind is sent after it.
local function dungeon(env)
	local teleports = env.game:GetService("TeleportService")
	local Dungeon = { retried = {} }
	function Dungeon.enter(players, options)
		return teleports:TeleportAsync(9, players, options)
	end
	teleports.TeleportInitFailed:Connect(function(player, result, _, placeId, options)
		table.insert(Dungeon.retried, `{player.Name} {result.Name}`)
		task.wait(1)
		teleports:TeleportAsync(placeId, { player }, options)
	end)
	return Dungeon
end

-- The grant and the purchase's id are one write, as Roblox's own sample has it.
local function shop(env)
	local store = env.game:GetService("DataStoreService"):GetDataStore("Purchases")
	env.game:GetService("MarketplaceService").ProcessReceipt = function(receipt)
		local isSaved = pcall(store.UpdateAsync, store, receipt.PlayerId, function(save)
			save = save or { gems = 0, done = {} }
			if save.done[receipt.PurchaseId] then
				return nil
			end
			save.done[receipt.PurchaseId] = true
			save.gems += 100
			return save
		end)
		return Enum.ProductPurchaseDecision[if isSaved then "PurchaseGranted" else "NotProcessedYet"]
	end
	return store
end

-- Waits for the end of the day, then the server that takes the claim pays.
local function weekly(env)
	local stores, claims = env.game:GetService("DataStoreService"), env.game:GetService("MemoryStoreService"):GetHashMap("Claims")
	local wins, Weekly = stores:GetOrderedDataStore("Wins"), { paid = {}, days = 0 }
	Weekly.wins = wins
	env.task.spawn(function()
		while true do
			local time = env.DateTime.now().UnixTimestamp
			local day = time // 86400
			env.task.wait((day + 1) * 86400 - time)
			Weekly.days += 1
			assert(env.os.date("!%j") == day + 1 and env.serverTimeNow() >= (day + 1) * 86400)
			local mine = false
			claims:UpdateAsync(day, function(by)
				mine = by == nil
				return if mine then env.game.JobId else nil
			end, 3600)
			if mine then
				local pages, best = wins:GetSortedAsync(false, 2), nil
				while true do
					for _, entry in pages:GetCurrentPage() do
						best = best or entry.value
						if entry.value == best then
							table.insert(Weekly.paid, entry.key)
						end
					end
					if pages.IsFinished then
						break
					end
					pages:AdvanceToNextPageAsync()
				end
			end
		end
	end)
	return Weekly
end

local modules = { Match = matchmaking, Dungeon = dungeon, Shop = shop, Weekly = weekly }
local spelled = nil
local function cloud()
	return source({
		task = task,
		load = function(globals, changeSource)
			spelled = changeSource
			local loaded = {}
			return function(module)
				loaded[module] = loaded[module] or module(globals)
				return loaded[module]
			end
		end,
		module = function(name, load)
			return load(assert(modules[name], `no ModuleScript is called {name}`))
		end,
	})
end

during(function()
	local server = cloud()
	local a, b = server({ run = function(started) started.require("Match") end }), server()
	local first, second = a.require("Match"), b.require("Match")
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
	local match = server("Ann")
	local code = match.game.PrivateServerId
	assert(match == server(bob) and string.find(code, "match of", 1, true), "one match for both")
	assert(#match.Players:GetPlayers() == 2 and #a.Players:GetPlayers() == 0 and ann.Parent == nil, "they left and arrived")
	local arrived = match.require("Match").arrived
	table.sort(arrived)
	assert(arrived[1] == `Ann {code}` and arrived[2] == `Bob {code}`, "the data comes along")
	assert(#first.arrived == 1 and a.calls.UpdateAsync == 2, "calls are counted")
end)

during(function()
	local server = cloud()
	local lobby = server()
	local ann, bob, carl = lobby.join("Ann", 1), lobby.join("Bob", 2), lobby.join("Carl", 3)
	local Dungeon, options = lobby.require("Dungeon"), Instance.new()
	options.ShouldReserveServer = true
	options:SetTeleportData({ floor = 1 })
	lobby.fail[bob] = 1
	local result = Dungeon.enter({ ann, bob, carl }, options)
	task.wait(0.5)
	local instance = server("Ann")
	assert(instance == server("Carl") and server("Bob") == lobby and instance.game.PlaceId == 9)
	assert(result.PrivateServerId == instance.game.PrivateServerId and result.ReservedServerAccessCode ~= result.PrivateServerId)
	task.wait(1)
	assert(server("Bob") == instance and #Dungeon.retried == 1 and Dungeon.retried[1] == "Bob Failure", "only Bob is sent again")
	local joinData = instance.Players:FindFirstChild("Ann"):GetJoinData()
	assert(joinData.TeleportData.floor == 1 and #joinData.Members == 3 and joinData.SourcePlaceId == 7)
	joinData.TeleportData.floor = 2
	assert(instance.Players:FindFirstChild("Ann"):GetJoinData().TeleportData.floor == 1)

	-- A group that goes to a place stays together, also the one sent later, and a full server takes nobody.
	server({ PlaceId = 9, MaxPlayers = 1 })
	local small = server({ PlaceId = 9, MaxPlayers = 2 })
	local dan, eve = lobby.join("Dan", 4), lobby.join("Eve", 5)
	lobby.fail[eve] = 1
	Dungeon.enter({ dan, eve })
	task.wait(3)
	assert(server("Dan") == small and server("Eve") == small and #Dungeon.retried == 2)
	local full = Instance.new()
	full.ServerInstanceId = small.game.JobId
	Dungeon.enter({ lobby.join("Finn", 6) }, full)
	task.wait(0.5)
	assert(server("Finn") == lobby and Dungeon.retried[3] == "Finn GameFull")
	full.ReservedServerId = "x"
	refused(function() Dungeon.enter({ lobby.join("Gus", 7) }, full) end, "Incompatible Parameters")
	refused(function() Dungeon.enter({ ann }) end, "Ann is not in this server")

	-- Who could not go to a reserved server is sent there again, not anywhere else.
	local reserved, hal = Instance.new(), lobby.join("Hal", 8)
	reserved.ReservedServerId = "raid"
	lobby.fail[hal] = 1
	Dungeon.enter({ hal }, reserved)
	task.wait(3)
	assert(server("Hal").game.PrivateServerId == "raid" and Dungeon.retried[4] == "Hal Failure", server("Hal").game.PrivateServerId)
	refused(function()
		lobby.game:GetService("TeleportService"):TeleportToPrivateServer(9, "none", { lobby.join("Ida", 9) })
	end, "no server is reserved with the access code none")
	assert(server({ PrivateServerOwnerId = 42 }).game.PrivateServerOwnerId == 42 and lobby.game.PrivateServerOwnerId == 0, "whose private server it is")
end)

during(function()
	local server = cloud()
	-- The answer of the callback, of the write, or the write itself is lost, and the server with it.
	for id, case in { { "lose", "ProcessReceipt" }, { "lose", "UpdateAsync" }, { "fail", "UpdateAsync" } } do
		local a, b = server(), server()
		local ann = a.join("Ann", id)
		a.require("Shop")
		a[case[1]][case[2]] = 1
		assert(a.buy(ann, 5) == false, `{case[1]} {case[2]}: it is not acknowledged`)
		a.crash()
		b.join("Ann", id)
		task.wait(0.5)
		b.require("Shop")
		task.wait(0.5)
		assert(b.require("Shop"):GetAsync(id).gems == 100 and b.calls.ProcessReceipt == 1, `{case[1]} {case[2]}: granted once`)
		server().join("Ann", id)
		assert(b.buy(b.Players:FindFirstChild("Ann"), 5) and b.require("Shop"):GetAsync(id).gems == 200 and b.calls.ProcessReceipt == 2)
	end
	-- A purchase that is still open waits for its own player.
	local left, other = server(), server()
	local ann = left.join("Ann", 21)
	left.require("Shop")
	left.lose.ProcessReceipt = 1
	left.buy(ann, 5)
	other.require("Shop")
	other.join("Bob", 22)
	task.wait(1)
	assert(other.calls.ProcessReceipt == nil, "nobody gets the purchase of another player")
	local a = server()
	refused(function() a.buy(a.join("Bob", 9), 5) end, "ProcessReceipt")
	local queue = a.game:GetService("MemoryStoreService"):GetQueue("Tickets")
	a.lose.AddAsync = 1
	refused(function() queue:AddAsync(1, 60) end, "lost the answer")
	assert(queue:GetSizeAsync() == 1, "the write counts")
end)

during(function()
	local server, skip = cloud()
	local a, b = server(), server()
	local queue, others = a.game.MemoryStoreService:GetQueue("Tickets", 5), b.game.MemoryStoreService:GetQueue("Tickets", 5)
	queue:AddAsync("old", 600)
	local _, id = queue:ReadAsync(1, false, 0)
	local mine, waits = {}, 0
	task.spawn(function()
		while true do
			waits += 1
			for _, ticket in queue:ReadAsync(1) do
				table.insert(mine, ticket)
			end
		end
	end)
	task.wait(1)
	a.crash()
	others:AddAsync("new", 600)
	task.wait(3)
	assert(others:ReadAsync(2, false, 0)[1] == "new" and #mine == 0 and waits == 1, "a server that is gone takes no ticket")
	skip(5)
	others:RemoveAsync(id)
	local back = nil
	task.spawn(function() back = others:ReadAsync(3, true, 30) end)
	task.wait(0.2)
	assert(#others:ReadAsync(2, true, 0) == 2, "what it had read comes back, and its id removes nothing any more")
	skip(30)
	task.wait(0.2)
	assert(back ~= nil, "the skipped time ends a read that waits")
end)

during(function()
	local server = cloud()
	local a, b = server(), server()
	local heard = {}
	for index, one in { a, b } do
		one.game.MessagingService:SubscribeAsync("Guild", function(message)
			heard[index] = message.Data.invites
			if index == 1 then
				table.sort(message.Data.invites, function(x, y) return x.name < y.name end)
				message.Data.invites[1].seen = true
			end
		end)
	end
	local sent = { invites = { { name = "Zed" }, { name = "Amy" } } }
	a.game.MessagingService:PublishAsync("Guild", sent)
	task.wait(1)
	assert(heard[1][1].name == "Amy" and heard[2][1].name == "Zed" and heard[2][2].seen == nil and sent.invites[1].name == "Zed")
	for _, wrong in { { f = print }, { "a", b = 1 }, { a.join("Ann") } } do
		refused(function() a.game.MessagingService:PublishAsync("Guild", wrong) end, "would not come back as it is")
	end
	for _, store in { a.game.DataStoreService:GetDataStore("S"), a.game.MemoryStoreService:GetHashMap("S") } do
		local kept = store:UpdateAsync("list", function() return { list = { 1 } } end, 60)
		table.insert(kept.list, 2)
		assert(#store:GetAsync("list").list == 1, "what a write returns is a copy too")
	end
end)

during(function()
	local server, skip = cloud()
	local a, b, c = server(), server(), server()
	local first, second, third = a.require("Weekly"), b.require("Weekly"), c.require("Weekly")
	for key, wins in { [11] = 5, [12] = 7, [13] = 7, [14] = 7, [15] = 1 } do
		first.wins:SetAsync(key, wins)
	end
	assert(first.wins:IncrementAsync(15, 2) == 3 and #first.wins:GetSortedAsync(true, 10, 3, 5):GetCurrentPage() == 2)
	refused(function() first.wins:SetAsync(1, 1.5) end, "takes whole numbers")
	assert(#first.wins:GetSortedAsync(true, 2):GetCurrentPage() == 2 and #first.wins:GetSortedAsync(true):GetCurrentPage() == 5, "pages as long as asked for")
	for _, count in { 0, 101 } do
		refused(function() first.wins:GetSortedAsync(true, count) end, "pages of 1 to 100 entries")
	end
	task.wait(1)
	assert(#first.paid + #second.paid == 0)
	c.crash()
	skip(86400)
	task.wait(1)
	assert(first.days == 1 and second.days == 1 and third.days == 0, "a server that is gone sees no midnight")
	local paid = table.concat(first.paid, " ") .. table.concat(second.paid, " ")
	assert(paid == "12 13 14", `each of the tied once: {paid}`)
	for given, wanted in {
		["return workspace:GetServerTimeNow() // 60"] = "return serverTimeNow(workspace) // 60",
		['local t = game:GetService("Workspace"):GetServerTimeNow()'] = 'local t = serverTimeNow(game:GetService("Workspace"))',
		["f(game.Workspace:GetServerTimeNow())"] = "f(serverTimeNow(game.Workspace))",
		["function Clock:GetServerTimeNow() end"] = "function Clock:GetServerTimeNow() end",
		['Remotes:WaitForChild("Coins"):FireClient(player, 5)'] = 'fireClient(Remotes:WaitForChild("Coins"), player, 5)',
		["Net.Coins:FireClient(player)"] = "fireClient(Net.Coins, player)",
		['game:GetService("ReplicatedStorage"):WaitForChild("Net"):FireClient(player)'] = 'fireClient(game:GetService("ReplicatedStorage"):WaitForChild("Net"), player)',
		['game:GetService("ReplicatedStorage").Net.Coins:FireClient(player)'] = 'fireClient(game:GetService("ReplicatedStorage").Net.Coins, player)',
		['Net["Coins"]:FireClient(player)'] = 'Net["Coins"]:FireClient(player)',
		["function Net:FireClient(player, ...)"] = "function Net:FireClient(player, ...)",
		["stats.Parent = player\nstats.Name = 'x'"] = "stats.Parent = bodyOf(player, stats)\nstats.Name = 'x'",
		["self.gui.Parent = nil"] = "self.gui.Parent = bodyOf(nil, self.gui)",
		["a.Parent = player:FindFirstChild('x')"] = "a.Parent = player:FindFirstChild('x')",
		["a.Parent = if b then c else d"] = "a.Parent = if b then c else d",
		["if a.Parent == player then return end"] = "if a.Parent == player then return end",
	} do
		assert(spelled(given) == wanted, spelled(given))
	end
end)

during(function()
	local server = cloud()
	local a, b = server(), server()
	local ann = a.join("Ann", 1)
	local here, there = a.game:GetService("BadgeService"), b.game:GetService("BadgeService")
	assert(not there:UserHasBadgeAsync(1, 50) and not there:AwardBadgeAsync(1, 50), "only a player who is here gets a badge")
	assert(here:AwardBadgeAsync(ann.UserId, 50) and not here:AwardBadge(1, 50) and there:UserHasBadgeAsync(1, 50), "once")
	assert(#there:CheckUserBadgesAsync(1, { 50, 51 }) == 1 and there:GetUserBadgesAsync(1, { 50, 51 })[1].BadgeId == 50)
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
	local range = ranks:GetRangeAsync(Enum.SortDirection.Descending, 2, { sortKey = 1 })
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

-- What a game puts into a player is there, and stays the instance it was.
during(function()
	local new = roblox.Instance.new
	Instance.new = new
	local a = cloud()()
	local ann = a.join("Ann", 1)
	a.require(function(env)
		local stats = env.Instance.new("Folder")
		stats.Name = "leaderstats"
		stats.Parent = env.bodyOf(ann, stats)
		local coins = env.Instance.new("IntValue", ann)
		coins.Name = "Coins"
		assert(ann.leaderstats == stats and ann:FindFirstChild("Coins") == coins and typeof(coins) == "Instance")
		assert(env.bodyOf(ann, {}) == ann, "a table of the game keeps the player")
		env.fireClient(new("RemoteEvent"), ann, 5)
		local sent = nil
		env.fireClient({ FireClient = function(_, player) sent = player end }, ann)
		assert(sent == ann, "the game's own way to send still runs")
		return true
	end)
end)
-- What a server tells of itself and its players, and the other ways to wait, to send and to keep.
during(function()
	Instance.new = plainInstance
	local server, skip = cloud()
	local a, b = server(), server()
	local players, seen, waited = a.game:GetService("Players"), {}, nil
	local connection = players.PlayerAdded:Connect(function(player) table.insert(seen, player.Name) end)
	players.PlayerAdded:Once(function(player) table.insert(seen, `once {player.Name}`) end)
	task.spawn(function() waited = players.PlayerAdded:Wait() end)
	players.PlayerRemoving:Connect(function(player) table.insert(seen, `bye {player.Name}`) end)
	local ann = a.join("Ann", 1)
	assert(connection.Connected and waited == ann)
	connection:Disconnect()
	local bob = a.join("Bob", 2)
	assert(not connection.Connected and waited == ann)
	assert(ann:IsA("Player") and ann:IsA("Instance") and not ann:IsA("Model") and ann:IsDescendantOf(a.game))
	ann:Kick("spam")
	bob:Kick()
	assert(not ann:IsDescendantOf(a.game) and #players:GetPlayers() == 0)
	assert(table.concat(a.said, "; ") == "Ann was kicked: spam; Bob was kicked")
	table.sort(seen)
	assert(table.concat(seen, " ") == "Ann bye Ann bye Bob once Ann", table.concat(seen, " "))

	local run = a.game:GetService("RunService")
	assert(run:IsServer() and run:IsRunning() and not (run:IsClient() or run:IsStudio() or run:IsEdit()), "as in a live server")
	assert(run.Name == "Run Service" and run:Pause() == real.RunService, "what has no stand-in is asked of the real service")
	assert(a.game:GetService("BadgeService"):GetBadgeInfoAsync(50).IsEnabled)

	local heard = 0
	local listening = b.game:GetService("MessagingService"):SubscribeAsync("t", function() heard += 1 end)
	a.game:GetService("MessagingService"):PublishAsync("t", 1)
	task.wait(1)
	listening:Disconnect()
	a.game:GetService("MessagingService"):PublishAsync("t", 1)
	task.wait(1)
	assert(heard == 1, "who no longer listens hears nothing")

	local memory, stores = a.game:GetService("MemoryStoreService"), a.game:GetService("DataStoreService")
	local map, ranks = memory:GetHashMap("Bag"), memory:GetSortedMap("Bag")
	for _, key in { "x", "y", "z" } do
		map:SetAsync(key, `is {key}`, 60)
		ranks:SetAsync(key, 1, 60)
	end
	map:RemoveAsync("y")
	local pages = map:ListItemsAsync(1)
	assert(pages:GetCurrentPage()[1].value == "is x" and not pages.IsFinished)
	pages:AdvanceToNextPageAsync()
	assert(pages:GetCurrentPage()[1].key == "z" and pages.IsFinished and ranks:GetSizeAsync() == 3)
	stores:GetGlobalDataStore():SetAsync("best", 7)
	assert(b.game:GetService("DataStoreService"):GetGlobalDataStore():RemoveAsync("best") == 7)
	assert(stores:GetGlobalDataStore():GetAsync("best") == nil)

	local after = nil
	a.require(function(env)
		local started = env.tick()
		env.task.delay(600, function(word) after = `{word} {math.floor(env.tick() - started)}` end, "after")
		assert(env.os.time({ year = 2001 }) == env.os.time({ year = 1999 }), "a date of the game's own is not shifted")
		return true
	end)
	task.wait(1)
	assert(after == nil)
	skip(600)
	task.wait(1)
	assert(after == "after 601", after)
end)

-- The older calls that send players on arrive as well.
during(function()
	local server = cloud()
	local lobby = server()
	local teleports = lobby.game:GetService("TeleportService")
	local function sent(name, id, send)
		local player = lobby.join(name, id)
		local result = send(player)
		task.wait(1)
		local target = server(name)
		assert(target ~= lobby, `{name} is still in the lobby`)
		return target, target.Players:FindFirstChild(name):GetJoinData(), result
	end
	local first, data = sent("Ann", 1, function(player) teleports:Teleport(9, player, "hi") end)
	assert(first.game.PlaceId == 9 and data.TeleportData == "hi" and data.Members == nil)
	assert(sent("Bob", 2, function(player) teleports:TeleportToPlaceInstance(9, first.game.JobId, player) end) == first)
	local code, id = teleports:ReserveServerAsync(9)
	local private = sent("Carl", 3, function(player) teleports:TeleportToPrivateServer(9, code, { player }) end)
	assert(private ~= first and private.game.PrivateServerId == id)
	local party, _, jobId = sent("Dan", 4, function(player) return teleports:TeleportPartyAsync(9, { player }) end)
	assert(party.game.JobId == jobId)
	local here, _, placeId, job = teleports:GetPlayerPlaceInstanceAsync(3)
	assert(not here and placeId == 9 and job == private.game.JobId)
	refused(function() teleports:GetPlayerPlaceInstanceAsync(99) end, "is on no server")
end)

-- Players who are kicked, events that are waited for, and the timers and the
-- clock of a server.
during(function()
	local server, skip = cloud()
	local a, b = server(), server()
	local ann, heard = a.join("Ann", 1), {}
	a.Players.PlayerAdded:Once(function(player) table.insert(heard, `{player} once`) end)
	local added = a.Players.PlayerAdded:Connect(function(player) table.insert(heard, `{player} came`) end)
	task.spawn(function() table.insert(heard, `{a.Players.PlayerRemoving:Wait()} waited for`) end)
	a.join("Bob", 2)
	a.join("Carl", 3)
	added:Disconnect()
	a.join("Dora", 4)
	table.sort(heard)
	assert(table.concat(heard, ", ") == "Bob came, Bob once, Carl came", table.concat(heard, ", "))
	assert(ann:IsA("Player") and not ann:IsA("Model") and ann:IsDescendantOf(a.Players))
	ann:Kick("idle")
	assert(heard[4] == "Ann waited for" and not ann:IsDescendantOf(a.Players) and #a.Players:GetPlayers() == 3, heard[4])
	assert(a.said[1] == "Ann was kicked: idle", a.said[1])

	a.game:GetService("DataStoreService"):GetGlobalDataStore():SetAsync("all", 9)
	assert(b.game:GetService("DataStoreService"):GetGlobalDataStore():GetAsync("all") == 9, "every server has the same global store")
	local news = 0
	local subscribed = b.game:GetService("MessagingService"):SubscribeAsync("t", function() news += 1 end)
	subscribed:Disconnect()
	a.game:GetService("MessagingService"):PublishAsync("t", 1)
	task.wait(1)
	assert(news == 0, "who unsubscribed hears nothing")

	a.require(function(env)
		local began, ticked, rang = env.time(), env.tick(), {}
		env.delay(600, function(name) table.insert(rang, name) end, "delay")
		env.task.delay(600, function(name) table.insert(rang, name) end, "task.delay")
		skip(599)
		assert(#rang == 0, "a timer rings before its time")
		skip(2)
		assert(env.task.wait(0.5) >= 0.5, "a wait tells how long it was")
		assert(#rang == 2 and env.time() - began >= 601 and env.tick() - ticked >= 601, `{#rang} {env.time() - began} {env.tick() - ticked}`)
		return true
	end)
end)
print("Edit chunks run several servers that share memory stores and messages")
