local fs = require("@lune/fs")
local luau = require("@lune/luau")
local source = fs.readFile("tools/plugin_ws_bridge/BridgeEditorSync.module.luau")
local function extract(first, after, environment, returned)
	local start = assert(source:find(first, 1, true))
	local finish = assert(source:find(after, start, true))
	return luau.load(source:sub(start, finish - 1) .. "\nreturn " .. returned, { environment = environment })()
end
do
	local failures = {}
	local diagnostic = extract("local function recordCleanupFailure(", "local SESSION_TTL_SECONDS", {
		cleanupFailures = failures,
		warn = function() error("Internal errors must not reach Studio Output") end,
	}, "recordCleanupFailure")
	local expire = extract("local function nativeWorkPending(", "local armSessionExpiry", {
		recordCleanupFailure = diagnostic,
		SESSION_TTL_SECONDS = 120,
		warn = function() error("Internal errors must not reach Studio Output") end,
	}, "expireSession")
	local session = { updatedAt = os.clock(), onExpire = function() error("missing original parent", 0) end }
	local sessions = { owned = session }
	assert(not expire(sessions, "owned", session))
	assert(sessions.owned == session and session.rollbackFailed == "missing original parent")
	assert(failures[1].operation == "session expiry" and failures[1].error == session.rollbackFailed)
	for index = 1, 20 do diagnostic("retry", index) end
	assert(#failures == 16 and failures[1].error == "5" and failures[16].error == "20")
	session.onExpire = function() end
	assert(expire(sessions, "owned", session) and sessions.owned == nil and session.rollbackFailed == nil)
end
do
	local generationApi = {}
	local lookups, scans = 0, 0
	local shelf = { FindFirstChild = function(_, name) return if name == "Held" then {} else nil end }
	local service = {
		FindFirstChildWhichIsA = function() scans += 1; return nil end,
		FindFirstChild = function(_, name)
			lookups += 1
			return if name == "LuauLSP_Settings" or name == "Row7" then {} else nil
		end,
	}
	local generations = extract("\tfunction api.getServiceChangeGenerations(", "\tlocal function hasDirectPackageLink(", {
		api = generationApi,
		ctx = { allowedServices = { TestService = true }, studioChangeGeneration = function() return 7 end },
		game = { GetService = function(_, name) assert(name == "TestService"); return service end },
		denseArrayLength = extract("local function denseArrayLength(", "local PATH_SEPARATOR", {}, "denseArrayLength"),
		matchedSettingsInstance = function() return nil end,
		getStateForService = function() return nil end,
		resolvePathSegments = function(segments)
			return if segments[2] == nil then service elseif segments[2] == "Shelf" then shelf else nil
		end,
	}, "api.getServiceChangeGenerations")
	local ordinary = generations({ services = { "TestService" } })
	assert(ordinary.generations.TestService == 7 and lookups == 0 and scans == 1)
	local function asked(path, ...)
		local roots = {}
		for _, name in { ... } do roots[name] = { `id of {name}` } end
		return { service = path[1], pathSegments = path, roots = roots }
	end
	local result = generations({ services = { "TestService" }, roots = {
		asked({ "TestService" }, "LuauLSP_Settings", "NewModel"),
		asked({ "TestService", "Shelf" }, "Held", "NewBook"),
		asked({ "TestService", "Gone" }, "NewBook"),
	} })
	assert(result.hasPackageLinks.TestService == false and lookups == 2)
	assert(scans == 1, "New roots are in no package, so none is looked for in the whole service")
	assert(#result.absentRoots == 3)
	assert(#result.absentRoots[1] == 1 and result.absentRoots[1][1] == "NewModel")
	assert(#result.absentRoots[2] == 1 and result.absentRoots[2][1] == "NewBook")
	assert(#result.absentRoots[3] == 0, "Nothing goes below an instance Studio does not have")
	shelf.GetChildren = function() return { { Name = "Held" }, { Name = "Book" }, { Name = "Held" } } end
	local beside = asked({ "TestService", "Shelf" }, "Held", "Book", "NewBook")
	beside.behind = { Held = 2, Book = 2 }
	local absent = generations({ services = { "TestService" }, roots = { beside } }).absentRoots[1]
	table.sort(absent)
	assert(table.concat(absent, " ") == "Held NewBook", "New ones come behind as many of their name as the push knows of")
	service.GetChildren = function() return { { Name = "Row7" } } end
	local rows = {}
	for index = 1, 60 do rows[index] = `Row{index}` end
	lookups = 0
	local many = generations({ services = { "TestService" }, roots = { asked({ "TestService" }, table.unpack(rows)) } }).absentRoots[1]
	assert(lookups == 16 and #many == 59 and table.find(many, "Row7") == nil, "Many names are looked for in one pass over the children")
	for _, roots in { { asked({ "Workspace" }, "x") }, { { service = "TestService" } }, { named = asked({ "TestService" }, "x") } } do
		assert(not pcall(generations, { services = { "TestService" }, roots = roots }))
	end
end
-- A store that says nothing of an engine container leaves it in Studio with
-- what it holds.
do
	local function node(name, className, parent)
		local item = { Name = name, ClassName = className, Parent = parent, children = {} }
		item.GetChildren = function() return item.children end
		if parent then table.insert(parent.children, item) end
		return item
	end
	local starterPlayer = node("StarterPlayer", "StarterPlayer")
	local playerScripts = node("StarterPlayerScripts", "StarterPlayerScripts", starterPlayer)
	local characterScripts = node("StarterCharacterScripts", "StarterCharacterScripts", starterPlayer)
	local old, health = node("Old", "Folder", playerScripts), node("Health", "Script", characterScripts)
	local function path(instance)
		local segments, ordinals = {}, {}
		while instance do
			table.insert(segments, 1, instance.Name)
			table.insert(ordinals, 1, 1)
			instance = instance.Parent
		end
		return segments, ordinals
	end
	local key = function(segments) return table.concat(segments, "/") end
	local isContainer = extract("local ENGINE_MANAGED_CONTAINERS = {", "local function isEngineManagedContainerEntry(", {
		game = { GetService = function() return starterPlayer end },
	}, "isEngineManagedContainerInstance")
	local plan = extract("\tlocal function prepareNativeServiceTargets(", "\tlocal function validatedContainerSettings(", {
		validateObjectTable = function() end, validateMutationPath = function() end,
		denseArrayLength = extract("local function denseArrayLength(", "local PATH_SEPARATOR", {}, "denseArrayLength"),
		BridgeIdentity = { newPathSnapshot = function() end, getRefPathParts = path, getDebugId = function(item) return item.Name end },
		ctx = { studioChangeGeneration = function() return 4 end }, Workspace = {}, pathCacheKey = key,
		resolvePathSegments = function(segments) return if #segments == 1 then starterPlayer else playerScripts end,
		isEngineManagedContainerInstance = isContainer, includeManagedInstance = function() return true end,
		ReferenceOverlay = { capture = function() end },
	}, "prepareNativeServiceTargets")
	local function group(target)
		return { serviceName = "StarterPlayer", target = target, targetPath = path(target), changeGeneration = 4,
			rootPaths = {}, retainedRoots = {}, packageRoots = {} }
	end
	local function binding(target, ordinal)
		return { pathSegments = path(target), className = target.ClassName, ordinal = 0, classCount = 1,
			binaryReferent = ordinal, referenceOnly = false }
	end
	local groups = { group(starterPlayer), group(playerScripts) }
	local targets, held = plan({ classes = { { name = "StarterPlayer", count = 1 }, { name = "StarterPlayerScripts", count = 1 } },
		bindings = { binding(starterPlayer, 0), binding(playerScripts, 1) } }, groups,
		{ serviceNames = { "StarterPlayer" }, nativeImportServices = { StarterPlayer = true } }, 2)
	assert(#targets.containers == 2 and #targets.bindings == 2, "The payload binds only what the store holds")
	assert(held.outgoing[old] == playerScripts and held.outgoing[health] == nil)
	assert(held.outgoing[characterScripts] == nil and held.containers[characterScripts] == "StarterPlayer")
end
-- A renamed root is present under its old name when an id it held finds a live
-- instance. The answer for the asked ids alone must equal the whole lookup's.
do
	local engineTypeof = typeof
	local helpers = {
		liveInstance = function(value) return if type(value) == "table" and value.live then value else nil end,
		typeof = function(value) return if type(value) == "table" and value.live ~= nil then "Instance" else engineTypeof(value) end,
	}
	local function load(first, after, returned)
		local start = assert(source:find(first, 1, true))
		helpers[returned] = luau.load(source:sub(start, assert(source:find(after, start, true)) - 1) .. "\nreturn " .. returned,
			{ environment = table.clone(helpers) })()
	end
	load("local function settingsIdText(", "local function strongSettingsId(", "settingsIdText")
	load("local function matchedSettingsInstance(", "local function rememberMatchedSettingsInstance(", "matchedSettingsInstance")
	load("local function getStateForService(", "local function parseInstanceIndexId(", "getStateForService")
	load("local function settingsIdLookupForService(", "local function resolveInstanceBySettingsId(", "settingsIdLookupForService")
	local nothing = function() return nil end
	local service = { FindFirstChildWhichIsA = nothing, FindFirstChild = nothing, GetChildren = function() return {} end }
	local function generationsFor(ctx)
		local environment = table.clone(helpers)
		environment.api, environment.ctx = {}, ctx
		environment.game = { GetService = function() return service end }
		environment.denseArrayLength = extract("local function denseArrayLength(", "local PATH_SEPARATOR", {}, "denseArrayLength")
		environment.resolvePathSegments = function() return service end
		return extract("\tfunction api.getServiceChangeGenerations(", "\tlocal function hasDirectPackageLink(", environment,
			"api.getServiceChangeGenerations")
	end
	math.randomseed(20261120)
	local cases, cachedCases, strangers = 0, 0, 0
	for _ = 1, 300 do
		local instances, stateIds = {}, {}
		for index = 1, math.random(0, 40) do
			local item = { live = math.random() < 0.7, debugId = `D{math.random(1, 60)}-{index}`,
				Parent = if math.random() < 0.5 then service else {}, Name = `Root{math.random(1, 17)}` }
			instances[index] = item
			local kind = math.random(1, 4)
			stateIds[item] = if kind == 1 then index elseif kind == 2 then math.random(0, 70)
				elseif kind == 3 then string.format("%x", math.random(1, 70))
				else false
		end
		local outsider = { live = true, debugId = "Doutside" }
		stateIds[outsider] = 3
		local matches = {}
		for _ = 1, math.random(0, 6) do
			matches[`m{math.random(1, 8)}`] = if math.random() < 0.5 then outsider else instances[math.random(1, math.max(1, #instances))]
		end
		local pool = { "0", "01", "1F", "0x1", "zz", "debug:", "debug:Doutside", `s{math.random(1, 20)}`, `m{math.random(1, 8)}` }
		for _ = 1, 4 do
			pool[#pool + 1] = string.format("%x", math.random(0, 75))
			local item = instances[math.random(1, math.max(1, #instances))]
			pool[#pool + 1] = if item then `debug:{item.debugId}` else "debug:D1"
		end
		local names, rootIds = {}, {}
		for index, id in ipairs(pool) do
			names[index] = `Root{index}`
			rootIds[names[index]] = { id }
		end
		local state = { instances = instances, instanceIdByInstance = stateIds }
		local function context()
			return { allowedServices = { TestService = true }, studioChangeGeneration = function() return 1 end,
				getState = function() return state end, matchedSettingsInstancesByService = { TestService = table.clone(matches) },
				identityModule = { getDebugId = function(item) return item.debugId end } }
		end
		local cached = math.random() < 0.2
		local reference = context()
		local lookup = helpers.settingsIdLookupForService("TestService", reference)
		local expected = {}
		for index, name in ipairs(names) do
			local id = rootIds[name][1]
			local found = helpers.liveInstance(lookup[id])
			-- A debug id of an earlier Studio session is another instance's now.
			if found and id:sub(1, 6) == "debug:" and found.Parent ~= service and found.Name ~= name then
				found = nil
				strangers += 1
			end
			if helpers.matchedSettingsInstance("TestService", id, context()) == nil and found == nil then
				expected[#expected + 1] = names[index]
			end
		end
		local ctx = context()
		if cached then
			-- A cached lookup answers as it is, even after the state moved on.
			ctx.settingsIdLookupByService = { TestService = { lookup = lookup, state = state } }
			instances[#instances + 1] = { live = true, debugId = "Dlate" }
			cachedCases += 1
		end
		local result = generationsFor(ctx)({ services = { "TestService" },
			roots = { { service = "TestService", pathSegments = { "TestService" }, roots = rootIds } } })
		local absent = result.absentRoots[1]
		local function byNumber(a, b) return tonumber(a:sub(5)) < tonumber(b:sub(5)) end
		table.sort(absent, byNumber)
		assert(#absent == #expected, `case {cases}: {#absent} absent roots, the lookup finds {#expected}`)
		for index, name in ipairs(expected) do
			assert(absent[index] == name, `case {cases}: {name} must be absent`)
		end
		assert(cached or ctx.settingsIdLookupByService == nil, "Answering for the asked ids must not build the whole lookup")
		cases += 1
	end
	assert(cachedCases > 0 and strangers > 0)
	local added = generationsFor({ allowedServices = { TestService = true }, studioChangeGeneration = function() return 1 end,
		getState = function() error("Only a position or a debug id is looked for in the whole service") end })({
		services = { "TestService" },
		roots = { { service = "TestService", pathSegments = { "TestService" }, roots = { Part = { "editor:5f" } } } } })
	assert(added.absentRoots[1][1] == "Part")
end
local lighting = { ClassName = "Lighting" }
local chat = { ClassName = "TextChatService" }
local material = { ClassName = "MaterialService" }
local starterPlayer = { ClassName = "StarterPlayer" }
local terrain = { ClassName = "Terrain" }
local workspace = { Terrain = terrain }
terrain.Parent = workspace
local predicate = extract("local function isNativeRootProperty(", "local function queueNativeRootWrite(", {
	Workspace = workspace,
	game = { GetService = function(_, name) return assert(({Lighting = lighting, TextChatService = chat, MaterialService = material, StarterPlayer = starterPlayer})[name]) end },
}, "isNativeRootProperty")
assert(predicate(lighting, "LightingStyle"))
assert(predicate(lighting, "PrioritizeLightingQuality"))
assert(predicate(terrain, "Decoration"))
assert(predicate(chat, "ChatVersion"))
assert(predicate(material, "Use2022Materials"))
for _, name in { "ModelStreamingBehavior", "StreamOutBehavior", "StreamingIntegrityMode", "StreamingTargetRadius", "UseNewLuauTypeSolver" } do
	assert(predicate(workspace, name))
	assert(not predicate({ ClassName = "Workspace" }, name))
end
assert(predicate(starterPlayer, "GameSettingsAvatar"))
assert(not predicate({ ClassName = "StarterPlayer" }, "GameSettingsAvatar"))
assert(not predicate(workspace, "SignalBehavior"), "Undo does not restore this engine field")
assert(not predicate(lighting, "Outlines"), "Undo does not restore this engine field")
assert(not predicate({ ClassName = "MaterialService" }, "Use2022Materials"))
assert(not predicate(material, "Use2022MaterialsXml"), "Serialized aliases must use the verified live setter")
assert(not predicate({ ClassName = "TextChatService" }, "ChatVersion"))
terrain.Name = "Renamed terrain"
workspace.Terrain = nil
assert(predicate(terrain, "Decoration"), "Terrain identity must not depend on its name")
assert(not predicate({ ClassName = "Lighting" }, "LightingStyle"), "Class names do not authorize foreign roots")
assert(not predicate(lighting, "Technology"), "Only verified setters are supported")
assert(not predicate(terrain, "Name"))
for _, name in { "MeshId", "MeshContent", "MeshSize", "CollisionFidelity", "RenderFidelity", "FluidFidelity" } do
	assert(predicate({ ClassName = "MeshPart" }, name))
	assert(not predicate({ ClassName = "Part" }, name))
end
assert(not predicate({ ClassName = "MeshPart" }, "TextureContent"))
assert(predicate({ ClassName = "SurfaceAppearance" }, "TexturePack"))
assert(not predicate({ ClassName = "MaterialVariant" }, "TexturePack"))
assert(predicate({ ClassName = "WeldConstraint" }, "State"))
assert(not predicate({ ClassName = "SurfaceAppearance" }, "ColorMap"))
assert(predicate({ ClassName = "Sky" }, "SourceAssetId"))
assert(predicate({ ClassName = "Model" }, "SourceAssetId"))
assert(not predicate({ ClassName = "Sky" }, "UniqueId"))
assert(predicate({ ClassName = "Model" }, "Scale"))
assert(predicate({ ClassName = "WorldModel" }, "Scale"))
assert(not predicate({ ClassName = "Part" }, "Scale"))

local queue = extract("local function queueNativeRootWrite(", "local function applyChangedProperty(", {
	decodePropertyValue = function(_, _, value) return true, value end,
	readProperty = function(instance, name) return instance[name] ~= nil, instance[name] end,
	propertyValuesEqual = function(_, _, a, b) return a == b end,
	markLiveMutation = function(ctx) ctx.editorTransaction.mutated = true end,
	recordProtectedWrite = function(stats, _, _, name) stats.protected = name end,
}, "queueNativeRootWrite")
local ctx = { editorTransaction = { historyRecording = "owned-recording" } }
do
	local model = { ClassName = "Model", Scale = 1 }
	local owned = { editorTransaction = { historyRecording = "owned-recording", createdInstances = {} } }
	local result = { noops = 0, propertyUpdated = 0 }
	local target = { service = "ServerStorage", pathSegments = { "ServerStorage", "Car" }, pathOrdinals = { 1, 1 } }
	assert(not pcall(queue, model, "Scale", 0.95, target, owned, result), "Existing models need their ordinary undo-aware setter")
	owned.editorTransaction.createdInstances[model] = "new"
	queue(model, "Scale", 0.95, target, owned, result)
	assert(model.Scale == 1 and result.nativeRootWrites[1].value == 0.95,
		"Initial scale must be queued as metadata without resizing newly built descendants")
	queue(model, "SourceAssetId", 7, target, owned, result)
	assert(#result.nativeRootWrites == 2, "A value plugins cannot read is written")
	owned.editorTransaction.createdInstances[model] = "loaded"
	queue(model, "SourceAssetId", 7, target, owned, result)
	assert(#result.nativeRootWrites == 2 and result.noops == 1, "An instance that was loaded with it has it")
	queue(model, "Scale", 0.9, target, owned, result)
	assert(#result.nativeRootWrites == 3, "A value that reads otherwise is written to a loaded one too")
end
do
	local owned = { editorTransaction = { historyRecording = "owned-recording" } }
	local result = { noops = 0, propertyUpdated = 0 }
	local target = { service = "Workspace", pathSegments = { "Workspace", "Rock" }, pathOrdinals = { 1, 1 } }
	local rock = { ClassName = "MeshPart", MeshId = "rock", CollisionFidelity = "Default" }
	queue(rock, "CollisionFidelity", "Default", target, owned, result)
	assert(result.noops == 1 and result.nativeRootWrites == nil)
	queue(rock, "MeshId", "rock", target, owned, result)
	assert(#result.nativeRootWrites == 1, "The mesh of a part an import brought is still to load")
	local weld = { ClassName = "WeldConstraint" }
	owned.editorTransaction.createdInstances = { [weld] = "loaded" }
	queue(weld, "State", 3, target, owned, result)
	assert(#result.nativeRootWrites == 2, "Studio resets the State of a weld as its parts are set")
	owned.editorTransaction.nativePropertiesAvailable = false
	queue(weld, "State", 3, target, owned, result)
	assert(#result.nativeRootWrites == 2 and result.protected == nil, "No approval is asked for a State")
end
local stats = { noops = 0, propertyUpdated = 0 }
local change = { service = "Lighting", pathSegments = { "Lighting" }, pathOrdinals = { 1 } }
lighting.PrioritizeLightingQuality = false
queue(lighting, "PrioritizeLightingQuality", false, change, ctx, stats)
assert(stats.noops == 1 and ctx.editorTransaction.nativeRootWrites == nil)
queue(lighting, "PrioritizeLightingQuality", true, change, ctx, stats)
assert(stats.propertyUpdated == 1 and stats.nativeRootWrites[1].index == 1)
assert(ctx.editorTransaction.nativeRootWrites[1].instance == lighting)
assert(not pcall(queue, lighting, "PrioritizeLightingQuality", true, change, {}, stats))
assert(not pcall(queue, lighting, "PrioritizeLightingQuality", true, change, { editorTransaction = {} }, stats))
queue(terrain, "SmoothGrid", { _type = "BinaryString" }, change, { editorTransaction = { nativePropertiesAvailable = false } }, stats)
assert(stats.protected == "SmoothGrid", "Without the native writers no undo recording exists, and the place file takes the value")

do
	local constructorDefault = { _type = "EnumItem", enumType = "CollisionFidelity", name = "Box" }
	local mesh = { ClassName = "MeshPart", CollisionFidelity = "Hull" }
	local destroyed, queued = 0, 0
	local reset = extract("local function newInstanceValue(", "local function deleteAttribute(", {
		Workspace = workspace,
		classHasProperty = function() return true end,
		resetValues = {},
		Instance = { new = function(class)
			assert(class == "MeshPart")
			return { CollisionFidelity = constructorDefault, Destroy = function() destroyed += 1 end }
		end },
		readProperty = function(instance, name) return true, instance[name] end,
		isNativeRootProperty = predicate,
		queueNativeRootWrite = function(instance, name, value, target, context)
			assert(instance == mesh and name == "CollisionFidelity" and value == constructorDefault)
			assert(target == change and context == ctx)
			queued += 1
		end,
		writePropertyForSync = function() error("Protected resets must use the native setter") end,
	}, "resetProperty")
	ctx.serializeValue = function(value) return value end
	reset(mesh, "CollisionFidelity", change, ctx, stats, {})
	assert(queued == 1 and destroyed == 1 and mesh.CollisionFidelity == "Hull")
end

local sessions = { test = ctx.editorTransaction }
local timers = {}
local leaseActive = true
local operations = 0
local target = lighting
local livePath = { "Lighting" }
local function cancel(_, token) if token then token.active = false end end
local preparationGeneration = 1
local onPrepareYield
local sampled = {}
local mesh = { ClassName = "MeshPart", MeshSize = { Magnitude = 0 } }
local function inPlace(instance)
	instance.IsDescendantOf = function() return instance.gone ~= true end
	instance.IsA = function(_, name) return name == instance.ClassName end
	instance.GetFullName = function() return instance.ClassName end
end
inPlace(lighting)
inPlace(mesh)
local fences = extract("\tlocal function captureStudioGenerations(", "\tfunction api.getTransactionState(", {
	game = {}, editorTransactions = sessions,
	ctx = {
		studioChangeGeneration = function() return preparationGeneration end,
		samplePropertyChange = function(instance, name) sampled[#sampled + 1] = `{instance.ClassName}.{name}` end,
		expectPropertyEvent = function() return { active = true } end,
	},
	assertTransactionLease = function() assert(leaseActive, "cancelled lease") end,
	isNativeRootProperty = predicate,
	cancelExpectedEvent = cancel,
	beginSessionOperation = function() operations += 1 end,
	endSessionOperation = function(_, id, session)
		operations -= 1
		if session.expireRequested then sessions[id] = nil end
	end,
	NATIVE_WRITE_SECONDS = 35,
	task = { delay = function(seconds, callback) assert(seconds == 35) table.insert(timers, callback) end },
	denseArrayLength = extract("local function denseArrayLength(", "local PATH_SEPARATOR", {}, "denseArrayLength"),
	pathCacheKey = function(segments, ordinals) return table.concat(segments, ".") .. table.concat(ordinals, ".") end,
	BridgeParallel = { newWorkBudget = function() return function()
		local callback = onPrepareYield
		onPrepareYield = nil
		if callback then callback(); return true end
		return false
	end end },
	BridgeIdentity = {
		newPathSnapshot = function() return {} end, newChildIndex = function() return {} end,
		getRefPathParts = function(instance, snapshot)
			assert(instance == lighting and snapshot ~= nil)
			return livePath, { 1 }
		end,
		resolvePathSegments = function() return target end,
	},
}, "{ describe = describeNativeRootTargets, queued = queuedNativeRootWrite, begin = beginNativeRootWrites, finish = finishNativeRootWrites }")
local terrainSaved = buffer.fromstring("small")
local api = extract("\tfunction api.getTransactionState(", "\tfunction api.cancelRequestLease(", {
	api = {}, ctx = {}, editorTransactions = sessions,
	describeNativeRootTargets = fences.describe,
	queuedNativeRootWrite = fences.queued,
	beginNativeRootWrites = fences.begin,
	finishNativeRootWrites = fences.finish,
	armSessionExpiry = function() end,
	nativeWorkPending = extract("local function nativeWorkPending(", "local function expireSession(", {}, "nativeWorkPending"),
	transactionOutcomes = { get = function() return nil end },
	assertTransactionLease = function() assert(leaseActive, "cancelled lease") end,
	Workspace = { FindFirstChildOfClass = function() return lighting end },
	SerializationService = { SerializeInstancesAsync = function() return terrainSaved end },
	EncodingService = { Base64Encode = function(_, saved) return saved end },
}, "api")
do
	local function read(start)
		return api.getTransactionState({ transactionId = "test", terrainPayloadStart = start, maxLen = 4 * 1024 * 1024 })
	end
	local small = api.getTransactionState({ transactionId = "test", captureTerrainPayload = true })
	assert(small.terrainPayload == "small" and small.terrainPayloadHeld == nil)
	terrainSaved = buffer.create(5 * 1024 * 1024)
	local large = api.getTransactionState({ transactionId = "test", captureTerrainPayload = true })
	assert(large.terrainPayload == nil and large.terrainPayloadHeld, "One answer holds no large Terrain")
	local first = read(1)
	local last = read(first.nextStart)
	assert(#first.chunk + #last.chunk == first.total and last.nextStart == last.total + 1 and first.total == 5 * 1024 * 1024)
	assert(not pcall(read, 1), "What was read is not kept")
end
local function begin(...)
	return api.getTransactionState({ transactionId = "test", nativeRootWrites = { ... } })
end
local function finish(finished, changed)
	return api.getTransactionState({ transactionId = "test", nativeRootWrites = finished,
		finishNativeRootWrites = true, nativeRootChanged = changed })
end
local session = sessions.test
session.scheduleExpiry = function(callback) callback() end
local lightingWrite = session.nativeRootWrites[1]
local function fresh()
	session.nativeRootWrites = { table.clone(lightingWrite) }
	for index, name in { "MeshId", "CollisionFidelity", "MeshContent" } do
		session.nativeRootWrites[index + 1] = { index = index + 1, instance = mesh, name = name,
			change = { service = "Workspace", pathSegments = { "Workspace", "Mesh" }, pathOrdinals = { 1, 1 } } }
	end
	session.expireRequested = nil
	session.nativeRootPreparation = nil
	sessions.test = session
	table.clear(sampled)
end

-- Chunks of Terrain that the files no longer have are emptied, outside undo and
-- without counting as an edit of somebody.
do
	local told = {}
	local terrain = { FillRegion = function(_, region, resolution, material)
		if region.from.X > 1000 then error("out of reach", 0) end
		table.insert(told, `{region.from} to {region.to} by {resolution} {material}`)
	end }
	local clear = extract("\tlocal function clearTerrainChunks(", "\tfunction api.getTransactionState(", {
		Workspace = { Terrain = terrain }, Region3 = { new = function(from, to) return { from = from, to = to } end }, Enum = { Material = { Air = "Air" } },
		Vector3 = require("@lune/roblox").Vector3,
		ctx = { beginOwnTerrainClear = function() table.insert(told, "begin") end, endOwnTerrainClear = function() table.insert(told, "end") end },
		BridgeEditorSync = { _undoHistory = { withSuppressed = function(isSuppressed, work) assert(isSuppressed) work() end } },
	}, "clearTerrainChunks")
	local write = { instance = terrain, name = "SmoothGrid" }
	local open = { pendingNativeRootWrites = { write } }
	clear(open, write, { { 0, 0, 0 }, { -1, 0, 2 } })
	assert(table.concat(told, "; ") == "begin; 0, 0, 0 to 128, 128, 128 by 4 Air; -128, 0, 256 to 0, 128, 384 by 4 Air; end", table.concat(told, "; "))
	local function refused(why, ...)
		table.clear(told)
		local ok, problem = pcall(clear, ...)
		assert(not ok and string.find(problem, why, 1, true), `{why}: {problem}`)
		return table.concat(told, " ")
	end
	assert(refused("out of reach", open, write, { { 9, 0, 0 } }) == "begin end", "one that fails ends it too")
	refused("Invalid Terrain chunk coordinate", open, write, { { 1, "2", 3 } })
	assert(refused("Invalid Terrain chunk clear list", open, write, table.create(65, { 0, 0, 0 })) == "", "too many at once")
	refused("in-flight Terrain write", {}, write, {})
	refused("in-flight Terrain write", { pendingNativeRootWrites = { {} } }, write, {})
	local other = { instance = terrain, name = "MaterialColors" }
	refused("in-flight Terrain write", { pendingNativeRootWrites = { other } }, other, {})
end

-- A tree kept for the next pull goes once its time is over or its service changed.
do
	local now, later, generation = 100, {}, { Workspace = 1, Lighting = 1 }
	local kept = {
		Workspace = { structureGen = 1, expiresAt = 160 }, Lighting = { structureGen = 0, expiresAt = 500 },
		Teams = { structureGen = 3, expiresAt = 100 }, Chat = { expiresAt = 130 }, SoundService = {},
	}
	local prune = extract("\tlocal bulkTreePruneScheduled = false", "\tlocal function resolveBulkTreeChunk(", {
		persistentBulkTreeCache = kept, ctx = { structureGeneration = function(service) return generation[service] end },
		os = { clock = function() return now end }, task = { delay = function(seconds, call) table.insert(later, { seconds, call }) end },
	}, "pruneExpiredBulkTreeCache")
	local function left()
		local names = {}
		for name in kept do table.insert(names, name) end
		table.sort(names)
		return table.concat(names, " ")
	end
	prune()
	assert(left() == "Chat SoundService Workspace" and #later == 1 and later[1][1] == 30.5, left())
	now = 130.5
	later[1][2]()
	assert(left() == "SoundService Workspace" and later[2][1] == 30, `{left()}, then in {later[2][1]} s`)
	generation.Workspace = 2
	later[2][2]()
	assert(left() == "SoundService" and #later == 2, "what never ends needs no look")
end

-- One fence holds many writes, and ends with those there was time for.
fresh()
assert(begin(1, 2, 3, 4).nativeRootWrites == 4 and operations == 1)
assert(not pcall(begin, 1), "Do not invoke a setter twice")
assert(not pcall(finish, { 5 }, {}) and operations == 1, "Only writes in flight finish")
local ended = finish({ 1, 2, 3 }, { 1, 3 })
assert(ended.state == "open" and ended.nativeRootWrites == nil and operations == 0)
assert(#ended.needsMeshCook == 1 and ended.needsMeshCook[1] == 2, "Only a finished mesh id without a size is cooked")
assert(table.concat(sampled, " ") == "Lighting.PrioritizeLightingQuality MeshPart.CollisionFidelity")
local writes = session.nativeRootWrites
assert(writes[1].token.active, "Deferred own events must still match")
assert(not writes[2].token.active, "No-op/failed writes must not mask later edits")
timers[1]()
assert(sessions.test == session, "An old timer must not roll back a completed write")
assert(not pcall(begin, 1), "Do not reuse completed native writes")
assert(begin(4).nativeRootWrites == 1 and #finish({ 4 }, { 4 }).needsMeshCook == 1, "A write left over starts again")

fresh()
leaseActive = false
assert(not pcall(begin, 1) and operations == 0)
leaseActive = true
lighting.gone = true
assert(not pcall(begin, 2, 1) and operations == 0 and session.pendingNativeRootWrites == nil, "Refuse targets that left the place")
lighting.gone = nil
begin(1, 2)
assert(operations == 1)
timers[#timers]()
assert(operations == 0 and sessions.test == nil, "Abandoned native writes must expire into rollback")
assert(not session.nativeRootWrites[1].token.active and not session.nativeRootWrites[2].token.active)

fresh()
session.serviceNames = { "Lighting" }
local function describeAll(indices)
	return api.getTransactionState({ transactionId = "test", describeNativeRootWrites = indices }).nativeRootTargets
end
assert(#describeAll({ 1 }) == 0, "Only paths that changed since the write was queued are sent")
livePath = { "Moved" }
local moved = describeAll({ 1 })
assert(#moved == 1 and moved[1].index == 1 and moved[1].pathSegments == livePath)
livePath = { "Lighting" }
assert(operations == 0 and session.pendingNativeRootWrites == nil, "Preparing all targets grants no write fence")
preparationGeneration += 1
assert(not pcall(begin, 1) and operations == 0, "Reject a hierarchy changed during host lookup")
fresh()
describeAll({ 1 })
begin(1)
assert(session.nativeRootPreparation == nil and operations == 1)
preparationGeneration += 1
finish({}, {})
begin(1)
finish({ 1 }, {})
assert(operations == 0, "Only the first fence waits on the shared lookup")
fresh()
for _, indices in { false, { named = 1 }, { 0 }, { 9 } } do
	assert(not pcall(describeAll, indices))
end
target = { ClassName = "Lighting" }
assert(not pcall(describeAll, { 1 }), "Refuse replaced targets")
target = lighting
onPrepareYield = function() preparationGeneration += 1 end
assert(not pcall(describeAll, { 1 }), "Reject an edit while preparing paths")
onPrepareYield = function() leaseActive = false end
assert(not pcall(describeAll, { 1 }), "Recheck the lease after yielding")
leaseActive = true
target = { ClassName = "Lighting" }
assert(not pcall(describeAll, { 1 }), "Reject a target that no longer resolves to its queued instance")
target = lighting
fresh()
print("Native roots: exact targets, undo requirement, no-op routing, lease/identity checks, deferred events and abandoned-operation cleanup")

local attributes = { added = 29, changed = "after" }
local instance = { Quality = true, GetAttributes = function() return attributes end }
local tokens = {}
local undoContext = {
	assertSessionOwnership = function() end,
	expectAttributeEvent = function(_, name, value)
		local token = { active = true, name = name, value = value }
		table.insert(tokens, token)
		return token
	end,
	expectPropertyEvent = function(_, name, value)
		local token = { active = true, name = name, value = value }
		table.insert(tokens, token)
		return token
	end,
}
local snapshot = {
	metadata = { { instance = instance, attributes = { changed = "before", removed = "original" } } },
	properties = { { instance = instance, name = "Quality", value = false } },
}
local transactionState = {}
transactionState.expectSnapshotUndo = extract("function TransactionState.expectSnapshotUndo(", "function TransactionState.rollbackSession(", {
	TransactionState = transactionState,
	exactValuesEqual = function(a, b) return a == b end,
	readProperty = function(object, name) return true, object[name] end,
}, "TransactionState.expectSnapshotUndo")
local drained = false
local frozen
local terrain = "outside"
transactionState.drainJournal = function()
	if drained then return {} end
	drained = true
	frozen = attributes.added
	return { { value = frozen } }
end
transactionState.prepareJournalRollback = function() end
transactionState.rollback = function(_, _, beforeReplace) beforeReplace() return {} end
transactionState.finishJournal = function() return { { value = frozen } } end
transactionState.replayJournal = function(records) attributes.added = records[1].value end
local rollback = extract("function TransactionState.rollbackSession(", "local NativeSerialization = {}", {
	TransactionState = transactionState,
	BridgeEditorSync = { _restoreIdentities = function() end },
	cancelExpectedEvent = cancel,
	Enum = { FinishRecordingOperation = { Cancel = "Cancel" } },
	finishHistoryRecording = function(recording, operation)
		if recording == nil then return end
		assert(drained, "Freeze outside edits before finishing engine history")
		if operation == "Cancel" then
			assert(#tokens == 4, "Expect added, removed and changed attributes, plus the property inverse")
			attributes.added = nil
			instance.Quality = false
			terrain = "before"
		else
			assert(#tokens == 0, "An untouched transaction must not expect any inverse writes")
		end
	end,
}, "TransactionState.rollbackSession")
for _, mutated in { true, false } do
	attributes.added = 29
	instance.Quality = true
	terrain = "outside"
	drained = false
	table.clear(tokens)
	rollback({ snapshot = snapshot, placements = { order = { instance } }, mutated = mutated, historyRecording = "recording" }, undoContext)
	assert(attributes.added == 29 and instance.Quality == not mutated)
	assert(terrain == if mutated then "before" else "outside", "Untouched rollback must preserve unobservable outside edits")
	for _, token in ipairs(tokens) do assert(not token.active) end
end
print("Rollback: preserve untouched Studio history and unobservable edits; freeze and replay outside edits around owned undo")

-- Explicit rollback owns its snapshots/retained roots, so cancellation must not
-- undo the unrelated Terrain history that property journals cannot observe.
for _, retained in { false, true } do
	local restored, replayed, committed = false, false, false
	local simpleState = {
		drainJournal = function() return {} end,
		prepareJournalRollback = function() end,
		expectSnapshotUndo = function() error("Explicit rollback must not invoke engine undo") end,
		rollback = function() restored = true return {} end,
		finishJournal = function() return {} end,
		replayJournal = function() assert(restored); replayed = true end,
	}
	local simpleRollback = extract("function TransactionState.rollbackSession(", "local NativeSerialization = {}", {
		TransactionState = simpleState,
		BridgeEditorSync = { _restoreIdentities = function() assert(restored and replayed) end },
		RunService = { Heartbeat = { Wait = function() end } },
		finishHistoryRecording = function(recording, operation)
			assert(recording == "recording" and operation == nil and restored and replayed,
				"Commit only after own values and outside edits are restored")
			committed = true
		end,
	}, "TransactionState.rollbackSession")
	local pending = { snapshot = {}, placements = { order = {} }, mutated = true, historyRecording = "recording" }
	if retained then pending.nativeUndo = { explicitRollback = true, prepared = {} } end
	simpleRollback(pending, { assertSessionOwnership = function() end })
	assert(committed and pending.historyRecording == nil)
end
do
	local state = {}
	local service = {}
	local missing = { Name = "AntiRoll", IsDescendantOf = function() return false end }
	local exact = { Parent = service, IsDescendantOf = function() return true end }
	local record = { service = "ServerStorage", parent = missing,
		parentPathSegments = { "ServerStorage", "Public", "Cars", "Car", "AntiRoll" },
		parentPathOrdinals = { 1, 1, 1, 2, 1 } }
	local calls = 0
	local available = false
	local resolve = extract("function TransactionState.isJournalInstanceLive(", "function TransactionState.markJournalServices(", {
		TransactionState = state,
		resolveReplacement = function(value, replacements) return replacements[value] or value end,
		game = { GetService = function() return service end },
		resolvePathSegments = function(segments, _, ordinals)
			calls += 1
			if #segments < #record.parentPathSegments then return service end
			assert(ordinals == record.parentPathOrdinals, "Duplicate-parent ordinals must survive rollback")
			return if available then exact else nil
		end,
	}, "TransactionState.resolveJournalParent")
	local ok, err = pcall(resolve, record, {})
	assert(not ok and tostring(err):find("original parent ServerStorage.Public.Cars.Car.AntiRoll is missing", 1, true),
		"A missing nested parent must not flatten AntiRollBarFL into ServerStorage")
	assert(calls == 0, "Rollback must resolve parent identity without guessing a path")
	local outside = { service = "ServerStorage", parent = missing, properties = { Size = 1, Anchored = 1, Name = 1, CFrame = 1 }, structural = true }
	ok, err = pcall(resolve, outside, {})
	assert(not ok and tostring(err):find("original parent AntiRoll is missing during rollback (properties: Anchored, CFrame, Name, Size; structural: true)", 1, true), err)
	available = true
	assert(not pcall(resolve, record, {}), "A same-path replacement is not proof of parent identity")
	local moved = { Parent = exact, IsDescendantOf = function() return true end }
	assert(resolve(record, { [missing] = moved }) == moved, "Mapped identity must win over old paths")
	record.parent = service
	assert(resolve(record, {}) == service, "Real service-root children must remain valid")
	record.parent = nil
	assert(resolve(record, {}) == nil, "A recorded deletion must not reuse its stale parent path")
end
do
	local verify = extract("local function verifyPropertyChange(", "local function expectContainerSettings(", {
		changedPropertyNames = function() return { "Readable", "Blocked", "Wrong" } end,
		verifyChangedProperty = function(_, name, wanted, _, _, stats, _, _, isReset)
			assert(isReset == (wanted == nil))
			if name == "Readable" or name == "Tags" then stats.verified += 1 end
			if name == "Wrong" then table.insert(stats.verifyMismatches, name) end
		end,
	}, "verifyPropertyChange")
	local stats = { verified = 0, verificationRow = 7, verifyMismatches = {}, unverifiedProperties = {} }
	verify({}, { properties = { Readable = 1, Blocked = 2, Wrong = 3 }, resetProperties = { "Tags", "Odd" } }, {}, stats, {}, "Workspace")
	assert(stats.verified == 2 and #stats.verifyMismatches == 1)
	assert(#stats.unverifiedProperties == 2 and stats.unverifiedProperties[1].row == 7
		and stats.unverifiedProperties[1].name == "Blocked" and stats.unverifiedProperties[2].name == "Odd",
		"Only unread fields may request native verification")
end
do
	local readable, current = false, "saved"
	local verify = extract("local function verifyChangedProperty(", "local function verifyPropertyChange(", {
		Workspace = {},
		isNativeRootProperty = function() return true end,
		classHasProperty = function() return true end,
		decodePropertyValue = function(_, _, value) return true, value end,
		newInstanceValue = function(_, name) return name ~= "Unmade", "new" end,
		readProperty = function() return readable, current end,
		propertyValuesEqual = function(_, _, a, b) return a == b end,
		recordVerifyMismatch = function(stats) stats.mismatches += 1 end,
	}, "verifyChangedProperty")
	local instance = { IsA = function() return false end }
	local stats = { verified = 0, mismatches = 0 }
	verify(instance, "DistanceAttenuation", "saved", {}, {}, stats, nil, "ServerStorage")
	assert(stats.verified == 0 and stats.mismatches == 0, "Unreadable native fields require snapshot proof, not a false mismatch or verification credit")
	readable = true
	verify(instance, "DistanceAttenuation", "saved", {}, {}, stats, nil, "ServerStorage")
	assert(stats.verified == 1)
	current = "different"
	verify(instance, "DistanceAttenuation", "saved", {}, {}, stats, nil, "ServerStorage")
	assert(stats.verified == 1 and stats.mismatches == 1, "Readable mismatches must still reject the push")
	current = "saved"
	verify(instance, "SourceAssetId", "saved", {}, {}, stats, nil, "ServerStorage")
	assert(stats.verified == 2, "A native setter that was already equal must receive readback credit")
	verify(instance, "DistanceAttenuation", nil, {}, {}, stats, nil, "ServerStorage", true)
	assert(stats.verified == 2 and stats.mismatches == 2, "a value that was not reset must reject the push")
	current = "new"
	verify(instance, "DistanceAttenuation", nil, {}, {}, stats, nil, "ServerStorage", true)
	verify(instance, "Unmade", nil, {}, {}, stats, nil, "ServerStorage", true)
	assert(stats.verified == 3 and stats.mismatches == 2)
end
do
	local originalParent, matchedParent = {}, {}
	local wrong = { ClassName = "Texture", Parent = originalParent }
	local first = { ClassName = "Texture", Parent = matchedParent }
	local second = { ClassName = "Texture", Parent = matchedParent }
	local resolve = extract("local function matchedEntryInstance(", "local function writeProperty(", {
		resolveEntryParent = function(_, resolved) return resolved.parent end,
		resolvePathSegments = function() return wrong end,
		resolveOrdinalChild = function(parent, name, ordinal)
			assert(parent == matchedParent and name == "Texture")
			return if ordinal == 1 then first else if ordinal == 2 then second else nil
		end,
		matchedSettingsInstance = function(_, settingsId)
			return if settingsId == "editor:made" then first else nil
		end,
		capturedIdentityInstance = function(_, settingsId)
			return if settingsId == "debug:1_7" then first else nil
		end,
		candidateBucketsForParent = function(parent)
			assert(parent == matchedParent)
			return { Texture = { Texture = { first, second, unclaimed = 1 } } }
		end,
		BridgeCandidateMatch = require("../BridgeCandidateMatch.module"),
	}, "resolveEntryInstance")
	local entry = { className = "Texture", pathSegments = { "Workspace", "Part", "Texture" },
		pathOrdinals = { 1, 109, 2 }, previousPathSegments = {}, ambiguousSiblings = true,
		matchProperties = {}, matchAttributes = {}, key = "second Texture" }
	assert(resolve(entry, "Workspace", {}, { parent = matchedParent }, {}) == second,
		"Duplicate children must follow the already matched parent identity")
	entry.anchorOnly = true
	assert(resolve(entry, "Workspace", {}, { parent = matchedParent }, {}) == second)
	assert(resolve(entry, "Workspace", {}, { parent = matchedParent }, { [second] = true }) == first,
		"An earlier duplicate match must not make the sole remaining sibling ambiguous")
	entry.pathOrdinals[3] = 1
	assert(resolve(entry, "Workspace", {}, { parent = matchedParent }, { [second] = true }) == first)
	entry.pathOrdinals[3] = 3
	assert(not pcall(resolve, entry, "Workspace", {}, { parent = matchedParent }, {}),
		"Missing duplicate ordinal must remain ambiguous, never borrow another parent's child")
	local push = { editorTransaction = { createdInstances = { [first] = "loaded", [second] = "new" } } }
	assert(resolve(entry, "Workspace", push, { parent = matchedParent }, {}) == nil,
		"Siblings that an earlier request of the push made are other entries', so this one is new")
	entry.ambiguousSiblings = false
	entry.previousPathSegments = { "Workspace", "PreviousParent", "Texture" }
	entry.previousPathOrdinals = { 1, 1, 1 }
	assert(resolve(entry, "Workspace", {}, { parent = matchedParent }, {}) == wrong,
		"A lookup-only ancestor must honor its established previous identity before its desired path")
	entry.previousPathSegments = {}
	entry.previousPathOrdinals = {}
	entry.ambiguousSiblings = true
	entry.anchorOnly = false
	entry.recreate = true
	assert(resolve(entry, "Workspace", {}, { parent = matchedParent }, {}) == nil,
		"A recreated instance is created, never matched to a sibling nobody claimed")
	entry.settingsId = "editor:made"
	first.Name = "Texture"
	assert(resolve(entry, "Workspace", {}, { parent = matchedParent }, {}) == first,
		"One that another push made here under this identity since is not made twice")
	assert(resolve(entry, "Workspace", {}, { parent = matchedParent }, { [first] = true }) == nil)
	first.Parent = wrong
	assert(resolve(entry, "Workspace", {}, { parent = matchedParent }, {}) == nil)
	first.Parent, entry.settingsId = matchedParent, nil
	entry.recreate = false
	entry.pathOrdinals[3] = 2
	entry.previousPathSegments = { "Workspace", "Part", "Texture" }
	entry.previousPathOrdinals = { 1, 109, 2 }
	entry.previousSettingsId = "debug:1_7"
	assert(resolve(entry, "Workspace", {}, { parent = matchedParent }, {}) == first,
		"The capture's identity for the instance outranks its previous path ordinal")
	assert(resolve(entry, "Workspace", {}, { parent = matchedParent }, { [first] = true }) == wrong,
		"A claimed identity falls back to the previous path")
end
do
	local function known(debugId) return { GetDebugId = function() return debugId end } end
	local atPath, elsewhere, pushed = known("1_7"), known("1_8"), known("1_9")
	local listed = 0
	local captured = extract("local function capturedIdentityInstance(", "local function describeUnresolvedPrevious(", {
		strongSettingsId = function(settingsId) return string.sub(settingsId, 1, 6) == "debug:" end,
		liveInstance = function(instance) return instance end,
		matchedSettingsInstance = function(_, settingsId) return if settingsId == "6c71" then pushed else nil end,
		resolveInstanceBySettingsId = function() return elsewhere end,
		game = { GetService = function()
			return { GetDescendants = function() listed += 1; return { atPath, elsewhere, pushed } end }
		end },
	}, "capturedIdentityInstance")
	local ctx = {}
	assert(captured("Workspace", "70f2", atPath, ctx) == nil,
		"An id of the files that no push matched is no position in the plugin's list of the service")
	assert(captured("Workspace", "6c71", atPath, ctx) == pushed)
	assert(captured("Workspace", "debug:1_7", atPath, ctx) == atPath and listed == 0,
		"The instance at the path is known by its own debug id, without a list of the service")
	assert(captured("Workspace", "debug:1_8", atPath, ctx) == elsewhere and listed == 1)
	assert(captured("Workspace", "debug:1_9", nil, ctx) == pushed and listed == 1)
end
do
	local tokens = {}
	local root, child = {}, {}
	root.GetDescendants = function() return { child } end
	local failed = false
	root.Destroy = function()
		assert(#tokens == 2 and tokens[1].active and tokens[2].active)
		if failed then error("destroy failed") end
	end
	local destroy = extract("function TransactionState.destroyOwned(", "function TransactionState.putBack(", {
		TransactionState = {},
		cancelExpectedEvent = function(_, token) token.active = false end,
	}, "TransactionState.destroyOwned")
	local ctx = {
		expectParentChange = function(instance, parent)
			assert(instance == root and parent == nil)
			local token = { active = true }; tokens[#tokens + 1] = token; return token
		end,
		expectPropertyEvent = function(instance, property, value)
			assert(instance == child and property == "Parent" and value == nil)
			local token = { active = true }; tokens[#tokens + 1] = token; return token
		end,
	}
	destroy(root, ctx)
	assert(tokens[1].active and tokens[2].active, "Deferred destruction signals still require their own expectations")
	tokens = {}; failed = true
	assert(not pcall(destroy, root, ctx))
	assert(not tokens[1].active and not tokens[2].active, "Failed destruction must cancel expectations")
end

-- Exercise the production commit, not a second model of its phase ordering.
local pendingSessions = {}
local attached, documents, finished, generation = 0, 0, 0, 0
local identified = 0
local commitPhase = nil
local commitContext = { studioChangeGeneration = function() return generation end }
local function commitBudget() return false end
local onFinish = nil
local commit = extract("local function commitTransactionUnsafe(", "function api.commitTransaction(", {
	editorTransactions = pendingSessions,
	pruneExpiredSessions = function() end,
	assertTransactionLease = function() end,
	captureOperationCancellation = function() return {} end,
	assertSessionOwnership = function() end,
	setTrackedOperationPhase = function(_, phase) commitPhase = phase end,
	TransactionState = {
		drainJournal = function() return {} end,
		fastenLeft = function() end,
		finishJournal = function() return {} end,
		replayJournal = function() end,
	},
	ReferenceOverlay = {
		chainReplacements = function() end,
		commitNative = function() attached += 1 end,
	},
	rememberImportedIdentities = function(prepared, ctx, _, budget)
		assert(attached == identified + 1, "Imported roots are identified once they are in the place")
		assert(prepared == pendingSessions.snapshot.nativeUndo.prepared and ctx == commitContext)
		assert(budget == commitBudget, "The commit's registration spends the commit request's budget")
		identified += 1
	end,
	BridgeParallel = {
		newRequestBudget = function() return commitBudget end,
		newWorkBudget = function() return function() end end,
	},
	ScriptDocumentState = { apply = function()
		assert(commitPhase == "scriptDocuments")
		documents += 1
	end },
	BridgeEditorSync = { _undoHistory = {
		withSuppressed = function(_, callback, ...) return callback(...) end,
	} },
	BridgeInstanceSwap = require("../BridgeInstanceSwap.module"),
	ctx = commitContext,
	cancelExpectedEvent = function() end,
	finishHistoryRecording = function() finished += 1;if onFinish then onFinish() end end,
	invalidateEditorService = function() end,
	finishTerminalTransaction = function(_, state, result) result.state = state return result end,
}, "commitTransactionUnsafe")
local function pending()
	local value = {
		historyRecording = "recording", snapshot = {}, placements = { order = {}, children = {} }, instanceReplacements = {},
		nativeUndo = { replacements = {}, prepared = {} },
		postCommitPropertyChanges = {}, heldAnchored = {}, serviceNames = { "Workspace" },
		studioGenerations = { Workspace = 0 },
	}
	pendingSessions.snapshot = value
	return value
end
local prepared = pending()
for _ = 1, 2 do
	local response = commit({ transactionId = "snapshot", prepareOnly = true }, {})
	assert(response.state == "prepared" and response.committed == false)
	assert(prepared.nativeUndo ~= nil and prepared.historyRecording == "recording")
end
assert(attached == 1 and documents == 1 and finished == 0, "Snapshot sees staged contents without closing undo")
assert(commit({ transactionId = "snapshot" }, {}).state == "committed")
assert(attached == 1 and documents == 1 and finished == 1, "Finalization must not attach twice")
assert(identified == 1, "Imported roots are identified with the commit that attaches them")
prepared = pending()
commit({ transactionId = "snapshot", prepareOnly = true }, {})
generation = 1
assert(not pcall(commit, { transactionId = "snapshot" }, {}), "Outside edits after snapshot preparation must reject publication")
assert(prepared.nativeUndo ~= nil and prepared.historyRecording == "recording")
assert(finished == 1, "Rejected snapshot must still be rollback-capable")
print("Protected snapshot: staged content, repeat preparation, single commit and intervening-edit rejection")

generation = 0
pending()
commitContext.capturePushProof = function()
	assert(commitPhase == "verifiedPushProof", "Proof capture must not be charged to script documents")
	return generation
end
onFinish = function() generation += 1 end
local committed = commit({ transactionId = "snapshot" }, {})
assert(committed.verifiedPushProof == 0 and generation == 1,
	"A post-commit callback must invalidate the cached proof, not become its baseline")
onFinish = nil
for _, interruption in ipairs({ "change", "cancel" }) do
	generation = 0
	local active = pending()
	local previouslyFinished = finished
	commitContext.capturePushProof = function()
		if interruption == "change" then generation += 1 else active.cancelRequested = true end
		return generation
	end
	assert(not pcall(commit, { transactionId = "snapshot" }, {}))
	assert(finished == previouslyFinished and active.historyRecording == "recording",
		"A change or cancellation during proof capture must leave rollback available")
end
do
	-- Which imports are through is known for a while, of the newest ones.
	local through = { old = { completedAt = 1, expiresAt = 5 }, broken = true }
	for index = 1, 66 do through[`i{index}`] = { completedAt = index, expiresAt = 99 } end
	extract("local function pruneCompletedBinaryImports()", "\narmSessionExpiry = function(", {
		completedBinaryImports = through, MAX_COMPLETED_BINARY_IMPORTS = 64, os = { clock = function() return 10 end },
	}, "pruneCompletedBinaryImports")()
	local left = 0
	for _ in through do left += 1 end
	assert(left == 64 and through.old == nil and through.i1 == nil and through.i2 == nil and through.i3 ~= nil, `{left} are left`)
end
print("Commit proof: post-commit edits invalidate equality; capture-time edits and cancellation retain rollback")

generation = 0
commitContext.capturePushProof = nil
local alreadyRegistered = pending()
alreadyRegistered.nativeServiceImport = { readerFinished = true, identitiesRegistered = true }
local beforeRegistered = identified
assert(commit({ transactionId = "snapshot" }, {}).state == "committed")
assert(identified == beforeRegistered, "Live native imports must not repeat the completed identity registration")

do
	local sessions = { inline = { transactionId = "transaction", nativeHeld = {}, leaseId = "lease" } }
	local completed = {}
	local receipts, finishes = 0, 0
	local inlineApi = {}
	inlineApi.appendBinaryImport = function(params)
		assert(params.importId == "inline" and params.nativeReceipt == true)
		assert(params.index == 1 and params.data == "receipt")
		receipts += 1
		return { ok = true }
	end
	local finish = extract("\tfunction api.finishBinaryImport(", "\tfunction api.cancelBinaryImport(", {
		api = inlineApi, binaryImports = sessions, completedBinaryImports = completed,
		editorTransactions = { transaction = {} }, COMPLETED_BINARY_IMPORT_TTL_SECONDS = 30,
		pruneExpiredSessions = function() end, pruneCompletedBinaryImports = function() end,
		assertTransactionLease = function() end,
		assertRequestLeaseActive = function(lease) assert(lease == "lease") end,
		currentRequestLeaseId = function() return "lease" end,
		captureOperationCancellation = function() return 1 end,
		assertSessionOwnership = function(generation) assert(generation == 1) end,
		armSessionExpiry = function() end, beginSessionOperation = function() end,
		endSessionOperation = function() end,
		releaseNativeFence = function() end,
		finishNativeServiceImport = function()
			assert(receipts == 1, "Completion must validate the receipt first")
			finishes += 1
			return { ok = true, nativeInserted = true }
		end,
	}, "api.finishBinaryImport")
	assert(not pcall(finish, { importId = "inline", nativePhase = "prepare", nativeReceiptChunk = {} }))
	assert(not pcall(finish, { importId = "inline", nativePhase = "complete", nativeReceiptChunk = { index = 2, data = "receipt" } }))
	assert(receipts == 0 and finishes == 0 and sessions.inline ~= nil)
	local request = { importId = "inline", nativePhase = "complete", nativeReceiptChunk = { index = 1, data = "receipt" } }
	local response = finish(request)
	assert(response.nativeInserted and sessions.inline == nil)
	assert(finish(request) == response and receipts == 1 and finishes == 1,
		"A repeated completion must return its accepted result without applying the receipt again")
end
print("Inline native receipt: validation precedes completion; duplicate completion is idempotent")

-- An import that fails on its way leaves nothing of what it made.
do
	local destroyed, quiet, released = {}, 0, 0
	local function thing(name, class, children)
		local one = { Name = name, IsA = function(_, asked) return asked == class end, GetChildren = function() return children or {} end, FindFirstChild = function(_, asked)
			for _, child in children or {} do if child.Name == asked then return child end end
			return nil
		end }
		one.Destroy = function() table.insert(destroyed, one.Name) end
		for _, child in children or {} do child.Parent = one end
		return one
	end
	local shop = thing("__ReniumImportRoot_1", "Model")
	local first = thing("first", "Folder", { shop })
	local second = thing("second", "Folder", {})
	local service = { GetChildren = function() return {} end }
	local function group(name, asked)
		return { serviceName = name, service = service, target = service, targetPath = { name }, payloadRootName = name, rootPaths = { { pathSegments = { name, asked }, pathOrdinals = { 1, 1 } } },
			count = 1, retainedRoots = {}, packageRoots = {} }
	end
	local transaction = { nativeHistorySuppress = true, assertOwnership = function() end }
	local import = extract("\tfunction api.finishBinaryImport(", "\tfunction api.cancelBinaryImport(", {
		api = {}, binaryImports = { fails = { transactionId = "transaction", groups = { group("first", "Shop"), group("second", "Brand") } } }, completedBinaryImports = {}, editorTransactions = { transaction = transaction },
		pruneExpiredSessions = function() end, pruneCompletedBinaryImports = function() end, assertTransactionLease = function() end, assertRequestLeaseActive = function() end, currentRequestLeaseId = function() return "lease" end,
		captureOperationCancellation = function() return 1 end, assertSessionOwnership = function() end, armSessionExpiry = function() end, beginSessionOperation = function() end, endSessionOperation = function() end,
		beginTrackedOperation = function() return {} end, setTrackedOperationPhase = function() end, finishTrackedOperation = function() end, ENGINE_MANAGED_CONTAINERS = {}, Workspace = {},
		ctx = { studioChangeGeneration = function() return 1 end }, includeManagedInstance = function() return true end, setParentForSync = function(instance, parent) instance.Parent = parent end,
		ReferenceOverlay = { assertPackageRoots = function() end, beginNativeGuard = function() return "guard" end, assertNativeGuard = function() end, finishNativeGuard = function(guard) released += if guard == "guard" then 1 else 0 end },
		SerializationService = { DeserializeInstancesAsync = function() return { first, second } end }, BridgeReferenceOverlay = {},
		BridgeEditorSync = { _undoHistory = { withSuppressed = function(suppressed, call)
			assert(suppressed)
			quiet += 1
			call()
		end } },
	}, "api.finishBinaryImport")
	local ok, problem = pcall(import, { importId = "fails" })
	assert(not ok and string.find(problem, "Studio cannot create second.Brand: it does not know the class", 1, true), tostring(problem))
	table.sort(destroyed)
	assert(table.concat(destroyed, " ") == "Shop first first second" and quiet == 1 and released == 1 and transaction.nativeGuard == nil, `{table.concat(destroyed, " ")} {quiet} {released}`)
end
