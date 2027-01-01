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
	LocalizationTable = { Contents = "GetEntries" },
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
-- The part of the time that comparing may take where nobody waits for it.
local IDLE_SHARE = 0.02

type Values = { [string]: any }

local function read(instance: any): Values
	local values = {}
	for name, reader in READERS[instance.ClassName] do
		-- Some have none to read, as a HapticEffect of a type of Roblox's own.
		local ok, value = pcall(instance[reader], instance)
		values[name] = if ok then value else nil
	end
	return values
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
	for key, value in one do
		if not areSame(value, other[key]) then
			return false
		end
	end
	for key in other do
		if one[key] == nil then
			return false
		end
	end
	return true
end

-- `note` is told of each instance and the name of a value that changed.
-- `isSynced` says whether an instance stands where it is saved, which is in
-- one of `services`.
function BridgeQuietValues.create(
	services: () -> { Instance },
	isSynced: (Instance) -> boolean,
	note: (Instance, string) -> ()
)
	local api = {}
	local held: { [Instance]: Values }? = nil
	-- Those that came since the last look, and those that Renium wrote to
	-- itself, which is no news.
	local came: { [Instance]: boolean } = {}
	local written: { [Instance]: boolean } = {}
	local materials: Values? = nil
	local nextLook = 0

	local function compare(instance: Instance, before: Values, now: Values, own: { [Instance]: boolean })
		if own[instance] then
			return
		end
		for name in READERS[instance.ClassName] or now do
			if not areSame(before[name], now[name]) then
				note(instance, name)
			end
		end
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

	-- Tells of what changed since this was last called.
	function api.look()
		local started = os.clock()
		local own = written
		written = {}
		local overrides = BridgeMaterialService.overrides()
		if materials ~= nil then
			compare(BridgeMaterialService.service, materials, overrides, own)
		end
		materials = overrides
		local all = held
		if all == nil then
			all = {}
			held = all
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
		local known = all :: { [Instance]: Values }
		for instance, before in known do
			if isSynced(instance) then
				local now = read(instance)
				compare(instance, before, now, own)
				known[instance] = now
			else
				known[instance] = nil
			end
		end
		for instance in came do
			if known[instance] == nil and isSynced(instance) then
				known[instance] = read(instance)
			end
		end
		came = {}
		nextLook = os.clock() + (os.clock() - started) / IDLE_SHARE
	end

	-- As `look`, for who asks again and again.
	function api.glance()
		if os.clock() >= nextLook then
			api.look()
		end
	end

	return api
end

return BridgeQuietValues
