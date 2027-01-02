-- What the plugin adds to a native capture: of each property a capture leaves
-- out, the values that differ from those of a new instance, in the form that
-- Renium reads. Runs the shipped encoders, comparisons and request handlers.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")
local source = fs.readFile("tools/plugin_ws_bridge/BridgePluginRuntime.module.luau")

local function slice(first: string, after: string): string
	local start = assert(source:find(first, 1, true), first)
	return source:sub(start, assert(source:find(after, start, true), after) - 1)
end
local function equal(actual, expected, label)
	local function text(value)
		if type(value) ~= "table" or value.ClassName then
			return `{typeof(value)} {value}`
		end
		local keys, parts = {}, {}
		for key in value do table.insert(keys, key) end
		table.sort(keys, function(a, b) return tostring(a) < tostring(b) end)
		for _, key in keys do table.insert(parts, `{key} = {text(value[key])}`) end
		return `\{ {table.concat(parts, ", ")} }`
	end
	assert(text(actual) == text(expected), `{label}: {text(actual)}, expected {text(expected)}`)
end
local function kindOf(value)
	return if type(value) == "table" and value.ClassName then "Instance"
		elseif type(value) == "table" and value.SourceType then "Content"
		else typeof(value)
end
local function load(name, environment)
	return luau.load(fs.readFile(`tools/plugin_ws_bridge/{name}.module.luau`), { environment = environment })()
end

-- A Studio with one class of each property, whose new instances `fresh` gives.
local function studio(schemas, fresh, exportAll)
	local made = { overlays = 0, pauses = 0, version = 0, ids = {}, settings = {}, unreadable = {} }
	local game = {}
	local encoding = {
		Base64Encode = function(_, bytes) return buffer.fromstring(`b64:{buffer.tostring(bytes)}`) end,
		Base64Decode = function(_, text) return buffer.fromstring(buffer.tostring(text):sub(5)) end,
		ComputeBufferHash = function(_, bytes) return buffer.fromstring(`hash of {buffer.tostring(bytes)}`) end,
		CompressBuffer = function() return buffer.fromstring("z") end,
	}
	local config = { bridgeMethodHandlers = {} }
	game.GetService = function(_, name)
		return if name == "HttpService" then { JSONEncode = function(_, payload)
			made.overlays += 1
			made.payload = payload
			return `payload {made.overlays}`
		end } else encoding
	end
	local chunking = load("BridgeChunking", { game = game })
	made.identity = load("BridgeIdentity", { game = game, typeof = kindOf })
	made.handlers = config.bridgeMethodHandlers
	local parts = {
		"local getClassPropertySchema, comparableDefault, propertyKey, refreshMatchedSettingsIds\n",
		"local activeDemandSerializers, MAX_ACTIVE_DEMAND_SERIALIZERS = 0, 4\n",
		slice("\tlocal COMPACT_TYPE_IDS = {", "\tConfig.LUA_SOURCE_CLASS = {"),
		slice("\trefreshMatchedSettingsIds = function(", "\n\tend\n"), "\n\tend\n",
		slice("\tlocal function tryReadModelPivotProperty(", "\tlocal function getDefaultTransportProperties("),
		slice("\tlocal function getDefaultTransportProperties(", "\n\tend\n"), "\n\tend\n",
		slice("\tgetClassPropertySchema = function(", "\n\tend\n"), "\n\tend\n",
		slice("\tfunction Config.neverEncodesProperty(", "\t-- The instances of a service as they stand."),
		slice("\tfunction Config.nativeRefSelectionContains(", "\tConfig.bridgeMethodHandlers = {}"),
		slice("\tConfig.bridgeMethodHandlers.getEditorNewInstanceValues = ", "\tConfig.bridgeMethodHandlers.getStudioChangeState = "),
		slice("\tConfig.bridgeMethodHandlers.getEditorBinaryOverlayChunk = ", "\tConfig.bridgeMethodHandlers.getLiveSourceBatch = "),
	}
	luau.load(table.concat(parts), { environment = {
		Config = config, game = game, typeof = kindOf, EncodingService = encoding,
		Enum = setmetatable({ HashAlgorithm = {}, CompressionAlgorithm = {} }, { __index = function(_, name) return roblox.Enum[name] end }),
		tostring = function(value) return if typeof(value) == "Enum" then string.gsub(tostring(value), "^Enum%.", "") else tostring(value) end,
		CODEC_VERSION = "codec", EXPORT_ALL_PROPERTIES = exportAll == true,
		ALLOWED_SERVICES = {}, NO_DEFAULTS = {}, NO_PROPERTIES = {},
		CLASS_PROPERTY_SCHEMA_CACHE = {}, DEFAULT_TRANSPORT_PROPERTY_CACHE = {}, PROPERTY_SCHEMAS_BY_CLASS = schemas, EXTERNAL_PROPERTY_SCHEMAS_BY_CLASS = schemas,
		demandSerializerGate = { Fire = function() end },
		Instance = { new = function(className) return fresh(className) end },
		IdentityModule = made.identity,
		ValueEqualityModule = load("BridgeValueEquality", { game = game, typeof = kindOf, Enum = roblox.Enum }),
		ValueCodecModule = load("BridgeValueCodec", { game = game, typeof = kindOf }),
		ContentModule = { serialize = function(content) return content.Uri end },
		MaterialServiceModule = { readOverride = function() return false end },
		CollisionGroupsModule = {},
		RbxDomDatabase = { Enums = { Material = { items = { Plastic = 256, Wood = 512 } } } },
		RbxDomModule = { readProperty = function(instance, name)
			if made.unreadable[name] then return true, made.unreadable[name] end
			return false
		end },
		ConnectionModule = { profileStep = function() end, profileWaitObserver = function() return nil, function() end end },
		ParallelModule = { newRequestBudget = function() return function() made.pauses += 1 return false end end },
		ChunkingModule = chunking,
		editorSync = {
			matchedSettingsIdVersion = function() return made.version end,
			matchedSettingsId = function(instance) return made.settings[instance] end,
			getBinaryExportState = function(id, name) assert(id == "export"); return made.states[name] end,
			validateBinaryExportState = function() end,
		},
	} })()
	function made.state(instances)
		local state = {
			instances = instances, classNames = {}, classNameByIndex = {}, originalNonArchivableInstances = {},
			instanceIdByInstance = { [instances[1]] = 1 }, debugIdByInstance = {}, outsideReferences = {},
			pathSegmentsByInstance = {}, pathOrdinalsByInstance = {}, requiresPcallByClassProperty = {},
			batchCacheByKey = {}, batchCacheKeys = {}, matchedSettingsIds = {},
		}
		for index, instance in instances do
			state.classNameByIndex[index] = instance.ClassName
			if not table.find(state.classNames, instance.ClassName) then
				table.insert(state.classNames, instance.ClassName)
			end
		end
		made.states = { Workspace = state }
		return state
	end
	-- The values an overlay holds of each instance, by its place and their names.
	function made.overlay(asked, variant, more)
		local request = {
			overlayId = "export", overlayCacheKey = "key", service = "Workspace", overlayVariant = variant,
			overlayPropertiesByClass = asked, supportsStableInstanceIds = false, maxLen = 100,
		}
		for key, value in more or {} do request[key] = value end
		local answer = made.handlers.getEditorBinaryOverlayChunk(request)
		local payload, found = made.payload, {}
		for _, group in payload.items do
			local className = made.states.Workspace.classNames[group[1] + 1]
			local names = {}
			for _, entry in schemas[className] do
				for _, name in asked[className] do
					if name == entry[1] or name[1] == entry[1] then table.insert(names, entry[1]) end
				end
			end
			for _, row in group[2] do
				local words = if type(row[3]) == "table" then row[3] else { row[3] }
				local values, at = {}, 0
				for index, name in names do
					if bit32.btest(words[(index - 1) // 31 + 1] or 0, bit32.lshift(1, (index - 1) % 31)) then
						at += 1
						values[name] = row[4][at]
					end
				end
				assert(row[2] == false and at == #row[4], "a row has a value for each property of its mask")
				found[row[1]] = values
			end
		end
		return found, answer, payload
	end
	return made
end

local function instance(className, values)
	local made = { ClassName = className, Name = className, Destroy = function() end }
	made.IsA = function(_, name) return name == className or name == "BasePart" and className == "Part" end
	for name, value in values or {} do made[name] = value end
	return made
end

local R = roblox
local wood, plastic = R.Enum.Material.Wood, R.Enum.Material.Plastic
local function font(family, weight, style)
	return R.Font.new(family, R.Enum.FontWeight[weight], R.Enum.FontStyle[style])
end
local function colors(...)
	local keys = {}
	for index, color in { ... } do table.insert(keys, R.ColorSequenceKeypoint.new(index - 1, color)) end
	return R.ColorSequence.new(keys)
end
local function numbers(...)
	local keys = {}
	for index, key in { ... } do table.insert(keys, R.NumberSequenceKeypoint.new(index - 1, key[1], key[2])) end
	return R.NumberSequence.new(keys)
end
local black, red = R.Color3.new(0, 0, 0), R.Color3.new(1, 0, 0)

-- By type: its number, a new instance's value, and others that differ from it
-- in one thing each, with what is sent of them. A text stands in the list of
-- texts, which `=` marks here.
local types = {
	Bool = { 1, false, { { true, true } } },
	Number = { 2, 1, { { 2.5, 2.5 } } },
	String = { 3, "old", { { "new", "=new" } } },
	Vector2 = { 4, R.Vector2.new(1, 2), { { R.Vector2.new(3, 2), { 3, 2 } }, { R.Vector2.new(1, 3), { 1, 3 } } } },
	Vector3 = { 5, R.Vector3.new(1, 2, 3), {
		{ R.Vector3.new(4, 2, 3), { 4, 2, 3 } }, { R.Vector3.new(1, 4, 3), { 1, 4, 3 } }, { R.Vector3.new(1, 2, 4), { 1, 2, 4 } },
	} },
	UDim = { 6, R.UDim.new(0.5, 2), { { R.UDim.new(1, 2), { 1, 2 } }, { R.UDim.new(0.5, 3), { 0.5, 3 } } } },
	UDim2 = { 7, R.UDim2.new(0.5, 1, 1, 2), {
		{ R.UDim2.new(0, 1, 1, 2), { 0, 1, 1, 2 } }, { R.UDim2.new(0.5, 3, 1, 2), { 0.5, 3, 1, 2 } },
		{ R.UDim2.new(0.5, 1, 0, 2), { 0.5, 1, 0, 2 } }, { R.UDim2.new(0.5, 1, 1, 3), { 0.5, 1, 1, 3 } },
	} },
	Color3 = { 8, black, {
		{ red, { 1, 0, 0 } }, { R.Color3.new(0, 0.5, 0), { 0, 0.5, 0 } }, { R.Color3.new(0, 0, 0.25), { 0, 0, 0.25 } },
	} },
	BrickColor = { 9, R.BrickColor.new(194), { { R.BrickColor.new(21), 21 } } },
	EnumItem = { 10, plastic, { { wood, 512 } } },
	CFrame = { 11, R.CFrame.new(1, 2, 3), {
		{ R.CFrame.new(1, 2, 4), { 1, 2, 4, 1, 0, 0, 0, 1, 0, 0, 0, 1 } },
		{ R.CFrame.new(1, 2, 3, 0, 0, 1, 0, 1, 0, -1, 0, 0), { 1, 2, 3, 0, 0, 1, 0, 1, 0, -1, 0, 0 } },
	} },
	Rect = { 12, R.Rect.new(1, 2, 3, 4), {
		{ R.Rect.new(0, 2, 3, 4), { 0, 2, 3, 4 } }, { R.Rect.new(1, 0, 3, 4), { 1, 0, 3, 4 } },
		{ R.Rect.new(1, 2, 5, 4), { 1, 2, 5, 4 } }, { R.Rect.new(1, 2, 3, 5), { 1, 2, 3, 5 } },
	} },
	Font = { 13, font("one", "Regular", "Normal"), {
		{ font("two", "Regular", "Normal"), { "=two", "=Enum.FontWeight.Regular", "=Enum.FontStyle.Normal" } },
		{ font("one", "Bold", "Normal"), { "=one", "=Enum.FontWeight.Bold", "=Enum.FontStyle.Normal" } },
		{ font("one", "Regular", "Italic"), { "=one", "=Enum.FontWeight.Regular", "=Enum.FontStyle.Italic" } },
	} },
	ColorSequence = { 14, colors(black, black), {
		{ colors(black, red), { 0, 0, 0, 0, 1, 1, 0, 0 } }, { colors(red, black), { 0, 1, 0, 0, 1, 0, 0, 0 } },
	} },
	NumberSequence = { 15, numbers({ 1, 0 }, { 1, 0 }), {
		{ numbers({ 1, 0 }, { 2, 0 }), { 0, 1, 0, 1, 2, 0 } }, { numbers({ 1, 0 }, { 1, 0.5 }), { 0, 1, 0, 1, 1, 0.5 } },
	} },
	ContentId = { 17, "rbxassetid://1", { { "rbxassetid://2", "=rbxassetid://2" } } },
	BinaryString = { 18, "", { { "text", "=text" }, { "\254", { _type = "BinaryString", base64 = "b64:\254" } } } },
	NumberRange = { 19, R.NumberRange.new(1, 2), {
		{ R.NumberRange.new(0, 2), { 0, 2 } }, { R.NumberRange.new(1, 3), { 1, 3 } },
	} },
	Axes = { 21, R.Axes.new(), {
		{ R.Axes.new(R.Enum.Axis.X), 1 }, { R.Axes.new(R.Enum.Axis.Y), 2 }, { R.Axes.new(R.Enum.Axis.Z, R.Enum.Axis.X), 5 },
	} },
	Faces = { 22, R.Faces.new(), {
		{ R.Faces.new(R.Enum.NormalId.Right), 1 }, { R.Faces.new(R.Enum.NormalId.Top), 2 }, { R.Faces.new(R.Enum.NormalId.Back), 4 },
		{ R.Faces.new(R.Enum.NormalId.Left), 8 }, { R.Faces.new(R.Enum.NormalId.Bottom), 16 }, { R.Faces.new(R.Enum.NormalId.Front), 32 },
	} },
	Ray = { 23, R.Ray.new(R.Vector3.new(1, 2, 3), R.Vector3.new(4, 5, 6)), {
		{ R.Ray.new(R.Vector3.new(1, 2, 0), R.Vector3.new(4, 5, 6)), { 1, 2, 0, 4, 5, 6 } },
		{ R.Ray.new(R.Vector3.new(1, 2, 3), R.Vector3.new(4, 5, 0)), { 1, 2, 3, 4, 5, 0 } },
	} },
}
local function textsOf(value, strings)
	if type(value) == "string" and value:sub(1, 1) == "=" then
		return (assert(table.find(strings, value:sub(2)), `{value} is not among the texts`))
	elseif type(value) == "table" and not value._type then
		local out = {}
		for index, entry in value do out[index] = textsOf(entry, strings) end
		return out
	end
	return value
end
for name, case in types do
	local schema = { Sample = { { "Kept", case[1], false }, { "Tried", case[1], false } } }
	local function fresh() return instance("Sample", { Kept = case[2], Tried = case[2] }) end
	local there = studio(schema, fresh)
	local instances = { instance("Workspace"), fresh() }
	for _, other in case[3] do
		table.insert(instances, instance("Sample", { Kept = case[2], Tried = other[1] }))
	end
	there.state(instances)
	local found, _, payload = there.overlay({ Sample = { "Kept", "Tried" } })
	assert(found[2] == nil, `{name}: an instance with the values of a new one is sent`)
	for index, other in case[3] do
		equal(found[index + 2], { Tried = textsOf(other[2], payload.strings) }, `{name} {index}`)
	end
	-- Once all properties are to be exported, those of a new one are too.
	local all = studio(schema, fresh, true)
	all.state({ instance("Workspace"), fresh() })
	local every = all.overlay({ Sample = { "Tried" } })
	assert(every[2].Tried ~= nil, `{name}: exporting all properties leaves out a default`)
	-- A preflight wants them as well, and a value it gets none of fails it.
	there.state({ instance("Workspace"), fresh() })
	assert(there.overlay({ Sample = { "Tried" } }, "package-preflight-defaults")[2].Tried ~= nil, `{name}: a preflight leaves out a default`)
	there.state({ instance("Workspace"), instance("Sample", { Tried = instance("Folder") }) })
	local ok, problem = pcall(there.overlay, { Sample = { "Tried" } }, "package-preflight-defaults")
	assert(not ok and string.find(tostring(problem), "Failed to encode Sample.Tried", 1, true), `{name}: {problem}`)
end

do
	-- A physical property of its own sort: nil stands for the material's own on a part.
	local function physical(...)
		local names = { "Density", "Friction", "Elasticity", "FrictionWeight", "ElasticityWeight", "AcousticAbsorption" }
		local values = { kind = "PhysicalProperties" }
		for index, value in { ... } do values[names[index]] = value end
		return values
	end
	local kind = kindOf
	kindOf = function(value) return if type(value) == "table" and value.kind then value.kind else kind(value) end
	local schema = {
		Part = { { "CustomPhysicalProperties", 20, false } },
		Sample = { { "CustomPhysicalProperties", 20, false }, { "Physics", 20, false } },
	}
	local there = studio(schema, function(className)
		return instance(className, { Physics = if className == "Sample" then physical(1, 2, 3, 4, 5, 6) else nil })
	end)
	local instances = { instance("Workspace"), instance("Part"), instance("Part", { CustomPhysicalProperties = physical(1, 2, 3, 4, 5, 6) }),
		instance("Sample", { Physics = physical(1, 2, 3, 4, 5, 6) }) }
	for index = 1, 6 do
		local values = { 1, 2, 3, 4, 5, 6 }
		values[index] = 9
		table.insert(instances, instance("Sample", { Physics = physical(table.unpack(values)) }))
	end
	there.state(instances)
	local found = there.overlay({ Part = { "CustomPhysicalProperties" }, Sample = { "CustomPhysicalProperties", "Physics" } })
	equal(found[2], { CustomPhysicalProperties = false }, "a part with the physics of its material")
	equal(found[3], { CustomPhysicalProperties = { 1, 2, 3, 4, 5, 6 } }, "a part with its own physics")
	assert(found[4] == nil, "physics of a new instance")
	for index = 1, 6 do
		local values = { 1, 2, 3, 4, 5, 6 }
		values[index] = 9
		equal(found[index + 4], { Physics = values }, `physics {index}`)
	end
	local values = there.handlers.getEditorNewInstanceValues({ className = "Sample", properties = { "Physics" } }).values
	equal(values.Physics, { _type = "PhysicalProperties", customPhysics = true, density = 1, friction = 2, elasticity = 3,
		frictionWeight = 4, elasticityWeight = 5, acousticAbsorption = 6 }, "the physics of a new instance")
	kindOf = kind
end

do
	-- What a new instance holds, in the form files spell values in.
	local spelled = {
		Bool = false, Number = 1, String = "old", Vector2 = { _type = "Vector2", x = 1, y = 2 }, Vector3 = { _type = "Vector3", x = 1, y = 2, z = 3 },
		UDim = { _type = "UDim", scale = 0.5, offset = 2 }, UDim2 = { _type = "UDim2", xScale = 0.5, xOffset = 1, yScale = 1, yOffset = 2 },
		Color3 = { _type = "Color3", r = 0, g = 0, b = 0 }, BrickColor = { _type = "BrickColor", number = 194 },
		EnumItem = { _type = "EnumItem", enumType = "Material", name = "Plastic" }, CFrame = { _type = "CFrame", components = { 1, 2, 3, 1, 0, 0, 0, 1, 0, 0, 0, 1 } },
		Rect = { _type = "Rect", minX = 1, minY = 2, maxX = 3, maxY = 4 },
		Font = { _type = "Font", family = "one", weight = "Enum.FontWeight.Regular", style = "Enum.FontStyle.Normal" },
		ColorSequence = { _type = "ColorSequence", keypoints = { { time = 0, value = { r = 0, g = 0, b = 0 } }, { time = 1, value = { r = 0, g = 0, b = 0 } } } },
		NumberSequence = { _type = "NumberSequence", keypoints = { { time = 0, value = 1, envelope = 0 }, { time = 1, value = 1, envelope = 0 } } },
		ContentId = "rbxassetid://1", BinaryString = "", NumberRange = { _type = "NumberRange", min = 1, max = 2 },
		Axes = { _type = "Axes", axes = {} }, Faces = { _type = "Faces", faces = {} },
		Ray = { _type = "Ray", origin = { x = 1, y = 2, z = 3 }, direction = { x = 4, y = 5, z = 6 } },
	}
	local schema, held, names = {}, {}, { "Unasked" }
	for name, case in types do
		table.insert(schema, { name, case[1], false })
		table.insert(names, name)
		held[name] = case[2]
	end
	local there = studio({ Sample = schema, Texture = { { "Rotation", 2, false } } }, function(className)
		if className == "Service" then error("cannot be made") end
		return instance(className, if className == "Sample" then held else { Rotation = 0 })
	end)
	local values = there.handlers.getEditorNewInstanceValues({ className = "Sample", properties = names }).values
	for _, name in names do equal(values[name], spelled[name], `{name} of a new instance`) end
	held.Axes, held.Faces = R.Axes.new(R.Enum.Axis.X, R.Enum.Axis.Y, R.Enum.Axis.Z), R.Faces.new(table.unpack(R.Enum.NormalId:GetEnumItems()))
	held.EnumItem, held.BinaryString, held.Number = R.Enum.Material.Slate, "\255", 0 / 0
	local more = studio({ Sample = schema }, function() return instance("Sample", held) end)
	values = more.handlers.getEditorNewInstanceValues({ className = "Sample", properties = names }).values
	equal(values.Axes, { _type = "Axes", axes = { "X", "Y", "Z" } }, "all axes")
	equal(values.Faces, { _type = "Faces", faces = { "Right", "Top", "Back", "Left", "Bottom", "Front" } }, "all faces")
	equal(values.EnumItem, { _type = "EnumItem", enumType = "Material", name = "800" }, "an item that no file knows by name")
	equal(values.BinaryString, { _type = "BinaryString", base64 = "b64:\255" }, "bytes that are no text")
	assert(type(values.Number) ~= "number", "a number that JSON cannot hold")
	equal(there.handlers.getEditorNewInstanceValues({ className = "Texture", properties = { "Rotation" } }).values, {}, "a texture's rotation is never told")
	equal(there.handlers.getEditorNewInstanceValues({ className = "Service", properties = { "Rotation" } }).values, {}, "a class without new instances")
	there.state({ instance("Workspace"), instance("Texture", { Rotation = 45 }) })
	equal(there.overlay({ Texture = { "Rotation" } }), {}, "a texture's rotation is never sent")
end

do
	-- References: those within the service are in the native capture already.
	local there = studio({ Link = { { "Target", 16, false } } }, function() return instance("Link") end)
	local workspace, outside = instance("Workspace"), instance("Folder")
	local first, second, third, lost = instance("Link"), instance("Link"), instance("Link"), instance("Link")
	first.Target, second.Target, third.Target, lost.Target = second, outside, workspace, instance("Folder")
	for _, inside in { first, second, third, lost } do
		inside.IsDescendantOf = function(_, above) return above == workspace end
	end
	outside.IsDescendantOf = function() return false end
	lost.Target.IsDescendantOf = function() return false end
	local state = there.state({ workspace, first, second, third, lost })
	local function prepare()
		state.pathSegmentsByInstance = { [outside] = { "ServerStorage", "Folder" }, [second] = { "Workspace", "Link" } }
		state.pathOrdinalsByInstance = { [outside] = { 1, 3 }, [second] = { 1, 2 } }
		state.debugIdByInstance = { [outside] = "0_7", [second] = false }
		state.batchCacheByKey = {}
	end
	prepare()
	local found, _, payload = there.overlay({ Link = { { "Target", true } } })
	local function ids(value) return textsOf(value, payload.strings) end
	assert(found[2] == nil, "the native capture holds a reference within the service")
	equal(found[3], { Target = ids({ 0, "=0_7", { 1, 3 }, "=ServerStorage", "=Folder" }) }, "a reference out of it")
	equal(found[4], { Target = 1 }, "a reference to the service")
	assert(found[5] == nil and state.outsideReferences[outside] and not state.outsideReferences[second], "a target that is gone has no path")
	-- Asked by its name alone, or of chosen instances, the capture may not hold it.
	prepare()
	found, _, payload = there.overlay({ Link = { "Target" } })
	equal(found[2], { Target = ids({ 0, false, { 1, 2 }, "=Workspace", "=Link" }) }, "a reference that no capture holds")
	prepare()
	state.chosen = true
	assert(there.overlay({ Link = { { "Target", true } } })[2] ~= nil, "of chosen instances every reference is told")
	state.chosen = nil
	-- Of the instances at these places alone.
	local function places(...)
		local bytes = {}
		for _, index in { ... } do table.insert(bytes, string.char(index % 256, index // 256 % 256, index // 65536)) end
		return { packed = `b64:{table.concat(bytes)}`, count = select("#", ...) }
	end
	prepare()
	found = there.overlay({ Link = { { "Target", places(2, 4) } } })
	assert(found[2] and found[4] and not found[3], "the references at the places asked for")
	prepare()
	local ok, problem = pcall(there.overlay, { Link = { { "Target", places(1) } } })
	assert(not ok and string.find(tostring(problem), "class mismatch", 1, true), `a place of another class: {problem}`)
	ok, problem = pcall(there.overlay, { Link = { { "Target", { packed = "b64:ab", count = 1 } } } })
	assert(not ok and string.find(tostring(problem), "Invalid native reference selection", 1, true), `broken places: {problem}`)
end

do
	-- Forty properties, one that reading throws for, and the saved Archivable.
	local schema, asked = {}, {}
	for index = 1, 40 do
		table.insert(schema, { `P{index}`, 2, false })
		table.insert(asked, `P{index}`)
	end
	table.insert(schema, { "Archivable", 1, false })
	table.insert(asked, "Archivable")
	local there = studio({ Wide = schema }, function()
		local made = instance("Wide", { Archivable = true })
		for index = 1, 40 do made[`P{index}`] = 0 end
		return made
	end)
	there.unreadable.P3 = 33
	local function wide(values)
		local made = instance("Wide", { Archivable = true })
		for index = 1, 40 do made[`P{index}`] = 0 end
		for name, value in values do made[name] = value end
		made.P3 = nil
		return setmetatable(made, { __index = function(_, name) if name == "P3" then error("P3 is closed") end return nil end })
	end
	local away = wide({})
	local state = there.state({ instance("Workspace"), wide({ P1 = 1, P31 = 31, P32 = 32, P40 = 40 }), wide({ P40 = 4 }), away })
	state.originalNonArchivableInstances[away] = true
	local found = there.overlay({ Wide = asked })
	equal(found[2], { P1 = 1, P3 = 33, P31 = 31, P32 = 32, P40 = 40 }, "properties of two words")
	equal(found[3], { P3 = 33, P40 = 4 }, "a property of the second word alone")
	equal(found[4], { P3 = 33, Archivable = false }, "an instance that is not archivable and made so for the capture")
	there.unreadable.P3 = nil
	state.batchCacheByKey = {}
	local ok, problem = pcall(there.overlay, { Wide = { "P3" } }, "package-preflight-defaults")
	assert(not ok and string.find(tostring(problem), "Failed to read Wide.P3", 1, true), `a property nothing reads: {problem}`)
end

do
	-- The answer around the values: ids, what was kept, and its parts.
	local there = studio({ Sample = { { "Value", 2, false } } }, function() return instance("Sample", { Value = 0 }) end)
	local workspace, sample = instance("Workspace"), instance("Sample", { Value = 7 })
	workspace.GetDebugId = function() return "0_1" end
	sample.GetDebugId = function() return "0_2" end
	local state = there.state({ workspace, sample })
	local asked, more = { Sample = { "Value" } }, { supportsStableInstanceIds = true }
	there.version, there.settings[sample] = 1, "editor:5"
	local found, answer, payload = there.overlay(asked, "combined", more)
	equal(found[2], { Value = 7 }, "the value")
	assert(buffer.tostring(payload.debugIdBuffer) == "0_1\0000_2" and payload.debugIdBufferBytes == 7, "the ids of all instances")
	equal(payload.settingsIds, { { 2, "editor:5" } }, "the ids files know instances by")
	assert(payload.total == 2 and payload.format == "native-overlay-v3" and payload.codecVersion == "codec")
	assert(answer.compression == "zstd-base64-v1" and answer.uncompressedBytes == #"payload 1" and answer.payloadHash == "b64:hash of payload 1")
	assert(there.overlays == 1 and select(2, there.overlay(asked, "combined", more)).payloadHash == answer.payloadHash and there.overlays == 1, "an unchanged overlay is kept")
	more.knownPayloadHash = answer.payloadHash
	local _, known = there.overlay(asked, "combined", more)
	assert(known.payloadCacheHit and known.chunk == "" and known.total == #"payload 1", "an overlay that Renium holds is not sent again")
	more.knownPayloadHash = "b64:hash of another"
	assert(select(2, there.overlay(asked, "combined", more)).chunk == "b64:z", "one of another time is")
	more.maxLen = 3
	assert(select(2, there.overlay(asked, "combined", more)).chunk == "pay", "packed it does not fit into the answer")
	more.maxLen, more.chunkStart = 100, 5
	assert(select(2, there.overlay(asked, "combined", more)).start == 5, "the next part is taken from the plain text")
	more.chunkStart = nil
	there.version = 2
	there.settings[sample] = nil
	_, answer, payload = there.overlay(asked, "combined", more)
	assert(there.overlays == 2 and payload.settingsIds == nil, "after a push the ids are told anew")
	there.overlay(asked, "direct", more)
	_, _, payload = there.overlay(asked, "direct", { supportsStableInstanceIds = false })
	assert(there.overlays == 4 and payload.debugIdBuffer == nil, "each question has its own answer")
	for index = 1, 300 do there.overlay(asked, `v{index}`) end
	assert(there.pauses > 300, "a long overlay leaves Studio frames of its own at each instance")
	local kept = 0
	for _ in state.batchCacheByKey do kept += 1 end
	assert(kept == 256 and #state.batchCacheKeys == 256, `{kept} answers are kept`)
	-- Several services in one request; one that is cut is left for a request of its own.
	there.states.Lighting = state
	local together = there.overlay
	local request = { overlayId = "export", overlayCacheKey = "key", overlayPropertiesByClass = asked, overlayVariant = "v300",
		supportsStableInstanceIds = false, maxLen = 100, services = { { service = "Workspace" }, { service = "Lighting", chunkStart = 5 } } }
	local answers = there.handlers.getEditorBinaryOverlayChunk(request)
	assert(answers.ok and answers.overlays[1].chunk == "b64:z" and answers.overlays[2].start == 5)
	request.maxLen = 2
	assert(there.handlers.getEditorBinaryOverlayChunk(request).overlays[1] == false, "one that does not fit is asked for by itself")
	request.maxLen = 100
	for field, value in { overlayId = "", overlayCacheKey = "", overlayPropertiesByClass = false } do
		local broken = table.clone(request)
		broken[field] = value
		assert(not pcall(there.handlers.getEditorBinaryOverlayChunk, broken), `a request without {field}`)
	end
end
print("Overlay: every type is sent as it differs from a new instance, with references, ids and kept answers")
