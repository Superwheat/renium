local fs = require("@lune/fs")
local luau = require("@lune/luau")

-- Exercise both shipped invalidation and cache reuse. A within-service move
-- emits Parent without a service DescendantAdded/Removing event.
local source = fs.readFile("tools/plugin_ws_bridge/BridgePluginRuntime.module.luau")
local first = assert(source:find("local nativeStructureGenerationByService:", 1, true))
local last = assert(source:find("function Config.updateStatusText()", first, true))
local prepareFirst = assert(source:find("prepareNativeState = function(", last, true)) + #"prepareNativeState = "
local prepareLast = assert(source:find("\n\t\tincludeExportInstance =", prepareFirst, true))
local prepareSource = source:sub(prepareFirst, prepareLast - 1):gsub(",%s*$", "")
local service = { ClassName = "ServerStorage" }
local left = { ClassName = "Folder", Parent = service, Archivable = true }
local right = { ClassName = "Folder", Parent = service, Archivable = true }
local target = { ClassName = "NumberValue", Parent = left, Archivable = true }
local ordered = { service, left, target, right }
local indexed, onProperty
local states = {}
local config = { studioChanges = {
	observeExports = function(_, property) onProperty = property end,
	noteExportChange = function() end,
	trackedServiceRoot = function() return service end,
	isTracking = function() return true end,
	hasNonArchivable = function() return false end,
	invalidateExportCache = function() indexed = nil end,
	exportInstances = function()
		indexed = indexed or table.clone(ordered)
		return indexed
	end,
} }
local prepare = luau.load(source:sub(first, last - 1) .. "\nreturn " .. prepareSource, { environment = {
	Config = config,
	PropertySchemaModule = { makeExportPropertyFilter = function() return function() return true end end },
	ALLOWED_SERVICES = { ServerStorage = true },
	game = { GetService = function() return service end },
	typeof = function() return "Instance" end,
	includeExportInstance = function() return true end,
	nativeStateByService = states,
	nativeExportGeneration = function(name) return config.exportProofGeneration(name) end,
	refreshMatchedSettingsIds = function() return false end,
	prepareService = function(_, _, _, _, instances)
		return nil, { instances = instances, batchCacheByKey = {}, batchCacheKeys = {},
			sourceBatchCacheByKey = {}, sourceBatchCacheKeys = {}, scriptObjects = {}, scriptSourcesByIndex = {} }
	end,
} })()
local cached = prepare("ServerStorage")
for index = 1, 100 do
	onProperty(target, "Value")
	assert(prepare("ServerStorage") == cached, "property edits must reuse structure")
	target.Parent = if index % 2 == 1 then right else left
	ordered = if index % 2 == 1 then { service, left, right, target } else { service, left, target, right }
	onProperty(target, "Parent")
	local updated = prepare("ServerStorage")
	assert(updated ~= cached, "within-service move must rebuild native identities")
	for position, instance in ipairs(ordered) do
		assert(updated.instances[position] == instance, "native overlay must use current serializer order")
	end
	assert(prepare("ServerStorage") == updated, "unchanged state must remain cached")
	cached = updated
end

-- What a serialization writes to Archivable and takes back is no edit, also
-- where Studio tells of both only afterwards; what someone sets later is one.
local editorSource = fs.readFile("tools/plugin_ws_bridge/BridgeEditorSync.module.luau")
local serializeFirst = assert(editorSource:find("local function serializeSnapshotRoots(", 1, true))
local serializeLast = assert(editorSource:find("-- A value to look instances up by.", serializeFirst, true))
for _, deferred in { false, true } do
	local events = {}
	local function write(instance, name, value)
		instance[name] = value
		if deferred then table.insert(events, name) else onProperty(instance, name) end
		return true
	end
	local held
	local serialize = luau.load(editorSource:sub(serializeFirst, serializeLast - 1) .. "\nreturn serializeSnapshotRoots", { environment = {
		writePropertyForSync = write,
		SerializationService = { SerializeInstancesAsync = function() held = target.Archivable return "bytes" end },
	} })()
	target.Archivable = false
	local before = config.exportProofGeneration("ServerStorage")
	local ctx = { savedArchivable = config.savedArchivable,
		beginStudioChangeSuppression = function() end, endStudioChangeSuppression = function() end }
	assert(serialize({ left }, { target }, ctx) == "bytes" and held == true and target.Archivable == false)
	for _, name in events do onProperty(target, name) end
	assert(config.exportProofGeneration("ServerStorage") == before, "a serialization leaves the proof of a pull")
	for count, value in { true, false } do
		target.Archivable = value
		onProperty(target, "Archivable")
		assert(config.exportProofGeneration("ServerStorage") == before + count, "an edit of Archivable counts")
	end
end
print("Native export order: 100 within-service moves preserve identity ordering and unchanged cache reuse")

-- Chosen instances are exported with all below them beside the cached state,
-- and refer to an instance that is not exported with them by its path.
local other = { ClassName = "NumberValue", Parent = right }
left.GetDescendants = function() return { target } end
local chosen = prepare("ServerStorage", nil, { {}, left })
assert(#chosen.instances == 3 and chosen.instances[2] == left and chosen.instances[3] == target)
assert(prepare("ServerStorage") == cached, "an export of chosen instances must leave the cached state")
local exporterFirst = assert(source:find("local function compactPropertyMask(", last, true))
local exporterLast = assert(source:find("\tfunction Config.dynamicCompactTypeIdForValue(", exporterFirst, true))
local export = luau.load(source:sub(exporterFirst, exporterLast - 1) .. "\nreturn Config.buildCompactV5Exporter", { environment = {
	Config = {},
	EXPORT_ALL_PROPERTIES = true,
	typeof = function() return "Instance" end,
} })()("ObjectValue", {
	count = 1, names = { "Value" }, typeIds = {}, defaults = {}, fastDefaults = {}, fastCompareModes = {}, compareFns = {},
	skipEncode = {}, maskWordIndices = { 1 }, maskBitValues = { 1 }, maxMaskWords = 1,
	encodeFns = { function(value) return value end }, nativeRefs = { true },
})
for _, row in { { cached, target, false }, { cached, other, false }, { chosen, target, false }, { chosen, other, true } } do
	local state, value, exported = row[1], row[2], row[3]
	state.classValueByIndex, state.parentIndexByIndex = { 1, 1, 1 }, {}
	state.instanceIdByInstance = {}
	for index, instance in ipairs(state.instances) do
		state.instanceIdByInstance[instance] = index
	end
	value.IsDescendantOf = function() return true end
	local answer = export(state, { Value = value }, 2, false, {}, {}, true)
	assert((answer ~= false) == exported, "the plugin exports the references no native capture of the instances holds")
end
