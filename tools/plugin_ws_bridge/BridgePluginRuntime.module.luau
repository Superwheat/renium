type ServiceState = {
	instances: { Instance },
	chosen: boolean?,
	nonArchivableInstances: { Instance },
	originalNonArchivableInstances: { [Instance]: boolean }?,
	nativeDebugIdBuffer: buffer?,
	classNames: { string },
	pathSegmentsByInstance: { [Instance]: { string } },
	pathOrdinalsByInstance: { [Instance]: { number } },
	debugIdByInstance: { [Instance]: string | boolean },
	instanceIdByInstance: { [Instance]: string | number | boolean },
	nativeNonArchivableIndices: { number }?,
	nativeStructureGeneration: number?,
	nativeArchivableGeneration: number?,
	nativeContentGeneration: number?,
	nativeHierarchyGeneration: number?,
	outsideReferences: { [Instance]: boolean },
	siblingOrdinalsByParent: { [Instance]: { [Instance]: number } }?,
	matchedSettingsIds: { { any } },
	matchedSettingsIdVersion: number?,
	batchCacheByKey: { [string]: string },
	batchCacheKeys: { string },
	hotPropertySchemaByClass: { [string]: { [string]: any } }?,
	classNameByIndex: { [number]: string },
	classValueByIndex: { number },
	requiresPcallByClassProperty: { [string]: { [string]: boolean } },
}

local BridgePluginRuntime = {}

-- Studio leaves instances of these out of every place and model it saves.
local NEVER_SERIALIZED_CLASSES = {
	Annotation = true,
	AudioSearchParams = true,
	DataStoreGetOptions = true,
	DataStoreIncrementOptions = true,
	DataStoreOptions = true,
	DataStoreSetOptions = true,
	ExperienceInviteOptions = true,
	Status = true,
	TouchTransmitter = true,
	WorkspaceAnnotation = true,
}

local function isNeverSerialized(instance: Instance): boolean
	return NEVER_SERIALIZED_CLASSES[instance.ClassName] == true
end

function BridgePluginRuntime.withSuppression(studioChanges, callback, params, scopeChanges)
	studioChanges.beginSuppress(nil, scopeChanges)
	local ok, result = pcall(callback, params)
	task.defer(studioChanges.endSuppress)
	if not ok then
		error(result, 0)
	end
	return result
end

-- Runs an edit of Renium's own under a tracking lease, which it takes first
-- unless an earlier run left it open, and gives back once Studio has the edit:
-- each request takes a frame of Studio. Without the lease, where Studio changed
-- something itself, nothing runs.
function BridgePluginRuntime.runEdit(studioChanges, run, params)
	local tracking = params.tracking
	local lease = if tracking.lease then studioChanges.getState(tracking.lease) else nil
	if lease ~= nil and lease.pushProofMatches ~= true then
		return { ok = true, lease = lease }
	end
	local result = BridgePluginRuntime.withSuppression(studioChanges, run, params)
	result.lease = lease
	local outcome = if result.ok and result.results then result.results[1] else nil
	if type(outcome) == "table" and outcome.lost == nil and outcome.refused == nil and #(outcome.missing or {}) == 0 then
		local released, state = pcall(studioChanges.getState, tracking.release)
		result.releaseResult = if released then state else nil
	end
	return result
end

function BridgePluginRuntime.start(context)
	local RunService = game:GetService("RunService")
	-- Published places can still be streaming when plugins start. Local files
	-- are deserialized before plugins run and do not set DataModel.IsLoaded,
	-- and some sessions never raise Loaded, so a quiet DataModel also counts.
	-- Play servers have already loaded their place and may keep creating
	-- descendants throughout the test; they must not wait for Edit to settle.
	if RunService:IsEdit() and game.PlaceId > 0 and not game:IsLoaded() then
		local settledSeconds = 3
		local lastChange = os.clock()
		local activity = game.DescendantAdded:Connect(function()
			lastChange = os.clock()
		end)
		while not game:IsLoaded() and os.clock() - lastChange < settledSeconds do
			task.wait(0.25)
		end
		activity:Disconnect()
	end
	local plugin = context.plugin
	local rootScript = context.rootScript

	local HttpService = game:GetService("HttpService")
	local EncodingService = game:GetService("EncodingService")
	local Selection = game:GetService("Selection")

	if not plugin then
		error("Renium must run as a Studio plugin")
	end

	local Config = {}
	local lifetimeConnections: { RBXScriptConnection } = {}
	local generatedRuntimeId = HttpService:GenerateGUID(false)
	if type(generatedRuntimeId) ~= "string" or generatedRuntimeId == "" then
		error("Renium could not create a bridge runtime identity")
	end
	Config.bridgeRuntimeId = generatedRuntimeId

	function Config.isPlayModeActiveForBridge(): boolean
		return not RunService:IsEdit()
	end

	function Config.getBridgeRole(): string
		if RunService:IsEdit() then
			return "edit"
		elseif RunService:IsClient() then
			return "play-client"
		end
		return "play-server"
	end

	Config.startedInPlayMode = Config.isPlayModeActiveForBridge()
	Config.bridgeRole = Config.getBridgeRole()
	Config.editorReviewUploads = {}
	local EDITOR_REVIEW_UPLOAD_TTL_SECONDS = 120
	local MAX_EDITOR_REVIEW_UPLOADS = 4
	local nextEditorReviewExpiryToken = 0

	local function pruneEditorReviewUploads()
		local now = os.clock()
		for uploadId, upload in pairs(Config.editorReviewUploads) do
			if
				type(upload) ~= "table"
				or now - (tonumber(upload.updatedAt) or 0) > EDITOR_REVIEW_UPLOAD_TTL_SECONDS
			then
				Config.editorReviewUploads[uploadId] = nil
			end
		end
	end

	local function editorReviewUploadCount(): number
		local count = 0
		for _ in pairs(Config.editorReviewUploads) do
			count += 1
		end
		return count
	end

	local function armEditorReviewUploadExpiry(uploadId: string, upload: { [any]: any })
		upload.updatedAt = os.clock()
		if upload.expiryArmed then
			return
		end
		nextEditorReviewExpiryToken += 1
		local token = nextEditorReviewExpiryToken
		upload.expiryToken = token
		upload.expiryArmed = true
		local function expireWhenIdle()
			local current = Config.editorReviewUploads[uploadId]
			if type(current) ~= "table" or current.expiryToken ~= token then
				return
			end
			local idleSeconds = os.clock() - (tonumber(current.updatedAt) or 0)
			if idleSeconds > EDITOR_REVIEW_UPLOAD_TTL_SECONDS then
				Config.editorReviewUploads[uploadId] = nil
				return
			end
			task.delay(math.max(1, EDITOR_REVIEW_UPLOAD_TTL_SECONDS - idleSeconds + 1), expireWhenIdle)
		end
		task.delay(EDITOR_REVIEW_UPLOAD_TTL_SECONDS + 1, expireWhenIdle)
	end

	function Config.getPlayerIdentity(): (string?, number?)
		if Config.bridgeRole ~= "play-client" then
			return nil, nil
		end
		local localPlayer = game:GetService("Players").LocalPlayer
		if localPlayer == nil then
			return nil, nil
		end
		return localPlayer.Name, localPlayer.UserId
	end

	local SETTINGS_PREFIX = "Renium_"
	local DEFAULT_HOST = "127.0.0.1"
	local DEFAULT_PORTS = { 8781, 8782 }
	local RECONNECT_SECONDS = 0.5
	local FAST_RECONNECT_SECONDS = 0.25
	local FAST_RECONNECT_WINDOW_SECONDS = 8.0
	local CONNECT_SESSION_TIMEOUT_SECONDS = 2.0
	local DEBUG_BRIDGE_CONNECTION = false
	local BRIDGE_VERSION = "0.8.2"
	local BRIDGE_PROTOCOL_VERSION = "compact-v5"
	local BRIDGE_BUILD_UNIX = 1798814996
	local MAX_ACTIVE_DEMAND_SERIALIZERS = 4
	local PERFORMANCE_ANSWER_SECONDS = 30
	local COMPACT_TYPE_IDS = {
		Absent = 0,
		Bool = 1,
		Number = 2,
		String = 3,
		Vector2 = 4,
		Vector3 = 5,
		UDim = 6,
		UDim2 = 7,
		Color3 = 8,
		BrickColor = 9,
		EnumItem = 10,
		CFrame = 11,
		Rect = 12,
		Font = 13,
		ColorSequence = 14,
		NumberSequence = 15,
		Ref = 16,
		ContentId = 17,
		BinaryString = 18,
		NumberRange = 19,
		PhysicalProperties = 20,
		Axes = 21,
		Faces = 22,
		Ray = 23,
	}
	-- How a value is compared with that of a new instance without encoding it.
	local FAST_COMPARE_EQUAL = 1
	local FAST_COMPARE_VECTOR2 = 2
	local FAST_COMPARE_VECTOR3 = 3
	local FAST_COMPARE_UDIM = 4
	local FAST_COMPARE_UDIM2 = 5
	local FAST_COMPARE_COLOR3 = 6
	local FAST_COMPARE_BRICKCOLOR = 7
	local FAST_COMPARE_ENUM_VALUE = 8
	local FAST_COMPARE_CFRAME = 9
	local FAST_COMPARE_RECT = 10
	local FAST_COMPARE_FONT = 11
	local FAST_COMPARE_MODES = {
		[COMPACT_TYPE_IDS.Bool] = FAST_COMPARE_EQUAL,
		[COMPACT_TYPE_IDS.Number] = FAST_COMPARE_EQUAL,
		[COMPACT_TYPE_IDS.String] = FAST_COMPARE_EQUAL,
		[COMPACT_TYPE_IDS.ContentId] = FAST_COMPARE_EQUAL,
		[COMPACT_TYPE_IDS.BinaryString] = FAST_COMPARE_EQUAL,
		[COMPACT_TYPE_IDS.Vector2] = FAST_COMPARE_VECTOR2,
		[COMPACT_TYPE_IDS.Vector3] = FAST_COMPARE_VECTOR3,
		[COMPACT_TYPE_IDS.UDim] = FAST_COMPARE_UDIM,
		[COMPACT_TYPE_IDS.UDim2] = FAST_COMPARE_UDIM2,
		[COMPACT_TYPE_IDS.Color3] = FAST_COMPARE_COLOR3,
		[COMPACT_TYPE_IDS.BrickColor] = FAST_COMPARE_BRICKCOLOR,
		[COMPACT_TYPE_IDS.EnumItem] = FAST_COMPARE_ENUM_VALUE,
		[COMPACT_TYPE_IDS.CFrame] = FAST_COMPARE_CFRAME,
		[COMPACT_TYPE_IDS.Rect] = FAST_COMPARE_RECT,
		[COMPACT_TYPE_IDS.Font] = FAST_COMPARE_FONT,
	}
	Config.LUA_SOURCE_CLASS = {
		Script = true,
		LocalScript = true,
		ModuleScript = true,
	}
	local function requireModule(parent: Instance?, name: string): any
		if parent == nil then
			error(`Renium is missing the parent of ModuleScript {name}`)
		end
		local child = parent:FindFirstChild(name)
		if child and child:IsA("ModuleScript") then
			local result = require(child)
			if type(result) == "table" then
				return result
			end
			error(`Renium module {name} must return a table`)
		end
		error(`Renium is missing ModuleScript {name}`)
	end

	local function requireChildModule(name: string): any
		return requireModule(rootScript, name)
	end

	local SettingsModule = requireChildModule("BridgeSettings")
	local StatusModule = requireChildModule("BridgeStatus")
	local UpdateModule = requireChildModule("BridgeUpdate")
	local ParallelModule = requireChildModule("BridgeParallel")
	ParallelModule.allowLongRun()
	local pause = ParallelModule.newWorkBudget(1)
	local WatchdogModule = requireChildModule("BridgeWatchdog")
	Config.watchdog = WatchdogModule.new()
	local stopWatchdogHeartbeat = Config.watchdog.startHeartbeatMonitor(RunService)
	local ChunkingModule = requireChildModule("BridgeChunking")
	local ContentModule = requireChildModule("BridgeContent")
	local ValueEqualityModule = requireChildModule("BridgeValueEquality")
	local ValueCodecModule = requireChildModule("BridgeValueCodec")
	local CODEC_VERSION = if ValueCodecModule.configureNativeNonFiniteJson(HttpService)
		then "compact-v5-schema-9"
		else "compact-v5-schema-8"
	local TransportModule = requireChildModule("BridgeTransport")
	local ConnectionModule = requireChildModule("BridgeConnection")
	local SessionLockModule = requireChildModule("BridgeSessionLock")
	local IdentityModule = requireChildModule("BridgeIdentity")
	local MaterialServiceModule = requireChildModule("BridgeMaterialService")
	local CollisionGroupsModule = requireChildModule("BridgeCollisionGroups")
	local UiModule = requireChildModule("BridgeUi")
	local PropertySchemaModule = requireChildModule("BridgePropertySchema")
	local StudioApiSchemaModule = requireChildModule("BridgeStudioApiSchema")
	local TransactionUploadModule = requireChildModule("BridgeTransactionUpload")
	local initialRuntimeSettings = SettingsModule.loadRuntimeSettings(plugin, SETTINGS_PREFIX)
	local activeExclusiveSessionGeneration = nil
	-- Nothing syncs or edits a test, so its server and client leave out what does,
	-- and every call of it does nothing there.
	local function forEditing(name: string, ...): any
		if Config.startedInPlayMode then
			return setmetatable({}, { __index = function()
				return function() end
			end })
		end
		return requireChildModule(name).create(...)
	end
	-- What only some requests need is loaded for the first of them. Before that
	-- it holds nothing it could let go.
	local function whenNeeded(name: string, ...): any
		local given = table.pack(...)
		local made
		return setmetatable({}, { __index = function(_, called)
			if made then
				return made[called]
			end
			return function(...)
				if table.find({ "release", "unwatch", "cleanup", "cancelRequestLease" }, called) and not made then
					return 0
				end
				if not made then
					local module = requireChildModule(name)
					made = if given.n > 0 then module.create(table.unpack(given, 1, given.n)) else module
				end
				return made[called](...)
			end
		end })
	end
	local editorSync
	local leases = ConnectionModule.createRequestLeases()
	local sessionLock
	local transactionExpectations = {}
	local RbxDomModule = requireChildModule("RbxDom")
	local RbxDomDatabase = RbxDomModule.database
	pause()
	local reportLiveSyncMoved
	sessionLock = SessionLockModule.create(
		Config.bridgeRuntimeId,
		BRIDGE_VERSION,
		function(details)
			reportLiveSyncMoved(details)
		end,
		not Config.startedInPlayMode
	)
	Config.hasLiveSyncLockNews = sessionLock.liveSyncNews

	local ui = UiModule.create(plugin, {
		play = Config.startedInPlayMode,
		version = BRIDGE_VERSION,
		buildUnix = BRIDGE_BUILD_UNIX,
		initiallyConnecting = initialRuntimeSettings.autoConnect,
	})
	-- The daemon's waiting status request answers at once with who holds Live
	-- Sync now; the panel says the same.
	reportLiveSyncMoved = function(details)
		if Config.studioChanges then
			Config.studioChanges.signalChange()
		end
		if Config.getBridgeSettings().notifications ~= false then
			ui.notify(
				"live-sync-moved",
				"Live Sync moved to another collaborator",
				SessionLockModule.personText(details.lost) .. " runs it now. rbx lon --take-over brings it back.",
				nil,
				nil,
				false
			)
		end
	end

	Config.bridgeHost = DEFAULT_HOST
	Config.bridgePorts = DEFAULT_PORTS
	Config.bridgeChannels = {}

	-- A play session's DataModels are copies of the Edit window's, so the ports
	-- the Edit window was on at the start of the test travel with them: a Studio
	-- redirected to another daemon's ports keeps its play server and clients on
	-- that daemon instead of the saved ports.
	local function launchBridgePorts()
		if not Config.startedInPlayMode then
			return nil
		end
		local testArgs = (game:GetService("StudioTestService") :: any):GetTestArgs()
		local launch = if type(testArgs) == "table" and type(testArgs.__renium) == "table" then testArgs.__renium else nil
		if launch ~= nil and type(launch.bridgePorts) == "table" and #launch.bridgePorts > 0 then
			return SettingsModule.parsePortsCsv(table.concat(launch.bridgePorts, ","))
		end
		local raw = game:GetAttribute("__ReniumBridgePorts")
		if type(raw) ~= "string" then
			return nil
		end
		return SettingsModule.parsePortsCsv(raw)
	end

	local ALLOWED_SERVICES = {
		Workspace = true,
		Players = true,
		Lighting = true,
		MaterialService = true,
		ReplicatedFirst = true,
		ReplicatedStorage = true,
		ServerScriptService = true,
		ServerStorage = true,
		StarterGui = true,
		StarterPack = true,
		StarterPlayer = true,
		Teams = true,
		SoundService = true,
		VoiceChatService = true,
		TextChatService = true,
		TestService = true,
		LocalizationService = true,
		VRService = true,
	}
	Config.shouldIgnoreInstance = sessionLock.isLockInstance
	local pendingStudioChangesSettingPrefix = SETTINGS_PREFIX .. "pendingStudioChanges:"
	local function pendingStudioChangesTarget(): { [string]: any }?
		-- Plugin settings are shared by every Studio DataModel. Published places have
		-- a stable identity; local files do not expose a path to plugins, so carrying
		-- an anonymous dirty marker across processes could apply it to another file.
		if game.GameId <= 0 or game.PlaceId <= 0 then
			return nil
		end
		return {
			gameId = game.GameId,
			placeId = game.PlaceId,
			setting = pendingStudioChangesSettingPrefix .. tostring(game.GameId) .. ":" .. tostring(game.PlaceId),
		}
	end
	Config.loadPendingStudioChanges = function()
		local target = pendingStudioChangesTarget()
		if target == nil then
			return nil
		end
		local stored = plugin:GetSetting(target.setting)
		if type(stored) ~= "table"
			or (stored.version ~= 3 and stored.version ~= 4)
			or type(stored.epoch) ~= "string"
			or type(stored.services) ~= "table"
		then
			if stored ~= nil then
				plugin:SetSetting(target.setting, nil)
			end
			return nil
		end
		return {
			epoch = stored.epoch,
			runtimeId = if type(stored.runtimeId) == "string" then stored.runtimeId else nil,
			services = stored.services,
		}
	end
	Config.savePendingStudioChanges = function(services, expectedEpoch)
		local target = pendingStudioChangesTarget()
		if target == nil then
			return nil
		end
		local stored = plugin:GetSetting(target.setting)
		local storedEpoch = if type(stored) == "table" and type(stored.epoch) == "string"
			then stored.epoch
			else nil
		if storedEpoch ~= nil and storedEpoch ~= expectedEpoch then
			return nil
		end
		if #services == 0 then
			if storedEpoch ~= nil and storedEpoch == expectedEpoch then
				plugin:SetSetting(target.setting, nil)
			end
			return nil
		end
		local epoch = Config.bridgeRuntimeId .. ":" .. HttpService:GenerateGUID(false)
		plugin:SetSetting(target.setting, {
			version = 4,
			epoch = epoch,
			runtimeId = Config.bridgeRuntimeId,
			services = services,
		})
		return epoch
	end
	Config.collisionGroups = CollisionGroupsModule
	Config.terrainProof = requireChildModule("BridgeTerrainProof").create(ConnectionModule.profileStep)
	Config.studioChanges = forEditing("BridgeStudioChanges", Config, ALLOWED_SERVICES)
	pause()
	local function beginEditorTransactionExpectation(transactionId: string, params: { [string]: any })
		table.clear(transactionExpectations)
		transactionExpectations[transactionId] = params
		Config.studioChanges.beginSuppress(nil, params)
	end
	local function finishEditorTransactionExpectation(transactionId: string)
		if transactionExpectations[transactionId] == nil then
			return
		end
		transactionExpectations[transactionId] = nil
		task.defer(Config.studioChanges.endSuppress)
	end
	local networkSimulation = requireChildModule("BridgeNetworkSimulation").create(function()
		return settings():GetService("NetworkSettings")
	end)
	local lentLevel = SETTINGS_PREFIX .. "lentLevel"
	if RunService:IsEdit() and plugin:GetSetting(lentLevel) == true then
		plugin:SetSetting(lentLevel, nil)
	end
	local RuntimeApi
	local renderQuality = requireChildModule("BridgeRenderQuality").create(function()
		return settings():GetService("RenderSettings")
	end, function()
		return UserSettings():GetService("UserGameSettings")
	end, Enum.QualityLevel:GetEnumItems(), if RunService:IsClient() and not RunService:IsEdit()
		then { before = RunService.RenderStepped, after = RunService.PreAnimation }
		else nil, {
		read = function()
			return plugin:GetSetting(lentLevel)
		end,
		write = function(value)
			plugin:SetSetting(lentLevel, value)
		end,
		inTest = function()
			return RuntimeApi.isPlayModeRunning()
		end,
	})
	local BridgePerformance = requireChildModule("BridgePerformance")
	local BridgePace = requireChildModule("BridgePace")
	local pace = if RunService:IsEdit() then nil else BridgePace.create()
	local endMeasurement = nil
	local function watchDrawing()
		return if RunService:IsClient() then BridgePerformance.watchDrawing(RunService, os.clock) else function() end
	end
	if RunService:IsEdit() then
		Config.studioChanges.watchChanges()
	end
	RuntimeApi = requireChildModule("BridgeRuntimeApi").create(plugin, {
		changedAt = Config.studioChanges.changedAt,
		undoStep = Config.studioChanges.undoStep,
		isSavedChange = Config.studioChanges.isSavedChange,
		networkSimulation = networkSimulation,
		renderQuality = renderQuality,
		watchDrawing = watchDrawing,
		runtimeId = Config.bridgeRuntimeId,
		bridgeRole = Config.bridgeRole,
		storedInstance = function(serviceName, settingsId, instance)
			return editorSync.storedInstance(serviceName, settingsId, instance)
		end,
		ownEdit = function(expected)
			return editorSync.ownEdit(expected)
		end,
		watchdog = Config.watchdog,
		watchdogModule = WatchdogModule,
		bridgePorts = function()
			return Config.bridgePorts
		end,
		assertSessionOwnership = function(sessionGeneration)
			-- Outside an exclusive request no generation is bound; the dispatcher
			-- already validated the request, so only the lock itself is checked.
			local expected = sessionGeneration or activeExclusiveSessionGeneration or sessionLock.capture()
			if not sessionLock.validate(expected) then
				error("Renium session ownership was lost")
			end
		end,
		expectParentChange = Config.studioChanges.expectParentChange,
		expectPropertyEvent = Config.studioChanges.expectPropertyEvent,
		beginNativeRootWindow = Config.studioChanges.beginNativeRootWindow,
		endNativeRootWindow = Config.studioChanges.endNativeRootWindow,
		expectAttributeEvent = Config.studioChanges.expectAttributeEvent,
		expectTagChange = Config.studioChanges.expectTagChange,
		cancelExpectedEvent = Config.studioChanges.cancelExpectedEvent,
		studioChangeGeneration = Config.studioChanges.editGeneration,
		describeJournalChange = Config.studioChanges.describeJournalChange,
		valuesEqual = ValueEqualityModule.valuesEqual,
		serializeValue = function(value)
			return Config.serializeEditorValue(value)
		end,
		assertRequestLeaseActive = leases.assertCurrentActive,
		lookAt = function(scope)
			return Config.looks.ui(scope)
		end,
		showLanguage = requireChildModule("BridgeLanguages").show,
		closedIn = function(screen, window)
			return Config.looks.closed(screen, window)
		end,
		copyOfPanel = function(name)
			return Config.plugins.copy(name)
		end,
	})
	if RunService:IsEdit() then
		BridgePace.watchRests(RuntimeApi.isPlayModeRunning)
	end
	Config.units = whenNeeded("BridgeUnits")
	local motion = whenNeeded("BridgeMotion", {
		followed = Config.units.followed,
		markersOf = Config.units.markersOf,
		find = function(path)
			return Config.looks.find(path)
		end,
		pathOf = RuntimeApi.pathOf,
		move = function(instance, parent)
			Config.moveQuietly(instance, parent)
		end,
	})
	local effects = whenNeeded("BridgeEffects")
	Config.looks = whenNeeded("BridgeLooks", {
		effects = effects,
		rigFaults = motion.rigFaults,
		jointFaults = whenNeeded("BridgeMachines").faults,
		followed = Config.units.followed,
		rules = whenNeeded("BridgeUiFaults"),
		screenArea = RuntimeApi.guiScreenArea,
		pathOf = RuntimeApi.pathOf,
		resolve = RuntimeApi.resolveWorldInstance,
		element = RuntimeApi.resolveGui,
		preview = RuntimeApi.previewOf,
		standIn = function(place, make)
			return Config.view.standIn(place, make)
		end,
		shapes = whenNeeded("BridgeShape", {
			find = function(path)
				return Config.looks.find(path)
			end,
			things = function(target)
				return Config.looks.things(target)
			end,
			partsOf = function(thing)
				return Config.looks.partsOf(thing)
			end,
			box = function(thing, parts)
				return Config.looks.box(thing, parts)
			end,
			pathOf = RuntimeApi.pathOf,
		}).shapes,
	})
	if RunService:IsEdit() then
		Config.looks.watch()
	end
	function Config.moveQuietly(instance, parent)
		if not RunService:IsEdit() then
			instance.Parent = parent
			return
		end
		BridgePluginRuntime.withSuppression(Config.studioChanges, function()
			Config.studioChanges.expectParentChange(instance, parent)
			instance.Parent = parent
		end)
	end
	function Config.followSounds()
		return requireChildModule("BridgeSounds").follow(RuntimeApi.pathOf)
	end
	Config.view = whenNeeded("BridgeView", {
		find = Config.looks.find,
		box = Config.looks.box,
		isPlace = Config.looks.isPlace,
		things = Config.looks.things,
		element = RuntimeApi.elementAt,
		motion = motion,
		unixMs = BridgePace.unixMillis,
		keepReal = if pace then pace.keepReal else function()
			return function() end
		end,
		sounds = Config.followSounds,
		load = Config.looks.load,
		inTheWay = Config.looks.inTheWay,
		effects = effects,
		ground = whenNeeded("BridgeWalk").ground,
		visit = whenNeeded("BridgeVisit", { all = RuntimeApi.worldInstances }),
		sight = whenNeeded("BridgeVisit").sight,
		inside = whenNeeded("BridgeVisit").inside,
		move = Config.moveQuietly,
		pathOf = RuntimeApi.pathOf,
		level = function()
			local settings = renderQuality.handle({}).settings
			return if RunService:IsEdit() then settings.edit else settings.play
		end,
		bestLevel = renderQuality.maximum,
		enlarge = function(undo, size, level)
			-- Studio drops a level that was written right before the size changes, so
			-- the level is read before the size and set after it.
			local shown = if RunService:IsEdit() then "edit" else "play"
			local own = renderQuality.handle({}).settings[shown]
			level = level or (if own > 0 then own else renderQuality.maximum)
			if shown == "play" then
				local device = if size then RuntimeApi.enlarge(undo, size) else nil
				local lent = renderQuality.whileDrawn(undo, level)
				if device then
					device.quality = lent
				end
				return device
			end
			local set = nil
			local function putBack()
				if set then
					renderQuality.putBack(set)
				end
			end
			table.insert(undo, putBack)
			local device = if size then RuntimeApi.enlarge(undo, size) else nil
			set = renderQuality.handle({ action = "set", values = { edit = level } })
			set.before.edit = own
			if device then
				table.insert(undo, putBack)
				device.quality = set
			end
			return device
		end,
		set = function(instance, property, value)
			if not RunService:IsEdit() then
				instance[property] = value
				return
			end
			BridgePluginRuntime.withSuppression(Config.studioChanges, function()
				Config.studioChanges.expectPropertyEvent(instance, property, value)
				instance[property] = value
			end)
		end,
	})
	Config.creatorApi = whenNeeded("BridgeCreatorApi", {
		assertRequestLeaseActive = leases.assertCurrentActive,
		scriptDocuments = requireChildModule("BridgeScriptDocuments"),
		withoutUndo = requireChildModule("BridgeRun").withoutUndo,
	})
	-- Roblox's version() global is available in Studio but absent from Selene's stdlib.
	-- selene: allow(undefined_variable)
	local studioVersion = version()
	local performance = BridgePerformance.create({
		stats = game:GetService("Stats"), runService = RunService,
		studioVersion = studioVersion, bridgeVersion = BRIDGE_VERSION,
		timestamp = function() return DateTime.now():ToIsoDate() end,
		unixMs = BridgePace.unixMillis,
		memoryTags = Enum.DeveloperMemoryTag:GetEnumItems(),
		trace = requireChildModule("BridgeMicroProfiler").create(function()
			return game:GetService("MicroProfilerService")
		end, os.clock, task.wait),
		encodeBuffer = function(data) return buffer.tostring(EncodingService:Base64Encode(data)) end,
		runtimeId = Config.bridgeRuntimeId, client = Config.bridgeRole == "play-client",
		serverTime = function() return workspace:GetServerTimeNow() end,
		edit = Config.bridgeRole == "edit",
		newId = function() return HttpService:GenerateGUID(false) end,
		delay = task.delay, cancel = task.cancel, spawn = task.spawn, wait = task.wait,
		-- Plugin and Roblox scripts have sources outside the place's services.
		isGame = function(source)
			local root = string.match(source, "^[^.]+")
			return root ~= "CoreGui" and root ~= "CorePackages" and game:FindFirstChild(root) ~= nil
		end,
		heapProfiler = function() return game:GetService("HeapProfilerService") end,
		scriptProfiler = function() return game:GetService("ScriptProfilerService") end,
		decode = function(text) return HttpService:JSONDecode(text) end,
		scriptMemoryKb = function()
			if Config.bridgeRole == "edit" then
				return gcinfo()
			end
			-- Plugins have a Luau heap of their own, so a runner reads the game's.
			local side = if Config.bridgeRole == "play-client" then "client" else "plugin"
			local run = RuntimeApi.executeLuau({ code = "return gcinfo()", context = side, timeoutSeconds = 1 })
			return if run.ok then run.results[1] else nil
		end,
		localPlayer = function() return game:GetService("Players").LocalPlayer end,
		pings = function()
			local Players = game:GetService("Players")
			local pings = {}
			for _, player in if Players.LocalPlayer then { Players.LocalPlayer } else Players:GetPlayers() do
				pings[player.Name] = math.round(player:GetNetworkPing() * 1000)
			end
			return pings
		end,
		viewport = function()
			local size = workspace.CurrentCamera.ViewportSize
			local settings = renderQuality.handle({}).settings
			local level = if Config.bridgeRole == "edit" then settings.edit else settings.play
			return `{size.X}x{size.Y}{if level > 0 then `, quality {level}` else ""}`
		end,
	})
	function Config.applyBridgeRuntimeSettings(runtimeSettings: { [string]: any })
		Config.studioChanges.setOptions({
			syncbackProperties = runtimeSettings.syncbackProperties,
			onlyCodeMode = runtimeSettings.onlyCodeMode,
		})
	end
	do
		local storedConflictResolution = SettingsModule.loadConflictResolution(plugin, SETTINGS_PREFIX, nil)
		if storedConflictResolution then
			Config.studioChanges.setConflictResolution(storedConflictResolution)
		end
	end

	local NO_DEFAULTS = {}
	local NO_PROPERTIES = {}
	local DEFAULT_TRANSPORT_PROPERTY_CACHE: { [string]: any } = {}
	local ENUM_VALUE_NAMES_BY_TYPE_CACHE: { [string]: any } = {}
	local CLASS_PROPERTY_SCHEMA_CACHE: { [string]: any } = {}
	local configuredExportAllProperties = plugin:GetSetting(SETTINGS_PREFIX .. "exportAllProperties")
	local EXPORT_ALL_PROPERTIES = configuredExportAllProperties == true
	local BUNDLED_PROPERTY_SCHEMAS_BY_CLASS: { [string]: { { any } } } =
		PropertySchemaModule.buildSchemasFromRbxDom(RbxDomDatabase, COMPACT_TYPE_IDS, StudioApiSchemaModule)
	local EXTERNAL_PROPERTY_SCHEMAS_BY_CLASS: { [string]: { { any } } } = BUNDLED_PROPERTY_SCHEMAS_BY_CLASS
	local EXTERNAL_PROPERTY_CANDIDATES_BY_CLASS: { [string]: { string } } =
		PropertySchemaModule.buildCandidatesFromSchemas(EXTERNAL_PROPERTY_SCHEMAS_BY_CLASS)

	Config.studioChanges.configurePropertyCandidates(EXTERNAL_PROPERTY_CANDIDATES_BY_CLASS)

	local stateByService: { [string]: ServiceState }
	local nativeStateByService: { [string]: ServiceState } = {}
	local demandSerializerGate = Instance.new("BindableEvent")
	local activeDemandSerializers = 0
	stateByService = {}
	function Config.invalidateRuntimeExportCache(serviceName: string)
		stateByService[serviceName] = nil
		local cached = nativeStateByService[serviceName]
		if cached ~= nil then
			table.clear(cached.batchCacheByKey)
			table.clear(cached.batchCacheKeys)
			cached.nativeContentGeneration = nil
		end
	end
	local editorActions = {}
	local editorActionCounter = 0
	-- The scripts that close in Studio once an editor has them, by the action
	-- that opens them there, and those that stay as nothing opened them.
	local closesOnceOpened: { [string]: Instance } = {}
	local staysOpen: { [Instance]: boolean } = setmetatable({}, { __mode = "k" }) :: any
	-- Closing a script brings another open one to the front.
	local closingScripts = 0
	local function queueEditorAction(action: { [string]: any }, closes: Instance?)
		editorActionCounter += 1
		action.id = tostring(editorActionCounter)
		editorActions[#editorActions + 1] = action
		if closes then
			closesOnceOpened[action.id] = closes
		end
		Config.newsForEditor += 1
		Config.studioChanges.signalChange()
	end

	-- Whether the script stands where files hold it.
	local function revealScript(revealed: Instance, closes: boolean?): boolean
		local pathSegments, pathOrdinals = IdentityModule.getRefPathParts(revealed)
		local serviceName = if pathSegments then tostring(pathSegments[1] or "") else ""
		if pathSegments == nil or pathOrdinals == nil or not ALLOWED_SERVICES[serviceName] then
			return false
		end
		local state = stateByService[serviceName]
		queueEditorAction({
			type = "revealScript",
			service = serviceName,
			settingsId = if state ~= nil then IdentityModule.getCachedInstanceId(state, revealed) else nil,
			pathSegments = pathSegments,
			pathOrdinals = pathOrdinals,
		}, if closes then revealed else nil)
		return true
	end

	local function openExternally(opened: Instance?)
		local documents = requireChildModule("BridgeScriptDocuments")
		for script in pairs(staysOpen) do
			if not documents.isOpen(script) then
				staysOpen[script] = nil
			end
		end
		if opened == nil then
			return
		end
		for _, script in pairs(closesOnceOpened) do
			if script == opened then
				return
			end
		end
		if not staysOpen[opened] then
			revealScript(opened, true)
		end
	end

	local function selectedScriptAction()
		local selected = Selection:Get()
		local selectedScript = nil
		for _, instance in ipairs(selected) do
			if instance:IsA("LuaSourceContainer") then
				selectedScript = instance
				break
			end
		end
		if selectedScript == nil then
			if not ui.showWidget then return end
			ui.notify(
				"reveal-script",
				"No script is selected",
				"Select a script in Studio, then run Reveal Script in Editor again.",
				nil,
				nil,
				false
			)
			ui.showWidget()
			return
		end
		if not revealScript(selectedScript) then
			if not ui.showWidget then return end
			ui.notify(
				"reveal-script",
				"Selected script is outside the synced tree",
				"Move it under a service Renium syncs, then try again.",
				nil,
				nil,
				false
			)
			ui.showWidget()
		end
	end

	local function settleEditorActions(acknowledged: any, failed: any, runtimeId: any)
		acknowledged = if type(acknowledged) == "table" then table.clone(acknowledged) else {}
		local errors = {}
		if type(failed) == "table" then
			for _, failure in ipairs(failed) do
				acknowledged[#acknowledged + 1] = failure.id
				errors[tostring(failure.id)] = tostring(failure.error)
			end
		end
		if #acknowledged > 0 then
			if type(runtimeId) ~= "string" or runtimeId ~= Config.bridgeRuntimeId then
				error("Editor action acknowledgment runtime does not match")
			end
			local acknowledgedIds = {}
			for _, id in ipairs(acknowledged) do
				acknowledgedIds[tostring(id)] = true
			end
			local kept = {}
			for _, action in ipairs(editorActions) do
				if not acknowledgedIds[action.id] then
					kept[#kept + 1] = action
					continue
				end
				local closes = closesOnceOpened[action.id]
				closesOnceOpened[action.id] = nil
				local failure = errors[action.id]
				if failure then
					if closes then
						staysOpen[closes] = true
					end
					ui.notify(
						"reveal-script",
						"No editor opened " .. table.concat(action.pathSegments or {}, "."),
						failure,
						nil,
						nil,
						false
					)
				elseif closes then
					closingScripts += 1
					task.spawn(function()
						pcall(requireChildModule("BridgeScriptDocuments").close, closes)
						task.wait()
						closingScripts -= 1
					end)
				end
			end
			editorActions = kept
		end
	end

	lifetimeConnections[#lifetimeConnections + 1] = ui.actions.reveal.Triggered:Connect(
		Config.watchdog.wrapCallback("ui.reveal", selectedScriptAction, { circuitBreaker = true })
	)

	-- Studio selects every object that undoing or redoing a waypoint restores.
	-- A Renium sync can restore hundreds, so the selection the user had is put
	-- back after Studio reacts to one of Renium's own waypoints.
	if not Config.startedInPlayMode then
		local ChangeHistoryService = game:GetService("ChangeHistoryService")
		local previousSelection: { Instance } = Selection:Get()
		local currentSelection: { Instance } = previousSelection
		local selectionChangedAt = -math.huge
		local keepSelection: { Instance }? = nil
		local keepUntil = 0
		local restoring = false
		local function sameSelection(left: { Instance }, right: { Instance }): boolean
			if #left ~= #right then
				return false
			end
			for index, instance in ipairs(left) do
				if right[index] ~= instance then
					return false
				end
			end
			return true
		end
		local function restoreSelection(selection: { Instance })
			local kept = {}
			for _, instance in ipairs(selection) do
				if instance:IsDescendantOf(game) then
					kept[#kept + 1] = instance
				end
			end
			restoring = true
			Selection:Set(kept)
			restoring = false
			currentSelection = kept
		end
		lifetimeConnections[#lifetimeConnections + 1] = Selection.SelectionChanged:Connect(
			Config.watchdog.wrapCallback("SelectionChanged", function()
				if restoring then
					return
				end
				previousSelection = currentSelection
				currentSelection = Selection:Get()
				selectionChangedAt = os.clock()
				local keep = keepSelection
				if keep ~= nil and os.clock() < keepUntil and not sameSelection(currentSelection, keep) then
					keepSelection = nil
					restoreSelection(keep)
				end
			end, { circuitBreaker = true })
		)
		local function onReniumWaypoint(name: string)
			if type(name) ~= "string" or string.sub(name, 1, 7) ~= "Renium:" then
				return
			end
			local keep = if os.clock() - selectionChangedAt < 0.25 then previousSelection else currentSelection
			keepSelection = keep
			keepUntil = os.clock() + 1
			if not sameSelection(currentSelection, keep) then
				keepSelection = nil
				restoreSelection(keep)
			end
		end
		lifetimeConnections[#lifetimeConnections + 1] = ChangeHistoryService.OnUndo:Connect(
			Config.watchdog.wrapCallback("ChangeHistory.OnUndo", onReniumWaypoint, { circuitBreaker = true })
		)
		lifetimeConnections[#lifetimeConnections + 1] = ChangeHistoryService.OnRedo:Connect(
			Config.watchdog.wrapCallback("ChangeHistory.OnRedo", onReniumWaypoint, { circuitBreaker = true })
		)
	end

	Config.bridgeConnectRequested = false
	Config.bridgeConnectedOnce = false
	Config.bridgeConnectSession = 0
	Config.bridgeConnectDeadline = 0
	Config.bridgeConnectionStatus = "Disconnected"

	local editorSyncStats = {
		lastAtUnix = 0,
		lastOk = true,
	}
	if not Config.startedInPlayMode then
		local StudioService = game:GetService("StudioService")
		lifetimeConnections[#lifetimeConnections + 1] = StudioService:GetPropertyChangedSignal("ActiveScript"):Connect(function()
			local opened = StudioService.ActiveScript
			local liveSync = editorSyncStats.liveSync
			-- Renium opens the scripts again that a sync of its own replaced.
			if
				closingScripts > 0
				or not Config.getBridgeSettings().openScriptsExternally
				or type(liveSync) ~= "table"
				or liveSync.running ~= true
				or editorSync.operationState() ~= nil
			then
				return
			end
			openExternally(opened)
		end)
	end
	local getClassPropertySchema
	local comparableDefault
	local propertyKey
	local prepareService
	local getState

	local function excludedExportRoots(serviceName: string, service: Instance): { Instance }
		local roots = {}
		if serviceName == "ServerStorage" then
			for _, child in ipairs(service:GetChildren()) do
				if sessionLock.isLockInstance(child) then
					roots[#roots + 1] = child
				end
			end
		elseif serviceName == "Players" then
			for _, child in ipairs(service:GetChildren()) do
				if child:IsA("Player") then
					roots[#roots + 1] = child
				end
			end
		end
		return roots
	end

	local function includeExportInstance(serviceName: string, instance: Instance): boolean
		if isNeverSerialized(instance) then
			return false
		end
		if serviceName == "ServerStorage" then
			return not sessionLock.isLockInstance(instance)
		end
		return serviceName ~= "Players"
			or not instance:IsA("Player") and not instance:FindFirstAncestorWhichIsA("Player")
	end
	Config.includeExportInstance = includeExportInstance
	Config.neverSerializedClasses = NEVER_SERIALIZED_CLASSES
	-- includeExportInstance for every instance under a service at once, where
	-- none of them can be a session lock or a player.
	Config.exportInclusionUnder = function(serviceName: string, service: Instance): ((Instance, string) -> boolean)?
		if serviceName == "Players" or sessionLock.holdsLock(service) then
			return nil
		end
		return function(_instance: Instance, className: string): boolean
			return NEVER_SERIALIZED_CLASSES[className] ~= true
		end
	end
	Config.profileStep = ConnectionModule.profileStep
	local nativeStructureGenerationByService: { [string]: number } = {}
	local nativeContentGenerationByService: { [string]: number } = {}
	local nativeArchivableGenerationByService: { [string]: number } = {}
	local nativeLastChangeByService: { [string]: string } = {}
	local nativeServiceNames: { [Instance]: string } = {}
	local hierarchyGeneration, hierarchyWatched = 0, false
	local exportPropertyRelevant = PropertySchemaModule.makeExportPropertyFilter(RbxDomDatabase, EXTERNAL_PROPERTY_CANDIDATES_BY_CLASS)
	for serviceName in pairs(ALLOWED_SERVICES) do
		nativeStructureGenerationByService[serviceName] = 0
		nativeContentGenerationByService[serviceName] = 0
		local service = game:GetService(serviceName)
		nativeServiceNames[service] = serviceName
	end
	Config.exportProofGeneration = function(serviceName: string): (number, string?)
		return nativeContentGenerationByService[serviceName] + (nativeArchivableGenerationByService[serviceName] or 0), nativeLastChangeByService[serviceName]
	end
	-- What a serialization writes to Archivable and takes back is no edit. The
	-- events of both can come after it.
	Config.savedArchivable = setmetatable({}, { __mode = "k" })
	local function writtenToSerialize(instance: Instance): boolean
		local state = Config.savedArchivable[instance]
		if state == "writing" or state == "restored" and not instance.Archivable then return true end
		Config.savedArchivable[instance] = nil
		return false
	end
	Config.invalidateTerrainExport = function()
		nativeContentGenerationByService.Workspace += 1
		nativeLastChangeByService.Workspace = "SmoothGrid"
	end
	-- The Terrain of a push that ends, whose proof is taken and then kept.
	local endingTerrain: { digest: string? }? = nil
	Config.captureTerrainProof = function(): string
		local ending = endingTerrain
		if ending == nil then
			return Config.terrainProof.capture()
		end
		local digest = ending.digest or Config.terrainProof.capture()
		ending.digest = digest
		return digest
	end
	local function markStructureChanged(serviceName: string, instance: Instance)
		hierarchyGeneration += 1
		local included = includeExportInstance(serviceName, instance)
		if included then
			nativeStructureGenerationByService[serviceName] += 1
			nativeContentGenerationByService[serviceName] += 1
			nativeLastChangeByService[serviceName] = "hierarchy"
		end
		return included
	end
	-- Export includes camera objects even though Live Sync deliberately ignores
	-- their edits. Its bytes therefore need a separate invalidation generation.
	-- Nothing exports a play session, and watching every property a running game
	-- writes would take part of each frame.
	if not Config.startedInPlayMode then
		hierarchyWatched = Config.studioChanges.observeExports(markStructureChanged, function(instance, propertyName)
			if typeof(instance) == "Instance" and exportPropertyRelevant(instance.ClassName, tostring(propertyName)) then
				local root = Config.studioChanges.trackedServiceRoot(instance)
				if root == nil then
					root = instance
					while root.Parent ~= nil and root.Parent ~= game do
						root = root.Parent
					end
				end
				local serviceName = nativeServiceNames[root]
				local archivable = string.lower(tostring(propertyName)) == "archivable"
				if serviceName ~= nil and includeExportInstance(serviceName, instance)
					and not (archivable and writtenToSerialize(instance)) then
					Config.studioChanges.noteExportChange(serviceName, instance, propertyName)
					nativeLastChangeByService[serviceName] = tostring(propertyName)
					if archivable then
						nativeArchivableGenerationByService[serviceName] = (nativeArchivableGenerationByService[serviceName] or 0) + 1
					else
						nativeContentGenerationByService[serviceName] += 1
						if propertyName == "Parent" or propertyName == "Name" then
							hierarchyGeneration += 1
							nativeStructureGenerationByService[serviceName] += 1
							Config.studioChanges.invalidateExportCache(serviceName)
						end
					end
				end
			end
		end, exportPropertyRelevant)
	end

	function Config.updateStatusText()
		if not ui.updateStatus then return end
		local statusState = {
			connectionStatus = Config.bridgeConnectionStatus,
			connectRequested = Config.bridgeConnectRequested,
			channels = Config.bridgeChannels,
			editorSyncStats = editorSyncStats,
			pendingEditCount = Config.studioChanges.pendingChangeCount(),
		}
		ui.updateStatus(StatusModule.view(statusState))
	end

	function Config.recordSyncCompletion()
		editorSyncStats.lastAtUnix = os.time()
		editorSyncStats.lastOk = true
		Config.updateStatusText()
	end

	local refreshMatchedSettingsIds
	local function nativeExportGeneration(serviceName: string): number
		-- ItemChanged covers ignored camera edits, but does not cover every
		-- attribute event. The tracker covers those without another listener set.
		return nativeContentGenerationByService[serviceName] + Config.studioChanges.serviceGeneration(serviceName)
			+ Config.studioChanges.tagGeneration() + Config.studioChanges.attributeGeneration(serviceName)
	end
	editorSync = forEditing("BridgeEditorSync", {
		leases = leases,
		stats = editorSyncStats,
		serializeValue = function(value)
			return Config.serializeEditorValue(value, nil)
		end,
		runtimeId = Config.bridgeRuntimeId,
		allowedServices = ALLOWED_SERVICES,
		setBulkExpectedProperties = Config.studioChanges.setBulkExpectedProperties,
		isItemChangedActive = Config.studioChanges.isItemChangedActive,
		hasBulkSideEffectObserved = Config.studioChanges.hasBulkSideEffectObserved,
		structureGeneration = function(serviceName: string): number
			return nativeStructureGenerationByService[serviceName] or 0
		end,
		-- Rises with whatever is added, removed, renamed or moved; nil where
		-- nobody watches for it.
		hierarchyGeneration = function(): number?
			return if hierarchyWatched then hierarchyGeneration else nil
		end,
		captureTerrainProof = Config.captureTerrainProof,
		savedArchivable = Config.savedArchivable,
		noteBulkExportChange = function(serviceName: string, propertyName: string, instances: { Instance }?)
			if nativeContentGenerationByService[serviceName] ~= nil then
				nativeContentGenerationByService[serviceName] += 1
				nativeLastChangeByService[serviceName] = propertyName
				Config.studioChanges.noteBulkExportChange(serviceName, propertyName, instances)
			end
		end,
		maxChangesPerRequest = 5000,
		maxInstanceEntriesPerChange = 5000,
		maxPathSegments = 128,
		maxSourceBytes = 8 * 1024 * 1024,
		luaSourceClass = Config.LUA_SOURCE_CLASS,
		identityModule = IdentityModule,
		getState = function(serviceName: string)
			return getState(serviceName)
		end,
		prepareNativeState = function(serviceName: string, chosenRoots: { Instance }?)
			if chosenRoots ~= nil then
				-- The first root is the snapshot's marker of the service.
				local instances: { Instance } = { game:GetService(serviceName) }
				for index = 2, #chosenRoots do
					instances[#instances + 1] = chosenRoots[index]
					for _, descendant in ipairs(chosenRoots[index]:GetDescendants()) do
						if includeExportInstance(serviceName, descendant) then
							instances[#instances + 1] = descendant
						end
					end
				end
				local state = prepareService(serviceName, true, instances)
				state.chosen = true
				return state
			end
			local structureGeneration = nativeStructureGenerationByService[serviceName] or 0
			local archivableGeneration = nativeArchivableGenerationByService[serviceName] or 0
			local contentGeneration = nativeExportGeneration(serviceName)
			local cached = nativeStateByService[serviceName]
			if cached ~= nil and cached.nativeStructureGeneration == structureGeneration then
				if not Config.studioChanges.isTracking(serviceName) or cached.nativeContentGeneration ~= contentGeneration then
					table.clear(cached.batchCacheByKey)
					table.clear(cached.batchCacheKeys)
				end
				-- What its instances refer to in another service may have moved.
				if (not hierarchyWatched or cached.nativeHierarchyGeneration ~= hierarchyGeneration)
					and IdentityModule.followMovedPaths(cached, cached.outsideReferences)
				then
					table.clear(cached.batchCacheByKey)
					table.clear(cached.batchCacheKeys)
				end
				cached.nativeHierarchyGeneration = hierarchyGeneration
				if cached.nativeArchivableGeneration ~= archivableGeneration then
					local nonArchivableInstances = {}
					local nonArchivableIndices = {}
					if Config.studioChanges.hasNonArchivable(serviceName) ~= false then
						for instanceIndex, instance in ipairs(cached.instances) do
							if not instance.Archivable then
								nonArchivableInstances[#nonArchivableInstances + 1] = instance
								nonArchivableIndices[#nonArchivableIndices + 1] = instanceIndex
							end
						end
					end
					cached.nonArchivableInstances = nonArchivableInstances
					cached.nativeNonArchivableIndices = nonArchivableIndices
					cached.nativeArchivableGeneration = archivableGeneration
				end
				if refreshMatchedSettingsIds(cached) then
					table.clear(cached.batchCacheByKey)
					table.clear(cached.batchCacheKeys)
				end
				cached.nativeContentGeneration = contentGeneration
				return cached
			end
			local trackedInstances = Config.studioChanges.exportInstances(serviceName)
			local state = prepareService(serviceName, true, trackedInstances)
			state.nativeStructureGeneration = structureGeneration
			state.nativeArchivableGeneration = archivableGeneration
			state.nativeContentGeneration = contentGeneration
			state.nativeHierarchyGeneration = hierarchyGeneration
			nativeStateByService[serviceName] = state
			return state
		end,
		includeExportInstance = includeExportInstance,
		nativeExportGeneration = nativeExportGeneration,
		capturePushProof = Config.studioChanges.capturePushProof,
		finishPushProofTerrain = Config.studioChanges.finishPushProofTerrain,
		forgetTerrainProof = Config.terrainProof.forget,
		beginOwnTerrainClear = Config.studioChanges.beginOwnTerrainClear,
		endOwnTerrainClear = Config.studioChanges.endOwnTerrainClear,
		getPropertySchema = function(className: string)
			return getClassPropertySchema(className) or {}
		end,
		getEnumValueNames = function(enumType: string)
			return Config.getEditorBinaryEnumValueNames(enumType)
		end,
		invalidateService = function(serviceName: string, keepStructure: boolean?)
			if keepStructure ~= true then
				Config.studioChanges.invalidateExportCache(serviceName)
			end
			Config.invalidateRuntimeExportCache(serviceName)
			nativeStateByService[serviceName] = nil
		end,
		updateStatus = Config.updateStatusText,
		getSyncOptions = function()
			return Config.getBridgeSettings()
		end,
		readRootProperties = function(serviceName: string, state: ServiceState)
			return Config.readEditorBinaryRootProperties(serviceName, state)
		end,
		assertSessionOwnership = function(generation)
			-- A plain source read runs outside the exclusive queue with no bound
			-- generation; it only needs the plugin to still own the session lock.
			local bound = activeExclusiveSessionGeneration
			if generation ~= nil and bound ~= nil and generation ~= bound then
				error("Renium session ownership was lost")
			end
			if not sessionLock.validate(generation or bound or sessionLock.capture()) then
				error("Renium session ownership was lost")
			end
		end,
		programConnected = function(program)
			return Config.programConnected(program)
		end,
		captureSessionOwnership = function()
			if not sessionLock.validate(activeExclusiveSessionGeneration) then
				error("Renium session ownership was lost")
			end
			return activeExclusiveSessionGeneration
		end,
		withSessionOwnership = function(generation, callback)
			local previous = activeExclusiveSessionGeneration
			activeExclusiveSessionGeneration = generation
			local results = table.pack(pcall(function()
				if not sessionLock.validate(generation) then
					error("Renium session ownership was lost")
				end
				return callback()
			end))
			activeExclusiveSessionGeneration = previous
			if not results[1] then
				error(results[2], 0)
			end
			return table.unpack(results, 2, results.n)
		end,
		currentSessionOwnership = sessionLock.capture,
		expectParentChange = Config.studioChanges.expectParentChange,
		expectPropertyEvent = Config.studioChanges.expectPropertyEvent,
		samplePropertyChange = Config.studioChanges.samplePropertyChange,
		noteWriting = Config.studioChanges.noteWriting,
		noteCollisionGroups = Config.studioChanges.noteCollisionGroups,
		expectAttributeEvent = Config.studioChanges.expectAttributeEvent,
		expectTagChange = Config.studioChanges.expectTagChange,
		cancelExpectedEvent = Config.studioChanges.cancelExpectedEvent,
		beginStudioChangeSuppression = Config.studioChanges.beginSuppress,
		endStudioChangeSuppression = Config.studioChanges.endSuppress,
		beginStudioChangeJournal = Config.studioChanges.beginChangeJournal,
		drainStudioChangeJournal = Config.studioChanges.drainChangeJournal,
		finishStudioChangeJournal = Config.studioChanges.finishChangeJournal,
		expireStudioChangeJournal = Config.studioChanges.expireChangeJournal,
		retireStudioChangeJournal = Config.studioChanges.retireChangeJournal,
		beginNativeImportObservations = Config.studioChanges.beginNativeImportObservations,
		finishNativeImportObservations = Config.studioChanges.finishNativeImportObservations,
		finishEditorTransactionExpectation = finishEditorTransactionExpectation,
		afterBridgeExclusiveIdle = function(callback)
			return Config.afterBridgeExclusiveIdle(callback)
		end,
		studioChangeGeneration = Config.studioChanges.editGeneration,
		isInIncomingCharacter = Config.studioChanges.isInIncomingCharacter,
		describeJournalChange = Config.studioChanges.describeJournalChange,
		isStudioChangeTracking = Config.studioChanges.isTracking,
		hasNonArchivable = Config.studioChanges.hasNonArchivable,
		attributeObservation = Config.studioChanges.attributeObservation,
	})

	refreshMatchedSettingsIds = function(state: ServiceState)
		local version = editorSync.matchedSettingsIdVersion()
		if state.matchedSettingsIdVersion == version then
			return false
		end
		local rows = {}
		if version > 0 then
			local seen = {}
			for index, instance in ipairs(state.instances) do
				local settingsId = editorSync.matchedSettingsId(instance)
				if settingsId ~= nil and not seen[settingsId] then
					seen[settingsId] = true
					rows[#rows + 1] = { index, settingsId }
				end
			end
		end
		state.matchedSettingsIds = rows
		state.matchedSettingsIdVersion = version
		return true
	end

	local function tryReadModelPivotProperty(instance: Instance, propertyName: string): (boolean, any)
		if not (instance:IsA("Model") or instance:IsA("WorldModel")) then
			return false, nil
		end
		if propertyName == "Scale" then
			return true, (instance :: any):GetScale()
		elseif propertyName == "WorldPivotData" or propertyName == "WorldPivot" then
			return true, (instance :: any).WorldPivot
		elseif propertyName == "Origin" then
			return true, (instance :: any):GetPivot()
		end
		return false, nil
	end

	local function tryRead(instance: Instance, propertyName: string): (boolean, any)
		local okModelPivot, modelPivotValue = tryReadModelPivotProperty(instance, propertyName)
		if okModelPivot then
			return true, modelPivotValue
		end
		local isMaterialOverride, materialOverride = MaterialServiceModule.readOverride(instance, propertyName)
		if isMaterialOverride then
			return true, materialOverride
		end
		local ok, value = pcall(function()
			return (instance :: any)[propertyName]
		end)
		if ok then
			return true, value
		end
		local okCustom, okRead, customValue = pcall(RbxDomModule.readProperty, instance, propertyName)
		if okCustom and okRead then
			return true, customValue
		end
		return false, value
	end

	local function physicalPropertiesComparable(value: any): { number }?
		if typeof(value) ~= "PhysicalProperties" then
			return nil
		end
		return {
			(value :: any).Density,
			(value :: any).Friction,
			(value :: any).Elasticity,
			(value :: any).FrictionWeight,
			(value :: any).ElasticityWeight,
			(value :: any).AcousticAbsorption,
		}
	end

	local function physicalPropertiesObject(value: any): any?
		local comparable = physicalPropertiesComparable(value)
		if comparable == nil then
			return nil
		end
		local encoded = ValueCodecModule.encodeComponents(table.unpack(comparable, 1, 6))
		return {
			_type = "PhysicalProperties",
			customPhysics = true,
			density = encoded[1],
			friction = encoded[2],
			elasticity = encoded[3],
			frictionWeight = encoded[4],
			elasticityWeight = encoded[5],
			acousticAbsorption = encoded[6],
		}
	end

	local function normalizeSchemaTransportValue(
		typeId: number,
		propertyName: string,
		instance: Instance,
		hasValue: boolean,
		value: any
	): (boolean, any)
		if
			hasValue
			and value == nil
			and typeId == COMPACT_TYPE_IDS.PhysicalProperties
			and propertyName == "CustomPhysicalProperties"
		then
			if instance:IsA("BasePart") then
				return true, false
			end
		end
		return hasValue, value
	end

	-- JSON carries text only; bytes that are not UTF-8 travel base64 encoded
	-- under the same shape the CLI uses for binary values in project files.
	local function serializeTransportString(value: string): any
		if utf8.len(value) ~= nil and string.find(value, "\xED[\xA0-\xBF]") == nil then
			return value
		end
		return {
			_type = "BinaryString",
			base64 = buffer.tostring(EncodingService:Base64Encode(buffer.fromstring(value))),
		}
	end
	Config.serializeTransportString = serializeTransportString

	local function serializeValue(value: any, state: ServiceState?): any
		local valueType = typeof(value)
		if valueType == "string" then
			return serializeTransportString(value)
		elseif valueType == "boolean" then
			return value
		elseif valueType == "number" then
			return ValueCodecModule.encodeNumber(value)
		elseif valueType == "Vector2" then
			local components = ValueCodecModule.encodeComponents(value.X, value.Y)
			return { _type = "Vector2", x = components[1], y = components[2] }
		elseif valueType == "Vector3" then
			local components = ValueCodecModule.encodeComponents(value.X, value.Y, value.Z)
			return { _type = "Vector3", x = components[1], y = components[2], z = components[3] }
		elseif valueType == "UDim" then
			local components = ValueCodecModule.encodeComponents(value.Scale, value.Offset)
			return { _type = "UDim", scale = components[1], offset = components[2] }
		elseif valueType == "UDim2" then
			local components =
				ValueCodecModule.encodeComponents(value.X.Scale, value.X.Offset, value.Y.Scale, value.Y.Offset)
			return {
				_type = "UDim2",
				xScale = components[1],
				xOffset = components[2],
				yScale = components[3],
				yOffset = components[4],
			}
		elseif valueType == "Color3" then
			local components = ValueCodecModule.encodeComponents(value.R, value.G, value.B)
			return { _type = "Color3", r = components[1], g = components[2], b = components[3] }
		elseif valueType == "BrickColor" then
			return { _type = "BrickColor", number = value.Number }
		elseif valueType == "NumberRange" then
			local components = ValueCodecModule.encodeComponents(value.Min, value.Max)
			return { _type = "NumberRange", min = components[1], max = components[2] }
		elseif valueType == "PhysicalProperties" then
			return physicalPropertiesObject(value)
		elseif valueType == "ColorSequence" then
			local keypoints = {}
			for i, keypoint in ipairs(value.Keypoints) do
				local components = ValueCodecModule.encodeComponents(
					keypoint.Time,
					keypoint.Value.R,
					keypoint.Value.G,
					keypoint.Value.B
				)
				keypoints[i] = {
					time = components[1],
					value = { r = components[2], g = components[3], b = components[4] },
				}
			end
			return { _type = "ColorSequence", keypoints = keypoints }
		elseif valueType == "NumberSequence" then
			local keypoints = {}
			for i, keypoint in ipairs(value.Keypoints) do
				local components = ValueCodecModule.encodeComponents(keypoint.Time, keypoint.Value, keypoint.Envelope)
				keypoints[i] = { time = components[1], value = components[2], envelope = components[3] }
			end
			return { _type = "NumberSequence", keypoints = keypoints }
		elseif valueType == "CFrame" then
			return { _type = "CFrame", components = ValueCodecModule.encodeComponents(value:GetComponents()) }
		elseif valueType == "Rect" then
			local components = ValueCodecModule.encodeComponents(value.Min.X, value.Min.Y, value.Max.X, value.Max.Y)
			return {
				_type = "Rect",
				minX = components[1],
				minY = components[2],
				maxX = components[3],
				maxY = components[4],
			}
		elseif valueType == "EnumItem" then
			-- A place file takes an item that the reflection data lacks by its number.
			local enumType = tostring(value.EnumType)
			local enum = RbxDomDatabase.Enums[enumType]
			local isKnown = enum ~= nil and enum.items[value.Name] ~= nil
			return { _type = "EnumItem", enumType = enumType, name = if isKnown then value.Name else tostring(value.Value) }
		elseif valueType == "Font" then
			return {
				_type = "Font",
				family = value.Family,
				weight = tostring(value.Weight),
				style = tostring(value.Style),
			}
		elseif valueType == "Axes" then
			local axes = {}
			if value.X then
				axes[#axes + 1] = "X"
			end
			if value.Y then
				axes[#axes + 1] = "Y"
			end
			if value.Z then
				axes[#axes + 1] = "Z"
			end
			return { _type = "Axes", axes = axes }
		elseif valueType == "Faces" then
			local faces = {}
			if value.Right then
				faces[#faces + 1] = "Right"
			end
			if value.Top then
				faces[#faces + 1] = "Top"
			end
			if value.Back then
				faces[#faces + 1] = "Back"
			end
			if value.Left then
				faces[#faces + 1] = "Left"
			end
			if value.Bottom then
				faces[#faces + 1] = "Bottom"
			end
			if value.Front then
				faces[#faces + 1] = "Front"
			end
			return { _type = "Faces", faces = faces }
		elseif valueType == "Ray" then
			local components = ValueCodecModule.encodeComponents(
				value.Origin.X,
				value.Origin.Y,
				value.Origin.Z,
				value.Direction.X,
				value.Direction.Y,
				value.Direction.Z
			)
			return {
				_type = "Ray",
				origin = { x = components[1], y = components[2], z = components[3] },
				direction = { x = components[4], y = components[5], z = components[6] },
			}
		elseif valueType == "Content" then
			return ContentModule.serialize(value)
		elseif valueType == "Instance" then
			return IdentityModule.serializeRefValue(state, value)
		end
		return nil
	end

	local function serializeContentValue(value: any): string?
		if type(value) == "string" then
			return value
		end
		if typeof(value) == "Content" then
			return ContentModule.serialize(value)
		end
		return nil
	end

	local function axesBitmask(value: any): number
		return (if value.X then 1 else 0) + (if value.Y then 2 else 0) + (if value.Z then 4 else 0)
	end

	local function facesBitmask(value: any): number
		return (if value.Right then 1 else 0)
			+ (if value.Top then 2 else 0)
			+ (if value.Back then 4 else 0)
			+ (if value.Left then 8 else 0)
			+ (if value.Bottom then 16 else 0)
			+ (if value.Front then 32 else 0)
	end

	local deepEqual = ValueEqualityModule.exactValuesEqual

	Config.serializeEditorValue = serializeValue

	local function normalizePropertyName(name: string): string
		return string.match(name, "^%s*(.-)%s*$")
	end

	propertyKey = function(name: string): string
		return string.lower(name)
	end

	local TRANSIENT_TRANSPORT_PROPERTIES: { [string]: boolean } = {
		absoluteposition = true,
		absoluterotation = true,
		absolutesize = true,
		absolutecanvassize = true,
		absolutewindowsize = true,
		absolutecontentsize = true,
		absolutecellcount = true,
		absolutecellsize = true,
		absolutepositionwrite = true,
		absolutesizewrite = true,
		arehingesdetected = true,
		channelcount = true,
		datamodelplaceversion = true,
		floormaterial = true,
		ispaused = true,
		issmooth = true,
		isspatial = true,
		lastusedmodificationmethod = true,
		localizedtext = true,
		localizationmatchedsourcetext = true,
		localizationmatchidentifier = true,
		maxextents = true,
		movedirection = true,
		movedirectioninternal = true,
		occupant = true,
		opentypefeatureserror = true,
		physicsreprrootpart = true,
		rolloffgain = true,
		rootpart = true,
		seatpart = true,
		steer = true,
		terrain = true,
		throttle = true,
		timeposition = true,
		timepositionreplicating = true,
		timepositionreplicator = true,
		resolution = true,
		walkdirection = true,
		weightcurrent = true,
		weighttarget = true,
		contenttext = true,
		textbounds = true,
		textfits = true,
		assemblyangularvelocity = true,
		assemblylinearvelocity = true,
		assemblycenterofmass = true,
		assemblymass = true,
		assemblyrootpart = true,
		centerofmass = true,
		currentcamera = true,
		currentphysicalproperties = true,
		distributedgametime = true,
		extentscframe = true,
		extentssize = true,
		isloaded = true,
		isplaying = true,
		mass = true,
		networkissleeping = true,
		playbackloudness = true,
		receiveage = true,
		rotvelocity = true,
		timelength = true,
	}

	local function shouldSkipStructuralTransportProperty(className: string, propertyName: string): boolean
		local key = propertyKey(propertyName)
		return TRANSIENT_TRANSPORT_PROPERTIES[key]
			or key == "source"
			or key == "robloxlocked"
			or key == "name"
			or key == "classname"
			or key == "parent"
			or (key == "runcontext" and className ~= "Script")
	end

	local function getDefaultTransportProperties(className: string): any
		local cached = DEFAULT_TRANSPORT_PROPERTY_CACHE[className]
		if cached ~= nil then
			if cached == NO_DEFAULTS then
				return nil
			end
			return cached
		end

		local ok, probe = pcall(Instance.new, className)
		if not ok or probe == nil then
			DEFAULT_TRANSPORT_PROPERTY_CACHE[className] = NO_DEFAULTS
			return nil
		end

		local defaults = {}
		local propertySchema = getClassPropertySchema(className) or {}
		for _, schemaEntry in ipairs(propertySchema) do
			local propertyName = schemaEntry[1]
			local typeId = schemaEntry[2]
			local got, value = tryRead(probe, propertyName)
			-- Roblox changes which collision fidelity a new mesh part holds from
			-- one Studio to the next, so a record that left it out would say
			-- another thing after an update: every capture states it.
			local alwaysStated = className == "MeshPart" and propertyName == "CollisionFidelity"
			if got and value ~= nil and not alwaysStated then
				defaults[propertyName] = comparableDefault(typeId, value)
			end
		end
		probe:Destroy()

		DEFAULT_TRANSPORT_PROPERTY_CACHE[className] = defaults
		return defaults
	end

	local function sanitizePropertySchemaEntry(className: string, rawEntry: any): { any }?
		if type(rawEntry) == "string" then
			local normalized = normalizePropertyName(rawEntry)
			if normalized == "" then
				error("Property candidate names must not be empty")
			end
			if shouldSkipStructuralTransportProperty(className, normalized) then
				return nil
			end
			return { normalized, COMPACT_TYPE_IDS.String, false }
		end
		if type(rawEntry) ~= "table" then
			error("Property candidate entries must be strings or arrays")
		end

		local rawName = rawEntry[1]
		local rawTypeId = rawEntry[2]
		if type(rawName) ~= "string" or rawName == "" then
			error("Property candidate names must be non-empty strings")
		end
		if
			type(rawTypeId) ~= "number"
			or rawTypeId ~= rawTypeId
			or rawTypeId % 1 ~= 0
			or rawTypeId < COMPACT_TYPE_IDS.Bool
			or rawTypeId > COMPACT_TYPE_IDS.Ray
		then
			error("Property candidate type IDs must be supported integers")
		end

		local normalized = normalizePropertyName(rawName)
		if normalized == "" then
			error("Property candidate names must not be empty")
		end
		if shouldSkipStructuralTransportProperty(className, normalized) then
			return nil
		end

		local rawEnumType = rawEntry[3]
		if rawEnumType ~= nil and rawEnumType ~= false and (type(rawEnumType) ~= "string" or rawEnumType == "") then
			error("Property candidate enum types must be non-empty strings")
		end
		return { normalized, rawTypeId, if type(rawEnumType) == "string" then rawEnumType else false }
	end

	local function sanitizePropertySchema(className: string, entries: { any }): { any }
		local numericEntryCount = 0
		for key in pairs(entries) do
			if type(key) ~= "number" or key < 1 or key % 1 ~= 0 then
				error("Property candidate class entries must be dense arrays")
			end
			numericEntryCount += 1
		end
		if numericEntryCount == 0 or numericEntryCount ~= #entries then
			error("Property candidate class entries must be non-empty dense arrays")
		end

		local sanitizedSchema = {}
		local seen: { [string]: boolean } = {}
		for _, rawEntry in ipairs(entries) do
			local schemaEntry = sanitizePropertySchemaEntry(className, rawEntry)
			if schemaEntry then
				local key = propertyKey(schemaEntry[1])
				if not seen[key] then
					seen[key] = true
					sanitizedSchema[#sanitizedSchema + 1] = schemaEntry
				end
			end
		end
		return sanitizedSchema
	end

	local function configurePropertyCandidates(payload: any): { [string]: any }
		if type(payload) ~= "table" then
			error("configurePropertyCandidates expects table payload")
		end

		local configuredSchemas = {}
		local configuredClassCount = 0
		local configuredPropertyCount = 0
		for className, names in pairs(payload) do
			if type(className) ~= "string" or className == "" or type(names) ~= "table" then
				error("Property candidate classes must map non-empty class names to arrays")
			end
			local sanitizedSchema = sanitizePropertySchema(className, names)
			if #sanitizedSchema > 0 then
				configuredSchemas[className] = sanitizedSchema
				configuredClassCount += 1
				configuredPropertyCount += #sanitizedSchema
			end
		end
		if configuredPropertyCount == 0 then
			error("Property candidate payload contains no usable properties")
		end

		EXTERNAL_PROPERTY_SCHEMAS_BY_CLASS =
			PropertySchemaModule.mergeSchemas(BUNDLED_PROPERTY_SCHEMAS_BY_CLASS, configuredSchemas)
		EXTERNAL_PROPERTY_CANDIDATES_BY_CLASS =
			PropertySchemaModule.buildCandidatesFromSchemas(EXTERNAL_PROPERTY_SCHEMAS_BY_CLASS)
		exportPropertyRelevant = PropertySchemaModule.makeExportPropertyFilter(RbxDomDatabase, EXTERNAL_PROPERTY_CANDIDATES_BY_CLASS)
		DEFAULT_TRANSPORT_PROPERTY_CACHE = {}
		CLASS_PROPERTY_SCHEMA_CACHE = {}
		for serviceName in pairs(stateByService) do
			stateByService[serviceName] = nil
		end

		Config.studioChanges.configurePropertyCandidates(EXTERNAL_PROPERTY_CANDIDATES_BY_CLASS)
		return { ok = true, classCount = configuredClassCount, propertyCount = configuredPropertyCount }
	end

	local function configureExportOptions(payload: any): { [string]: any }
		if type(payload) ~= "table" then
			error("setExportOptions expects an object")
		end
		for key, value in pairs(payload) do
			if key ~= "__reniumProfileStarted" then
				if key ~= "exportAllProperties" then
					error("Unknown export option " .. tostring(key))
				end
				if type(value) ~= "boolean" then
					error(key .. " must be a boolean")
				end
			end
		end
		if payload.exportAllProperties ~= nil and payload.exportAllProperties ~= EXPORT_ALL_PROPERTIES then
			EXPORT_ALL_PROPERTIES = payload.exportAllProperties
			table.clear(CLASS_PROPERTY_SCHEMA_CACHE)
			for _, serviceState in pairs(stateByService) do
				serviceState.hotPropertySchemaByClass = nil
			end
			plugin:SetSetting(SETTINGS_PREFIX .. "exportAllProperties", EXPORT_ALL_PROPERTIES)
		end
		Config.updateStatusText()
		return { exportAllProperties = EXPORT_ALL_PROPERTIES }
	end

	getClassPropertySchema = function(className: string): { { any } }?
		local cached = CLASS_PROPERTY_SCHEMA_CACHE[className]
		if cached == nil then
			local external = EXTERNAL_PROPERTY_SCHEMAS_BY_CLASS[className]
			if external ~= nil and #external > 0 then
				local ok, probe = pcall(Instance.new, className)
				if ok and probe ~= nil then
					local validated = {}
					for _, schemaEntry in ipairs(external) do
						local propertyName = schemaEntry[1]
						if not shouldSkipStructuralTransportProperty(className, propertyName) then
							local readable = tryRead(probe, propertyName)
							if readable then
								validated[#validated + 1] = { schemaEntry[1], schemaEntry[2], schemaEntry[3] }
							end
						end
					end
					probe:Destroy()
					if #validated > 0 then
						CLASS_PROPERTY_SCHEMA_CACHE[className] = validated
						cached = validated
					else
						CLASS_PROPERTY_SCHEMA_CACHE[className] = NO_PROPERTIES
						cached = NO_PROPERTIES
					end
				else
					CLASS_PROPERTY_SCHEMA_CACHE[className] = external
					cached = external
				end
			else
				CLASS_PROPERTY_SCHEMA_CACHE[className] = NO_PROPERTIES
				cached = NO_PROPERTIES
			end
		end
		if cached == nil or cached == NO_PROPERTIES then
			return nil
		end
		return cached
	end

	function Config.readEditorBinaryRootProperties(serviceName: string, state: ServiceState): { [string]: any }
		local service = game:GetService(serviceName)
		local properties = {}
		for _, schemaEntry in ipairs(getClassPropertySchema(service.ClassName) or {}) do
			local propertyName = schemaEntry[1]
			if serviceName == "Workspace" and propertyName == "CollisionGroupData" then
				continue
			end
			local okRead, value = tryRead(service, propertyName)
			if okRead then
				local serialized = serializeValue(value, state)
				if serialized ~= nil then
					properties[propertyName] = serialized
				end
			end
		end
		if serviceName == "Workspace" then
			properties.CollisionGroupData = CollisionGroupsModule.encode(CollisionGroupsModule.read())
			-- Persist the viewport role as a reference, never as an editable setting.
			-- Names and sibling ordinals cannot identify it after Studio reopens.
			properties.CurrentCamera = serializeValue(service.CurrentCamera, state)
		end
		return properties
	end

	local function enumDatabaseName(enumType: string): string
		local prefix = "Enum."
		if string.sub(enumType, 1, #prefix) == prefix then
			return string.sub(enumType, #prefix + 1)
		end
		return enumType
	end

	local function getEnumValueNames(enumType: string): any
		local cached = ENUM_VALUE_NAMES_BY_TYPE_CACHE[enumType]
		if cached ~= nil then
			return cached
		end

		local enumName = enumDatabaseName(enumType)
		local enums = type(RbxDomDatabase) == "table" and RbxDomDatabase.Enums or nil
		local enumData = type(enums) == "table" and enums[enumName] or nil
		local items = type(enumData) == "table" and enumData.items or nil

		local out = {}
		if type(items) == "table" then
			for name, value in pairs(items) do
				if type(name) == "string" and type(value) == "number" then
					out[tostring(value)] = name
				end
			end
		end
		if not next(out) then
			local okEnum, liveItems = pcall(function()
				return (Enum :: any)[enumName]:GetEnumItems()
			end)
			if okEnum and type(liveItems) == "table" then
				for _, item in ipairs(liveItems) do
					out[tostring(item.Value)] = item.Name
				end
			end
		end
		if not next(out) then
			ENUM_VALUE_NAMES_BY_TYPE_CACHE[enumType] = false
			return false
		end

		ENUM_VALUE_NAMES_BY_TYPE_CACHE[enumType] = out
		return out
	end

	Config.getEditorBinaryEnumValueNames = getEnumValueNames

	function Config.neverEncodesProperty(className: string, propertyName: string): boolean
		return className == "Texture" and propertyName == "Rotation"
	end

	function Config.getHotPropertySchema(state: ServiceState, className: string): { [string]: any }
		local cachedByClass = state.hotPropertySchemaByClass
		if cachedByClass == nil then
			cachedByClass = {}
			state.hotPropertySchemaByClass = cachedByClass
		end
		local cached = cachedByClass[className]
		if cached ~= nil then
			return cached
		end

		local defaultProperties = getDefaultTransportProperties(className) or {}
		local hotSchema = { names = {}, typeIds = {}, defaults = {}, encodeFns = {} }
		for i, schemaEntry in ipairs(getClassPropertySchema(className) or {}) do
			local propertyName, typeId = schemaEntry[1], schemaEntry[2]
			hotSchema.names[i] = propertyName
			hotSchema.typeIds[i] = typeId
			hotSchema.defaults[i] = defaultProperties[propertyName]
			hotSchema.encodeFns[i] = not Config.neverEncodesProperty(className, propertyName)
				and Config.encodeValueV5ByTypeId[typeId]
		end
		cachedByClass[className] = hotSchema
		return hotSchema
	end

	function Config.learnClassPropertyFallbacks(
		state: ServiceState,
		instance: Instance,
		className: string,
		propertyNames: { string }
	): { [string]: boolean }
		local fallbackMap = state.requiresPcallByClassProperty[className] or {}
		state.requiresPcallByClassProperty[className] = fallbackMap
		for _, propertyName in ipairs(propertyNames) do
			if not fallbackMap[propertyName] then
				local ok = pcall(function()
					return (instance :: any)[propertyName]
				end)
				if not ok then
					fallbackMap[propertyName] = true
				end
			end
		end
		return fallbackMap
	end

	function Config.internBatchString(strings: { string }, stringIds: { [string]: number }, text: string): number
		local existing = stringIds[text]
		if existing ~= nil then
			return existing
		end
		local nextId = #strings + 1
		strings[nextId] = text
		stringIds[text] = nextId
		return nextId
	end

	local function encodeComparableRefValue(state: ServiceState, instance: Instance): any
		local instanceIndex = IdentityModule.getCachedInstanceIndex(state, instance)
		if instanceIndex ~= nil then
			return instanceIndex
		end

		state.outsideReferences[instance] = true
		local pathSegments, pathOrdinals = IdentityModule.getCachedRefPathParts(state, instance)
		if pathSegments == nil or pathOrdinals == nil or #pathSegments == 0 then
			return nil
		end

		local out = table.create(#pathSegments + 3)
		out[1] = 0
		out[2] = IdentityModule.getCachedDebugId(state, instance) or false
		out[3] = pathOrdinals
		for i, segment in ipairs(pathSegments) do
			out[i + 3] = segment
		end
		return out
	end

	Config.encodeValueV5ByTypeId = {
		[COMPACT_TYPE_IDS.Bool] = function(value: any): any
			if type(value) == "boolean" then
				return value
			end
			return nil
		end,
		[COMPACT_TYPE_IDS.Number] = function(value: any): any
			return ValueCodecModule.encodeTransportNumber(value)
		end,
		[COMPACT_TYPE_IDS.String] = function(
			value: any,
			_state: ServiceState?,
			strings: { string },
			stringIds: { [string]: number }
		): any
			if type(value) == "string" then
				return Config.internBatchString(strings, stringIds, value)
			end
			return nil
		end,
		[COMPACT_TYPE_IDS.ContentId] = function(
			value: any,
			_state: ServiceState?,
			strings: { string },
			stringIds: { [string]: number }
		): any
			local serialized = serializeContentValue(value)
			if serialized then
				return Config.internBatchString(strings, stringIds, serialized)
			end
			return nil
		end,
		[COMPACT_TYPE_IDS.BinaryString] = function(
			value: any,
			_state: ServiceState?,
			strings: { string },
			stringIds: { [string]: number }
		): any
			if type(value) == "string" then
				local serialized = serializeTransportString(value)
				if type(serialized) == "table" then
					return serialized
				end
				return Config.internBatchString(strings, stringIds, serialized)
			end
			return nil
		end,
		[COMPACT_TYPE_IDS.Vector2] = function(value: any): any
			if typeof(value) == "Vector2" then
				return ValueCodecModule.encodeTransportComponents(value.X, value.Y)
			end
			return nil
		end,
		[COMPACT_TYPE_IDS.Vector3] = function(value: any): any
			if typeof(value) == "Vector3" then
				return ValueCodecModule.encodeTransportComponents(value.X, value.Y, value.Z)
			end
			return nil
		end,
		[COMPACT_TYPE_IDS.UDim] = function(value: any): any
			if typeof(value) == "UDim" then
				return ValueCodecModule.encodeTransportComponents(value.Scale, value.Offset)
			end
			return nil
		end,
		[COMPACT_TYPE_IDS.UDim2] = function(value: any): any
			if typeof(value) == "UDim2" then
				return ValueCodecModule.encodeTransportComponents(
					value.X.Scale,
					value.X.Offset,
					value.Y.Scale,
					value.Y.Offset
				)
			end
			return nil
		end,
		[COMPACT_TYPE_IDS.Color3] = function(value: any): any
			if typeof(value) == "Color3" then
				return ValueCodecModule.encodeTransportComponents(value.R, value.G, value.B)
			end
			return nil
		end,
		[COMPACT_TYPE_IDS.BrickColor] = function(value: any): any
			if typeof(value) == "BrickColor" then
				return value.Number
			end
			return nil
		end,
		[COMPACT_TYPE_IDS.NumberRange] = function(value: any): any
			if typeof(value) == "NumberRange" then
				return ValueCodecModule.encodeTransportComponents(value.Min, value.Max)
			end
			return nil
		end,
		[COMPACT_TYPE_IDS.PhysicalProperties] = function(value: any): any
			if value == false then
				return false
			end
			local comparable = physicalPropertiesComparable(value)
			return if comparable
				then ValueCodecModule.encodeTransportComponents(table.unpack(comparable, 1, 6))
				else nil
		end,
		[COMPACT_TYPE_IDS.EnumItem] = function(
			value: any,
			_state: ServiceState?,
			_strings: { string },
			_stringIds: { [string]: number }
		): any
			if typeof(value) == "EnumItem" then
				return value.Value
			end
			return nil
		end,
		[COMPACT_TYPE_IDS.CFrame] = function(value: any): any
			if typeof(value) == "CFrame" then
				return ValueCodecModule.encodeTransportComponents(value:GetComponents())
			end
			return nil
		end,
		[COMPACT_TYPE_IDS.Rect] = function(value: any): any
			if typeof(value) == "Rect" then
				return ValueCodecModule.encodeTransportComponents(value.Min.X, value.Min.Y, value.Max.X, value.Max.Y)
			end
			return nil
		end,
		[COMPACT_TYPE_IDS.Font] = function(
			value: any,
			_state: ServiceState?,
			strings: { string },
			stringIds: { [string]: number }
		): any
			if typeof(value) == "Font" then
				return {
					Config.internBatchString(strings, stringIds, value.Family),
					Config.internBatchString(strings, stringIds, tostring(value.Weight)),
					Config.internBatchString(strings, stringIds, tostring(value.Style)),
				}
			end
			return nil
		end,
		[COMPACT_TYPE_IDS.ColorSequence] = function(value: any): any
			if typeof(value) ~= "ColorSequence" then
				return nil
			end
			local keypoints = value.Keypoints
			local out = table.create(#keypoints * 4)
			local writeIndex = 1
			for _, keypoint in ipairs(keypoints) do
				local components = ValueCodecModule.encodeTransportComponents(
					keypoint.Time,
					keypoint.Value.R,
					keypoint.Value.G,
					keypoint.Value.B
				)
				out[writeIndex] = components[1]
				out[writeIndex + 1] = components[2]
				out[writeIndex + 2] = components[3]
				out[writeIndex + 3] = components[4]
				writeIndex += 4
			end
			return out
		end,
		[COMPACT_TYPE_IDS.NumberSequence] = function(value: any): any
			if typeof(value) ~= "NumberSequence" then
				return nil
			end
			local keypoints = value.Keypoints
			local out = table.create(#keypoints * 3)
			local writeIndex = 1
			for _, keypoint in ipairs(keypoints) do
				local components =
					ValueCodecModule.encodeTransportComponents(keypoint.Time, keypoint.Value, keypoint.Envelope)
				out[writeIndex] = components[1]
				out[writeIndex + 1] = components[2]
				out[writeIndex + 2] = components[3]
				writeIndex += 3
			end
			return out
		end,
		[COMPACT_TYPE_IDS.Axes] = function(value: any): any
			return if typeof(value) == "Axes" then axesBitmask(value) else nil
		end,
		[COMPACT_TYPE_IDS.Faces] = function(value: any): any
			return if typeof(value) == "Faces" then facesBitmask(value) else nil
		end,
		[COMPACT_TYPE_IDS.Ray] = function(value: any): any
			if typeof(value) ~= "Ray" then
				return nil
			end
			return ValueCodecModule.encodeTransportComponents(
				value.Origin.X,
				value.Origin.Y,
				value.Origin.Z,
				value.Direction.X,
				value.Direction.Y,
				value.Direction.Z
			)
		end,
		[COMPACT_TYPE_IDS.Ref] = function(
			value: any,
			state: ServiceState?,
			strings: { string },
			stringIds: { [string]: number }
		): any
			if typeof(value) ~= "Instance" then
				return nil
			end
			local comparable = encodeComparableRefValue(state, value)
			if comparable == nil then
				return nil
			end
			if type(comparable) == "number" then
				return comparable
			end
			local out = table.create(#comparable)
			out[1] = 0
			out[2] = if type(comparable[2]) == "string"
				then Config.internBatchString(strings, stringIds, comparable[2])
				else false
			out[3] = comparable[3]
			for i = 4, #comparable do
				out[i] = Config.internBatchString(strings, stringIds, comparable[i])
			end
			return out
		end,
	}

	-- The value of a new instance, as the values of others are compared with it.
	comparableDefault = function(typeId: number, value: any): any
		if typeId == COMPACT_TYPE_IDS.String or typeId == COMPACT_TYPE_IDS.BinaryString then
			return if type(value) == "string" then value else nil
		elseif typeId == COMPACT_TYPE_IDS.ContentId then
			return serializeContentValue(value)
		elseif typeId == COMPACT_TYPE_IDS.Font then
			return if typeof(value) == "Font" then { value.Family, tostring(value.Weight), tostring(value.Style) } else nil
		elseif typeId == COMPACT_TYPE_IDS.Ref then
			return nil
		end
		local encode = Config.encodeValueV5ByTypeId[typeId]
		return if encode then encode(value) else nil
	end

	local function compactPropertyMask(maskWords: { number }, maskWordCount: number): any
		if maskWordCount == 1 then
			return maskWords[1]
		end
		local denseMask = table.create(maskWordCount)
		for index = 1, maskWordCount do
			denseMask[index] = maskWords[index] or 0
		end
		return denseMask
	end

	-- What one instance holds of the properties of `hotSchema`: a mask of those that follow, and their values.
	-- `fallbackMap` names the properties that reading throws for.
	function Config.buildCompactV5Exporter(
		className: string,
		hotSchema: { [string]: any },
		includeDefaults: boolean?,
		fallbackMap: { [string]: boolean }?
	)
		local propertyCount = hotSchema.count
		local propertyNames = hotSchema.names
		local typeIds = hotSchema.typeIds
		local defaults = hotSchema.defaults
		local encodeFns = hotSchema.encodeFns
		local nativeRefs = hotSchema.nativeRefs
		local nativeRefReadIndices = hotSchema.nativeRefReadIndices
		local comparesDefaults = not EXPORT_ALL_PROPERTIES and not includeDefaults

		return function(
			state: ServiceState,
			instance: Instance,
			instanceIndex: number,
			strings: { string },
			stringIds: { [string]: number }
		): (any, { any }?)
			local maskWords = nil
			local maskWordCount = 0
			local valuesOut = nil
			local valueWriteIndex = 0

			for i = 1, propertyCount do
				local propertyName = propertyNames[i]
				local readIndices = nativeRefReadIndices[i]
				local value = nil
				local hasValue = false
				if not readIndices or Config.nativeRefSelectionContains(readIndices, instanceIndex) then
					if fallbackMap and fallbackMap[propertyName] then
						local got, safeValue = tryRead(instance, propertyName)
						if got then
							value = safeValue
							hasValue = true
						end
					else
						value = (instance :: any)[propertyName]
						hasValue = true
					end
				end
				if propertyName == "Archivable" and state.originalNonArchivableInstances[instance] then
					value = false
					hasValue = true
				end
				if includeDefaults and not hasValue then
					error(`Failed to read {className}.{propertyName} during package preflight`)
				end
				if propertyName == "CustomPhysicalProperties" then
					hasValue, value =
						normalizeSchemaTransportValue(typeIds[i], propertyName, instance, hasValue, value)
				end
				-- The native capture holds the references within it.
				if
					nativeRefs[i]
					and not readIndices
					and typeof(value) == "Instance"
					and value ~= state.instances[1]
					and not state.chosen
					and value:IsDescendantOf(state.instances[1])
				then
					hasValue = false
				end

				if hasValue and value ~= nil then
					local encodeFn = encodeFns[i]
					local encoded = nil
					local isDefault = false
					local default = defaults[i]
					if comparesDefaults and default ~= nil and encodeFn then
						local compareMode = FAST_COMPARE_MODES[typeIds[i]]
						if compareMode == FAST_COMPARE_EQUAL then
							isDefault = value == default
						elseif compareMode == FAST_COMPARE_VECTOR2 then
							isDefault = value.X == default[1] and value.Y == default[2]
						elseif compareMode == FAST_COMPARE_VECTOR3 then
							isDefault = value.X == default[1] and value.Y == default[2] and value.Z == default[3]
						elseif compareMode == FAST_COMPARE_UDIM then
							isDefault = value.Scale == default[1] and value.Offset == default[2]
						elseif compareMode == FAST_COMPARE_UDIM2 then
							isDefault = value.X.Scale == default[1]
								and value.X.Offset == default[2]
								and value.Y.Scale == default[3]
								and value.Y.Offset == default[4]
						elseif compareMode == FAST_COMPARE_COLOR3 then
							isDefault = value.R == default[1] and value.G == default[2] and value.B == default[3]
						elseif compareMode == FAST_COMPARE_BRICKCOLOR then
							isDefault = value.Number == default
						elseif compareMode == FAST_COMPARE_ENUM_VALUE then
							isDefault = value.Value == default
						elseif compareMode == FAST_COMPARE_CFRAME then
							local c0, c1, c2, c3, c4, c5, c6, c7, c8, c9, c10, c11 = value:GetComponents()
							isDefault = c0 == default[1]
								and c1 == default[2]
								and c2 == default[3]
								and c3 == default[4]
								and c4 == default[5]
								and c5 == default[6]
								and c6 == default[7]
								and c7 == default[8]
								and c8 == default[9]
								and c9 == default[10]
								and c10 == default[11]
								and c11 == default[12]
						elseif compareMode == FAST_COMPARE_RECT then
							isDefault = value.Min.X == default[1]
								and value.Min.Y == default[2]
								and value.Max.X == default[3]
								and value.Max.Y == default[4]
						elseif compareMode == FAST_COMPARE_FONT then
							isDefault = value.Family == default[1]
								and tostring(value.Weight) == default[2]
								and tostring(value.Style) == default[3]
						else
							encoded = encodeFn(value, state, strings, stringIds)
							isDefault = deepEqual(encoded, default)
						end
					end
					if encoded == nil and encodeFn and not isDefault then
						encoded = encodeFn(value, state, strings, stringIds)
					end
					if encoded == nil and includeDefaults then
						error(`Failed to encode {className}.{propertyName} during package preflight`)
					end
					if encoded ~= nil and not isDefault then
						if maskWords == nil then
							maskWords = table.create(math.ceil(propertyCount / 31))
							valuesOut = table.create(math.min(8, propertyCount))
						end
						local wordIndex = math.floor((i - 1) / 31) + 1
						maskWords[wordIndex] = bit32.bor(maskWords[wordIndex] or 0, bit32.lshift(1, (i - 1) % 31))
						maskWordCount = wordIndex
						valueWriteIndex += 1
						valuesOut[valueWriteIndex] = encoded
					end
				end
			end

			return if maskWords then compactPropertyMask(maskWords, maskWordCount) else nil, valuesOut
		end
	end

	function Config.acquireDemandSerializerSlot()
		while activeDemandSerializers >= MAX_ACTIVE_DEMAND_SERIALIZERS do
			demandSerializerGate.Event:Wait()
		end
		activeDemandSerializers += 1
	end

	function Config.releaseDemandSerializerSlot()
		if activeDemandSerializers > 0 then
			activeDemandSerializers -= 1
		end
		demandSerializerGate:Fire()
	end

	-- The instances of a service as they stand. A native export tells each by its place among them, which
	-- `givenInstances` may hold already; an edit looks them up by it.
	prepareService = function(serviceName: string, nativeExport: boolean?, givenInstances: { Instance }?): ServiceState
		local yieldForBudget = if nativeExport
			then ParallelModule.newRequestBudget()
			else ParallelModule.newWorkBudget()
		if not ALLOWED_SERVICES[serviceName] then
			error("Unsupported service: " .. tostring(serviceName))
		end
		local service = game:GetService(serviceName)
		local generation = Config.studioChanges.serviceGeneration(serviceName)
		local given = givenInstances ~= nil and givenInstances[1] == service
		local descendants = if given then givenInstances else service:GetDescendants()
		if not given then
			local excludedRoots = excludedExportRoots(serviceName, service)
			local descendantCount = #descendants
			local includedCount = 0
			if #excludedRoots == 0 then
				for index = 1, descendantCount do
					yieldForBudget()
					local instance = descendants[index]
					if not isNeverSerialized(instance) then
						includedCount += 1
						descendants[includedCount] = instance
					end
				end
			else
				local excludedByInstance = {}
				for _, root in ipairs(excludedRoots) do
					yieldForBudget()
					excludedByInstance[root] = true
				end
				for index = 1, descendantCount do
					yieldForBudget()
					local instance = descendants[index]
					local excluded = excludedByInstance[instance] == true
						or excludedByInstance[instance.Parent] == true
					if excluded then
						excludedByInstance[instance] = true
					elseif not isNeverSerialized(instance) then
						includedCount += 1
						descendants[includedCount] = instance
					end
				end
			end
			for index = includedCount + 1, descendantCount do
				yieldForBudget()
				descendants[index] = nil
			end
		end
		local instances = table.create(#descendants + 1)
		local classNames = { service.ClassName }
		local classNameByIndex = table.create(#descendants + 1)
		local seenClasses = { [service.ClassName] = true }
		local instanceIdByInstance: { [Instance]: string | number | boolean } = { [service] = 1 }
		local nonArchivableInstances = {}
		local nonArchivableIndices = {}
		-- To know it of a service may take a walk through all of it.
		local descendantsAreArchivable = not nativeExport
			or #descendants > 1024 and Config.studioChanges.hasNonArchivable(serviceName) == false
		local instanceCount = 1
		instances[1] = service
		classNameByIndex[1] = service.ClassName
		if not service.Archivable then
			nonArchivableInstances[1] = service
			nonArchivableIndices[1] = 1
		end

		for descendantIndex = if given then 2 else 1, #descendants do
			if not nativeExport or descendantIndex % 1024 == 0 then
				yieldForBudget()
			end
			local instance = descendants[descendantIndex]
			instanceCount += 1
			instances[instanceCount] = instance
			if not nativeExport then
				instanceIdByInstance[instance] = instanceCount
			end
			local className = instance.ClassName
			if not seenClasses[className] then
				seenClasses[className] = true
				classNames[#classNames + 1] = className
			end
			classNameByIndex[instanceCount] = className
			if not descendantsAreArchivable and not instance.Archivable then
				nonArchivableInstances[#nonArchivableInstances + 1] = instance
				nonArchivableIndices[#nonArchivableIndices + 1] = instanceCount
			end
		end

		local state: ServiceState = {
			instances = instances,
			nonArchivableInstances = nonArchivableInstances,
			nativeDebugIdBuffer = nil,
			classNames = classNames,
			pathSegmentsByInstance = { [service] = { serviceName } },
			pathOrdinalsByInstance = { [service] = { 1 } },
			debugIdByInstance = {},
			instanceIdByInstance = instanceIdByInstance,
			classNameByIndex = classNameByIndex,
			nativeNonArchivableIndices = nonArchivableIndices,
			nativeStructureGeneration = nil,
			nativeArchivableGeneration = nil,
			outsideReferences = {},
			siblingOrdinalsByParent = nil,
			matchedSettingsIds = {},
			matchedSettingsIdVersion = nil,
			batchCacheByKey = {},
			batchCacheKeys = {},
			hotPropertySchemaByClass = nil,
			requiresPcallByClassProperty = {},
		}
		refreshMatchedSettingsIds(state)
		if not nativeExport then
			if Config.studioChanges.serviceGeneration(serviceName) ~= generation then
				error(`Studio changed {serviceName} while preparing the export; retry the sync`)
			end
			stateByService[serviceName] = state
		end
		return state
	end

	function Config.placeFacts(): string
		local Players = game:GetService("Players")
		local streaming = if workspace.StreamingEnabled then "on" else "off"
		local spawns = if Players.CharacterAutoLoads then "" else "; CharacterAutoLoads off"
		return `streaming {streaming}; max players {Players.MaxPlayers}{spawns}`
	end

	function Config.getBridgeInfo(): { [string]: any }
		local playerName, playerUserId = Config.getPlayerIdentity()
		local testArgs = if Config.startedInPlayMode
			then (game:GetService("StudioTestService") :: any):GetTestArgs()
			else nil
		local launch = if type(testArgs) == "table" and type(testArgs.__renium) == "table"
			then testArgs.__renium
			else nil
		return {
			runtimeId = Config.bridgeRuntimeId,
			launchNonce = if launch then launch.nonce else game:GetAttribute("__ReniumLaunchNonce"),
			launchEditRuntimeId = if launch then launch.editRuntimeId else game:GetAttribute("__ReniumEditRuntimeId"),
			launchPlaceName = if launch then launch.placeName else nil,
			playerName = playerName,
			playerUserId = playerUserId,
			placeId = game.PlaceId,
			gameId = game.GameId,
			placeName = game.Name,
			teamCreate = if RunService:IsEdit() then #game:GetService("Players"):GetPlayers() > 0 else nil,
			placeFacts = if Config.bridgeRole == "edit" then Config.placeFacts() else nil,
			bridgeVersion = BRIDGE_VERSION,
			bridgeBuildUnix = BRIDGE_BUILD_UNIX,
			protocolVersion = BRIDGE_PROTOCOL_VERSION,
			codecVersion = CODEC_VERSION,
			bridgeRole = Config.bridgeRole,
			exportAllProperties = EXPORT_ALL_PROPERTIES,
			bulkPropertyPatch = true,
			manyAtOnce = true,
			countsCreated = true,
			overlaysTogether = true,
		}
	end

	getState = function(serviceName: string): ServiceState
		return stateByService[serviceName] or prepareService(serviceName)
	end

	function Config.nativeRefSelectionContains(selection, instanceIndex: number): boolean
		local offset = selection.offset
		local candidate = selection.candidate
		local packed = selection.packed
		local length = buffer.len(packed)
		while candidate and candidate < instanceIndex do
			offset += 3
			if offset < length then
				candidate = buffer.readu8(packed, offset)
					+ bit32.lshift(buffer.readu8(packed, offset + 1), 8)
					+ bit32.lshift(buffer.readu8(packed, offset + 2), 16)
			else
				candidate = nil
			end
		end
		selection.offset = offset
		selection.candidate = candidate
		return candidate == instanceIndex
	end

	local function readPackedInstanceIndex(packed: buffer, offset: number): number
		return buffer.readu8(packed, offset)
			+ bit32.lshift(buffer.readu8(packed, offset + 1), 8)
			+ bit32.lshift(buffer.readu8(packed, offset + 2), 16)
	end

	local function decodeNativeRefSelection(rawSelection: { [string]: any }): any
		local packed = EncodingService:Base64Decode(buffer.fromstring(rawSelection.packed))
		local count = tonumber(rawSelection.count)
		if not count or count < 1 or count % 1 ~= 0 or buffer.len(packed) ~= count * 3 then
			error("Invalid native reference selection")
		end
		local indices = table.create(count)
		for index = 1, count do
			indices[index] = readPackedInstanceIndex(packed, (index - 1) * 3)
		end
		return {
			packed = packed,
			offset = 0,
			candidate = indices[1],
			indices = indices,
		}
	end

	-- The properties of a class that are asked for: each by its name, and a reference also by `true`, where
	-- the native capture holds those within it, or by the places of the instances it is wanted of.
	function Config.getNativeOverlayHotSchema(state: ServiceState, className: string, asked: { any }?): { [string]: any }
		local source = Config.getHotPropertySchema(state, className)
		local askedByName = {}
		for _, entry in ipairs(asked or {}) do
			if type(entry) == "string" then
				askedByName[entry] = {}
			elseif type(entry[2]) == "table" then
				askedByName[entry[1]] = { nativeRef = true, places = decodeNativeRefSelection(entry[2]) }
			else
				askedByName[entry[1]] = { nativeRef = true }
			end
		end
		local out = {
			count = 0,
			names = {},
			typeIds = {},
			defaults = {},
			encodeFns = {},
			nativeRefs = {},
			nativeRefReadIndices = {},
			nativeRefCandidateIndices = {},
			nativeRefSelectionOnly = true,
		}
		local candidates = {}
		for sourceIndex, propertyName in ipairs(source.names) do
			local entry = askedByName[propertyName]
			if entry then
				out.count += 1
				local index = out.count
				out.names[index] = propertyName
				out.typeIds[index] = source.typeIds[sourceIndex]
				out.defaults[index] = source.defaults[sourceIndex]
				out.encodeFns[index] = source.encodeFns[sourceIndex]
				out.nativeRefs[index] = entry.nativeRef or false
				out.nativeRefReadIndices[index] = entry.places or false
				if entry.places then
					for _, instanceIndex in ipairs(entry.places.indices) do
						candidates[instanceIndex] = true
					end
				else
					out.nativeRefSelectionOnly = false
				end
			end
		end
		for instanceIndex in pairs(candidates) do
			table.insert(out.nativeRefCandidateIndices, instanceIndex)
		end
		table.sort(out.nativeRefCandidateIndices)
		return out
	end

	-- What the plugin adds to a native capture of a service, as JSON: the asked properties of its instances
	-- where they differ from those of a new one, and with `withIds` the ids of all.
	function Config.getNativeOverlay(
		serviceName: string,
		state: ServiceState,
		propertiesByClass: { [string]: { any } },
		propertiesKey: string,
		variant: string,
		withIds: boolean
	): (string, number)
		if refreshMatchedSettingsIds(state) then
			table.clear(state.batchCacheByKey)
			table.clear(state.batchCacheKeys)
		end
		local key = `{propertiesKey}:{variant}:{withIds}`
		local cachedPayload = state.batchCacheByKey[key]
		if cachedPayload then
			return cachedPayload, 0
		end

		local observeWait = nil
		local requestBudget = ParallelModule.newRequestBudget()
		local function yieldForBudget()
			return requestBudget(observeWait)
		end
		local instances = state.instances
		local total = #instances

		local function buildPayload(): { [string]: any }
			local strings = table.create(math.min(total * 2, 65536))
			local stringIds = {}
			local groups = {}
			local exporters = {}
			local chosenOnly = true
			for classIndex, className in ipairs(state.classNames) do
				yieldForBudget()
				local hotSchema = Config.getNativeOverlayHotSchema(state, className, propertiesByClass[className])
				if hotSchema.count > 0 then
					chosenOnly = chosenOnly and hotSchema.nativeRefSelectionOnly
					local exportValues, rows = nil, nil
					exporters[className] = {
						places = hotSchema.nativeRefCandidateIndices,
						export = function(index: number)
							local instance = instances[index]
							if exportValues == nil then
								local fallbacks = Config.learnClassPropertyFallbacks(state, instance, className, hotSchema.names)
								exportValues = Config.buildCompactV5Exporter(
									className,
									hotSchema,
									variant == "package-preflight-defaults",
									if next(fallbacks) then fallbacks else nil
								)
							end
							local mask, values = exportValues(state, instance, index, strings, stringIds)
							if mask then
								if rows == nil then
									rows = {}
									groups[#groups + 1] = { classIndex - 1, rows }
								end
								rows[#rows + 1] = { index, false, mask, values }
							end
						end,
					}
				end
			end
			if withIds and state.nativeDebugIdBuffer == nil then
				local ids = table.create(total)
				for index, instance in ipairs(instances) do
					if index % 1024 == 0 then
						yieldForBudget()
					end
					ids[index] = instance:GetDebugId(32)
				end
				state.nativeDebugIdBuffer = buffer.fromstring(table.concat(ids, "\0"))
			end
			if chosenOnly then
				for className, exporter in pairs(exporters) do
					for _, index in ipairs(exporter.places) do
						yieldForBudget()
						if state.classNameByIndex[index] ~= className then
							error("Native reference candidate class mismatch")
						end
						exporter.export(index)
					end
				end
			else
				for index, className in ipairs(state.classNameByIndex) do
					yieldForBudget()
					local exporter = exporters[className]
					if exporter then
						exporter.export(index)
					end
				end
			end
			local ids = if withIds then state.nativeDebugIdBuffer else nil
			return {
				format = "native-overlay-v3",
				codecVersion = CODEC_VERSION,
				total = total,
				strings = strings,
				debugIdBuffer = ids,
				debugIdEncoding = if ids then "nul-text-v1" else nil,
				debugIdBufferBytes = if ids then buffer.len(ids) else 0,
				settingsIds = if withIds and #state.matchedSettingsIds > 0 then state.matchedSettingsIds else nil,
				items = groups,
			}
		end

		local acquired = false
		local ok, payload = xpcall(function()
			local slotStarted = os.clock()
			Config.acquireDemandSerializerSlot()
			ConnectionModule.profileStep(`{serviceName}: wait for overlay worker`, slotStarted)
			acquired = true
			local buildStarted = os.clock()
			local finishWork
			observeWait, finishWork = ConnectionModule.profileWaitObserver(
				`{serviceName}: overlay scheduler yield`, `{serviceName}: overlay row computation`)
			-- The targets of its references often stand side by side.
			state.siblingOrdinalsByParent = {}
			local built = buildPayload()
			if finishWork then
				finishWork()
			end
			ConnectionModule.profileStep(`{serviceName}: build overlay rows`, buildStarted, { instances = total })
			return built
		end, debug.traceback)
		state.siblingOrdinalsByParent = nil
		if acquired then
			Config.releaseDemandSerializerSlot()
		end
		if not ok then
			error(payload, 0)
		end
		local encodeStarted = os.clock()
		local encoded, encodeMs = ChunkingModule.jsonEncodeTimed(payload)
		ConnectionModule.profileStep(`{serviceName}: encode overlay JSON`, encodeStarted, { bytes = #encoded })

		state.batchCacheByKey[key] = encoded
		table.insert(state.batchCacheKeys, key)
		if #state.batchCacheKeys > 256 then
			state.batchCacheByKey[table.remove(state.batchCacheKeys, 1)] = nil
		end
		return encoded, encodeMs
	end

	local function hashBatchPayload(encoded: string): (string, number)
		local started = os.clock()
		local hash = buffer.tostring(
			EncodingService:Base64Encode(
				EncodingService:ComputeBufferHash(buffer.fromstring(encoded), Enum.HashAlgorithm.Blake3)
			)
		)
		return hash, (os.clock() - started) * 1000
	end

	local function tryCompressBatchPayload(encoded: string, maxLen: number, encodeMs: number): { [string]: any }?
		local started = os.clock()
		local ok, compressedText = pcall(function()
			local compressed = EncodingService:CompressBuffer(
				buffer.fromstring(encoded),
				Enum.CompressionAlgorithm.Zstd,
				1
			)
			return buffer.tostring(EncodingService:Base64Encode(compressed))
		end)
		local compressionMs = (os.clock() - started) * 1000
		ConnectionModule.profileStep("compress overlay payload", started, { bytes = #encoded })
		if not ok or type(compressedText) ~= "string" or #compressedText >= #encoded or #compressedText > maxLen then
			return nil
		end
		return {
			start = 1,
			nextStart = #compressedText + 1,
			total = #compressedText,
			chunk = compressedText,
			pluginEncodeMs = encodeMs + compressionMs,
			compression = "zstd-base64-v1",
			uncompressedBytes = #encoded,
		}
	end

	function Config.getNativeOverlayChunk(
		encoded: string,
		encodeMs: number,
		chunkStart: number?,
		maxLen: number?,
		knownPayloadHash: string?
	): { [string]: any }
		local payloadHash, hashMs = hashBatchPayload(encoded)
		encodeMs += hashMs
		local result
		if payloadHash == knownPayloadHash then
			result = { start = 1, nextStart = 1, total = #encoded, chunk = "", pluginEncodeMs = encodeMs }
		elseif math.floor(tonumber(chunkStart) or 1) <= 1 then
			result = tryCompressBatchPayload(
				encoded,
				math.clamp(math.floor(tonumber(maxLen) or 2000), 1, 8 * 1024 * 1024),
				encodeMs
			)
		end
		result = result or ChunkingModule.chunkEncodedString(encoded, chunkStart, maxLen, encodeMs)
		result.payloadHash = payloadHash
		result.payloadCacheHit = payloadHash == knownPayloadHash
		return result
	end

	Config.bridgeMethodHandlers = {}

	Config.bridgeMethodHandlers.getBridgeInfo = function()
		return Config.getBridgeInfo()
	end

	Config.bridgeMethodHandlers.redirectBridgePorts = function(params)
		local list = {}
		for _, value in ipairs(if type(params) == "table" then params.ports or {} else {}) do
			list[#list + 1] = tostring(value)
		end
		if #list ~= 2 then
			return { ok = false, error = "redirectBridgePorts needs exactly two ports" }
		end
		task.defer(function()
			Config.redirectBridgePorts(list)
		end)
		return { ok = true, ports = list }
	end
	local function cancelRequestLeaseResources(leaseId: string)
		Config.studioChanges.cancelWait(leaseId)
		local active = leases.cancel(leaseId)
		editorSync.cancelRequestLease(leaseId)
		local cancelledUploads = Config.editorTransactionUploads.cancelLease(leaseId)
		local cancelledJobs = Config.creatorApi.cancelRequestLease(leaseId)
		local cameras = Config.view.release(leaseId)
		Config.afterBridgeExclusiveIdle(function()
			local result = editorSync.finishRequestLeaseCancellation(leaseId)
			for _, transactionId in ipairs(if result then result.transactionIds else {}) do
				transactionExpectations[transactionId] = nil
			end
		end)
		return active, cancelledUploads, cancelledJobs, cameras
	end
	Config.bridgeMethodHandlers.cancelRequestLease = function(p)
		local leaseId = p.leaseId
		if type(leaseId) ~= "string" or leaseId == "" or #leaseId > 128 then
			error("Invalid request lease id")
		end
		local bridgeResult = Config.cancelBridgeRequestLease(leaseId)
		local active, cancelledUploads, cancelledJobs, cameras = cancelRequestLeaseResources(leaseId)
		return {
			ok = true,
			active = bridgeResult.active or active,
			queued = bridgeResult.queued,
			uploads = cancelledUploads,
			creatorJobs = cancelledJobs,
			cameras = cameras,
		}
	end
	Config.bridgeMethodHandlers.setUpdateStatus = function(p)
		local version = p.latestVersion
		local available = not Config.startedInPlayMode
			and plugin:GetSetting(SETTINGS_PREFIX .. "notifications") ~= false
			and UpdateModule.isNewer(version, BRIDGE_VERSION)
		if available then
			ui.notify(
				"update-" .. version,
				`Renium {version} is available`,
				"Update the editor extension and Studio plugin together.",
				"Update",
				function()
					queueEditorAction({ type = "installUpdate", version = version })
				end,
				true
			)
		end
		return { ok = true, available = available }
	end

	Config.bridgeMethodHandlers.configurePropertyCandidates = function(p)
		return configurePropertyCandidates(p.classes)
	end

	Config.bridgeMethodHandlers.setExportOptions = configureExportOptions

	Config.bridgeMethodHandlers.beginEditorPushReview = function(p)
		pruneEditorReviewUploads()
		local uploadId = tostring(p.uploadId or "")
		local totalChunks = tonumber(p.totalChunks)
		local changeCount = tonumber(p.changeCount)
		local changesThreshold = tonumber(p.changesThreshold)
		local rowCount = tonumber(p.rowCount)
		if uploadId == "" or not totalChunks or totalChunks < 1 or totalChunks > 4096 or totalChunks % 1 ~= 0 then
			error("Invalid editor review upload")
		end
		if not changeCount or changeCount < 0 or changeCount % 1 ~= 0 then
			error("Invalid editor review change count")
		end
		if changesThreshold and (changesThreshold < 0 or changesThreshold % 1 ~= 0) then
			error("Invalid editor review change threshold")
		end
		if not rowCount or rowCount < 1 or rowCount % 1 ~= 0 then
			error("Invalid editor review row count")
		end
		if not Config.editorReviewUploads[uploadId] and editorReviewUploadCount() >= MAX_EDITOR_REVIEW_UPLOADS then
			error("Too many active editor review uploads")
		end
		Config.editorReviewUploads[uploadId] = {
			changeCount = changeCount,
			changesThreshold = changesThreshold,
			report = p.report == true,
			unlisted = p.unlisted,
			rowCount = rowCount,
			totalChunks = totalChunks,
			chunks = table.create(totalChunks),
			receivedChunks = 0,
			receivedRows = 0,
			updatedAt = os.clock(),
		}
		armEditorReviewUploadExpiry(uploadId, Config.editorReviewUploads[uploadId])
		return { ok = true, uploadId = uploadId }
	end

	Config.bridgeMethodHandlers.appendEditorPushReview = function(p)
		pruneEditorReviewUploads()
		local uploadId = tostring(p.uploadId or "")
		local upload = Config.editorReviewUploads[uploadId]
		if type(upload) ~= "table" then
			error("Editor review upload was not found")
		end
		local index = tonumber(p.index)
		if not index or index < 1 or index > upload.totalChunks or index % 1 ~= 0 or type(p.rows) ~= "table" then
			error("Invalid editor review upload chunk")
		end
		if not upload.chunks[index] then
			if upload.receivedRows + #p.rows > upload.rowCount then
				error("Editor review upload exceeds its declared row count")
			end
			upload.chunks[index] = p.rows
			upload.receivedChunks += 1
			upload.receivedRows += #p.rows
		end
		armEditorReviewUploadExpiry(uploadId, upload)
		return { ok = true, rows = #p.rows }
	end

	Config.bridgeMethodHandlers.finishEditorPushReview = function(p)
		pruneEditorReviewUploads()
		local uploadId = tostring(p.uploadId or "")
		local upload = Config.editorReviewUploads[uploadId]
		Config.editorReviewUploads[uploadId] = nil
		if
			type(upload) ~= "table"
			or upload.receivedChunks ~= upload.totalChunks
			or upload.receivedRows ~= upload.rowCount
		then
			error("Editor review upload is incomplete")
		end
		local rows = {}
		for index = 1, upload.totalChunks do
			for _, row in ipairs(upload.chunks[index]) do
				rows[#rows + 1] = row
			end
		end
		return ui.requestEditorPushReview(
			{
				changeCount = upload.changeCount,
				changesThreshold = upload.changesThreshold,
				report = upload.report,
				unlisted = upload.unlisted,
				rows = rows,
			},
			Config.getBridgeSettings(),
			{
				decodeValue = editorSync.decodeReviewValue,
				readProperty = editorSync.readReviewProperty,
				valuesEqual = ValueEqualityModule.valuesEqual,
				resolveInstance = editorSync.resolveReviewInstance,
				yieldForBudget = ParallelModule.newWorkBudget(),
			}
		)
	end

	Config.bridgeMethodHandlers.cancelEditorPushReview = function(p)
		local uploadId = tostring(p.uploadId or "")
		local found = Config.editorReviewUploads[uploadId] ~= nil
		Config.editorReviewUploads[uploadId] = nil
		return { ok = true, found = found }
	end

	Config.bridgeMethodHandlers.requestEditorPushReview = function(p)
		return ui.requestEditorPushReview(p, Config.getBridgeSettings(), {
			decodeValue = editorSync.decodeReviewValue,
			readProperty = editorSync.readReviewProperty,
			valuesEqual = ValueEqualityModule.valuesEqual,
			resolveInstance = editorSync.resolveReviewInstance,
			yieldForBudget = ParallelModule.newWorkBudget(),
		})
	end

	Config.bridgeMethodHandlers.requestProtectedWriteReview = function(p)
		return ui.requestProtectedWriteReview(p, {
			decodeValue = editorSync.decodeReviewValue,
			readProperty = editorSync.readReviewProperty,
			valuesEqual = ValueEqualityModule.valuesEqual,
			resolveInstance = editorSync.resolveReviewInstance,
			yieldForBudget = ParallelModule.newWorkBudget(),
		})
	end

	Config.bridgeMethodHandlers.getEditorPushReviewDecision = ui.getEditorPushReviewDecision
	Config.bridgeMethodHandlers.setEditorPushReviewDecision = ui.setEditorPushReviewDecision

	Config.bridgeMethodHandlers.beginEditorBinaryExport = function(p)
		return editorSync.beginBinaryExport(p)
	end
	Config.bridgeMethodHandlers.awaitEditorBinaryExport = editorSync.awaitBinaryExport
	Config.bridgeMethodHandlers.readEditorBinaryExport = editorSync.readBinaryExport
	Config.bridgeMethodHandlers.readEditorBinaryExportBatch = editorSync.readBinaryExportBatch
	Config.bridgeMethodHandlers.finishEditorBinaryExport = editorSync.finishBinaryExport
	Config.bridgeMethodHandlers.beginEditorBinaryImport = editorSync.beginBinaryImport
	Config.bridgeMethodHandlers.appendEditorBinaryImport = editorSync.appendBinaryImport
	Config.bridgeMethodHandlers.cancelEditorBinaryImport = editorSync.cancelBinaryImport
	Config.bridgeMethodHandlers.cancelEditorReconcile = editorSync.cancelReconcile
	Config.bridgeMethodHandlers.getEditorFilterCandidates = editorSync.getFilterCandidates
	Config.bridgeMethodHandlers.getEditorMutationPackages = editorSync.getMutationPackages
	Config.bridgeMethodHandlers.getEditorServiceChangeGenerations = editorSync.getServiceChangeGenerations
	Config.editorTransactionUploads = TransactionUploadModule.create(
		editorSync.beginTransaction,
		function(id, params)
			beginEditorTransactionExpectation(id, params)
		end,
		ValueEqualityModule.exactValuesEqual
	)
	Config.bridgeMethodHandlers.beginEditorTransactionUpload = function(p, _, leaseId)
		return Config.editorTransactionUploads.begin(p, leaseId)
	end
	Config.bridgeMethodHandlers.appendEditorTransactionUpload = function(p, _, leaseId)
		return Config.editorTransactionUploads.append(p, leaseId)
	end
	Config.bridgeMethodHandlers.finishEditorTransactionUpload = function(p, _, leaseId)
		return Config.editorTransactionUploads.finish(p, leaseId)
	end
	Config.bridgeMethodHandlers.cancelEditorTransactionUpload = function(p, _, leaseId)
		return Config.editorTransactionUploads.cancel(p, leaseId)
	end
	Config.bridgeMethodHandlers.beginEditorTransaction = function(p)
		local result = editorSync.beginTransaction(p)
		if result.ok == true then
			beginEditorTransactionExpectation(tostring(p.transactionId or ""), p)
		end
		return result
	end
	-- Commits a push whose values Studio holds and gives its tracking lease
	-- back: each request takes a frame of Studio.
	local function commitPush(p: any, terrain: string?): any
		local checked, released = nil, nil
		if type(p.check) == "table" then
			-- The push stays open where Studio holds other values than it wrote.
			checked = editorSync.applyChanges(p.check)
			if checked.ok ~= true or checked.errors > 0 or #checked.verifyMismatches > 0 then
				return { ok = true, transactionId = p.transactionId, state = "open", checked = checked }
			end
		end
		local ok, committed = nil, nil
		local tracked = transactionExpectations[tostring(p.transactionId or "")] ~= nil
		if tracked then
			endingTerrain = if terrain or p.releaseTracking then { digest = terrain } else nil
			ok, committed = pcall(editorSync.commitTransaction, p)
		else
			ok, committed = pcall(BridgePluginRuntime.withSuppression, Config.studioChanges, editorSync.commitTransaction, p)
		end
		if
			ok
			and tracked
			and type(p.releaseTracking) == "table"
			and type(committed) == "table"
			and committed.state == "committed"
		then
			local release = table.clone(p.releaseTracking)
			release.retainPushProof = committed.verifiedPushProof
			local okRelease, state = pcall(Config.studioChanges.getState, release)
			if okRelease and type(state) == "table" and state.ok == true then
				released = state
			end
		end
		endingTerrain = nil
		if not ok then
			error(committed, 0)
		end
		if checked ~= nil or released ~= nil then
			committed = table.clone(committed)
			committed.checked, committed.releaseResult = checked, released
		end
		return committed
	end

	Config.bridgeMethodHandlers.commitEditorTransaction = function(p)
		return commitPush(p)
	end
	Config.bridgeMethodHandlers.rollbackEditorTransaction = function(p)
		if transactionExpectations[tostring(p.transactionId or "")] ~= nil then
			return editorSync.rollbackTransaction(p)
		end
		return BridgePluginRuntime.withSuppression(Config.studioChanges, editorSync.rollbackTransaction, p)
	end
	Config.bridgeMethodHandlers.getEditorTransactionState = function(p)
		return editorSync.getTransactionState(p)
	end

	Config.bridgeMethodHandlers.finishEditorBinaryImport = function(p)
		return BridgePluginRuntime.withSuppression(Config.studioChanges, editorSync.finishBinaryImport, p)
	end

	-- What Renium still writes itself, or takes into the files, before the commit.
	local LEFT_TO_RENIUM = { "followers", "nativeRootWrites", "nativeGeometryWrites", "protectedWrites" }

	function Config.failed(result: any): boolean
		return type(result) == "table" and (result.ok == false or (tonumber(result.errors) or 0) > 0)
	end

	-- Whether Renium has something to do about a change before its push is kept.
	function Config.leavesWork(result: any): boolean
		if type(result) ~= "table" or Config.failed(result) or result.fallbackFullCapture == true then
			return true
		end
		for _, name in LEFT_TO_RENIUM do
			local left = result[name]
			if left ~= nil and (type(left) ~= "table" or next(left) ~= nil) then
				return true
			end
		end
		return false
	end

	-- Commits the push whose last request left nothing for Renium to do first.
	function Config.endPush(p: any, result: any, terrain: string?)
		if
			type(p.commit) ~= "table"
			or Config.leavesWork(result)
			or (result.sourcesHeld ~= nil and result.sourcesHeld ~= #p.sourceChanges)
		then
			return
		end
		if terrain == nil then
			-- What the changes made others in Studio do comes first.
			task.defer(coroutine.running())
			coroutine.yield()
		end
		local ending = table.clone(p.commit)
		ending.transactionId = p.transactionId
		local ok, committed = pcall(commitPush, ending, terrain)
		if ok and type(committed) == "table" and committed.state ~= "open" then
			result.commitResult = committed
		end
	end

	Config.bridgeMethodHandlers.applyEditorChanges = function(p)
		local transactionScoped = transactionExpectations[tostring(p.transactionId or "")] ~= nil
		if transactionScoped then
			local result = editorSync.applyChanges(p)
			Config.endPush(p, result)
			return result
		end
		return BridgePluginRuntime.withSuppression(Config.studioChanges, editorSync.applyChanges, p, p)
	end

	Config.bridgeMethodHandlers.applyEditorBulkProperties = function(p)
		local transactionScoped = transactionExpectations[tostring(p.transactionId or "")] ~= nil
		local result = if transactionScoped
			then editorSync.applyBulkProperties(p)
			else BridgePluginRuntime.withSuppression(Config.studioChanges, editorSync.applyBulkProperties, p, p)
		if not transactionScoped and type(result) == "table" then
			result.exactRetained = false
		end
		local preTerrain = if type(result) == "table" then result._preTerrainDigest else nil
		if type(result) == "table" then
			result._preTerrainDigest = nil
		end
		if transactionScoped then
			Config.endPush(p, result, preTerrain)
		end
		return result
	end

	Config.bridgeMethodHandlers.sampleStudioProperty = function(p)
		assert(type(p.property) == "string" and p.property ~= "", "Invalid property sample")
		local instance = IdentityModule.resolvePathSegments(p.pathSegments, nil, p.pathOrdinals)
		assert(instance ~= nil and instance.ClassName == p.className, "Property sample target changed")
		-- Studio signals no change of a property that is closed to plugins.
		if p.closed then
			Config.studioChanges.noteItem(instance, p.property)
		else
			Config.studioChanges.samplePropertyChange(instance, p.property)
		end
		return { ok = true }
	end

	Config.bridgeMethodHandlers.getEditorNamesakes = function(p)
		return { namesakes = editorSync.namesakes(p.parents) }
	end

	-- A capture leaves out of an instance the values a new instance of its
	-- class holds. These are those values, for a comparison with files that
	-- spell one out: only of the properties a capture compares that way.
	Config.bridgeMethodHandlers.getEditorNewInstanceValues = function(p)
		assert(type(p.className) == "string" and type(p.properties) == "table", "Invalid new instance request")
		local values = {}
		local compared = getDefaultTransportProperties(p.className)
		local ok, probe = pcall(Instance.new, p.className)
		if compared and ok and probe then
			for _, name in ipairs(p.properties) do
				if compared[name] ~= nil and not Config.neverEncodesProperty(p.className, name) then
					local got, value = tryRead(probe, name)
					if got and value ~= nil then
						values[name] = serializeValue(value, nil)
					end
				end
			end
		end
		if ok and probe then
			probe:Destroy()
		end
		return { values = values }
	end

	Config.bridgeMethodHandlers.getStudioChangeState = function(p, _sessionGeneration, leaseId)
		if type(p.liveSyncStatus) == "table" then
			editorSyncStats.liveSync = p.liveSyncStatus
			Config.updateStatusText()
		end
		-- The daemon claims Live Sync of a Team Create place before it starts,
		-- keeps the claim with every wait, and gives it up when Live Sync stops.
		-- The answer says how the claim stands once the wait is over, so a
		-- claim that moves during the wait is in the answer it ends.
		if p.liveSyncLock == "acquire" or p.liveSyncLock == "takeOver" then
			local lock = sessionLock.holdLiveSync(p.liveSyncLock == "takeOver", p.sharesWithRojo == true)
			ui.dismissNotification("live-sync-moved")
			if lock.teamCreate and not lock.held then
				return { ok = true, liveSyncLock = lock }
			end
		elseif p.liveSyncLock == "keep" then
			sessionLock.keepLiveSync()
		elseif p.liveSyncLock == "release" or type(p.liveSyncStatus) == "table" and p.liveSyncStatus.running ~= true then
			sessionLock.releaseLiveSync()
		end
		local function liveSyncLock()
			return if p.liveSyncLock ~= nil or sessionLock.liveSyncNews() then sessionLock.liveSync() else nil
		end
		local runtimeSettings = Config.getBridgeSettings()
		if tostring(p.runtimeId or "") == Config.bridgeRuntimeId then
			Config.ackPendingBridgeSettingChanges(p.ackRuntimeSettingsSeq)
		end
		settleEditorActions(p.ackEditorActions, p.failedEditorActions, p.runtimeId)
		-- What waits for an editor as it stands once the wait is over.
		local function addNewsForEditor(answer: any, waited: any)
			local changes, seq, count = Config.getPendingBridgeSettingChanges()
			answer.runtimeSettingChanges = changes
			answer.runtimeSettingsSeq = seq
			answer.runtimeSettingChangeCount = count
			answer.editorActions = if p.compact == true then {} else table.clone(editorActions)
			answer.editorActionCount = #editorActions
			if p.waitSeconds ~= nil and not waited.waitCancelled then
				Config.newsForEditorTold = Config.newsForEditor
			end
			return answer
		end
		if runtimeSettings.twoWaySync == false then
			-- Manual pushes still need transaction guards and acknowledgements when
			-- user-facing two-way sync is disabled. Do not silently turn an ordinary
			-- status request into persistent tracking, but preserve every internal
			-- guard/lease/ack parameter.
			local internalParams = table.clone(p)
			if type(p.trackingGuardId) ~= "string" or p.trackingGuardId == "" then
				internalParams.start = false
			end
			internalParams.compact = true
			local guardState = Config.studioChanges.getState(internalParams, leaseId)
			return addNewsForEditor({
				ok = true,
				tracking = false,
				role = Config.bridgeRole,
				dirtyServices = {},
				fullSyncServices = {},
				propertyChanges = {},
				changes = {},
				propertyChangeCount = 0,
				changeCount = 0,
				twoWaySyncEnabled = false,
				syncbackProperties = guardState.syncbackProperties,
				onlyCodeMode = guardState.onlyCodeMode,
				runtimeId = Config.bridgeRuntimeId,
				seq = guardState.seq,
				snapshotSeq = guardState.snapshotSeq,
				serviceGenerations = guardState.serviceGenerations,
				pendingEpoch = guardState.pendingEpoch,
				restoredPendingEpoch = guardState.restoredPendingEpoch,
				operation = editorSync.operationState(),
				liveSyncLock = liveSyncLock(),
			}, guardState)
		end
		-- What changes while an instance is copied is in the state after it.
		local copies = if type(p.copies) == "table" then editorSync.serializedCopies(p.copies) else nil
		local changeState = Config.studioChanges.getState(p, leaseId)
		changeState.copies = copies
		-- A pull that finds all as it left it is done with that.
		if p.recordSyncCompletion == true and changeState.pushProofMatches == true then
			Config.recordSyncCompletion()
		end
		-- A pull of chosen instances converts them by the schema a capture of
		-- their service reads.
		if type(p.propertySchemaClasses) == "table" then
			local schemas = {}
			for _, className in ipairs(p.propertySchemaClasses) do
				schemas[tostring(className)] = getClassPropertySchema(tostring(className)) or {}
			end
			changeState.propertySchemaByClass = schemas
		end
		if p.nativeTerrainRelay == true then
			changeState.nativeTerrainPaused = RuntimeApi.isPlayModeRunning()
		end
		changeState.twoWaySyncEnabled = true
		addNewsForEditor(changeState, changeState)
		changeState.operation = editorSync.operationState()
		changeState.liveSyncLock = liveSyncLock()
		return changeState
	end

	Config.bridgeMethodHandlers.getConsoleOutput = RuntimeApi.getConsoleOutput
	Config.bridgeMethodHandlers.getGuiBounds = RuntimeApi.getGuiBounds
	Config.bridgeMethodHandlers.captureGui = RuntimeApi.captureGui
	Config.bridgeMethodHandlers.getGuiInventory = RuntimeApi.getGuiInventory
	Config.bridgeMethodHandlers.explainMissing = RuntimeApi.explainMissing
	Config.bridgeMethodHandlers.findModules = RuntimeApi.findModules
	local walker = whenNeeded("BridgeWalk", {
		guard = RuntimeApi.operationGuard,
		resolve = RuntimeApi.resolveWorldInstance,
		all = RuntimeApi.worldInstances,
		pathOf = RuntimeApi.pathOf,
	})
	RuntimeApi.walk = walker.walkCharacter
	RuntimeApi.ground = whenNeeded("BridgeWalk").ground
	Config.bridgeMethodHandlers.walkCharacter = RuntimeApi.walkCharacter
	Config.bridgeMethodHandlers.planCourse = walker.planCourse
	Config.bridgeMethodHandlers.whereIs = walker.whereIs
	Config.bridgeMethodHandlers.getMouseLocation = RuntimeApi.getMouseLocation
	Config.bridgeMethodHandlers.sendVirtualInput = RuntimeApi.sendVirtualInput
	Config.bridgeMethodHandlers.deviceSimulator = RuntimeApi.deviceSimulator
	-- A line or processor that Renium's helper makes slow goes by the real time.
	local endRealTime = nil
	local received = if RunService:IsClient() and not RunService:IsEdit()
		then requireChildModule("BridgeReceived").watch(game:GetService("Stats"), game:GetService("Players"), RunService.Heartbeat, os.clock)
		else nil
	Config.bridgeMethodHandlers.networkSimulation = function(p)
		local isClient = Config.bridgeRole == "play-client"
		assert((p.client == true) == isClient, "Network target changed; select the current client")
		if p.action == "watch" then
			assert(received, "Only a player receives something")
			local rows, age = received()
			return { ok = true, rows = rows, age = age, runtimeId = Config.bridgeRuntimeId }
		end
		if isClient then
			assert(not RunService:IsEdit() and game:GetService("Players").LocalPlayer ~= nil, "The selected play client has stopped")
		elseif p.action ~= "show" then
			assert(RunService:IsEdit(), "Use --player to change networking during Play")
		end
		if p.action == "set" then
			renderQuality.expect()
		end
		if p.realTime ~= nil and pace then
			local ended = endRealTime
			endRealTime = if p.realTime then pace.keepReal() else nil
			if ended then
				ended()
			end
		end
		local result = networkSimulation.handle(p)
		result.runtimeId = Config.bridgeRuntimeId
		result.scope = if isClient then "client-process" else "studio-settings"
		return result
	end
	Config.bridgeMethodHandlers.renderQuality = function(p)
		local isClient = Config.bridgeRole == "play-client"
		assert((p.client == true) == isClient, "Render quality target changed; select the current client")
		local result = renderQuality.handle(p)
		result.runtimeId = Config.bridgeRuntimeId
		result.scope = if isClient then "client-process" else "studio-settings"
		return result
	end
	Config.bridgeMethodHandlers.performance = function(p)
		assert(p.runtimeId == Config.bridgeRuntimeId, "Performance target changed; select the current runtime")
		local action = ({ snapshot = performance.snapshot, start = performance.start, stop = performance.stop,
			heap = performance.heap, page = performance.page,
			assets = function()
				return { ok = true, runtimeId = Config.bridgeRuntimeId, assets = requireChildModule("BridgeAssets").list(game, p.top, p.server) }
			end })[p.action]
		assert(action, "Unknown performance action")
		if pace and (p.action == "start" or p.action == "stop") then
			local endLast = endMeasurement
			endMeasurement = if p.action == "start" then pace.keepReal((p.seconds or 0) + PERFORMANCE_ANSWER_SECONDS) else nil
			if endLast then
				endLast()
			end
		end
		return action(p)
	end
	Config.bridgeMethodHandlers.passTime = function(p)
		task.wait(p.seconds)
		return { ok = true }
	end
	Config.bridgeMethodHandlers.captureViewportProbe = RuntimeApi.captureViewportProbe
	Config.bridgeMethodHandlers.executeLuau = function(p)
		if p.tracking then
			return BridgePluginRuntime.runEdit(Config.studioChanges, RuntimeApi.executeLuau, p)
		end
		local moved = if Config.startedInPlayMode then nil
			else requireChildModule("BridgeFollowers").watchPositions(tostring(p.code))
		local function run()
			-- What counts frames is to count those that Studio really draws.
			local timed = if pace and p.realSeconds then pace.keepReal() else nil
			if pace then
				pace.follow(tostring(p.code))
			end
			local ok, result = pcall(RuntimeApi.executeLuau, p)
			if timed then
				pace.keepReal(p.realSeconds)
				timed()
			end
			if moved ~= nil and Config.studioChanges.noteItem ~= nil then
				moved(Config.studioChanges.noteItem)
			end
			return ok, result
		end
		if not p.timesFrames then
			local ok, result = run()
			return if ok then result else error(result, 0)
		end
		local drawing, started = watchDrawing(), os.clock()
		local ok, result = run()
		-- A chunk that only connects its counters returns at once.
		local left = 0.2 - (os.clock() - started)
		if left > 0 then
			task.wait(left)
		end
		local held = drawing()
		if not ok then
			error(result, 0)
		end
		result.held = held
		return result
	end
	if Config.bridgeRole == "play-client" then
		local ownPlayer = requireChildModule("BridgePlayer").create(RuntimeApi.coveredBy, BridgePace.unixMillis)
		ownPlayer.tellTo(RuntimeApi.news)
		Config.looks.watchLight()
		task.spawn(requireChildModule("BridgeSounds").watch, RuntimeApi.pathOf, RuntimeApi.news)
		local readScreen, followScreen = requireChildModule("BridgeScreen").create(RuntimeApi.gui, Config.followSounds, Config.units.followed)
		Config.bridgeMethodHandlers.playerState = ownPlayer.playerState
		Config.bridgeMethodHandlers.readScreen = readScreen
		Config.bridgeMethodHandlers.getGuiInventory = function(p)
			local listing = RuntimeApi.getGuiInventory(p)
			if table.find(p.include or {}, "player") then
				listing.player = ownPlayer.line()
				followScreen()
			end
			return listing
		end
		for _, method in { "executeLuau", "walkCharacter" } do
			Config.bridgeMethodHandlers[method] = ownPlayer.whileHere(Config.bridgeMethodHandlers[method])
		end
	end
	Config.plugins = requireChildModule("BridgePlugins").create(setmetatable({
		world = RuntimeApi.resolveWorldInstance,
		move = Config.moveQuietly,
	}, { __index = RuntimeApi.gui }))
	Config.bridgeMethodHandlers.pluginPanels = Config.plugins.panels
	Config.bridgeMethodHandlers.pluginPanel = Config.plugins.panel
	Config.bridgeMethodHandlers.collectLuauRunner = RuntimeApi.collectLuauRunner
	Config.bridgeMethodHandlers.startStopPlay = RuntimeApi.startStopPlay
	Config.bridgeMethodHandlers.getStudioState = RuntimeApi.studioState
	Config.bridgeMethodHandlers.getCreatorContext = Config.creatorApi.creatorContext
	Config.bridgeMethodHandlers.cameraCapture = Config.view.cameraCapture
	local picture = whenNeeded("BridgePicture", ChunkingModule, {
		preview = RuntimeApi.previewOf,
		move = Config.moveQuietly,
	})
	Config.bridgeMethodHandlers.takePicture = picture.takePicture
	Config.bridgeMethodHandlers.readPicture = picture.readPicture
	local playEdits = whenNeeded("BridgePlayEdits", {
		pathOf = IdentityModule.getRefPathParts,
		childOf = IdentityModule.resolveOrdinalChild,
		storedInstance = function(serviceName, settingsId)
			return editorSync.storedInstance(serviceName, settingsId)
		end,
		serializeValue = function(value)
			return Config.serializeEditorValue(value)
		end,
		decodeValue = function(raw, name)
			return requireChildModule("BridgeEditorSync").decodeValue(raw, name)
		end,
		valuesEqual = ValueEqualityModule.valuesEqual,
		pack = function(instance)
			local model = game:GetService("SerializationService"):SerializeInstancesAsync({ instance })
			return buffer.tostring(EncodingService:Base64Encode(model))
		end,
		unpack = function(model)
			local bytes = EncodingService:Base64Decode(buffer.fromstring(model))
			return game:GetService("SerializationService"):DeserializeInstancesAsync(bytes)[1]
		end,
	})
	Config.bridgeMethodHandlers.editedInterface = playEdits.editedInterface
	Config.bridgeMethodHandlers.showEditedInterface = playEdits.showEditedInterface
	Config.bridgeMethodHandlers.otherScripts = playEdits.otherScripts
	-- An instance as a model file, with what the scripts of a test made in it.
	Config.bridgeMethodHandlers.packModel = function(params)
		if params.chunkStart == 1 then
			local target, problem = Config.looks.find(params.path, true)
			if target == nil then
				error(problem, 0)
			end
			local roots = { target }
			if target.Parent == game then
				roots = {}
				for _, child in target:GetChildren() do
					if child.Archivable and not (child:IsA("Terrain") or child:IsA("Camera")) then
						table.insert(roots, child)
					end
				end
			end
			local model = game:GetService("SerializationService"):SerializeInstancesAsync(roots)
			Config.packedModel = buffer.tostring(EncodingService:Base64Encode(model))
		end
		local chunk = ChunkingModule.chunkEncodedString(Config.packedModel, params.chunkStart, params.maxLen)
		if chunk.nextStart > chunk.total then
			Config.packedModel = nil
		end
		return chunk
	end
	Config.bridgeMethodHandlers.looks = Config.looks.looks
	Config.bridgeMethodHandlers.groundMoves = Config.looks.ground
	Config.bridgeMethodHandlers.insertAsset = Config.creatorApi.insertAsset
	Config.bridgeMethodHandlers.generateModel = Config.creatorApi.generateModel
	Config.bridgeMethodHandlers.creatorJob = Config.creatorApi.creatorJob
	Config.bridgeMethodHandlers.placeMade = Config.creatorApi.placeMade
	Config.bridgeMethodHandlers.multiEdit = Config.creatorApi.multiEdit
	Config.bridgeMethodHandlers.uploadImages = Config.creatorApi.uploadImages
	Config.bridgeMethodHandlers.publishPlace = function(p, sessionGeneration)
		return requireChildModule("BridgePublish").run(p, {
			runtimeId = Config.bridgeRuntimeId,
			isPlayModeRunning = RuntimeApi.isPlayModeRunning,
			assertRequestLeaseActive = leases.assertCurrentActive,
			assertSessionOwnership = function()
				assert(sessionLock.validate(sessionGeneration), "Renium session ownership was lost")
			end,
		})
	end

	Config.bridgeMethodHandlers.recordSyncCompletion = function()
		Config.recordSyncCompletion()
		return { ok = true }
	end

	Config.bridgeMethodHandlers.getEditorBinaryOverlayChunk = function(p)
		if type(p.overlayPropertiesByClass) ~= "table" then
			error("Native export overlay properties must be an object")
		end
		local overlayId = tostring(p.overlayId or "")
		if overlayId == "" or #overlayId > 128 then
			error("Invalid native export overlay id")
		end
		local overlayCacheKey = tostring(p.overlayCacheKey or "")
		if overlayCacheKey == "" or #overlayCacheKey > 128 then
			error("Invalid native export overlay cache key")
		end
		local function overlayOf(asked)
			local serviceName = tostring(asked.service)
			local state = editorSync.getBinaryExportState(overlayId, serviceName)
			local encoded, encodeMs = Config.getNativeOverlay(
				serviceName,
				state,
				p.overlayPropertiesByClass,
				overlayCacheKey,
				tostring(p.overlayVariant or ""),
				p.supportsStableInstanceIds ~= false
			)
			local payloadStarted = os.clock()
			local result =
				Config.getNativeOverlayChunk(encoded, encodeMs, asked.chunkStart, p.maxLen, asked.knownPayloadHash)
			ConnectionModule.profileStep(
				`{serviceName}: hash and chunk overlay payload`,
				payloadStarted,
				{ bytes = #result.chunk, cacheHit = result.payloadCacheHit }
			)
			editorSync.validateBinaryExportState(overlayId, serviceName)
			return result
		end
		if p.services == nil then
			return overlayOf(p)
		end
		local overlays = table.create(#p.services)
		for index, asked in ipairs(p.services) do
			-- A cut one may end within a character, which no JSON string can.
			local overlay = overlayOf(asked)
			overlays[index] = if overlay.payloadCacheHit or overlay.nextStart > overlay.total then overlay else false
		end
		return { ok = true, overlays = overlays }
	end

	Config.bridgeMethodHandlers.getLiveSourceBatch = function(p)
		return editorSync.getLiveSourceBatch(p)
	end

	function Config.handleMethod(
		method: string,
		params: { [string]: any },
		sessionGeneration: number?,
		leaseId: string?
	): any
		ParallelModule.allowLongRun()
		local handler = Config.bridgeMethodHandlers[method]
		if not handler then
			error("Unknown method: " .. tostring(method))
		end
		local allowCancelled = method == "cancelRequestLease"
			or method == "getEditorTransactionState"
			or method == "rollbackEditorTransaction"
			or method == "cancelEditorTransactionUpload"
			or method == "cancelEditorBinaryImport"
			or method == "cancelEditorReconcile"
			or method == "cancelEditorPushReview"
			or method == "finishEditorBinaryExport"
		Config.studioChanges.noteCollisionGroups()
		if params.serverChunks and Config.bridgeRole == "play-client" then
			RuntimeApi.awaitServer(params.serverChunks)
		end
		local function run()
			return leases.with(
				leaseId,
				allowCancelled,
				handler,
				params,
				sessionGeneration,
				leaseId
			)
		end
		local aheadBefore = if pace then BridgePace.aheadMs() else 0
		local answer = if pace then pace.during(run) else run()
		local first = if method == "beginEditorTransaction" then params.first else nil
		if first ~= nil and answer.ok == true and answer.packageMutation ~= true then
			-- The push stays open where this fails, so that Renium takes it back.
			local ok, result =
				pcall(Config.handleMethod, first.method, first.params, sessionGeneration, leaseId)
			answer = table.clone(answer)
			answer.first = if ok then { answer = result } else { error = tostring(result) }
		end
		local following = params.next
		if following ~= nil and not Config.failed(answer) then
			if following.params.commit ~= nil and Config.leavesWork(answer) then
				following.params.commit = nil
			end
			answer = table.clone(answer)
			answer.next = Config.handleMethod(following.method, following.params, sessionGeneration, leaseId)
			answer.next.skippedMs = nil
		end
		local skipped = if pace then BridgePace.aheadMs() - aheadBefore else 0
		if skipped > 0 and type(answer) == "table" then
			answer.skippedMs = skipped
		end
		return answer
	end

	Config.bridgeExclusiveMethods = {
		configurePropertyCandidates = true,
		setExportOptions = true,
		applyEditorChanges = true,
		beginEditorTransaction = true,
		beginEditorTransactionUpload = true,
		finishEditorTransactionUpload = true,
		cancelEditorTransactionUpload = true,
		commitEditorTransaction = true,
		rollbackEditorTransaction = true,
		beginEditorBinaryImport = true,
		appendEditorBinaryImport = true,
		finishEditorBinaryImport = true,
		beginEditorBinaryExport = true,
		finishEditorBinaryExport = true,
		deviceSimulator = true,
		networkSimulation = true,
		renderQuality = true,
		captureViewportProbe = true,
		sendVirtualInput = true,
		pluginPanel = true,
		walkCharacter = true,
		executeLuau = true,
		startStopPlay = true,
		cameraCapture = true,
		captureGui = true,
		insertAsset = true,
		generateModel = true,
		placeMade = true,
		multiEdit = true,
		uploadImages = true,
		publishPlace = true,
	}
	Config.bridgeSessionOwnedMethods = {
		-- Profiling is synchronous and independent of place mutations. Keep its
		-- ownership/replay fences, but allow captures during a yielding commit.
		performance = true,
		executeLuau = true,
		cameraCapture = true,
		cancelEditorBinaryImport = true,
		cancelEditorReconcile = true,
		awaitEditorBinaryExport = true,
		readEditorBinaryExport = true,
		readEditorBinaryExportBatch = true,
		getEditorBinaryOverlayChunk = true,
	}
	Config.bridgeReplayProtectedMethods = {
		configurePropertyCandidates = true,
		setExportOptions = true,
		applyEditorChanges = true,
		beginEditorTransaction = true,
		beginEditorTransactionUpload = true,
		appendEditorTransactionUpload = true,
		finishEditorTransactionUpload = true,
		cancelEditorTransactionUpload = true,
		commitEditorTransaction = true,
		rollbackEditorTransaction = true,
		beginEditorBinaryImport = true,
		appendEditorBinaryImport = true,
		cancelEditorBinaryImport = true,
		cancelEditorReconcile = true,
		finishEditorBinaryImport = true,
		beginEditorPushReview = true,
		appendEditorPushReview = true,
		finishEditorPushReview = true,
		cancelEditorPushReview = true,
		requestEditorPushReview = true,
		requestProtectedWriteReview = true,
		getEditorPushReviewDecision = true,
		getEditorFilterCandidates = true,
		getEditorMutationPackages = true,
		setEditorPushReviewDecision = true,
		beginEditorBinaryExport = true,
		finishEditorBinaryExport = true,
		getStudioChangeState = true,
		sampleStudioProperty = true,
		getConsoleOutput = true,
		getGuiBounds = true,
		getMouseLocation = true,
		sendVirtualInput = true,
		pluginPanel = true,
		walkCharacter = true,
		deviceSimulator = true,
		networkSimulation = true,
		renderQuality = true,
		performance = true,
		captureViewportProbe = true,
		executeLuau = true,
		collectLuauRunner = true,
		startStopPlay = true,
		getStudioState = true,
		getCreatorContext = true,
		cameraCapture = true,
		captureGui = true,
		insertAsset = true,
		generateModel = true,
		creatorJob = true,
		placeMade = true,
		multiEdit = true,
		uploadImages = true,
		publishPlace = true,
	}

	for property, holder in {
		Name = game,
		PlaceId = game,
		GameId = game,
		StreamingEnabled = workspace,
		MaxPlayers = game:GetService("Players"),
		CharacterAutoLoads = game:GetService("Players"),
	} do
		lifetimeConnections[#lifetimeConnections + 1] = holder:GetPropertyChangedSignal(property):Connect(
			Config.watchdog.wrapCallback(`{holder.ClassName}.{property}`, function()
				Config.notifyBridgeInfoChanged()
			end, { circuitBreaker = true })
		)
	end
	pause()
	ConnectionModule.create({
		plugin = plugin,
		config = Config,
		ui = ui,
		watchdog = Config.watchdog,
		settingsModule = SettingsModule,
		transportModule = TransportModule,
		httpService = HttpService,
		settingsPrefix = SETTINGS_PREFIX,
		runtimeSettings = initialRuntimeSettings,
		defaultHost = DEFAULT_HOST,
		defaultPorts = DEFAULT_PORTS,
		launchPorts = launchBridgePorts(),
		reconnectSeconds = RECONNECT_SECONDS,
		fastReconnectSeconds = FAST_RECONNECT_SECONDS,
		fastReconnectWindowSeconds = FAST_RECONNECT_WINDOW_SECONDS,
		connectSessionTimeoutSeconds = CONNECT_SESSION_TIMEOUT_SECONDS,
		debugBridgeConnection = DEBUG_BRIDGE_CONNECTION,
		maxQueuedExclusiveRequests = 16,
		allowedMethods = Config.bridgeMethodHandlers,
		isExclusiveMethod = function(method, params)
			if method == "getEditorTransactionState" then
				return params.nativeRootWrites ~= nil or params.nativeRootWrite ~= nil or params.loadMeshes ~= nil or params.nativeTerrainBaseline ~= nil or params.meshGeometry ~= nil
			end
			return not not Config.bridgeExclusiveMethods[method]
				and not (method == "startStopPlay" and (next(params) == nil or Config.bridgeRole ~= "edit"))
				-- One may wait for what another does. Only in Edit do they share a place with a push.
				and not (method == "executeLuau" and Config.bridgeRole ~= "edit")
				and not (method == "cameraCapture" and params.action == "restore")
		end,
		isSessionOwnedMethod = function(method)
			return not not Config.bridgeSessionOwnedMethods[method]
		end,
		isReplayProtectedMethod = function(method)
			return not not Config.bridgeReplayProtectedMethods[method]
		end,
		handleMethod = Config.handleMethod,
		news = RuntimeApi.news,
		updateStatusText = Config.updateStatusText,
		onRuntimeSettingsChanged = Config.applyBridgeRuntimeSettings,
		onRequestLeaseDisconnected = cancelRequestLeaseResources,
		acquireSessionLock = sessionLock.acquire,
		releaseSessionLock = sessionLock.release,
		releaseLiveSyncLock = sessionLock.releaseLiveSync,
		inspectSessionLock = sessionLock.inspect,
		sessionPersonText = SessionLockModule.personText,
		captureSessionLock = sessionLock.capture,
		validateSessionLock = sessionLock.validate,
		setExclusiveSessionGeneration = function(generation)
			activeExclusiveSessionGeneration = generation
		end,
		requestShutdown = function(unloading: boolean)
			editorSync.requestCancellation()
			local runtimeCleanupGeneration = RuntimeApi.requestCancellation()
			return function()
				if unloading and Config.studioChangeNotificationConnection then
					Config.studioChangeNotificationConnection:Disconnect()
					Config.studioChangeNotificationConnection = nil
				end
				if unloading then
					stopWatchdogHeartbeat()
					for _, connection in ipairs(lifetimeConnections) do
						connection:Disconnect()
					end
					table.clear(lifetimeConnections)
				end
				table.clear(Config.editorReviewUploads)
				Config.editorTransactionUploads.cleanup()
				editorSync.cleanup()
				if unloading then
					Config.studioChanges.stop()
				end
				table.clear(transactionExpectations)
				RuntimeApi.cleanup(runtimeCleanupGeneration)
				Config.creatorApi.cleanup()
				if unloading then
					networkSimulation.restore()
					renderQuality.restore(true)
				end
				Config.view.release()
				Config.looks.unwatch()
				performance.cleanup()
			end
		end,
	})
	if Config.startedInPlayMode then return end
	local studioChangeStatusUpdatePending = false
	Config.studioChangeNotificationConnection = Config.studioChanges.onChanged(function()
		if studioChangeStatusUpdatePending then
			return
		end
		studioChangeStatusUpdatePending = true
		task.defer(function()
			studioChangeStatusUpdatePending = false
			Config.updateStatusText()
			local runtimeSettings = Config.getBridgeSettings()
			if runtimeSettings.notifications ~= false and not Config.hasOpenChannel() then
				local pendingCount = Config.studioChanges.pendingChangeCount()
				if pendingCount > 0 then
					local threshold = tonumber(runtimeSettings.changesThreshold) or 5
					local detail = if pendingCount > threshold
						then `{pendingCount} edits are waiting, above the review threshold of {threshold}.`
						else if pendingCount == 1
							then "One edit is waiting to sync."
							else `{pendingCount} edits are waiting to sync.`
					ui.notify(
						"disconnected-dirty",
						"Studio changes are waiting",
						detail,
						"Connect",
						Config.connectAll,
						true
					)
					return
				end
			end
			ui.dismissNotification("disconnected-dirty")
		end)
	end)
end

return BridgePluginRuntime
