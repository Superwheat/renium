-- The helper in Studio puts the clock forward once every session has finished
-- its frame. Here a made-up one does, with frames that work for 1 ms of 16.
local fs = require("@lune/fs")
local luau = require("@lune/luau")

local source = fs.readFile("tools/plugin_ws_bridge/BridgePace.module.luau")
local FIRST, KIND, ARGUMENT = 5e15, 1e12, 1e6
local FRAME, WORK = 0.016, 0.001

local function equal(actual, expected, what)
	assert(actual == expected, `{what}: {tostring(actual)}, not {tostring(expected)}`)
end

-- A test with one session, the server when it has `scripts`.
local function world(helper: boolean, players: number, scripts)
	local self = { real = 100, skipped = 0, skipping = false, asked = {}, queue = 0, sounds = {}, players = {} }
	for index = 1, players do
		local player = { Character = {} }
		player.CharacterAdded = { Once = function(_, handler)
			player.spawned = handler
		end }
		self.players[index] = player
	end
	local learning, reads = false, 0
	local ready, sleeping, frames = {}, {}, {}
	local added

	local function resume(thread, ...)
		local ok, problem = coroutine.resume(thread, ...)
		assert(ok, problem)
	end
	local function drain()
		while #ready > 0 do
			local job = table.remove(ready, 1)
			resume(job.thread, table.unpack(job.with, 1, job.with.n))
		end
	end
	local function clock()
		return self.real + self.skipped
	end
	local function signal(list)
		return { Connect = function(_, handler)
			table.insert(list, handler)
		end }
	end
	function self.sound(properties)
		local changed = {}
		local sound = setmetatable({
			Parent = {},
			IsA = function(_, class)
				return class == "Sound"
			end,
			GetPropertyChangedSignal = function(_, name)
				equal(name, "Playing", "what is followed of a sound")
				return signal(changed)
			end,
			set = function(sound, name, value)
				sound[name] = value
				for _, handler in changed do
					handler()
				end
			end,
		}, { __index = properties })
		table.insert(self.sounds, sound)
		if added then
			added(sound)
		end
		return sound
	end

	local services = {
		ContentProvider = setmetatable({}, { __index = function()
			return self.queue
		end }),
		Players = { CharacterAutoLoads = true, PlayerAdded = signal({}), GetPlayers = function()
			return self.players
		end },
		RunService = { PreSimulation = signal(frames), IsClient = function()
			return scripts == nil
		end, IsServer = function()
			return scripts ~= nil
		end },
	}
	local fake = {
		wait = function(seconds)
			local thread, from = coroutine.running(), clock()
			table.insert(sleeping, { thread = thread, at = from + (seconds or 0), from = from })
			return coroutine.yield()
		end,
		defer = function(job, ...)
			table.insert(ready, { thread = coroutine.create(job), with = table.pack(...) })
		end,
		delay = function(seconds, job)
			table.insert(sleeping, { thread = coroutine.create(job), at = clock() + seconds, from = clock() })
		end,
		spawn = function(job, ...)
			resume(coroutine.create(job), ...)
		end,
	}
	local wanted, seen, facts = 0, false, 0
	local function date(format, number)
		if format ~= "!*t" or not number or number < FIRST then
			return "00"
		elseif not (helper or self.helper) then
			return nil
		end
		local rest = number - FIRST
		local kind = rest // KIND
		local argument = rest % KIND // ARGUMENT
		table.insert(self.asked, kind)
		assert(kind == 0 or rest % ARGUMENT > 0, "a session tells who it is")
		learning = if kind == 4 then argument == 1 elseif kind == 5 then false else learning
		if kind == 1 or kind == 3 then
			wanted, seen = argument, kind == 3
			facts = argument // 4 % 4
		end
		self.skipping = wanted % 4 == 1 and wanted // 16 == 2 and seen
		return { year = 6200, hour = facts, min = self.skipped * 1000, sec = if self.skipping then 1 else 0 }
	end
	self.Pace = luau.load(source, { environment = {
		game = {
			GetService = function(_, name)
				return services[name]
			end,
			QueryDescendants = function(_, class)
				return if class == "Sound" then table.clone(self.sounds) elseif class == "LuaSourceContainer" then scripts else {}
			end,
			DescendantAdded = { Connect = function(_, handler)
				added = handler
			end },
		},
		workspace = { GetServerTimeNow = function()
			reads += 1
			assert(learning, "the time of the server is read to show where it comes from")
			self.taught = self.taught or reads > 2
			return reads
		end },
		task = fake,
		os = { clock = clock, date = date, time = function()
			return 0
		end },
		DateTime = { now = function()
			return { UnixTimestampMillis = 1000000 + math.round(clock() * 1000) }
		end },
	} })()
	self.task = fake
	self.clock = clock
	self.autoLoads = function(on)
		services.Players.CharacterAutoLoads = on
	end
	self.joins = function()
		self.taught = false
	end

	-- Frames of the game until `seconds` of it have passed, and how long they
	-- took outside of it.
	function self.run(seconds, drift)
		local real, till = self.real, clock() + seconds
		while clock() < till do
			for _, handler in frames do
				handler()
			end
			self.real += WORK
			local due = {}
			for index = #sleeping, 1, -1 do
				if sleeping[index].at <= clock() then
					table.insert(due, 1, table.remove(sleeping, index))
				end
			end
			for _, job in due do
				resume(job.thread, clock() - job.from + (drift or 0))
			end
			drain()
			if self.skipping then
				self.skipped += FRAME - WORK
			else
				self.real += FRAME - WORK
			end
		end
		return self.real - real
	end
	-- Starts a command that waits for `seconds` of the game.
	function self.command(pace, seconds, ...)
		local answer = {}
		local given = table.pack(...)
		fake.spawn(function()
			answer.values = table.pack(pcall(pace.during, function(...)
				if seconds > 0 then
					fake.wait(seconds)
				end
				if given[1] == "fails" then
					error("said by the command", 0)
				end
				return ...
			end, table.unpack(given, 1, given.n)))
		end)
		return answer
	end
	return self
end

do
	local test = world(true, 1)
	local pace = test.Pace.create()
	assert(test.run(1) > 0.98, "a test that nobody waits for takes its time")
	equal(test.skipped, 0, "what is left out before a command")
	test.joins()

	local answer = test.command(pace, 3, 1, nil, "three")
	local took = test.run(3.2)
	assert(took < 0.45, `3 seconds of waiting took {took}`)
	equal(table.concat({ answer.values.n, answer.values[2], answer.values[4] }, " "), "4 1 three", "what the command returns")
	assert(test.skipped > 2.7, `only {test.skipped} seconds were left out`)
	assert(test.taught, "a client shows the time of its server again once it has joined")
	assert(math.abs(test.Pace.unixMillis() - 1000000 - test.real * 1000) <= 1, "the date outside of the test")
	assert(test.run(1) > 0.98, "after the command the test takes its time again")

	answer = test.command(pace, 1, "fails")
	test.run(1.2)
	equal(answer.values[1], false, "an error of a command")
	equal(answer.values[2], "said by the command", "the error of a command stays as it is")

	local asked = #test.asked
	answer = test.command(pace, 0, "at once")
	equal(answer.values[2], "at once", "an answer without waiting")
	equal(#test.asked, asked, "a command that does not wait asks for nothing")
	assert(test.run(0.5) > 0.48, "a command that does not wait leaves nothing out")
end

do
	local test = world(true, 1)
	local pace = test.Pace.create()
	test.run(0.5)
	local told = {}
	pace.onReal(function(isReal)
		table.insert(told, isReal)
	end)
	local stop = pace.keepReal()
	pace.keepReal()()
	test.command(pace, 1)
	assert(test.run(1) > 0.98, "a measurement gets its real time")
	stop()
	stop()
	test.command(pace, 1)
	assert(test.run(1) < 0.2, "after a measurement time is left out again")
	pace.keepReal(1)
	test.command(pace, 3)
	local took = test.run(3)
	assert(took > 0.98 and took < 1.4, `real time ends by itself: {took}`)

	equal(#told, 4, "one that begins beside another is no news")
	assert(told[1] and not told[2] and told[3] and not told[4], "whether somebody measures")

	test.queue = 5
	test.command(pace, 2)
	took = test.run(2)
	assert(took > 0.48 and took < 0.8, `assets that do not get on hold a test for a moment: {took}`)
end

do
	local test = world(true, 1)
	local pace = test.Pace.create()
	test.run(0.5, 0.01)
	test.command(pace, 4)
	local took = test.run(4, 0.01)
	assert(took > 3, `an engine with another clock keeps its time: {took}`)
end

for _, case in {
	{ comes = 0.8, took = 0.8 },
	{ took = 30 },
	{ comes = 0.8, took = 0, isClient = true },
	{ comes = 0.8, took = 0, isOff = true },
	{ took = 0, hadOne = true },
} do
	local test = world(true, 1, if case.isClient then nil else {})
	local player = test.players[1]
	if not case.hadOne then
		player.Character = nil
	end
	local pace = test.Pace.create()
	test.autoLoads(not case.isOff)
	test.run(0.1)
	player.Character = nil
	if case.comes and player.spawned then
		-- A game may take it away in the same moment.
		test.task.delay(case.comes, player.spawned)
	end
	test.command(pace, 40)
	local took = test.run(40)
	assert(took > case.took and took < case.took + 3, `a player without a character: {took}, not {case.took}`)
end

local BY_ENDS, BY_POSITION = "shot.Ended:Wait()", "local at = song.TimePosition - offset"
for _, case in {
	{ scripts = { "local x = sound.Looped shot.TimePosition = 0", BY_ENDS }, holds = true },
	{ scripts = { "repeat task.wait() until not shot.IsPlaying" }, holds = true },
	{ scripts = { BY_ENDS }, length = 60 },
	{ scripts = { BY_ENDS }, looped = true },
	{ scripts = { BY_POSITION }, length = 60, looped = true, holds = true },
	{ scripts = { "shot.TimePosition = 3 UserInputService.InputEnded:Wait() if shot.Playing then end", false } },
} do
	local scripts = {}
	for index, source in case.scripts do
		scripts[index] = setmetatable({}, { __index = function(_, key)
			return assert(key == "Source" and source, "no text")
		end })
	end
	local test = world(true, 1, scripts)
	local pace = test.Pace.create()
	test.run(0.5)
	test.command(pace, 1)
	assert(test.run(1) < 0.2, "without a sound nothing is held")
	local shot = test.sound({ Playing = false, Looped = case.looped or false, TimeLength = case.length or 2 })
	shot:set("Playing", true)
	test.command(pace, 1)
	equal(test.run(1) > 0.98, case.holds or false, `a sound with "{case.scripts[1]}"`)
	shot:set("Playing", false)
	test.command(pace, 1)
	assert(test.run(1) < 0.2, "a sound that has ended holds nothing")
end

do
	local test = world(true, 1, {})
	local pace = test.Pace.create()
	test.run(0.5)
	pace.follow("shot:Play() shot.Ended:Wait()")
	test.sound({ Playing = true, Looped = false, TimeLength = 2 })
	test.command(pace, 1)
	assert(test.run(1) > 0.98, "a sound that a chunk waits for")
end

-- Between two tests the date waits for the real one, and where the helper came
-- after the game had read the real date, that one stays.
do
	local test = world(true, 1)
	local isTestRunning = false
	test.Pace.watchRests(function()
		return isTestRunning
	end)
	local function asked(seconds)
		table.clear(test.asked)
		test.run(seconds)
		return table.find(test.asked, 6) ~= nil
	end
	equal(asked(1), false, "a date that is the real one is left alone")
	test.skipped = 5
	equal(asked(1), true, "a date that is ahead waits for the real one")
	isTestRunning = true
	equal(asked(1), false, "a test that runs keeps its date")
end
for _, case in { { scripts = {}, late = true }, { scripts = {} }, { late = true } } do
	local test = world(not case.late, 1, case.scripts)
	test.Pace.create()
	test.run(0.5)
	test.helper = true
	test.run(0.5)
	local keeps, learns = table.find(test.asked, 7), table.find(test.asked, 4)
	equal(keeps ~= nil, (case.scripts and case.late) == true, "a server that began without the helper keeps its date")
	assert(learns and (keeps or 0) < learns, "the date is right before the game's functions are shown")
end

for _, case in { { helper = false, players = 1 }, { helper = true, players = 2 } } do
	local test = world(case.helper, case.players)
	local pace = test.Pace.create()
	test.run(0.5)
	local answer = test.command(pace, 1, "said")
	assert(test.run(1.1) > 1.05, "without the helper or a session a test takes its time")
	equal(answer.values[2], "said", "the answer without the helper")
	equal(test.skipped, 0, "nothing is left out")
end
