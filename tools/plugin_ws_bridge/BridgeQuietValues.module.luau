--!strict
-- Values that only functions read and write, and that Studio changes with no
-- event: the keys of a curve, the entries of a LocalizationTable, the
-- materials that stand for others. Whoever asks for what changed has them
-- compared first. A place without any pays nothing.
local BridgeMaterialService = require(script.Parent.BridgeMaterialService)

local BridgeQuietValues = {}

local ATTENUATION = { AngleAttenuation = "GetAngleAttenuation", DistanceAttenuation = "GetDistanceAttenuation" }
local KEYS = { ValuesAndTimes = "GetKeys" }
-- The function that reads each value, by the name it is saved under.
local READERS: { [string]: { [string]: string } } = {
	AudioEmitter = ATTENUATION,
	AudioListener = ATTENUATION,
	FloatCurve = KEYS,
	HapticEffect = { WaveformData = "GetWaveformKeys" },
	HumanoidDescription = { EmotesDataInternal = "GetEmotes", EquippedEmotesDataInternal = "GetEquippedEmotes" },
	LocalizationTable = { Contents = "GetContents" },
	MarkerCurve = { ValuesAndTimes = "GetMarkers" },
	Path2D = { PropertiesSerialize = "GetControlPoints" },
	RotationCurve = KEYS,
	StyleQuery = { ConditionsSerialize = "GetConditions" },
	StyleRule = { PropertiesSerialize = "GetProperties", PropertyTransitionsSerialize = "GetPropertyTransitions" },
	ValueCurve = KEYS,
}
-- Those saved in a form that only Studio can tell the value of.
local PACKED: { [string]: { [string]: boolean } } = {
	FloatCurve = { ValuesAndTimes = true },
	HapticEffect = { WaveformData = true },
	HumanoidDescription = { EmotesDataInternal = true, EquippedEmotesDataInternal = true },
	MarkerCurve = { ValuesAndTimes = true },
	Path2D = { PropertiesSerialize = true },
	RotationCurve = { ValuesAndTimes = true },
	StyleQuery = { ConditionsSerialize = true },
	StyleRule = { PropertyTransitionsSerialize = true },
	ValueCurve = { ValuesAndTimes = true },
}
-- The part of the time that comparing may take where nobody waits for it, what
-- it takes of one frame, and the pause after all were compared.
local IDLE_SHARE = 0.02
local SLICE_SECONDS = 0.0003
local PAUSE_SECONDS = 1

type Reader = { name: string, read: (any) -> any }
type Known = { instance: Instance, readers: { Reader }, values: { any } }

local readersByClass: { [string]: { Reader } } = {}
local function readersOf(instance: any): { Reader }
	local readers = readersByClass[instance.ClassName]
	if readers == nil then
		readers = {}
		for name, reader in READERS[instance.ClassName] do
			table.insert(readers, { name = name, read = instance[reader] })
		end
		readersByClass[instance.ClassName] = readers
	end
	return readers
end

-- The bytes of a model with one instance, which has the one value. A
-- HapticEffect tells its keys only as one of type Custom, and loses them when
-- its type is set later.
local function model(className: string, name: string, bytes: string): string
	local function chunk(kind: string, data: string): string
		return kind .. string.pack("<I4I4I4", 0, #data, 0) .. data
	end
	local custom = if className == "HapticEffect"
		then chunk("PROP", string.pack("<I4s4B>I4", 0, "Type", 0x12, Enum.HapticEffectType.Custom.Value))
		else ""
	return "<roblox!\x89\xff\r\n\x1a\n\0\0"
		.. string.pack("<I4I4I8", 1, 1, 0)
		.. chunk("INST", string.pack("<I4s4BI4I4", 0, className, 0, 1, 0))
		.. custom
		.. chunk("PROP", string.pack("<I4s4Bs4", 0, name, 1, bytes))
		.. chunk("PRNT", string.pack("<BI4I4", 0, 1, 0) .. "\0\0\0\1")
		.. chunk("END\0", "</roblox>")
end

-- Whether `name` of `instance` is saved in a form that `unpack` tells the value
-- of.
function BridgeQuietValues.isPacked(instance: Instance, name: string): boolean
	local packed = PACKED[instance.ClassName]
	return packed ~= nil and packed[name] == true
end

function BridgeQuietValues.get(instance: any, name: string): any
	return instance[READERS[instance.ClassName][name]](instance)
end

-- The value that `bytes` stand for: that of an instance loaded with them.
function BridgeQuietValues.unpack(instance: Instance, name: string, bytes: string): any
	local saved = buffer.fromstring(model(instance.ClassName, name, bytes))
	local copy = game:GetService("SerializationService"):DeserializeInstancesAsync(saved)[1]
	return BridgeQuietValues.get(copy, name)
end

function BridgeQuietValues.set(instance: any, name: string, value: any)
	local isMarkers = instance.ClassName == "MarkerCurve"
	-- SetKeys of a RotationCurve refuses the keys that its GetKeys gives.
	if isMarkers or instance.ClassName == "RotationCurve" then
		if instance.Length > 0 then
			instance[if isMarkers then "RemoveMarkerAtIndex" else "RemoveKeyAtIndex"](instance, 1, instance.Length)
		end
		for _, one in value do
			if isMarkers then
				instance:InsertMarkerAtTime(one.Time, one.Value)
			else
				instance:InsertKey(one)
			end
		end
		return
	end
	local setter = string.gsub(READERS[instance.ClassName][name], "^Get", "Set")
	instance[setter](instance, value)
end

local function areSame(one: any, other: any): boolean
	if type(one) ~= "table" or type(other) ~= "table" then
		return one == other
	end
	local count = 0
	for key, value in one do
		local held = other[key]
		if value ~= held and (type(value) ~= "table" or not areSame(value, held)) then
			return false
		end
		count += 1
	end
	for _ in other do
		count -= 1
	end
	return count == 0
end

-- `note` is told of each instance and the name of a value that changed.
-- `isSynced` says whether an instance stands where it is saved, which is in
-- one of `services`, `command` which one asks now, if one does, and `isGlancing`
-- whether somebody asks for a glance again and again.
function BridgeQuietValues.create(
	services: () -> { Instance },
	isSynced: (Instance) -> boolean,
	note: (Instance, string) -> (),
	command: () -> string?,
	isGlancing: () -> boolean
)
	local api = {}
	local known: { Known } = {}
	local knownByInstance: { [Instance]: Known } = {}
	-- Those that came since they were last compared, and those that Renium wrote
	-- to itself, which is no news.
	local came: { [Instance]: boolean } = {}
	local written: { [Instance]: boolean } = {}
	local materials: { [string]: any }? = nil
	-- A round compares all once, from the last of `known` to the first.
	local isSearched, isUnderway, left = false, false, 0
	local nextGlance, nextLook = 0, 0
	local lookedFor: string? = nil

	local function renew(one: Known, isNews: boolean)
		local instance, values = one.instance, one.values
		for index, reader in one.readers do
			-- Some have none to read, as a HapticEffect of a type of Roblox's own.
			local ok, value = pcall(reader.read, instance)
			if not ok then
				value = nil
			end
			local isSame = not isNews or areSame(values[index], value)
			values[index] = value
			if not isSame then
				note(instance, reader.name)
			end
		end
	end

	local function renewMaterials(isNews: boolean)
		local before, now = materials, BridgeMaterialService.overrides()
		materials = now
		if before ~= nil and isNews then
			for name, value in now do
				if before[name] ~= value then
					note(BridgeMaterialService.service, name)
				end
			end
		end
	end

	local function take(instance: Instance)
		came[instance] = nil
		if knownByInstance[instance] ~= nil then
			return
		end
		written[instance] = nil
		if isSynced(instance) then
			local one = { instance = instance, readers = readersOf(instance), values = {} }
			renew(one, false)
			knownByInstance[instance] = one
			table.insert(known, one)
		end
	end

	-- `there` holds which parents stand where they are saved.
	local function compare(index: number, there: { [Instance]: boolean })
		local one = known[index]
		local instance = one.instance
		local parent = instance.Parent
		local isThere = false
		if parent ~= nil then
			isThere = there[parent]
			if isThere == nil then
				isThere = isSynced(instance)
				there[parent] = isThere
			end
		end
		if isThere then
			renew(one, not written[instance])
		else
			knownByInstance[instance] = nil
			known[index] = known[#known]
			known[#known] = nil
		end
		written[instance] = nil
	end

	local function begin()
		local materialService = BridgeMaterialService.service
		renewMaterials(not written[materialService])
		written[materialService] = nil
		isUnderway, left = true, #known
		if not isSearched then
			isSearched = true
			local classes = {}
			for className in READERS do
				table.insert(classes, className)
			end
			for _, service in services() do
				for _, instance in service:QueryDescendants(table.concat(classes, ", ")) do
					came[instance] = true
				end
			end
		end
	end

	-- Goes on with a round, until `deadline` at most.
	local function goOn(deadline: number)
		for instance in came do
			if os.clock() >= deadline then
				return
			end
			take(instance)
		end
		local there = {}
		while left > 0 do
			if os.clock() >= deadline then
				return
			end
			compare(left, there)
			left -= 1
		end
		isUnderway = false
	end

	-- An instance that came to a service.
	function api.came(instance: Instance)
		if READERS[instance.ClassName] ~= nil then
			came[instance] = true
		end
	end

	-- Called ahead of a setter of Renium's own.
	function api.wrote(instance: Instance)
		if READERS[instance.ClassName] ~= nil or instance == BridgeMaterialService.service then
			written[instance] = true
		end
	end

	-- Tells of what changed since this was last called. What changes while one
	-- command runs is told to the next one, and what Live Sync does by itself
	-- leaves it to the glances.
	function api.look()
		local started = os.clock()
		local asking = command()
		local isCompared = if asking == nil then isGlancing() else asking == lookedFor and started < nextLook
		if isCompared and isSearched then
			for instance in came do
				take(instance)
			end
			for instance in written do
				local one = knownByInstance[instance]
				if one ~= nil then
					renew(one, false)
				elseif instance == BridgeMaterialService.service then
					renewMaterials(false)
				end
			end
		else
			lookedFor = asking
			begin()
			goOn(math.huge)
			nextLook = os.clock() + (os.clock() - started) / IDLE_SHARE
		end
		table.clear(written)
	end

	-- As `look`, a little at a time for who asks again and again: how many
	-- seconds to wait before the next time.
	function api.glance(): number
		local started = os.clock()
		if started >= nextGlance then
			if not isUnderway then
				begin()
			end
			goOn(started + SLICE_SECONDS)
			local now = os.clock()
			nextGlance = now + math.max((now - started) / IDLE_SHARE, if isUnderway then 0 else PAUSE_SECONDS)
			started = now
		end
		return nextGlance - started
	end

	return api
end

return BridgeQuietValues
