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
local mockGame = {}
local Identity = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeIdentity.module.luau"), {
	environment = { game = mockGame },
})()
local service = { ClassName = "ServerStorage" }
local storage = { ClassName = "ReplicatedStorage", Name = "ReplicatedStorage", Parent = mockGame }
local box = { ClassName = "Folder", Name = "Box", Parent = storage, Archivable = true }
local tool = { ClassName = "Folder", Name = "Tool", Parent = box, Archivable = true }
local left = { ClassName = "Folder", Parent = service, Archivable = true }
local right = { ClassName = "Folder", Parent = service, Archivable = true }
local target = { ClassName = "NumberValue", Parent = left, Archivable = true }
local ordered = { service, left, target, right }
local indexed, onProperty
local states = {}
local tracked = true
local config = { studioChanges = {
	observeExports = function(_, property) onProperty = property end,
	noteExportChange = function() end,
	trackedServiceRoot = function(instance)
		return if instance == box or instance == tool then storage else service
	end,
	isTracking = function() return tracked end,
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
	ALLOWED_SERVICES = { ServerStorage = true, ReplicatedStorage = true },
	game = { GetService = function(_, name) return if name == "ReplicatedStorage" then storage else service end },
	IdentityModule = Identity,
	typeof = function() return "Instance" end,
	includeExportInstance = function() return true end,
	nativeStateByService = states,
	nativeExportGeneration = function(name) return config.exportProofGeneration(name) end,
	refreshMatchedSettingsIds = function() return false end,
	prepareService = function(_, _, _, _, instances)
		return nil, { instances = instances, batchCacheByKey = {}, batchCacheKeys = {},
			sourceBatchCacheByKey = {}, sourceBatchCacheKeys = {}, scriptObjects = {}, scriptSourcesByIndex = {},
			pathSegmentsByInstance = {}, pathOrdinalsByInstance = {}, debugIdByInstance = {}, instanceIdByInstance = {},
			outsideReferences = {} }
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

-- What a kept service says of an instance in another one follows that one's
-- place, and stays as it is while that one does. Without Live Sync nothing
-- encoded is kept, only the state it is encoded from.
for _, watched in { true, false } do
	tracked = watched
	box.Name = "Box"
	local inside = { [storage] = { box }, [box] = { tool } }
	for _, instance in { storage, box, tool } do
		instance.GetDebugId = function() return "0_1" end
		instance.IsDescendantOf = function(self)
			return self == storage or self.Parent ~= nil and self.Parent:IsDescendantOf()
		end
	end
	storage.GetChildren = function() return inside[storage] end
	box.GetChildren = function() return inside[box] end
	local referenceFirst = assert(source:find("local function encodeComparableRefValue(", 1, true))
	local referenceLast = assert(source:find("\n\tencodeSchemaComparableValue = ", referenceFirst, true))
	local encode = luau.load(source:sub(referenceFirst, referenceLast - 1) .. "\nreturn encodeComparableRefValue", {
		environment = { IdentityModule = Identity },
	})()
	states.ServerStorage = nil
	local function pulled()
		local state = prepare("ServerStorage")
		local kept = state.batchCacheByKey.all
		local reference = kept or encode(state, tool)
		state.batchCacheByKey.all = reference
		return reference and table.concat(reference, "/", 4), kept ~= nil
	end
	assert(select(2, pulled()) == false)
	onProperty(box, "Archivable")
	local path, kept = pulled()
	assert(path == "ReplicatedStorage/Box/Tool" and kept == watched, "an unmoved target leaves what is kept")
	box.Name = "Crate"
	onProperty(box, "Name")
	path, kept = pulled()
	assert(path == "ReplicatedStorage/Crate/Tool" and not kept, "a renamed instance above the target is told")
	table.insert(inside[storage], 1, { Name = "Other", Parent = storage })
	onProperty(tool, "Parent")
	assert(select(2, pulled()) == watched, "another instance beside it changes nothing")
	inside[storage][1].Name = "Crate"
	onProperty(tool, "Parent")
	assert(not select(2, pulled()), "a namesake before it gives it another number")
	tool.Parent = nil
	onProperty(tool, "Parent")
	path, kept = pulled()
	assert(path == nil and not kept, "a target that is gone is none")
	tool.Parent = box
	onProperty(tool, "Parent")
	assert(pulled() == "ReplicatedStorage/Crate/Tool", "a target that comes back is told again")
end
tracked = true
cached = prepare("ServerStorage")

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
