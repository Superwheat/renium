-- Values that Studio changes with no event are told once, to whom and by which
-- name they belong, and never where Renium wrote them or nothing changed.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local service, synced = {}, {}
local reads, clock = 0, 0

-- What `held` gives under the name of a function is what that function reads.
local function instance(className, name, held)
	local one = { ClassName = className, Name = name, held = held, Parent = {} }
	for reader in held do
		one[reader] = function(self)
			reads += 1
			clock += 0.001
			local value = self.held[reader]
			if value == nil then error("has none") end
			return if type(value) == "table" then table.clone(value) else value
		end
	end
	synced[one] = true
	return one
end

local overrides = { PlasticName = "", GrassName = "Meadow" }
local queried = 0
local root = { QueryDescendants = function(_, selector)
	queried += 1
	local found = {}
	for one in synced do
		for className in string.gmatch(selector, "%w+") do
			if synced[one] and className == one.ClassName then table.insert(found, one) end
		end
	end
	return found
end }
local loads
local module = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeQuietValues.module.luau"), { environment = {
	script = { Parent = {} },
	Enum = { HapticEffectType = { Custom = { Value = 5 } } },
	game = { GetService = function() return { DeserializeInstancesAsync = function(_, saved) return { loads(buffer.tostring(saved)) } end } end },
	require = function() return { service = service, overrides = function() return table.clone(overrides) end } end,
	os = { clock = function() return clock end },
} })()

local told = {}
local asking, isGlancing = nil, false
local function create()
	return module.create(function() return { root } end, function(one) return synced[one] == true end, function(one, name)
		table.insert(told, `{one.Name or "MaterialService"}.{name}`)
	end, function() return asking end, function() return isGlancing end)
end
local function heard(expected, message)
	table.sort(told)
	local all = table.concat(told, " ")
	table.clear(told)
	assert(all == expected, `{message}: told "{all}"`)
end
local function news(api, expected, message)
	api.look()
	heard(expected, message)
end

do
	local api = create()
	news(api, "", "a place without any")
	news(api, "", "a place without any")
	assert(reads == 0 and queried == 1, "a place without any is searched once and pays nothing")
end

-- Every value, by the function that reads it and the name that it is saved under.
for className, values in {
	AudioEmitter = { GetAngleAttenuation = "AngleAttenuation", GetDistanceAttenuation = "DistanceAttenuation" },
	AudioListener = { GetAngleAttenuation = "AngleAttenuation", GetDistanceAttenuation = "DistanceAttenuation" },
	FloatCurve = { GetKeys = "ValuesAndTimes" },
	HapticEffect = { GetWaveformKeys = "WaveformData" },
	HumanoidDescription = { GetEmotes = "EmotesDataInternal", GetEquippedEmotes = "EquippedEmotesDataInternal" },
	LocalizationTable = { GetContents = "Contents" },
	MarkerCurve = { GetMarkers = "ValuesAndTimes" },
	Path2D = { GetControlPoints = "PropertiesSerialize" },
	RotationCurve = { GetKeys = "ValuesAndTimes" },
	StyleQuery = { GetConditions = "ConditionsSerialize" },
	StyleRule = { GetProperties = "PropertiesSerialize", GetPropertyTransitions = "PropertyTransitionsSerialize" },
	ValueCurve = { GetKeys = "ValuesAndTimes" },
} do
	local held = {}
	for reader in values do held[reader] = { { Time = 0, Value = "a" } } end
	local one = instance(className, className, held)
	local api = create()
	news(api, "", `{className} at the start`)
	news(api, "", `{className} unchanged`)
	for reader, name in values do
		local before = held[reader]
		for _, now in { { { Time = 0, Value = "b" } }, {}, { { Time = 0 } }, { { Time = 0, Value = "a" }, { Time = 1, Value = "b" } } } do
			held[reader] = now
			news(api, `{className}.{name}`, `{reader} of {className}`)
			news(api, "", `{reader} of {className} told already`)
		end
		held[reader] = nil
		news(api, `{className}.{name}`, `{reader} of {className} has none now`)
		news(api, "", `{reader} of {className} has none still`)
		held[reader] = before
		news(api, `{className}.{name}`, `{reader} of {className} has some again`)
	end
	synced[one] = nil
end

local walk = {}
for index = 1, 9 do walk[index] = instance("FloatCurve", `Walk{index}`, { GetKeys = { 1 } }) end
local function set(one, ...) one.held.GetKeys = { ... } end
local api = create()
news(api, "", "what stands at the start")
set(walk[3], 2)
set(walk[7], 1, 2)
news(api, "Walk3.ValuesAndTimes Walk7.ValuesAndTimes", "two changed")

-- What comes is compared from then on, and what goes is forgotten.
local late = instance("FloatCurve", "Late", { GetKeys = { 1 } })
local plain = instance("Folder", "Plain", { GetKeys = { 1 } })
api.came(late)
api.came(plain)
synced[walk[2]] = false
set(walk[2], 2)
set(walk[5], 5)
news(api, "Walk5.ValuesAndTimes", "one came, one went and one changed")
set(late, 2)
set(plain, 2)
news(api, "Late.ValuesAndTimes", "what came changed")
synced[walk[2]] = true
api.came(walk[2])
news(api, "", "what came back")
set(walk[2], 3)
news(api, "Walk2.ValuesAndTimes", "what came back changed")
-- One that is moved has come and stood there before.
set(walk[2], 4)
api.came(walk[2])
news(api, "Walk2.ValuesAndTimes", "one that moved and changed")
for one in synced do synced[one] = false end
news(api, "", "all went")
reads = 0
news(api, "", "none is left")
assert(reads == 0 and queried == 14, "nothing is read once none is left")
for index, one in walk do synced[one] = true api.came(one) end
news(api, "", "all came back")

-- What Renium writes is no news, and what somebody changes after it is.
set(walk[4], 2)
set(walk[1], 2)
api.wrote(walk[4])
news(api, "Walk1.ValuesAndTimes", "a push and a change beside it")
set(walk[4], 3)
news(api, "Walk4.ValuesAndTimes", "a change after the push")

overrides.PlasticName = "Mine"
news(api, "MaterialService.PlasticName", "a material")
overrides.PlasticName, overrides.GrassName = "", ""
api.wrote(service)
news(api, "", "materials of a push")
overrides.GrassName = "Lawn"
news(api, "MaterialService.GrassName", "a material after it")

-- One command has all compared once: what changes while it runs is told to the
-- next one, and what it writes itself to none.
reads, asking = 0, "first"
set(walk[6], 6)
news(api, "Walk6.ValuesAndTimes", "a change before a command")
assert(reads == 9, `a command has all compared, not {reads}`)
reads = 0
local fresh = instance("FloatCurve", "Fresh", { GetKeys = { 1 } })
api.came(fresh)
api.wrote(fresh)
api.wrote(walk[8])
set(walk[8], 8)
api.wrote(service)
overrides.GrassName = "Moss"
set(walk[9], 9)
news(api, "", "the same command again")
assert(reads == 2, `only what came and what it wrote is read again, not {reads}`)
set(walk[8], 1)
set(fresh, 2)
asking = "second"
news(api, "Fresh.ValuesAndTimes Walk8.ValuesAndTimes Walk9.ValuesAndTimes", "the next command")
set(walk[9], 1)
clock += 60
news(api, "Walk9.ValuesAndTimes", "a command that runs for long")
asking = nil
for _ = 1, 2 do
	set(walk[9], { _ })
	news(api, "Walk9.ValuesAndTimes", "nobody says which command asks")
end

-- Live Sync has its glances compare them, but for the first time.
isGlancing = true
reads = 0
set(walk[9], 1)
api.wrote(walk[8])
set(walk[8], 8)
news(api, "", "Live Sync itself")
assert(reads == 1, `Live Sync reads what it wrote, not {reads}`)
asking = "third"
news(api, "Walk9.ValuesAndTimes", "a command beside Live Sync")
asking = nil
local other = create()
reads = 0
news(other, "", "the first time in Live Sync")
assert(reads == 10, `the first time all are read, not {reads}`)
isGlancing = false

-- Nobody waits for a glance, so it takes a small part of the time and of a
-- frame, and in the end all were compared.
local from, most, isGone = clock + 1, 0, false
clock = from
reads = 0
overrides.GrassName = "Lawn"
while clock < from + 9 do
	local before = reads
	local pause = api.glance()
	most = math.max(most, reads - before)
	assert(pause > 0, "a glance is never asked for at once again")
	if reads > 4 and not isGone then
		isGone = true
		synced[walk[1]], synced[walk[9]] = false, false
		set(walk[1], 7)
		set(walk[9], 7)
		set(walk[2], 7)
		set(walk[3], 7)
	end
	clock += math.max(pause, 1 / 60)
	before = reads
	clock -= 0.001
	if api.glance() > 0.001 then assert(reads == before, "asked again too early, it reads nothing") end
	clock += 0.001
end
assert(most == 1, `a glance took {most} ms of a frame`)
assert(reads > 9 and reads * 0.001 < 9 * 0.03, `glances took {reads} ms of 9 s`)
heard("MaterialService.GrassName Walk2.ValuesAndTimes Walk3.ValuesAndTimes", "glances")

-- What a push brings is told by an instance loaded with its bytes and set by a
-- function; what is in the files as text goes the usual way.
for className, name in {
	FloatCurve = "ValuesAndTimes",
	HapticEffect = "WaveformData",
	HumanoidDescription = "EquippedEmotesDataInternal",
	MarkerCurve = "ValuesAndTimes",
	Path2D = "PropertiesSerialize",
	RotationCurve = "ValuesAndTimes",
	StyleQuery = "ConditionsSerialize",
	StyleRule = "PropertyTransitionsSerialize",
	ValueCurve = "ValuesAndTimes",
} do
	local one: any = { ClassName = className, calls = {} }
	local function notes(call, answer)
		one[call] = function(self, ...)
			assert(self == one, "another instance is asked")
			table.insert(self.calls, { call, ... })
			return answer
		end
	end
	for _, what in { "Keys", "WaveformKeys", "ControlPoints", "Conditions", "PropertyTransitions", "EquippedEmotes" } do
		notes(`Get{what}`, { "held" })
		notes(`Set{what}`)
	end
	notes("GetMarkers", { "held" })
	for _, call in { "InsertMarkerAtTime", "RemoveMarkerAtIndex", "InsertKey", "RemoveKeyAtIndex" } do
		notes(call)
	end
	assert(module.isPacked(one, name) and not module.isPacked(one, "Name"), className)
	assert(module.get(one, name)[1] == "held", className)
	local reader = one.calls[1][1]
	table.clear(one.calls)

	local brought = nil
	loads = function(saved)
		local loaded = roblox.deserializeModel(saved)
		assert(#loaded == 1 and loaded[1].ClassName == className, `{className} is not what is loaded`)
		local custom = string.find(saved, string.pack("<s4B>I4", "Type", 0x12, 5), 1, true)
		assert((custom ~= nil) == (className == "HapticEffect"), "no other type tells its keys")
		assert(custom == nil or custom < string.find(saved, name, 1, true), "a type set later takes the keys")
		local copy = setmetatable({ ClassName = className }, { __newindex = function() error("the copy is changed") end })
		rawset(copy, reader, function()
			brought = string.match(saved, `PROP.*{name}\1(.*)PRNT`)
			return { { Time = 1, Value = "a" }, { Time = 2, Value = "b" } }
		end)
		return copy
	end
	local saved = if className == "HumanoidDescription" then "\0text " else "\0bytes\255"
	local value = module.unpack(one, name, saved)
	assert(brought == string.pack("<s4", saved), `{className}.{name} is loaded with other bytes`)
	assert(#one.calls == 0, "the instance itself is left alone")
	for length = 0, 2 do
		one.Length = length
		table.clear(one.calls)
		module.set(one, name, value)
		if className ~= "MarkerCurve" and className ~= "RotationCurve" then
			assert(#one.calls == 1 and one.calls[1][1] == "S" .. string.sub(reader, 2) and one.calls[1][2] == value, className)
			continue
		end
		if length > 0 then
			local gone = table.remove(one.calls, 1)
			assert(gone[1] == (if className == "MarkerCurve" then "RemoveMarkerAtIndex" else "RemoveKeyAtIndex"), "what was there before")
			assert(gone[2] == 1 and gone[3] == length, "what was there before")
		end
		if className == "RotationCurve" then
			assert(#one.calls == 2 and one.calls[1][1] == "InsertKey" and one.calls[1][2] == value[1] and one.calls[2][2] == value[2], "the keys")
			continue
		end
		assert(#one.calls == 2 and one.calls[2][1] == "InsertMarkerAtTime", "the markers")
		assert(one.calls[1][2] == 1 and one.calls[1][3] == "a" and one.calls[2][2] == 2 and one.calls[2][3] == "b", "the markers")
	end
end
for className, name in { AudioEmitter = "AngleAttenuation", LocalizationTable = "Contents", StyleRule = "PropertiesSerialize", Part = "Name" } do
	assert(not module.isPacked({ ClassName = className }, name), `{className}.{name} needs no loading`)
end
print("Values that change with no event: told once by name, never a push's own, and set by their functions")
