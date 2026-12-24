-- What the sounds of a client do while it is recorded: when each plays, how
-- loud it is at the player's ear and how far, and what is wrong with it.
local BridgeSounds = {}

local ContentProvider = game:GetService("ContentProvider")
local CoreGui = game:GetService("CoreGui")
local RunService = game:GetService("RunService")
local SoundService = game:GetService("SoundService")

local AT_ONCE = 0.06
local CUT = 0.5
local LATE = 0.1
local EVERY = 0.1
local AUDIBLE = 0.01
local LOADING = 0.3
local SOUNDS_TOLD = 12
local FAULTS_TOLD = 8
local TIMES_TOLD = 12
local VOLUMES_TOLD = 16

local function ofRoblox(id: string): boolean
	return string.find(id, "^rbxasset:") ~= nil
end

local function short(value: number): string
	return tostring(math.round(value * 100) / 100)
end

local function placeOf(holder): Vector3?
	if holder and holder:IsA("BasePart") then
		return holder.Position
	end
	return if holder and holder:IsA("Attachment") then holder.WorldPosition else nil
end

local function ear(): Vector3
	local _, place = SoundService:GetListener()
	place = place or workspace.CurrentCamera.CFrame
	return place.Position
end

local function reaching(sound, distance: number): number
	local near, far, mode = sound.RollOffMinDistance, sound.RollOffMaxDistance, sound.RollOffMode
	if distance <= near then
		return 1
	elseif distance >= far then
		return 0
	end
	local straight = (far - distance) / (far - near)
	local inverse = near / (near + SoundService.RolloffScale * (distance - near))
	if mode == Enum.RollOffMode.Linear then
		return straight
	elseif mode == Enum.RollOffMode.LinearSquare then
		return straight ^ 2
	end
	return if mode == Enum.RollOffMode.InverseTapered then math.min(inverse, straight ^ 2) else inverse
end

-- The volume with which what `node` gives out at `volume` reaches a device, and
-- the emitters it reaches.
local function routed(node, volume: number, emitters, passed): number?
	local loudest = nil
	local function reach(wire)
		local target = wire.TargetInstance
		if target == nil or wire.TargetName == "Sidechain" or passed[target] then
			return
		elseif target:IsA("AudioDeviceOutput") then
			loudest = math.max(loudest or 0, volume)
		elseif target:IsA("AudioEmitter") then
			table.insert(emitters, { target, volume })
		else
			passed[target] = true
			local onward = if target:IsA("AudioFader") and not target.Bypass then target.Volume else 1
			local reached = routed(target, volume * onward, emitters, passed)
			loudest = if reached then math.max(loudest or 0, reached) else loudest
			passed[target] = nil
		end
	end
	for _, pin in node:GetOutputPins() do
		for _, wire in node:GetConnectedWires(pin) do
			reach(wire)
		end
	end
	return loudest
end

-- The volume at the player's ear, the place it comes from when it has one, and
-- why no player can hear it.
local function heardAt(sound): (number, Vector3?, string?)
	if sound:IsA("Sound") then
		local volume, group = sound.Volume, sound.SoundGroup
		while group do
			volume *= group.Volume
			group = group:FindFirstAncestorWhichIsA("SoundGroup")
		end
		local place = placeOf(sound.Parent)
		return if place then volume * reaching(sound, (place - ear()).Magnitude) else volume, place, nil
	end
	local emitters = {}
	local loudest = routed(sound, sound.Volume, emitters, {})
	if loudest == nil and #emitters == 0 then
		return 0, nil, "no Wire leads from it to an AudioDeviceOutput or AudioEmitter"
	end
	local place = nil
	for _, entry in emitters do
		local emitter, volume = entry[1], entry[2]
		place = place or placeOf(emitter.PositionInstance or emitter.Parent)
		for _, listener in emitter:GetInteractingListeners() do
			local out = routed(listener, 1, {}, {})
			loudest = if out then math.max(loudest or 0, volume * out * emitter:GetAudibilityFor(listener)) else loudest
		end
	end
	return loudest or 0, place, if loudest then nil else "no AudioListener that is wired to an AudioDeviceOutput hears its AudioEmitter; set SoundService.DefaultListenerLocation or add one"
end

-- Follows every sound of this client until stopped. Gives what tells of the
-- seconds after `start`, what stops it, and whether a sound of the game itself
-- began after `start`. With `fresh` it tells only of those, not of what played
-- before and the engine's steps. `pathOf` names an instance.
function BridgeSounds.follow(pathOf)
	local from, plays, playing, connections = os.clock(), {}, {}, {}

	local function on(signal, callback)
		table.insert(connections, signal:Connect(callback))
	end

	local function sample(play)
		local sound = play.sound
		local volume, place, why = heardAt(sound)
		play.volume, play.place, play.why = volume, place, why
		play.loudest = math.max(play.loudest, volume)
		if place then
			local distance = (place - ear()).Magnitude
			play.near, play.far = math.min(play.near, distance), math.max(play.far, distance)
		end
		play.length, play.position = sound.TimeLength, sound.TimePosition
		play.looped = if sound:IsA("Sound") then sound.Looped else sound.Looping
		play.ready = play.ready or if sound[play.loaded] then os.clock() - play.at else nil
		for index = #play.volumes + 1, math.floor((os.clock() - play.at) / EVERY) + 1 do
			play.volumes[index] = volume
		end
	end

	local function ended(sound)
		local play = playing[sound]
		if play then
			playing[sound] = nil
			play.till = os.clock()
			play.cut = play.ready and play.volume > AUDIBLE and not ofRoblox(play.id)
				and (play.looped or play.length - play.position > CUT)
		end
	end

	local function started(sound, runs: string, loaded: string, before: boolean?)
		local now, last = os.clock(), playing[sound]
		ended(sound)
		if last then
			last.cut = false
		end
		local play = {
			sound = sound,
			path = pathOf(sound),
			id = if sound:IsA("Sound") then sound.SoundId else sound.Asset,
			at = now,
			sampled = now,
			before = before,
			runs = runs,
			loaded = loaded,
			loudest = 0,
			near = math.huge,
			far = 0,
			volumes = {},
		}
		playing[sound] = play
		table.insert(plays, play)
		sample(play)
	end

	local function add(sound, before: boolean?)
		local plain = sound:IsA("Sound")
		if not plain and not sound:IsA("AudioPlayer") or sound:IsDescendantOf(CoreGui) then
			return
		end
		local runs, loaded = if plain then "Playing" else "IsPlaying", if plain then "IsLoaded" else "IsReady"
		local function look()
			if not sound[runs] then
				ended(sound)
			elseif playing[sound] == nil then
				started(sound, runs, loaded, before)
			end
		end
		on(sound:GetPropertyChangedSignal(runs), look)
		look()
		before = nil
	end
	for _, class in { "Sound", "AudioPlayer" } do
		for _, sound in game:QueryDescendants(class) do
			add(sound, true)
		end
	end
	on(game.DescendantAdded, add)
	-- Roblox tells neither that a sound came to its end nor that one was played
	-- again before that.
	on(RunService.Heartbeat, function()
		for sound, play in playing do
			local position = sound.TimePosition
			if sound.Parent == nil or not sound[play.runs] then
				ended(sound)
			elseif not play.looped and position < play.position then
				started(sound, play.runs, play.loaded)
			elseif os.clock() - play.sampled >= EVERY then
				play.sampled = os.clock()
				sample(play)
			else
				play.position = position
			end
		end
	end)

	-- The line of the plays of one asset, between `zero` and `last`.
	local function told(group, zero: number, last: number): string
		local first, times, paths = group[1], {}, {}
		local near, far, loudest = math.huge, 0, 0
		for _, play in group do
			near, far, loudest = math.min(near, play.near), math.max(far, play.far), math.max(loudest, play.loudest)
			paths[play.path] = true
			if #times < TIMES_TOLD then
				table.insert(times, if play.before or play.at < zero - 0.01 then "from before" else short(math.max(play.at - zero, 0)))
			end
		end
		local others = -1
		for _ in paths do
			others += 1
		end
		local parts = { table.concat(times, " ") .. if #group > #times then ` and {#group - #times} more` else "" }
		if #group > 1 then
			table.insert(parts, `{#group} times`)
		elseif first.till and first.till <= last then
			parts[1] ..= `-{short(first.till - zero)}`
		end
		if first.length > 0 then
			table.insert(parts, `{short(first.length)} s long{if first.looped then ", looped" else ""}`)
		end
		local lead = math.max(math.round((zero - first.at) / EVERY), 0)
		local count = math.min(#first.volumes, math.floor((last - first.at) / EVERY) + 1)
		local volumes, every = {}, math.max(math.ceil((count - lead) / VOLUMES_TOLD), 1)
		local least = math.huge
		for index = lead + 1, count, every do
			least = math.min(least, first.volumes[index])
			table.insert(volumes, short(first.volumes[index]))
		end
		table.insert(parts, if #group == 1 and #volumes > 1 and short(least) ~= short(loudest) and loudest - least > 0.1 * loudest
			then `volume every {short(every * EVERY)} s: {table.concat(volumes, " ")}`
			else `volume {short(loudest)}`)
		if far > 0 then
			local out = loudest == 0 and first.sound:IsA("Sound")
			table.insert(parts, `{math.round(near)}{if math.round(far) > math.round(near) then `-{math.round(far)}` else ""} studs away{if out
				then ` (RollOffMaxDistance {short(first.sound.RollOffMaxDistance)})` else ""}`)
		end
		return `{first.path}{if others > 0 then ` and {others} more` else ""}: {table.concat(parts, ", ")}`
	end

	local function isFresh(play, start: number): boolean
		return not play.before and play.at >= from + start and not ofRoblox(play.id)
	end

	return function(start: number, seconds: number, fresh: boolean?)
		for _, play in if fresh then plays else {} do
			while isFresh(play, start) and not play.ready and os.clock() - play.at < LOADING do
				RunService.Heartbeat:Wait()
			end
		end
		local zero = from + start
		local last = zero + seconds
		local faults, byText = {}, {}
		local function wrong(rank: number, play, text: string, clock: number?)
			local whole = `{play.path}: {text}`
			local fault = byText[whole]
			if fault == nil then
				fault = { rank = rank + #faults / 1000, text = whole, at = clock and `at {short(math.max(clock - zero, 0))} s`, times = 0 }
				byText[whole] = fault
				table.insert(faults, fault)
			end
			fault.times += 1
		end
		local byAsset, groups, latest = {}, {}, {}
		for _, play in plays do
			if play.at > last or play.till and play.till < zero or fresh and not isFresh(play, start) then
				continue
			end
			local key = if play.id == "" then play.path else play.id
			if byAsset[key] == nil then
				byAsset[key] = {}
				table.insert(groups, byAsset[key])
			end
			table.insert(byAsset[key], play)
			if play.id == "" then
				wrong(1, play, "has no asset to play")
			elseif not play.ready then
				local refused = ContentProvider:GetAssetFetchStatus(play.id) == Enum.AssetFetchStatus.Failure
				if refused or not ofRoblox(play.id) or (play.till or os.clock()) - play.at > LOADING then
					wrong(1, play, `never loaded {play.id}{if refused then ", Roblox refuses it to this game" else ""}`)
				end
			elseif play.why then
				wrong(2, play, play.why)
			elseif play.ready > LATE and not play.before then
				wrong(4, play, `set in {short(play.ready)} s late, still loading; preload it with ContentProvider:PreloadAsync`, play.at)
			end
			local same = latest[key]
			if same and not play.before and play.at - same.at < AT_ONCE and play.loudest > AUDIBLE
				and (if play.place and same.place then (play.place - same.place).Magnitude < 4 else play.place == same.place)
			then
				wrong(3, play, `plays twice at once{if same.path == play.path then "" else `, also as {same.path}`}`, play.at)
			end
			latest[key] = play
			if play.cut and play.till <= last then
				wrong(5, play, `cut off at volume {short(play.volume)} {if play.looped
					then "in its loop" else `after {short(play.till - play.at)} of {short(play.length)} s`}; fade it out first`, play.till)
			end
		end
		table.sort(faults, function(left, right)
			return left.rank < right.rank
		end)
		local lines, texts = {}, {}
		for index = 1, math.min(#groups, SOUNDS_TOLD) do
			lines[index] = told(groups[index], zero, last)
		end
		if #groups > SOUNDS_TOLD then
			table.insert(lines, `and {#groups - SOUNDS_TOLD} more`)
		end
		for index = 1, math.min(#faults, FAULTS_TOLD) do
			local fault, when = faults[index], {}
			table.insert(when, fault.at)
			if fault.times > 1 then
				table.insert(when, `{fault.times} times`)
			end
			texts[index] = fault.text .. if #when > 0 then ` ({table.concat(when, ", ")})` else ""
		end
		if #faults > FAULTS_TOLD then
			table.insert(texts, `and {#faults - FAULTS_TOLD} more`)
		end
		return lines, texts
	end, function()
		for _, connection in connections do
			connection:Disconnect()
		end
	end, function(start: number): boolean
		for _, play in plays do
			if isFresh(play, start) then
				return true
			end
		end
		return false
	end
end

return BridgeSounds
