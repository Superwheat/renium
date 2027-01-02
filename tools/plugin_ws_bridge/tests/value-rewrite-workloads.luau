local fs = require("@lune/fs")
local luau = require("@lune/luau")
local serde = require("@lune/serde")

-- Lune has no engine Content type; use its public SourceType/Uri contract.
local kinds = { None = "None", Uri = "Uri", Object = "Object" }
local equality = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeValueEquality.module.luau"), {
	environment = {
		Enum = { ContentSourceType = kinds },
		game = { GetService = function()
			return { JSONDecode = function(_, text) return serde.decode("json", text) end }
		end },
		typeof = function(value)
			return if type(value) == "table" and value.SourceType then "Content" else typeof(value)
		end,
	},
})()
local function content(uri)
	return { SourceType = kinds.Uri, Uri = uri }
end
local canonical = "rbxassetid://123"
for _, spelling in { "http://www.roblox.com/asset/?id=123", "https://ROBLOX.com/asset?id=123", "RBXASSETID://123" } do
	assert(equality.valuesEqual(content(canonical), spelling), spelling)
	assert(equality.valuesEqual(spelling, content(canonical)), spelling)
	assert(equality.valuesEqual(content(canonical), content(spelling)), `Content to Content: {spelling}`)
end
for _, other in { "rbxassetid://124", "https://ww.roblox.com/asset?id=123", "https://roblox.com.evil/asset?id=123", "rbxassetid://123&version=2" } do
	assert(not equality.valuesEqual(content(canonical), other), other)
end
assert(equality.valuesEqual(content(canonical .. "&version=2"), "https://www.roblox.com/asset/?id=123&version=2"))
assert(not equality.valuesEqual(canonical, "http://www.roblox.com/asset/?id=123"), "ordinary strings keep their spelling")
assert(not equality.valuesEqual({ SourceType = kinds.Object }, ""), "object content is not empty URI content")

-- How a part takes up sound is one of its physical values, which an older Studio does not have.
do
	local function physical(density, acoustic)
		return setmetatable({ kind = "PhysicalProperties", Density = density, Friction = 1, Elasticity = 1, FrictionWeight = 1, ElasticityWeight = 1 }, {
			__index = function(_, name)
				return if name == "AcousticAbsorption" and acoustic then acoustic else error(`{name} is not a valid member`)
			end,
		})
	end
	local values = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeValueEquality.module.luau"), { environment = {
		Enum = { ContentSourceType = kinds }, game = { GetService = function() end },
		typeof = function(value) return if type(value) == "table" then value.kind else typeof(value) end,
	} })().valuesEqual
	assert(values(physical(1, 0.5), physical(1, 0.5)) and values(physical(1), physical(1)))
	assert(not values(physical(1, 0.5), physical(2, 0.5)) and not values(physical(1, 0.5), physical(1, 0.25)))
	assert(not values(physical(1, 0.5), physical(1)) and not values(physical(1), physical(1, 0.5)))
end

local source = fs.readFile("tools/plugin_ws_bridge/BridgeEditorSync.module.luau")
local first = assert(source:find("local valuesEqual = BridgeValueEquality.valuesEqual", 1, true))
local last = assert(source:find("BridgeEditorSync.decodeValue =", first, true))
local propertyEqual = luau.load(source:sub(first, last - 1) .. "\nreturn propertyValuesEqual", {
	environment = {
		BridgeValueEquality = equality,
		RbxDomModule = { findCanonicalPropertyDescriptor = function(_, name)
			return { dataType = if name == "SoundId" then "ContentId" elseif name == "TextureContent" then "Content" elseif name == "Transparency" then "Float32" else "String" }
		end },
	},
})()
local function instance(class)
	return { ClassName = class, IsA = function(_, name) return name == class end }
end
for _, name in { "SoundId", "TextureContent" } do
	assert(propertyEqual(instance("Sound"), name, canonical, "http://www.roblox.com/asset/?id=123"), name)
	assert(not propertyEqual(instance("Sound"), name, canonical, "rbxassetid://124"), name)
end
assert(not propertyEqual(instance("StringValue"), "Value", canonical, "http://www.roblox.com/asset/?id=123"))
assert(propertyEqual(instance("Part"), "Transparency", string.unpack("f", string.pack("f", 0.3)), 0.3), "what Studio keeps of a number in 32 bits")
assert(not propertyEqual(instance("NumberValue"), "Value", 2.00000001, 2), "a number in 64 bits is kept whole")
assert(propertyEqual(instance("Lighting"), "TimeOfDay", "13:24:40", "-10:35:20"))
assert(propertyEqual(instance("Lighting"), "TimeOfDay", "01:00:00", "25:00"))
assert(not propertyEqual(instance("Lighting"), "TimeOfDay", "13:24:40", "13:24:41"))
for _, name in { "FrontAccessory", "BackAccessory", "HairAccessory" } do
	assert(propertyEqual(instance("HumanoidDescription"), name, "123,456", "456, 123"), name)
	assert(not propertyEqual(instance("HumanoidDescription"), name, "123,456", "123,789"), name)
	assert(not propertyEqual(instance("HumanoidDescription"), name, "123,456", "123,123,456"), name)
end
first = assert(source:find("local function writeDecodedProperty", 1, true))
last = assert(source:find("local function isMeshGeometryProperty", first, true))
for _, row in { { { SourceType = kinds.None }, "", 0 }, { content(canonical), "", 1 }, { { SourceType = kinds.None }, canonical, 1 } } do
	local stats, writes = { noops = 0, propertyUpdated = 0 }, 0
	luau.load(source:sub(first, last - 1) .. "\nreturn writeDecodedProperty", { environment = {
		readProperty = function() return true, row[1] end,
		exactValuesEqual = equality.exactValuesEqual, propertyValuesEqual = propertyEqual,
		writePropertyForSync = function() writes += 1 return true end,
	} })()(instance("Model"), "ExplorerIconContent", row[2], nil, stats)
	assert(writes == row[3] and stats.propertyUpdated == writes, "only content that differs is written")
end
-- What only functions read and write is known by the name it is saved under, and
-- each value of a StyleRule is brought as one of its own.
do
	local parts: any = { Error = { Kind = {}, new = function(kind) return kind end } }
	local environment = {
		script = { Parent = parts, database = { Value = fs.readFile("tools/vendor/rbx-dom/rbx_dom_lua/src/database.json") } },
		game = { GetService = function() return { JSONDecode = function(_, text) return serde.decode("json", text) end } end },
		Enum = { Material = setmetatable({}, { __index = function() return {} end }) },
		require = function(value) return value end,
	}
	for _, name in { "customProperties", "PropertyDescriptor" } do
		parts[name] = luau.load(fs.readFile(`tools/plugin_ws_bridge/rbx_dom_lua/{name}.module.luau`), { environment = environment })()
		environment.script[name] = parts[name]
	end
	environment.script.Error = parts.Error
	local dom = luau.load(fs.readFile("tools/plugin_ws_bridge/rbx_dom_lua/init.module.luau"), { environment = environment })()
	for className, values in parts.customProperties do
		for name in values do
			local found = dom.findCanonicalPropertyDescriptor(className, name)
			assert(found ~= nil and found.name == name, `{className}.{name} is saved under another name`)
		end
	end
	local decode = function(raw)
		if type(raw) ~= "table" then return true, raw end
		if raw._type ~= "Color3" then return false, "unknown" end
		return true, `color {raw.r}`
	end
	first = assert(source:find("local function decodePropertyValue(", 1, true))
	last = assert(source:find("local valuesEqual = BridgeValueEquality", first, true))
	local decodeProperty = luau.load(source:sub(first, last - 1) .. "\nreturn decodePropertyValue", { environment = {
		RbxDomModule = dom, decodeValue = decode, enumHintForProperty = function() return nil end,
		BridgeEditorSync = { _quietValues = { isPacked = function() return false end } },
	} })()
	local rule = { ClassName = "StyleRule", props = { Gone = 1, Kept = 2 } }
	function rule:GetProperties() return table.clone(self.props) end
	function rule:SetProperty(name, value) self.props[name] = value end
	local ok, value = decodeProperty(rule, "Properties", { Kept = 3, BackgroundColor3 = { _type = "Color3", r = 1 } }, {}, "ReplicatedStorage")
	assert(ok and dom.writeProperty(rule, "Properties", value))
	local _, held = dom.readProperty(rule, "Properties")
	assert(equality.valuesEqual(held, { Kept = 3, BackgroundColor3 = "color 1" }) and equality.valuesEqual(rule.props, held), "the values of a rule")
	assert(not decodeProperty(rule, "Properties", { Kept = { _type = "Other" } }, {}, "ReplicatedStorage"), "a value nobody knows")
end
-- A whole push asks what an instance holds that a new one does not.
first = assert(source:find("TransactionState.defaultsByClass = {}", 1, true))
last = assert(source:find("-- The instance each change names", first, true))
do
	local new = { ClassName = "Part", Size = 4, Shown = 1, Destroy = function() end }
	local reads = {}
	local state = luau.load("local TransactionState = {}\n" .. source:sub(first, last - 1) .. "\nreturn TransactionState", { environment = {
		Instance = { new = function() return table.clone(new) end },
		BridgeFollowers = { isView = function() return false end },
		ReflectionService = { GetPropertiesOfClass = function() return {} end },
		RbxDomModule = { findCanonicalPropertyDescriptor = function() return {} end },
		exactValuesEqual = equality.exactValuesEqual,
		readProperty = function(held, name)
			reads[#reads + 1] = name
			if name == "Shown" then
				return true, `saved {held[name]}`
			end
			return true, held[name]
		end,
	} })()
	local ctx = {
		getPropertySchema = function() return { { "Size" }, { "Shown" }, { "Owner" } } end,
		serializeValue = function(value) return value end,
	}
	for _, row in { { {}, "" }, { { Size = 5 }, "Size=5" }, { { Shown = 2 }, "Shown=saved 2" }, { { Owner = "me" }, "Owner=me" } } do
		local instance = table.clone(new)
		for name, value in row[1] do
			instance[name] = value
		end
		state.classDefaults("Part", ctx)
		table.clear(reads)
		local told = {}
		for name, value in state.heldValues(instance, { "*" }, ctx).values or {} do
			told[#told + 1] = `{name}={value}`
		end
		assert(table.concat(told, " ") == row[2], table.concat(told, " "))
		assert(not table.find(reads, "Size") == (instance.Size == new.Size), "what is as in a new one is read once, directly")
	end
end
local held = '[{"key":"a","context":"menu","examples":"Hi","source":"Hello","values":{"de":"Hallo"}},{"key":"b","values":{}}]'
local sent = '[{"key":"b","source":""},{"context":"menu","example":"Hi","key":"a","source":"Hello","values":{"de":"Hallo"}}]'
assert(propertyEqual(instance("LocalizationTable"), "Contents", held, sent), "a table's entries in Studio's order and names")
for _, other in { sent:gsub("Hallo", "Servus"), sent:gsub("Hi", "Hey"), sent:gsub("menu", "shop"), "[]", "" } do
	assert(not propertyEqual(instance("LocalizationTable"), "Contents", held, other), other)
end
local written
local contents = luau.load(fs.readFile("tools/plugin_ws_bridge/rbx_dom_lua/customProperties.module.luau"), {
	environment = {
		game = { GetService = function() return {} end },
		Enum = { Material = setmetatable({}, { __index = function() return {} end }) },
		script = { Parent = {} },
		require = function() return {} end,
	},
})().LocalizationTable.Contents
contents.write({ SetContents = function(_, value) written = value end }, "Contents", held)
assert(propertyEqual(instance("LocalizationTable"), "Contents", written, held) and not written:find("examples"), written)
print("Value rewrites: asset types, authored strings, clock values, accessory lists and translations")
