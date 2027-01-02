-- A command that waits in a test does not wait for the time in which Studio
-- itself only waits for its next frame: Renium's helper in Studio leaves that
-- out. This tells the helper when this session begins and has finished a frame
-- and what its commands need. The game gets the frames and seconds it always
-- gets; only what runs outside of its clock has to be given its real time.
local ContentProvider = game:GetService("ContentProvider")
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")

-- A time that no calendar has is a question to the helper, and the date is its
-- answer. Without the helper there is none.
local FIRST, KIND, ARGUMENT, YEAR = 5e15, 1e12, 1e6, 6200
local STATE, WANTS, FRAME_BEGINS, FRAME_ENDS, LEARN, LEARN_END, RESTS, KEEPS_DATE = 0, 1, 2, 3, 4, 5, 6, 7
local WAITS, REAL_TIME, FACT, SESSIONS = 1, 2, 4, 16
local FOLLOWS_ENDS, FOLLOWS_POSITIONS = 1, 2
local SERVER_TIME = 1
local ENDS = { "%.Ended%f[^%w_]", "%.DidLoop%f[^%w_]", "until[^\n]-%.I?s?Playing", "while[^\n]-%.I?s?Playing" }
local SHORT_SOUND_SECONDS = 10
local READING_SECONDS = 0.004
local LOOK_SECONDS = 0.25
local LOADING_SECONDS = 0.5
local SPAWN_SECONDS = 30
local REST_SECONDS = 0.25
local SERVER_TIME_READS = 100
local CHECKED_FRAMES = 60
local TOLERANCE = 0.1

-- Since when the server has each player whose first character has not come yet.
-- Roblox sends what it looks like, which takes real time.
local newPlayers = setmetatable({}, { __mode = "k" })

local BridgePace = {}

local function ask(kind: number, argument: number, id: number)
	local date = os.date("!*t", FIRST + kind * KIND + argument * ARGUMENT + id)
	return if type(date) == "table" and date.year == YEAR then date else nil
end

-- By how much the test is ahead of the time outside of it.
function BridgePace.aheadMs(): number
	local state = ask(STATE, 0, 0)
	return if state then state.min else 0
end

function BridgePace.unixMillis(): number
	return DateTime.now().UnixTimestampMillis - BridgePace.aheadMs()
end

function BridgePace.isNew(player): boolean
	return newPlayers[player] ~= nil
end

-- Has the date that a test is ahead with wait for the real one once no test
-- runs any more. The next one goes on from what it is when that starts.
function BridgePace.watchRests(isTestRunning: () -> boolean)
	task.spawn(function()
		while true do
			task.wait(REST_SECONDS)
			if BridgePace.aheadMs() > 0 and not isTestRunning() then
				ask(RESTS, 0, 1)
			end
		end
	end)
end

-- Shows the helper through which functions the game reads the date.
local function learn(id: number)
	ask(LEARN, 0, id)
	local _ = { os.time(), os.date("!%S"), DateTime.now() }
	ask(LEARN, SERVER_TIME, id)
	-- It takes the date only when its last answer is a microsecond old.
	local first = workspace:GetServerTimeNow()
	for _ = 1, SERVER_TIME_READS do
		if workspace:GetServerTimeNow() > first then
			break
		end
	end
	ask(LEARN_END, 0, id)
end

-- What `source` waits for or reads of a sound.
local function soundsIn(source: string): number
	local facts = 0
	for _, pattern in ENDS do
		if string.find(source, pattern) then
			facts = bit32.bor(facts, FOLLOWS_ENDS)
		end
	end
	for after in string.gmatch(source, "%.TimePosition%s*(=?=?)") do
		if after ~= "=" then
			facts = bit32.bor(facts, FOLLOWS_POSITIONS)
		end
	end
	return facts
end

-- The same of all scripts of the game. Only the server of a test has their
-- text.
local function soundsFollowed(): number
	local facts, sliceStarted = 0, os.clock()
	for _, script in game:QueryDescendants("LuaSourceContainer") do
		local readable, source = pcall(function()
			return script.Source
		end)
		if readable then
			facts = bit32.bor(facts, soundsIn(source))
		end
		if os.clock() - sliceStarted > READING_SECONDS then
			task.wait()
			sliceStarted = os.clock()
		end
	end
	return facts
end

-- The sounds and videos that play. Studio plays them in real time, so a game
-- that waits for the end of one or goes by where it is would get less of it.
local function soundsPlaying()
	local playing = {}
	local function add(sound)
		local isPlayer = sound:IsA("AudioPlayer")
		if not isPlayer and not sound:IsA("Sound") and not sound:IsA("VideoFrame") then
			return
		end
		local runs, loops = if isPlayer then "IsPlaying" else "Playing", if isPlayer then "Looping" else "Looped"
		local function look()
			playing[sound] = if sound[runs] then { runs = runs, loops = loops, since = playing[sound] and playing[sound].since } else nil
		end
		sound:GetPropertyChangedSignal(runs):Connect(look)
		look()
	end
	for _, class in { "Sound", "AudioPlayer", "VideoFrame" } do
		for _, sound in game:QueryDescendants(class) do
			add(sound)
		end
	end
	game.DescendantAdded:Connect(add)
	return function(facts: number, now: number)
		for sound, how in playing do
			if sound.Parent == nil or not sound[how.runs] then
				playing[sound] = nil
				continue
			end
			how.since = how.since or now
			if bit32.btest(facts, FOLLOWS_POSITIONS) then
				return true
			elseif not sound[how.loops] and sound.TimeLength <= SHORT_SOUND_SECONDS
				and now - how.since < SHORT_SOUND_SECONDS then
				return true
			end
		end
		return false
	end
end

function BridgePace.create()
	local pace = {}
	local id = math.random(1, 999999)
	local commands, realTime = 0, 0
	local watcher = nil
	local state, isPlaying = nil, nil
	local queued, queuedAt = 0, 0
	local frames, counted, began = 0, 0, 0
	local disagrees = false
	local facts, factsKnown = 0, RunService:IsClient()

	local function loads(now: number): boolean
		local size = ContentProvider.RequestQueueSize
		if size ~= queued then
			queued, queuedAt = size, now
		end
		return size > 0 and now - queuedAt < LOADING_SECONDS
	end

	local function spawns(now: number): boolean
		for _, player in if Players.CharacterAutoLoads then Players:GetPlayers() else {} do
			if now - (newPlayers[player] or -math.huge) < SPAWN_SECONDS then
				return true
			end
		end
		return false
	end

	local function wants(): number
		local own = facts * FACT + SESSIONS * (1 + #Players:GetPlayers())
		if commands > 0 then
			own += WAITS
		end
		local now = os.clock() - state.min / 1000
		local isReal = realTime > 0 or disagrees or not factsKnown or loads(now) or spawns(now)
		if not isReal and state.hour > 0 then
			isPlaying = isPlaying or soundsPlaying()
			isReal = isPlaying(state.hour, now)
		end
		return own + if isReal then REAL_TIME else 0
	end

	local function tell()
		if state then
			state = ask(WANTS, wants(), id)
		end
	end

	-- The frames of the engine have to go by the clock that is put forward.
	local function check(delta: number)
		if state.sec == 0 then
			frames, counted, began = 0, 0, os.clock()
			return
		end
		-- A client has the time of its server only some time after it joined.
		if frames == 0 then
			learn(id)
		end
		frames += 1
		counted += delta
		if frames == CHECKED_FRAMES then
			local passed = os.clock() - began
			disagrees = disagrees or math.abs(counted - passed) > TOLERANCE * passed
			frames, counted, began = 0, 0, os.clock()
		end
	end

	local function finished()
		state = ask(FRAME_ENDS, wants(), id)
	end

	-- Runs `run`. While it waits, the time that only passes is left out.
	function pace.during(run, ...)
		local ended, waits = false, false
		task.defer(function()
			if not ended then
				waits = true
				commands += 1
				tell()
			end
		end)
		local results = table.pack(pcall(run, ...))
		ended = true
		if waits then
			commands -= 1
			tell()
		end
		if not results[1] then
			error(results[2], 0)
		end
		return table.unpack(results, 2, results.n)
	end

	-- Has the sounds that a chunk follows play in real time as well.
	function pace.follow(source: string)
		facts = bit32.bor(facts, soundsIn(source))
		tell()
	end

	local function wantReal(change: number)
		realTime += change
		tell()
		if watcher and realTime == math.max(change, 0) then
			watcher(change > 0)
		end
	end

	-- Calls `callback` with whether somebody measures or the player is a slow
	-- one, each time that changes.
	function pace.onReal(callback)
		watcher = callback
		if realTime > 0 then
			callback(true)
		end
	end

	-- Keeps the test at real time until the returned function is called, or for
	-- `seconds` at the longest.
	function pace.keepReal(seconds: number?)
		local ended = false
		wantReal(1)
		local function stop()
			if not ended then
				ended = true
				wantReal(-1)
			end
		end
		if seconds then
			task.delay(seconds, stop)
		end
		return stop
	end

	if not RunService:IsClient() then
		local function joined(player)
			newPlayers[player] = if player.Character then nil else os.clock() - BridgePace.aheadMs() / 1000
			player.CharacterAdded:Once(function()
				newPlayers[player] = nil
			end)
		end
		Players.PlayerAdded:Connect(joined)
		for _, player in Players:GetPlayers() do
			joined(player)
		end
	end
	task.spawn(function()
		state = ask(STATE, 0, id)
		local isLate = state == nil
		while state == nil do
			task.wait(LOOK_SECONDS)
			state = ask(STATE, 0, id)
		end
		if isLate and RunService:IsServer() then
			state = ask(KEEPS_DATE, 0, id)
		end
		learn(id)
		if not factsKnown then
			task.spawn(function()
				facts = bit32.bor(facts, soundsFollowed())
				factsKnown = true
			end)
		end
		RunService.PreSimulation:Connect(function()
			ask(FRAME_BEGINS, 0, id)
		end)
		while true do
			check(task.wait())
			-- After everything else that this frame resumes.
			task.defer(finished)
		end
	end)
	return pace
end

return BridgePace
