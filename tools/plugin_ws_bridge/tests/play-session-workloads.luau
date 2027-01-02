local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local PREVIOUS = "Failed to start the test because a previous one is still in progress"
local moduleSource = fs.readFile("tools/plugin_ws_bridge/BridgeRuntimeApi.module.luau")
local NetworkSimulation = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeNetworkSimulation.module.luau"))()

local function studio(role)
	local network = {}
	for _, direction in { "Inbound", "Outbound" } do
		network[`{direction}NetworkMinDelayMs`], network[`{direction}NetworkJitterMs`] = 0, 0
		network[`{direction}NetworkLossPercent`] = 0
	end
	local self = { network = network, later = {}, calls = {}, front = {}, executions = 0, running = role ~= "edit", endTestWorks = true, refusals = 0 }
	local now, waiting = 0, {}
	local executor
	local function resume(thread, ...)
		local ok, problem = coroutine.resume(thread, ...)
		assert(ok, problem)
		return thread
	end
	function self.frame(seconds)
		now += seconds or 1 / 60
		local due = waiting
		waiting = {}
		for _, thread in due do
			resume(thread)
		end
	end
	function self.finishTest(value)
		assert(executor ~= nil, "the call that runs the test was cancelled")
		resume(executor, value)
	end
	local function execute()
		self.executions += 1
		if self.refusals > 0 then
			self.refusals -= 1
			error(PREVIOUS)
		end
		executor = coroutine.running()
		return coroutine.yield()
	end
	local testService = {
		ExecutePlayModeAsync = execute,
		ExecuteMultiplayerTestAsync = execute,
		AddPlayers = function(_, count)
			table.insert(self.calls, `AddPlayers {count}`)
		end,
		CanLeaveTest = function() return assert(self.canLeave) == "yes" end,
		LeaveTest = function() table.insert(self.calls, "LeaveTest") end,
		EndTest = function()
			table.insert(self.calls, "EndTest")
			assert(self.endTestWorks, "EndTest: can only be called from the server DataModel")
		end,
	}
	local character = { IsDescendantOf = function() return true end }
	local players = { { Name = "Player1", Character = character } }
	local services = {
		StudioTestService = setmetatable({}, {
			__index = function(_, key)
				if key ~= "EditModeActive" then
					return testService[key]
				end
				return if self.editing == nil then not self.running else self.editing
			end,
			__newindex = function(_, _, editing)
				table.insert(self.calls, "EditModeActive")
				self.editing = editing
			end,
		}),
		RunService = {
			RunState = roblox.Enum.RunState.Stopped,
			IsEdit = function() return role == "edit" end,
			IsRunning = function() return role ~= "edit" and self.running end,
			IsRunMode = function() return self.runMode end,
			IsClient = function() return false end,
			IsServer = function() return true end,
			IsStudio = function() return true end,
			Stop = function() table.insert(self.calls, "RunService.Stop") end,
		},
		HttpService = { GenerateGUID = function() return "guid" end },
		Players = {
			CharacterAutoLoads = true,
			GetPlayers = function() return players end,
			GetChildren = function() return {} end,
			PlayerRemoving = { Connect = function(_, handler) self.leave = handler end },
		},
	}
	self.runService, self.players, self.playersService = services.RunService, players, services.Players
	local anyMember = setmetatable({ Connect = function() return { Disconnect = function() end } end }, {
		__call = function() return {} end,
	})
	local anyService = setmetatable({}, { __index = function() return anyMember end })
	local codec = {}
	local RuntimeApi = luau.load(moduleSource, {
		environment = {
			game = {
				Name = "Place",
				GetService = function(_, name) return services[name] or anyService end,
				BindToClose = function(_, handler) self.close = handler end,
			},
			workspace = {},
			Enum = roblox.Enum,
			os = setmetatable({ clock = function() return now end }, { __index = os }),
			script = { Parent = { BridgePace = { isNew = function(player) return player.isNew end }, BridgeValueCodec = codec, BridgeNews = require("./bridge-news")(), BridgeRun = { encode = function(value) return value end } } },
			task = {
				spawn = function(callback, ...) return resume(coroutine.create(callback), ...) end,
				defer = function(callback, ...) return resume(coroutine.create(callback), ...) end,
				wait = function()
					table.insert(waiting, coroutine.running())
					coroutine.yield()
					return 1 / 60
				end,
				delay = function(_, callback) table.insert(self.later, callback) end,
				cancel = function(thread)
					coroutine.close(thread)
					executor = if executor == thread then nil else executor
				end,
			},
			require = function(module) return module end,
		},
	})()
	self.api = RuntimeApi.create({}, {
		runtimeId = `test-{role}`,
		bridgeRole = role,
		networkSimulation = NetworkSimulation.create(function() return network end),
		renderQuality = { isLeft = function() return false end, arrive = function() end, comeBack = function() end },
		keepFront = function()
			table.insert(self.front, "kept")
			return function() table.insert(self.front, "back") end
		end,
		changedAt = function() end,
		ownEdit = function() end,
		assertRequestLeaseActive = function() end,
		assertSessionOwnership = function() end,
	})
	function self.play(params)
		local answer
		local thread = resume(coroutine.create(function()
			answer = self.api.startStopPlay(params)
		end))
		assert(coroutine.status(thread) == "dead", "a play request must not wait for Studio")
		return answer
	end
	return self
end

do
	local server = studio("play-server")
	server.play({ stop = true })
	server.play({ stop = true })
	assert(table.concat(server.calls, ",") == "EndTest", `a test is ended once, got {table.concat(server.calls, ",")}`)
	local listed = server.play({ listPlayers = true })
	assert(listed.running and listed.players[1] == "Player1" and #listed.left == 0)
	local second = { Name = "Player2", isNew = true }
	table.insert(server.players, second)
	local function comes()
		return table.concat(server.play({ listPlayers = true }).comes, ",")
	end
	assert(comes() == "Player1,Player2", "a start hears that Roblox still loads a character")
	second.isNew = false
	assert(comes() == "Player1", "the game took it away")
	server.playersService.CharacterAutoLoads = false
	assert(comes() == "", "a game that spawns nobody by itself")
	table.remove(server.players)
	server.leave(second)
	assert(server.play({ listPlayers = true }).left[1] == "Player2", "a start hears of a player who was kicked")
	assert(server.play({}).mode == nil)
	server.runMode = true
	assert(server.play({}).mode == "run", "a Run that a person started has no player to wait for")
	server.close()
	assert(not server.play({}).running, "a server whose close callbacks run is ending")
	server = studio("play-server")
	server.running = false
	local early = server.play({ listPlayers = true })
	assert(not early.running and early.paused == nil, "players of a server that does not run yet are not ready")
	server.runService.RunState = roblox.Enum.RunState.Paused
	assert(server.play({ listPlayers = true }).paused ~= nil, "a start hears of a test that a person paused")
	local client = studio("play-client")
	client.running = false
	client.runService.RunState = roblox.Enum.RunState.Paused
	assert(string.find(client.api.sendVirtualInput({}).error, "paused", 1, true), "input hears of it too")

	server = studio("play-server")
	server.endTestWorks = false
	server.play({ stop = true })
	assert(table.concat(server.calls, ",") == "EndTest,EditModeActive,RunService.Stop",
		`a refused EndTest falls back, got {table.concat(server.calls, ",")}`)

	for answer, call in { yes = "LeaveTest", no = "EndTest", [false] = "EndTest" } do
		for role, ends in { ["play-client"] = call, ["play-server"] = "EndTest" } do
			local member = studio(role)
			member.canLeave = answer
			member.play({ stop = true })
			assert(table.concat(member.calls, ",") == ends, `{role}, leaving: {answer}: {table.concat(member.calls, ",")}`)
		end
	end
end

do
	local edit = studio("edit")
	edit.endTestWorks = false
	assert(edit.play({ start = true, launchNonce = "first" }).executing)
	edit.running = true
	edit.frame()
	edit.play({ stop = true, launchNonce = "first" })
	edit.running = false
	edit.frame()
	edit.frame(5)
	local closing = edit.play({})
	assert(not closing.running and closing.executing, "a test whose close callbacks still run has not ended")
	assert(closing.launchNonce == nil and closing.endedLaunchNonce == "first")
	assert(table.concat(edit.front, " ") == "kept")
	edit.finishTest(true)
	assert(table.concat(edit.front, " ") == "kept back", "what stood in front comes back once the test has ended")
	local ended = edit.play({})
	assert(not ended.running and not ended.executing and ended.lastResult == true)
	local second = edit.play({ start = true, launchNonce = "second" })
	assert(second.launchNonce == "second" and edit.executions == 2, "the next test starts the moment the last one ended")

	edit.finishTest()
	edit.play({ stop = true })
	assert(edit.play({}).endedLaunchNonce == "second", "a stop where nothing runs ends nothing")

	edit = studio("edit")
	edit.play({ start = true, launchNonce = "asked-twice" })
	assert(edit.play({ start = true, launchNonce = "asked-twice" }).ok and edit.executions == 1, "a start that is asked for again while the test comes up")
	edit.running = true
	edit.frame()
	assert(edit.play({ start = true, launchNonce = "asked-twice" }).ok and edit.executions == 1, "and while it runs")

	edit = studio("edit")
	edit.endTestWorks = false
	edit.play({ start = true, launchNonce = "slow" })
	edit.running = true
	edit.frame()
	edit.play({ stop = true, launchNonce = "slow" })
	edit.frame()
	local late = edit.play({})
	assert(late.running and late.launchNonce == "slow", "a test stopped before its server came up still runs")

	edit = studio("edit")
	edit.network.OutboundNetworkMinDelayMs = 5
	edit.play({ start = true, launchNonce = "delayed", network = { inDelay = 100, outDelay = 90 } })
	local function delays()
		return `{edit.network.InboundNetworkMinDelayMs} {edit.network.OutboundNetworkMinDelayMs}`
	end
	assert(delays() == "100 90", "the delay stands before Studio starts the test")
	edit.finishTest()
	edit.play({ start = true, launchNonce = "undelayed" })
	assert(delays() == "0 5", "a start without one runs on Studio's own values")
	edit.finishTest()
	edit.play({ start = true, launchNonce = "delayed-again", network = { inDelay = 100 } })
	for _, callback in edit.later do
		callback()
	end
	assert(delays() == "100 5", "the end of an earlier test leaves a running one alone")
	edit.finishTest()
	assert(delays() == "0 5", "the end of the test brings Studio's own values back")
	edit.play({ start = true, launchNonce = "changed", network = { inDelay = 100, outDelay = 90 } })
	edit.network.InboundNetworkMinDelayMs = 400
	edit.finishTest()
	assert(delays() == "400 5", "what a client changed waits for its own plugin")
	edit.network.InboundNetworkMinDelayMs = 100
	edit.later[#edit.later]()
	assert(delays() == "0 5", "and comes back after it")

	edit = studio("edit")
	edit.play({ start = true, players = 2, launchNonce = "windows" })
	edit.frame()
	edit.finishTest()
	assert(#edit.front == 0, "a test in windows of its own moves nothing in Studio")
	local over = edit.play({})
	assert(not over.running and not over.starting, "a multiplayer test that ends by itself leaves nothing running")
	assert(over.endedLaunchNonce == "windows", "its closing windows are told apart from a running test")
	assert(over.lastTest.mode == "multi" and over.lastTest.players == 2, "and what it was is known while its windows go on")
end

do
	local edit = studio("edit")
	edit.refusals = 3
	edit.play({ start = true, launchNonce = "after-studio-button" })
	for _ = 1, 3 do
		assert(edit.play({}).lastError == nil, "Studio still ending its own test is not a failed start")
		edit.frame()
	end
	assert(edit.executions == 4 and edit.play({}).executing)

	edit = studio("edit")
	edit.refusals = math.huge
	edit.play({ start = true, launchNonce = "stopped" })
	edit.play({ stop = true, launchNonce = "stopped" })
	edit.frame()
	assert(edit.executions == 1 and not edit.play({}).running, "a stopped start is not tried again")
	edit.refusals = 1
	edit.play({ start = true, launchNonce = "after-a-stop" })
	edit.frame()
	assert(edit.executions == 3 and edit.play({}).executing, "the stop was for the start before this one")
	edit.finishTest()
	edit.refusals = math.huge

	edit.play({ start = true, launchNonce = "stuck" })
	edit.frame(6)
	local stuck = edit.play({})
	assert(not stuck.running and not stuck.executing and string.find(stuck.lastError, PREVIOUS, 1, true))
end

for count, calls in { [3] = "3", [10] = "5 5", [11] = string.rep("1 ", 10) .. "1", [48] = "8 8 8 8 8 8" } do
	local server = studio("play-server")
	assert(server.play({ addPlayers = count }).ok)
	local asked = string.gsub(table.concat(server.calls, " "), "AddPlayers ", "")
	assert(asked == calls, `{count} players join as {asked}`)
end
print("Play starts when Studio has ended the last test and leaves close callbacks alone")
