local fs = require("@lune/fs")
local luau = require("@lune/luau")
local source = fs.readFile("tools/plugin_ws_bridge/BridgePluginRuntime.module.luau")
local game = {}
local service = { ClassName = "ServerStorage", Name = "Vault", Parent = game, Archivable = true }
local child = { ClassName = "Part", Name = "Pushed", Parent = service, Archivable = true }
function game:GetService(name) assert(name == "ServerStorage"); return service end
function game:FindService(name) return if name == "ServerStorage" then service else nil end
function service:GetChildren() return { child } end
function service:GetDescendants() return { child } end
function service:IsDescendantOf(root) return root == game end
function child:IsDescendantOf(root) return root == game or root == service end
function service:GetDebugId() return "fixture-service" end
function child:GetDebugId() return "fixture-child" end
local Identity = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeIdentity.module.luau"), {
	environment = { game = game },
})()
local environment = {
	game = game, IdentityModule = Identity, ALLOWED_SERVICES = { ServerStorage = true },
	ParallelModule = { newWorkBudget = function() return function() end end, newRequestBudget = function() return function() end end },
	Config = {
		LUA_SOURCE_CLASS = {},
		studioChanges = { serviceGeneration = function() return 0 end, hasNonArchivable = function() return false end },
	},
	excludedExportRoots = function() return {} end,
	isNeverSerialized = function() return false end,
	refreshMatchedSettingsIds = function() end,
	stateByService = {},
}
local function extract(first, last, result)
	local start = assert(source:find(first, 1, true))
	local finish = assert(source:find(last, start, true))
	return luau.load("local " .. source:sub(start, finish - 1) .. "\nreturn " .. result, {
		environment = environment,
	})()
end
-- Run the shipped functions; only unrelated export dependencies are stubbed.
local prepare = extract("prepareService = function(", "\n\tfunction Config.placeFacts", "prepareService")
local encodeRef = extract("function encodeComparableRefValue(", "\n\tConfig.encodeValueV5ByTypeId =", "encodeComparableRefValue")
for _, native in { false, true } do
	local state = prepare("ServerStorage", native)
	assert(state.instances[1] == service and state.instances[2] == child)
	local segments, ordinals = Identity.getCachedRefPathParts(state, child)
	assert(#segments == 2 and segments[1] == "ServerStorage" and segments[2] == "Pushed", "Export reference seed must use the service class")
	assert(#ordinals == 2 and ordinals[1] == 1 and ordinals[2] == 1)
	if native then
		local ref = Identity.serializeRefValue(state, child)
		assert(ref.pathSegments[1] == "ServerStorage" and ref.pathSegments[2] == "Pushed")
		local compact = encodeRef(state, child)
		assert(compact[1] == 0 and compact[4] == "ServerStorage" and compact[5] == "Pushed", "Native export references must keep the canonical root")
	else
		assert(encodeRef(state, child) == 2, "Ordinary local references keep their instance index")
	end
	assert(service.Name == "Vault", "Exporting must not rename the live service")
end
-- What no pull takes is left out with all that stands below it, and the rest is
-- numbered as it is saved.
do
	local lock = { ClassName = "Folder", Name = "Lock", Parent = service, Archivable = true }
	local inner = { ClassName = "Folder", Name = "Inner", Parent = lock, Archivable = true }
	local deep = { ClassName = "Folder", Name = "Deep", Parent = inner, Archivable = true }
	local given = service.GetDescendants
	environment.excludedExportRoots = function() return { lock } end
	environment.refreshMatchedSettingsIds = function(state) state.matchedSettingsIds[2] = "known" end
	service.GetDescendants = function() return { lock, inner, deep, child } end
	prepare = extract("prepareService = function(", "\n\tfunction Config.placeFacts", "prepareService")
	for _, native in { false, true } do
		for _, archivable in { true, false } do
			service.Archivable = archivable
			local state = prepare("ServerStorage", native)
			assert(#state.instances == 2 and state.instances[2] == child, `{#state.instances} instances`)
			assert(state.nonArchivableInstances[1] == (if archivable then nil else service) and state.nativeNonArchivableIndices[1] == (if archivable then nil else 1),
				"a service that is not saved itself")
			assert(state.matchedSettingsIds[2] == "known", "what the files call it")
		end
	end
	service.GetDescendants, service.Archivable = given, true
end
print("Renamed service export: ordinary and native state keep canonical root paths")
