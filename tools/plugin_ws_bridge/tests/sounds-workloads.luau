local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local Vector3, CFrame, Enum = roblox.Vector3, roblox.CFrame, roblox.Enum
local SOURCE = fs.readFile("tools/plugin_ws_bridge/BridgeSounds.module.luau")

local clock, due, all, signals, wall, news
local Fake = {}
Fake.__index = function(self, key)
	return Fake[key] or rawget(self, "fields")[key]
end
Fake.__newindex = function(self, key, value)
	local fields = rawget(self, "fields")
	if fields[key] ~= value then
		fields[key] = value
		self:fire(key)
	end
end
local function signal(list)
	return {
		Connect = function(_, callback)
			table.insert(list, callback)
			return { Disconnect = function()
				table.remove(list, table.find(list, callback))
			end }
		end,
	}
end
local function new(class, fields)
	local self = setmetatable({ fields = fields, lists = {} }, Fake)
	fields.ClassName, fields.Wires = class, {}
	table.insert(all, self)
	for _, callback in table.clone(signals.added) do
		callback(self)
	end
	return self
end
function Fake:list(key)
	local lists = rawget(self, "lists")
	lists[key] = lists[key] or {}
	return lists[key]
end
function Fake:fire(key)
	for _, callback in table.clone(self:list(key)) do
		callback()
	end
end
function Fake:IsA(class)
	return self.ClassName == class or class == "BasePart" and self.ClassName == "Part"
end
function Fake:IsDescendantOf(other)
	return self.Parent == other
end
function Fake:GetPropertyChangedSignal(key)
	return signal(self:list(key))
end
function Fake:FindFirstAncestorWhichIsA(class)
	return if self.Parent and self.Parent:IsA(class) then self.Parent else nil
end
function Fake:GetConnectedWires()
	return self.Wires
end
function Fake:GetOutputPins()
	return { "Output" }
end
function Fake:GetInteractingListeners()
	return self.Listeners
end
function Fake:GetAudibilityFor()
	return 0.5
end

local function sound(name, fields)
	local defaults = {
		Name = name, SoundId = "rbxassetid://" .. name, Volume = 1, TimeLength = 2, TimePosition = 0, Looped = false,
		Playing = false, IsLoaded = true, RollOffMinDistance = 10, RollOffMaxDistance = 100,
		RollOffMode = Enum.RollOffMode.Linear, Parent = "SoundService", PlaybackLoudness = 200,
	}
	for key, value in fields or {} do
		defaults[key] = value
	end
	if type(defaults.Parent) == "string" then
		defaults.Parent = new("Folder", {})
	end
	return new("Sound", defaults)
end
local function player(name, fields)
	fields.Name, fields.Asset, fields.Parent = name, "rbxassetid://" .. name, new("Folder", {})
	fields.TimeLength, fields.TimePosition, fields.Looping, fields.IsPlaying, fields.IsReady = 2, 0, false, false, true
	return new("AudioPlayer", fields)
end
local function play(target)
	target.TimePosition = 0
	if target.ClassName == "Sound" then
		target.Playing = true
	else
		target.IsPlaying = true
	end
end
local function halt(target)
	target.TimePosition = 0
	target[if target.ClassName == "Sound" then "Playing" else "IsPlaying"] = false
end
-- As in Roblox, nothing is fired when a sound comes to its end.
local function pass(seconds)
	for _ = 1, math.round(seconds * 60) do
		clock += 1 / 60
		for _, target in all do
			if target.Playing or target.IsPlaying then
				local fields = rawget(target, "fields")
				fields.TimePosition += 1 / 60
				if not target.Looped and target.TimePosition >= target.TimeLength then
					fields.TimePosition, fields.Playing, fields.IsPlaying = 0, false, false
				end
			end
		end
		for _, callback in table.clone(signals.beat) do
			callback()
		end
		for index = #due, 1, -1 do
			if due[index].at <= clock then
				table.remove(due, index).callback()
			end
		end
	end
end

-- What a recording tells of the sounds that `act` plays, the client having
-- run for a second before with those that `before` left playing. The video
-- ends after `seconds`.
local function recorded(before, act, seconds: number?, fresh: boolean?): (string, string)
	clock, due, all, signals = 100, {}, {}, { added = {}, beat = {} }
	local beat = signal(signals.beat)
	function beat:Wait()
		pass(1 / 60)
	end
	local services = {
		CoreGui = "CoreGui",
		RunService = { Heartbeat = beat },
		SoundService = { RolloffScale = 1, GetListener = function()
			return Enum.ListenerType.Camera, nil
		end },
		ContentProvider = { GetAssetFetchStatus = function(_, id)
			return if string.find(id, "^rbxasset:") then Enum.AssetFetchStatus.None else Enum.AssetFetchStatus.Failure
		end },
	}
	local env = {
		game = {
			IsLoaded = function()
				return true
			end,
			DescendantAdded = signal(signals.added),
			GetService = function(_, name)
				return services[name]
			end,
			QueryDescendants = function(_, class)
				local found = {}
				for _, target in all do
					if target.ClassName == class then
						table.insert(found, target)
					end
				end
				return found
			end,
		},
		workspace = { CurrentCamera = { CFrame = CFrame.new() }, Raycast = function()
			return wall and { Instance = wall }
		end },
		RaycastParams = { new = function()
			return { AddToFilter = function() end }
		end },
		os = { clock = function()
			return clock
		end },
		DateTime = { now = function()
			return { UnixTimestampMillis = clock * 1000 }
		end },
		task = { delay = function(seconds, callback)
			table.insert(due, { at = clock + seconds, callback = callback })
		end, spawn = function(callback)
			coroutine.wrap(callback)()
		end, wait = function(seconds)
			local thread = coroutine.running()
			table.insert(due, { at = clock + seconds, callback = function()
				coroutine.resume(thread)
			end })
			coroutine.yield()
			return true
		end },
		Enum = Enum,
	}
	local world = before()
	local Sounds = luau.load(SOURCE, { environment = env })()
	local function pathOf(target)
		return target.Name
	end
	if news then
		Sounds.watch(pathOf, news, news.onReal or function() end)
		act(world)
		return "", ""
	end
	local report, stop = Sounds.follow(pathOf)
	pass(1)
	act(world)
	local lines, faults = report(if fresh then 0.999 else 1, seconds or 30, fresh)
	stop()
	assert(#signals.beat == 0 and #signals.added == 0, "the client is still followed")
	return table.concat(lines, "\n"), table.concat(faults, "\n")
end
local function same(got: string, want: string)
	assert(got == want, `got\n{got}\ninstead of\n{want}`)
end

do -- a crossfade, and a track that goes on from before the recording
	local lines, faults = recorded(function()
		local old = sound("1", { Looped = true, TimeLength = 90 })
		play(old)
		return { old, sound("2", { Looped = true, TimeLength = 60, Volume = 0 }), sound("3", { Looped = true, Volume = 0 }) }
	end, function(world)
		pass(1)
		play(world[2])
		play(world[3])
		for step = 1, 10 do
			world[3].Volume = step / 5000
			world[1].Volume, world[2].Volume = 1 - step / 10, step / 10
			pass(0.1)
		end
		halt(world[1])
		pass(1)
	end)
	same(faults, "")
	assert(string.find(lines, "1: from before-2, 90 s long, looped, volume every 0.2 s: 1 1 1 1 1 0.", 1, true), lines)
	assert(string.find(lines, "2: 1, 60 s long, looped, volume every 0.2 s: 0 ", 1, true), lines)
	assert(string.find(lines, "3: 1, 2 s long, looped, volume 0", 1, true), lines)
end

do -- steps, one of them far off, one through a group, one restarted at once
	local lines, faults = recorded(function()
		local group = new("SoundGroup", { Volume = 0.5, Parent = new("SoundGroup", { Volume = 0.5 }) })
		return {
			sound("1", { TimeLength = 0.3, SoundGroup = group }),
			sound("2", { TimeLength = 0.3, Parent = new("Part", { Position = Vector3.new(55, 0, 0) }) }),
			sound("3", { TimeLength = 0.3, Parent = new("Part", { Position = Vector3.new(150, 0, 0) }) }),
		}
	end, function(world)
		for _ = 1, 3 do
			for _, step in world do
				play(step)
			end
			pass(0.5)
		end
	end)
	same(faults, "")
	same(lines, "1: 0 0.5 1, 3 times, 0.3 s long, volume 0.25\n"
		.. "2: 0 0.5 1, 3 times, 0.3 s long, volume 0.5, 55 studs away\n"
		.. "3: 0 0.5 1, 3 times, 0.3 s long, volume 0, 150 studs away (RollOffMaxDistance 100)")
end

do -- what a player hears wrong
	local _, faults = recorded(function()
		return {
			sound("1", { IsLoaded = false }),
			sound("2", { IsLoaded = false }),
			sound("3"), sound("3b", { SoundId = "rbxassetid://3" }),
			sound("4", { Looped = true }),
			sound("5"),
			sound("6", { SoundId = "" }),
			sound("7", { SoundId = "rbxasset://sounds/step.mp3", Looped = true }),
			sound("8", { SoundId = "rbxasset://sounds/run.mp3", IsLoaded = false }),
			sound("9", { SoundId = "rbxasset://Renium-0a/1b.ogg", Looped = true }),
		}
	end, function(world)
		for _, each in world do
			play(each)
		end
		pass(0.25)
		world[2].IsLoaded = true
		world[9].Parent = nil
		pass(0.25)
		halt(world[5])
		halt(world[8])
		halt(world[10])
		world[6].Parent = nil
		pass(0.5)
	end)
	same(faults, "1: never loaded rbxassetid://1, Roblox refuses it to this game\n"
		.. "6: has no asset to play\n"
		.. "3b: plays twice at once, also as 3 (at 0 s)\n"
		.. "2: set in 0.35 s late, still loading; preload it with ContentProvider:PreloadAsync (at 0 s)\n"
		.. "4: cut off at volume 1 in its loop; fade it out first (at 0.5 s)\n"
		.. "5: cut off at volume 1 after 0.52 of 2 s; fade it out first (at 0.52 s)\n"
		.. "9: cut off at volume 1 in its loop; fade it out first (at 0.5 s)")
end

do -- what an input played, beside music and steps, one sound still loading
	local late
	local lines, faults = recorded(function()
		play(sound("1", { Looped = true }))
		late = sound("4", { IsLoaded = false })
		return { sound("2"), sound("3", { SoundId = "rbxasset://sounds/step.mp3" }), late }
	end, function(world)
		for _, each in world do
			play(each)
		end
		table.insert(due, { at = clock + 0.15, callback = function()
			late.IsLoaded = true
		end })
	end, nil, true)
	same(lines, "2: 0, 2 s long, volume 1\n4: 0, 2 s long, volume 1")
	same(faults, "4: set in 0.23 s late, still loading; preload it with ContentProvider:PreloadAsync (at 0 s)")
end

do -- an input beside cars far away: the loudest first, without what does not reach the player
	local function far(name, volume)
		return sound(name, { Looped = true, Volume = volume, RollOffMaxDistance = 1000, Parent = new("Part", { Position = Vector3.new(505, 0, 0) }) })
	end
	local lines, faults = recorded(function()
		return { far("1", 0.04), far("2", 0.6), sound("3") }
	end, function(world)
		for _, each in world do
			play(each)
		end
		pass(0.5)
		world[2].Volume = 0.2
		pass(0.5)
		halt(world[1])
		halt(world[2])
	end, nil, true)
	same(lines, "3: 0, 2 s long, volume 1\n2: 0-1, 2 s long, looped, volume 0.3, 505 studs away")
	same(faults, "2: cut off at volume 0.1 in its loop; fade it out first (at 1 s)")
end

do -- an effect nobody hears under the music, and one that comes through
	local _, faults = recorded(function()
		play(sound("1", { Looped = true, PlaybackLoudness = 400 }))
		return { sound("2", { PlaybackLoudness = 30 }), sound("3", { Volume = 0.3 }), sound("4", { PlaybackLoudness = 0 }) }
	end, function(world)
		for _, each in world do
			play(each)
			pass(2.1)
		end
	end)
	same(faults, "2: hardly heard: 1 is 13 times louder all the while (at 0 s)")
end

do -- a radio through walls whose range nobody set
	local function radio(range)
		return recorded(function()
			return sound("1", { Looped = true, RollOffMaxDistance = range, Parent = new("Part", { Position = Vector3.new(52, 0, 0) }) })
		end, function(world)
			play(world)
			pass(1)
		end)
	end
	wall = { Name = "Wall", Anchored = true, Transparency = 0 }
	local _, faults = radio(10000)
	same(faults, "1: heard 52 studs away through Wall: its RollOffMaxDistance is still the default 10000")
	_, faults = radio(200)
	same(faults, "")
	wall = nil
	_, faults = radio(10000)
	same(faults, "")
end

do -- a whole game, asked now and then
	local asked, told = nil, {}
	news = { beforeAnswers = function(look)
		asked = look
	end, add = function(kind, entry)
		table.insert(told, `{kind} {entry.message}`)
	end }
	recorded(function()
		play(sound("1", { Looped = true }))
		return { sound("2"), sound("3", { Looped = true }), sound("4", { IsLoaded = false }) }
	end, function(world)
		for _, each in world do
			play(each)
		end
		pass(0.03)
		play(world[1])
		pass(1)
		asked()
		asked()
		for _ = 1, 2 do
			play(world[2])
			pass(0.5)
			halt(world[2])
			pass(0.5)
			asked()
		end
		pass(3)
		asked()
	end)
	news = nil
	same(table.concat(told, "\n"), "sound 3: cut off at volume 1 in its loop; fade it out first")
end

do -- nobody asks for half a minute: what was wrong is there all the same
	local told = {}
	news = { beforeAnswers = function() end, add = function(_, item)
		table.insert(told, item.message)
	end }
	recorded(function()
		return { sound("1", { Looped = true }) }
	end, function(world)
		play(world[1])
		pass(1)
		halt(world[1])
		pass(20)
		assert(#told == 0, "told before its time")
		pass(12)
	end)
	news = nil
	same(table.concat(told, "\n"), "1: cut off at volume 1 in its loop; fade it out first")
end

do -- somebody measures: nothing of a sound is looked at until that is over
	local told, asked, measures = {}, nil, nil
	news = {
		beforeAnswers = function(look)
			asked = look
		end,
		add = function(_, item)
			table.insert(told, item.message)
		end,
		onReal = function(callback)
			measures = callback
		end,
	}
	recorded(function()
		return { sound("1", { Looped = true }), sound("2", { Looped = true }), sound("3", { Looped = true }) }
	end, function(world)
		local function cut(target)
			play(target)
			pass(1)
			halt(target)
			pass(0.5)
		end
		cut(world[1])
		measures(true)
		assert(#signals.beat == 0 and #signals.added == 0 and #world[2]:list("Playing") == 0, "sounds are looked at in a measurement")
		cut(world[2])
		measures(false)
		measures(true)
		pass(4)
		assert(#signals.beat == 0, "the next measurement began meanwhile")
		measures(false)
		pass(4)
		cut(world[3])
		asked()
	end)
	news = nil
	same(table.concat(told, "\n"), "1: cut off at volume 1 in its loop; fade it out first\n3: cut off at volume 1 in its loop; fade it out first")
end

do -- a button that clicks when it is pressed and when it is let go
	local lines, faults = recorded(function()
		return { sound("1", { TimeLength = 0.4 }) }
	end, function(world)
		for _ = 1, 2 do
			play(world[1])
			pass(0.035)
			play(world[1])
			pass(0.965)
		end
	end, nil, true)
	same(lines, "1: 0 0.05 1 1.05, 4 times, 0.4 s long, volume 1")
	same(faults, "1: plays twice at once (at 0.05 s, 2 times)")
end

do -- steps of a character that lands as it spawns
	local _, faults = recorded(function()
		return { sound("1", { SoundId = "rbxasset://sounds/step.mp3", Looped = true }) }
	end, function(world)
		play(world[1])
		pass(0.02)
		halt(world[1])
		play(world[1])
		pass(0.5)
	end)
	same(faults, "")
end

do -- what goes on after the video ended
	local lines, faults = recorded(function()
		return { sound("1", { Looped = true }), sound("2") }
	end, function(world)
		play(world[1])
		pass(1)
		halt(world[1])
		play(world[2])
		pass(0.2)
		halt(world[2])
	end, 0.5)
	same(faults, "")
	same(lines, "1: 0, 2 s long, looped, volume 1")
end

do -- the Audio API, wired and not
	local lines, faults = recorded(function()
		local function wire(from, to, pin)
			table.insert(from.Wires, { TargetInstance = to, TargetName = pin or "Input" })
		end
		local device = new("AudioDeviceOutput", {})
		local fader = new("AudioFader", { Volume = 0.5 })
		wire(fader, device)
		local listener = new("AudioListener", {})
		wire(listener, fader)
		local heard = new("AudioEmitter", { Parent = new("Part", { Position = Vector3.new(0, 0, 20) }), Listeners = { listener } })
		local deaf = new("AudioEmitter", { Parent = new("Part", { Position = Vector3.new(0, 0, 20) }), Listeners = {} })
		local world = {}
		for index, target in { fader, heard, deaf } do
			world[index] = player(tostring(index), { Volume = 1 })
			wire(world[index], target)
		end
		world[4] = player("4", { Volume = 1 })
		wire(world[4], new("AudioCompressor", {}), "Sidechain")
		return world
	end, function(world)
		for _, each in world do
			play(each)
		end
		pass(1)
		play(world[1])
		pass(0.5)
	end)
	same(lines, "1: 0 1.02, 2 times, 2 s long, volume 0.5\n"
		.. "2: 0, 2 s long, volume 0.25, 20 studs away\n"
		.. "3: 0, 2 s long, volume 0, 20 studs away\n"
		.. "4: 0, 2 s long, volume 0")
	same(faults, "3: no AudioListener that is wired to an AudioDeviceOutput hears its AudioEmitter; "
		.. "set SoundService.DefaultListenerLocation or add one\n"
		.. "4: no Wire leads from it to an AudioDeviceOutput or AudioEmitter")
end
