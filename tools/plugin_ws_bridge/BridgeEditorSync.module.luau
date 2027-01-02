local BridgeEditorSync = { _quietValues = require(script.Parent.BridgeQuietValues) }

local BridgeCandidateMatch = require(script.Parent.BridgeCandidateMatch)
local BridgeConnection = require(script.Parent.BridgeConnection)
local BridgeContent = require(script.Parent.BridgeContent)
local BridgeFollowers = require(script.Parent.BridgeFollowers)
local BridgeIdentity = require(script.Parent.BridgeIdentity)
local BridgeParallel = require(script.Parent.BridgeParallel)

-- Attributes Studio writes for itself (reimport tracking, migrations) are neither
-- authored nor retained through a sync.
local function isEngineManagedAttribute(name: any): boolean
	return string.sub(tostring(name), 1, 4) == "RBX_"
end
local BridgeInstanceSwap = require(script.Parent.BridgeInstanceSwap)
local BridgeMaterialService = require(script.Parent.BridgeMaterialService)
local BridgeCollisionGroups = require(script.Parent.BridgeCollisionGroups)
local BridgeReferenceOverlay = require(script.Parent.BridgeReferenceOverlay)
local BridgeReferenceRetarget = require(script.Parent.BridgeReferenceRetarget)
local BridgeScriptDocuments = require(script.Parent.BridgeScriptDocuments)
local BridgeValueEquality = require(script.Parent.BridgeValueEquality)
local BridgeValueCodec = require(script.Parent.BridgeValueCodec)
local ChangeHistoryService = game:GetService("ChangeHistoryService")
local CollectionService = game:GetService("CollectionService")
local ReflectionService = game:GetService("ReflectionService")
local EncodingService = game:GetService("EncodingService")
local RunService = game:GetService("RunService")
local Selection = game:GetService("Selection")
local SerializationService = game:GetService("SerializationService")
local Workspace = game:GetService("Workspace")

local RbxDomModule = require(script.Parent.RbxDom)

local function cloneArray(raw: any): { any }
	local out = {}
	if type(raw) ~= "table" then
		return out
	end
	for i, value in ipairs(raw) do
		out[i] = value
	end
	return out
end

local function denseArrayLength(raw: any): (boolean, number)
	if type(raw) ~= "table" then
		return false, 0
	end
	local length = #raw
	for key in pairs(raw) do
		if type(key) ~= "number" or key % 1 ~= 0 or key < 1 or key > length then
			return false, 0
		end
	end
	return true, length
end

local PATH_SEPARATOR = BridgeIdentity.PATH_SEPARATOR
local reconcileSessions = {}
local binaryImports = {}
local completedBinaryImports = {}
local binaryExports = {}
local nativeSnapshotPools = {}
local nativePayloadProofs = {}
local editorTransactions = {}
-- Recovery ownership outlives both the active lock and the bounded outcome cache.
local transactionRecoveries = {}
local recoveryDiagnostics = {}
local RECOVERY_RETENTION_SECONDS = 30 * 60
local MAX_RECOVERY_ATTEMPTS = 8
local NATIVE_PREPARE_SECONDS = 120
local NATIVE_UNKNOWN_REASON = "Native work was authorized but its terminal outcome is unknown; rollback is blocked because a native write may still be running. Restart Studio to clear this operation"
local cleanupFailures = {}

local function recordCleanupFailure(operation: string, detail: any)
	-- Agent diagnostics travel over the bridge, never Studio's game console.
	if #cleanupFailures == 16 then
		table.remove(cleanupFailures, 1)
	end
	cleanupFailures[#cleanupFailures + 1] = {
		operation = operation,
		error = tostring(detail),
		atUnix = os.time(),
	}
end
local SESSION_TTL_SECONDS = 120
local NATIVE_WRITE_SECONDS = 35
local TRANSACTION_OUTCOME_TTL_SECONDS = 300
local MAX_TRANSACTION_OUTCOMES = 64
local MAX_RECONCILE_SESSIONS = 16
local MAX_BINARY_IMPORT_SESSIONS = 4
local BINARY_IMPORT_CHUNK_BYTES = 2097152
local COMPLETED_BINARY_IMPORT_TTL_SECONDS = 300
local MAX_COMPLETED_BINARY_IMPORTS = 64
local NATIVE_SERIALIZATION_SERVICE_LIMIT = 4096
local NATIVE_SERIALIZATION_BATCH_LIMIT = 8192
local NATIVE_IDENTITY_CARRIER_CLASS = "HumanoidRigDescription"
local NATIVE_IDENTITY_CARRIER_SLOTS = {
	"Chest",
	"HeadBase",
	"LeftAnkle",
	"LeftClavicle",
	"LeftElbow",
	"LeftHip",
	"LeftKnee",
	"LeftShoulder",
	"LeftToeBase",
	"LeftWrist",
	"Neck",
	"RightAnkle",
	"RightClavicle",
	"RightElbow",
	"RightHip",
	"RightKnee",
	"RightShoulder",
	"RightToeBase",
	"RightWrist",
	"Root",
	"Spine",
	"Waist",
}

local function binaryReadRange(params: { [string]: any }, totalBytes: number, label: string): (number, number)
	local offset = tonumber(params.offset)
	local length = tonumber(params.length)
	if not offset or offset < 0 or offset % 1 ~= 0 then
		error(`Invalid {label} offset`)
	end
	if not length or length < 1 or length > 8388608 or length % 1 ~= 0 then
		error(`Invalid {label} length`)
	end
	if params.clampLength == true then
		length = math.min(length, totalBytes - offset)
	end
	if length < 1 or offset + length > totalBytes then
		error(`{label} range exceeds its payload`)
	end
	return offset, length
end

local function encodeBinaryChunk(
	chunk: buffer,
	offset: number,
	length: number,
	totalBytes: number,
	serializationComplete: boolean,
	payloadHash: string?,
	knownPayloadHash: string?,
	supportsPayloadCache: boolean?
): { [string]: any }
	if supportsPayloadCache and payloadHash ~= nil and payloadHash == knownPayloadHash then
		return {
			start = 1,
			nextStart = 1,
			total = totalBytes,
			chunk = "",
			pluginEncodeMs = 0,
			serializationComplete = serializationComplete,
			payloadHash = payloadHash,
			payloadCacheHit = true,
		}
	end
	local encodeStarted = os.clock()
	local encoded = buffer.tostring(EncodingService:Base64Encode(chunk))
	return {
		start = offset + 1,
		nextStart = offset + length + 1,
		total = totalBytes,
		chunk = encoded,
		pluginEncodeMs = (os.clock() - encodeStarted) * 1000,
		serializationComplete = serializationComplete,
		payloadHash = if supportsPayloadCache then payloadHash else nil,
		payloadCacheHit = false,
	}
end

local function countEntries(values: { [any]: any }): number
	local count = 0
	for _ in pairs(values) do
		count += 1
	end
	return count
end

local function nativeWorkPending(session): boolean
	return session.pendingNativeRootWrites ~= nil
		or (session.nativeServiceImport ~= nil and not session.nativeServiceImport.readerFinished)
		or (session.nativeHeld ~= nil and session.nativeHeld.readerArmed and not session.nativeHeld.readerFinished)
end

local function expireOwnedSession(values: { [any]: any }, key: any, session: { [any]: any }): boolean
	if values[key] ~= session then
		return false
	end
	if session.expiring or (session.activeOperations or 0) > 0 or nativeWorkPending(session) then
		return false
	end
	-- Only failures of attempts begun after 120 idle seconds count toward
	-- release. Direct rollback/cancellation failures never consume this budget.
	local idleAttempt = os.clock() - session.updatedAt >= SESSION_TTL_SECONDS
	session.expiring = true
	session.activeOperations = (session.activeOperations or 0) + 1
	local okExpire, expireError = pcall(function()
		if session.onExpire then
			session.onExpire()
		end
	end)
	if values[key] == session and not okExpire then
		session.rollbackFailed = tostring(expireError)
		session.updatedAt = os.clock()
		recordCleanupFailure("session expiry", expireError)
		if idleAttempt then
			session.idleRollbackFailures = (session.idleRollbackFailures or 0) + 1
		end
		if (session.idleRollbackFailures or 0) >= 2 and session.retainRecovery then
			local retained, retainError = pcall(session.retainRecovery)
			if not retained then
				recordCleanupFailure("transaction recovery transfer", retainError)
			end
		end
	elseif values[key] == session and okExpire then
		session.rollbackFailed = nil
		session.onExpire = nil
		values[key] = nil
	end
	session.activeOperations -= 1
	session.expiring = nil
	return values[key] ~= session
end

local function expireSession(values, key, session): boolean
	if session.retireInvalidated and session.retireInvalidated() then return true end
	if not session.withOwnership then return expireOwnedSession(values, key, session) end
	local ok, result = pcall(session.withOwnership, function()
		return expireOwnedSession(values, key, session)
	end)
	if not ok then
		recordCleanupFailure("session ownership", result)
		return false
	end
	return result
end

local armSessionExpiry

local function beginSessionOperation(session: { [any]: any })
	if session.expiring then
		error("Editor transaction recovery is in progress")
	end
	session.activeOperations = (session.activeOperations or 0) + 1
	session.updatedAt = os.clock()
end

local function endSessionOperation(values: { [any]: any }, key: any, session: { [any]: any })
	session.activeOperations -= 1
	session.updatedAt = os.clock()
	if session.activeOperations == 0 and values[key] == session then
		if session.expireRequested then
			session.expireRequested = nil
			local function expireRequested()
				if not expireSession(values, key, session) then
					armSessionExpiry(values, key, session)
				end
			end
			if session.scheduleExpiry then
				session.scheduleExpiry(expireRequested)
			else
				expireRequested()
			end
		else
			armSessionExpiry(values, key, session)
		end
	end
end

local function runWithStudioChangeSuppression(ctx: { [string]: any }, operation)
	ctx.beginStudioChangeSuppression(nil)
	local result = table.pack(xpcall(operation, debug.traceback))
	ctx.endStudioChangeSuppression()
	if not result[1] then
		error(result[2], 0)
	end
	return table.unpack(result, 2, result.n)
end

local function runSessionOperation(values: { [any]: any }, key: any, session: { [any]: any }, operation)
	beginSessionOperation(session)
	local result = table.pack(xpcall(operation, debug.traceback))
	endSessionOperation(values, key, session)
	if not result[1] then
		error(result[2], 0)
	end
	return table.unpack(result, 2, result.n)
end

local function pruneExpiredSessions(values: { [any]: any })
	local now = os.clock()
	for key, session in pairs(values) do
		if now - session.updatedAt >= SESSION_TTL_SECONDS then
			expireSession(values, key, session)
		end
	end
end

local function pruneCompletedBinaryImports()
	local now = os.clock()
	local records = {}
	for importId, record in pairs(completedBinaryImports) do
		if type(record) ~= "table" or (tonumber(record.expiresAt) or 0) <= now then
			completedBinaryImports[importId] = nil
		else
			table.insert(records, { importId = importId, completedAt = tonumber(record.completedAt) or 0 })
		end
	end
	if #records <= MAX_COMPLETED_BINARY_IMPORTS then
		return
	end
	table.sort(records, function(a, b)
		return a.completedAt < b.completedAt
	end)
	for index = 1, #records - MAX_COMPLETED_BINARY_IMPORTS do
		completedBinaryImports[records[index].importId] = nil
	end
end

armSessionExpiry = function(values: { [any]: any }, key: any, session: { [any]: any })
	if values[key] ~= session then
		return
	end
	session.updatedAt = os.clock()
	if session.expiryArmed then
		return
	end
	session.expiryArmed = true
	local function expireWhenIdle()
		if values[key] ~= session then
			return
		end
		local remaining = SESSION_TTL_SECONDS - (os.clock() - session.updatedAt)
		if remaining > 0 then
			task.delay(remaining, expireWhenIdle)
			return
		end
		session.expiryArmed = nil
		local function expireIdle()
			-- The exclusive queue may have waited behind a request that renewed
			-- the lease. Recheck the idle deadline after acquiring the gate.
			if values[key] ~= session then return end
			if os.clock() - session.updatedAt >= SESSION_TTL_SECONDS then
				expireSession(values, key, session)
			end
			if values[key] == session and not nativeWorkPending(session) then
				armSessionExpiry(values, key, session)
			end
		end
		if session.scheduleExpiry then
			session.scheduleExpiry(expireIdle)
		else
			expireIdle()
		end
	end
	task.delay(SESSION_TTL_SECONDS, expireWhenIdle)
end

BridgeEditorSync._undoHistory = {
	pauseToken = "__ReniumPause",
	resumeToken = "__ReniumResume",
	depth = 0,
}

function BridgeEditorSync._undoHistory.pause(): boolean
	local state = BridgeEditorSync._undoHistory
	if state.depth > 0 then
		state.depth += 1
		return true
	end
	local ok = pcall(
		ChangeHistoryService.FinishRecording,
		ChangeHistoryService,
		state.pauseToken,
		Enum.FinishRecordingOperation.Cancel
	)
	if not ok then
		return false
	end
	state.depth = 1
	return true
end

function BridgeEditorSync._undoHistory.resume()
	local state = BridgeEditorSync._undoHistory
	if state.depth <= 0 then
		return
	end
	state.depth -= 1
	if state.depth == 0 then
		pcall(
			ChangeHistoryService.FinishRecording,
			ChangeHistoryService,
			state.resumeToken,
			Enum.FinishRecordingOperation.Commit
		)
	end
end

function BridgeEditorSync._undoHistory.withSuppressed(enabled: boolean, callback, ...)
	if not enabled then
		return callback(...)
	end
	if not BridgeEditorSync._undoHistory.pause() then
		return callback(...)
	end
	local results = table.pack(pcall(callback, ...))
	BridgeEditorSync._undoHistory.resume()
	if not results[1] then
		error(results[2], 0)
	end
	return table.unpack(results, 2, results.n)
end

function BridgeEditorSync._undoHistory.withUnpaused(waitFn)
	local state = BridgeEditorSync._undoHistory
	local savedDepth = state.depth
	if savedDepth > 0 then
		state.depth = 0
		pcall(
			ChangeHistoryService.FinishRecording,
			ChangeHistoryService,
			state.resumeToken,
			Enum.FinishRecordingOperation.Commit
		)
	end
	local results = table.pack(pcall(waitFn))
	if savedDepth > 0 then
		local rePaused = pcall(
			ChangeHistoryService.FinishRecording,
			ChangeHistoryService,
			state.pauseToken,
			Enum.FinishRecordingOperation.Cancel
		)
		if rePaused then
			state.depth = savedDepth
		end
	end
	if not results[1] then
		error(results[2], 0)
	end
	return table.unpack(results, 2, results.n)
end

local function finishHistoryRecording(recording: any?, operation: any?)
	if recording == nil then
		return
	end
	local finishOperation = operation or Enum.FinishRecordingOperation.Commit
	ChangeHistoryService:FinishRecording(recording, finishOperation)
end

local function restoreExplorerSelection(selected: { Instance }, replacements: { [Instance]: Instance }?)
	local restored = {}
	for _, instance in ipairs(selected) do
		local candidate = if replacements ~= nil then replacements[instance] or instance else instance
		if typeof(candidate) == "Instance" and (candidate.Parent ~= nil or candidate:IsDescendantOf(game)) then
			restored[#restored + 1] = candidate
		end
	end
	Selection:Set(restored)
end

local function cancelExpectedEvent(ctx: { [string]: any }?, token: any)
	if token ~= nil and ctx ~= nil then
		ctx.cancelExpectedEvent(token)
	end
end

local function markTransactionMutation(ctx: { [string]: any }?)
	if ctx ~= nil and type(ctx.editorTransaction) == "table" then
		ctx.editorTransaction.mutated = true
	end
end

local function markLiveMutation(ctx: { [string]: any }?, instance: Instance?)
	if instance ~= nil and (instance == game or instance:IsDescendantOf(game)) then
		markTransactionMutation(ctx)
	end
end

local function rememberPlacement(ctx: { [string]: any }?, instance: Instance)
	if ctx ~= nil and type(ctx.editorTransaction) == "table" then
		BridgeInstanceSwap.remember(ctx.editorTransaction.placements, instance)
	end
end

local function setParentForSync(instance: Instance, parent: Instance?, ctx: { [string]: any }?, serializedInsertion: boolean?)
	if ctx and ctx.assertSessionOwnership then
		ctx.assertSessionOwnership()
	end
	if instance.Parent == parent then
		return
	end
	if instance:IsA("PackageLink") then
		error("PackageLink instances cannot be reparented")
	end
	local viewport = Workspace.CurrentCamera
	if viewport ~= nil and viewport.Parent ~= Workspace and viewport ~= instance
		and viewport:IsDescendantOf(instance)
		and (parent == nil or parent ~= Workspace and not parent:IsDescendantOf(Workspace))
	then
		-- Detaching its ancestor makes Studio allocate a replacement camera.
		-- Keep the existing viewport live before changing that ancestor.
		setParentForSync(viewport, Workspace, ctx)
	end
	local wasLive = instance:IsDescendantOf(game)
	rememberPlacement(ctx, instance)
	local token = if ctx ~= nil then ctx.expectParentChange(instance, parent, serializedInsertion) else nil
	local ok, result = pcall(function()
		instance.Parent = parent
	end)
	if not ok then
		cancelExpectedEvent(ctx, token)
		error(result, 0)
	end
	if wasLive or instance:IsDescendantOf(game) then
		markTransactionMutation(ctx)
	end
	if instance.Parent ~= parent then
		cancelExpectedEvent(ctx, token)
		local target = if parent == nil then "nil" else parent:GetFullName()
		error(`Roblox rejected parenting {instance:GetFullName()} to {target}`, 0)
	end
	if token ~= nil and token.complete then
		token.complete()
	end
end

local function setNameForSync(instance: Instance, name: string, ctx: { [string]: any }?)
	if instance.Name == name then
		return
	end
	if instance:IsA("PackageLink") then
		error("PackageLink instances cannot be renamed")
	end
	rememberPlacement(ctx, instance)
	local token = if ctx ~= nil then ctx.expectPropertyEvent(instance, "Name", name) else nil
	local ok, result = pcall(function()
		instance.Name = name
	end)
	if not ok then
		cancelExpectedEvent(ctx, token)
		error(result, 0)
	end
	markLiveMutation(ctx, instance)
	if instance.Name ~= name then
		cancelExpectedEvent(ctx, token)
		error(`Roblox rejected renaming {instance:GetFullName()} to {name}`, 0)
	end
end

local function setCurrentCameraForSync(camera: Camera?, ctx: { [string]: any }?)
	if Workspace.CurrentCamera == camera then
		return
	end
	local token = if ctx ~= nil then ctx.expectPropertyEvent(Workspace, "CurrentCamera", camera) else nil
	local ok, result = pcall(function()
		Workspace.CurrentCamera = camera
	end)
	if not ok then
		cancelExpectedEvent(ctx, token)
		error(result, 0)
	end
	markLiveMutation(ctx, Workspace)
	if Workspace.CurrentCamera ~= camera then
		cancelExpectedEvent(ctx, token)
		error("Roblox did not retain Workspace.CurrentCamera", 0)
	end
end

local function removeInstanceForUndo(instance: Instance, ctx: { [string]: any }?, retainedParent: Instance?)
	if instance:IsA("PackageLink") then
		error(`PackageLink instances cannot be removed directly: {instance:GetFullName()}`)
	end
	setParentForSync(instance, retainedParent, ctx)
end

local pathKey = BridgeIdentity.pathKey
local pathCacheKey = BridgeIdentity.pathCacheKey
local resolveOrdinalChild = BridgeIdentity.resolveOrdinalChild
local resolvePathSegments = BridgeIdentity.resolvePathSegments

local function containsPackageLink(root: Instance): boolean
	return root:IsA("PackageLink") or root:FindFirstChildWhichIsA("PackageLink", true) ~= nil
end

local function settingsIdText(raw: any): string?
	if raw == nil then
		return nil
	end
	local text = string.match(tostring(raw), "^%s*(.-)%s*$") or ""
	if text == "" then
		return nil
	end
	return text
end

local function strongSettingsId(raw: any): boolean
	local settingsId = settingsIdText(raw)
	return settingsId ~= nil and string.sub(settingsId, 1, 6) == "debug:"
end

local liveInstance = BridgeIdentity.liveInstance

-- The instance an earlier request named by this id. The files keep the debug
-- ids of the session that wrote them, so the same id can be the one Studio
-- gave another instance in this session: where the path of the request leads to
-- that one, it is meant.
local function matchedSettingsInstance(
	serviceName: string,
	rawSettingsId: any,
	ctx: { [string]: any },
	pathSegments: any,
	pathOrdinals: any,
	resolveCache: { [string]: any }?
): Instance?
	local settingsId = settingsIdText(rawSettingsId)
	if settingsId == nil or type(ctx.matchedSettingsInstancesByService) ~= "table" then
		return nil
	end
	local serviceMatches = ctx.matchedSettingsInstancesByService[serviceName]
	if type(serviceMatches) ~= "table" then
		return nil
	end
	local instance = liveInstance(serviceMatches[settingsId])
	if instance == nil then
		serviceMatches[settingsId] = nil
	elseif type(pathSegments) == "table" and strongSettingsId(settingsId) then
		local there = resolvePathSegments(pathSegments, resolveCache, pathOrdinals, ctx.resolveChildIndex)
		if there ~= nil and there ~= instance and "debug:" .. there:GetDebugId(32) == settingsId then
			return there
		end
	end
	return instance
end

local function rememberMatchedSettingsInstance(
	serviceName: string,
	rawSettingsId: any,
	instance: Instance,
	ctx: { [string]: any },
	importing: { [string]: any }?
)
	local settingsId = settingsIdText(rawSettingsId)
	if settingsId == nil or liveInstance(instance) == nil then
		return
	end
	if type(ctx.matchedSettingsInstancesByService) ~= "table" then
		ctx.matchedSettingsInstancesByService = {}
	end
	local serviceMatches = ctx.matchedSettingsInstancesByService[serviceName]
	if type(serviceMatches) ~= "table" then
		serviceMatches = {}
		ctx.matchedSettingsInstancesByService[serviceName] = serviceMatches
	end
	-- One settings id names one instance; a stale binding to another live
	-- object would make the next export emit the id twice.
	local previous = liveInstance(serviceMatches[settingsId])
	local session = importing or ctx.editorTransaction
	if session ~= nil and (previous ~= instance
		or not strongSettingsId(settingsId) and (ctx.matchedSettingsIdByInstance or {})[instance] ~= settingsId) then
		BridgeEditorSync._keepIdentity(session, serviceName, settingsId, instance, ctx)
	end
	if previous ~= nil and previous ~= instance and type(ctx.matchedSettingsIdByInstance) == "table"
		and ctx.matchedSettingsIdByInstance[previous] == settingsId then
		ctx.matchedSettingsIdByInstance[previous] = nil
		ctx.matchedSettingsIdVersion = (tonumber(ctx.matchedSettingsIdVersion) or 0) + 1
	end
	serviceMatches[settingsId] = instance
	if settingsId ~= "1" and not strongSettingsId(settingsId) then
		if type(ctx.matchedSettingsIdByInstance) ~= "table" then
			ctx.matchedSettingsIdByInstance = setmetatable({}, { __mode = "k" })
		end
		if ctx.matchedSettingsIdByInstance[instance] ~= settingsId then
			BridgeEditorSync._giveUpId(session, serviceName, instance, ctx)
			ctx.matchedSettingsIdByInstance[instance] = settingsId
			ctx.matchedSettingsIdVersion = (tonumber(ctx.matchedSettingsIdVersion) or 0) + 1
		end
	end
	if type(ctx.settingsIdLookupByService) == "table" then
		local cached = ctx.settingsIdLookupByService[serviceName]
		if type(cached) == "table" and type(cached.lookup) == "table" then
			cached.lookup[settingsId] = instance
		end
	end
end

-- What an id and its instances were to each other before a push binds them
-- anew, for `_restoreIdentities` to give back when Studio does not keep the push.
function BridgeEditorSync._keepIdentity(session: { [string]: any }, serviceName: string, settingsId: string,
	instance: Instance, ctx: { [string]: any })
	local former = session.formerIdentities
	if former == nil then
		former = { byService = {}, byInstance = {} }
		session.formerIdentities = former
	end
	local byId = former.byService[serviceName]
	if byId == nil then
		byId = {}
		former.byService[serviceName] = byId
	end
	local previous = ctx.matchedSettingsInstancesByService[serviceName][settingsId]
	if byId[settingsId] == nil then
		byId[settingsId] = previous or false
	end
	local ids = ctx.matchedSettingsIdByInstance or {}
	for _, bound in { instance, previous } do
		if former.byInstance[bound] == nil then
			former.byInstance[bound] = ids[bound] or false
		end
	end
end

-- An instance that a push gives another id no longer goes by the one it had: a
-- row with that id is another instance's now.
function BridgeEditorSync._giveUpId(session: { [string]: any }?, serviceName: string, instance: Instance, ctx: { [string]: any })
	local former = ctx.matchedSettingsIdByInstance[instance]
	local serviceMatches = ctx.matchedSettingsInstancesByService[serviceName]
	if former == nil or serviceMatches[former] ~= instance then
		return
	end
	if session ~= nil then
		BridgeEditorSync._keepIdentity(session, serviceName, former, instance, ctx)
	end
	serviceMatches[former] = nil
	local cached = if type(ctx.settingsIdLookupByService) == "table" then ctx.settingsIdLookupByService[serviceName] else nil
	if type(cached) == "table" and type(cached.lookup) == "table" and cached.lookup[former] == instance then
		cached.lookup[former] = nil
	end
end

function BridgeEditorSync._restoreIdentities(session: { [string]: any }, replacements: { [Instance]: Instance }, ctx: { [string]: any })
	local former = session.formerIdentities
	if former == nil then
		return
	end
	session.formerIdentities = nil
	for serviceName, byId in former.byService do
		local serviceMatches = ctx.matchedSettingsInstancesByService[serviceName]
		if serviceMatches == nil then
			serviceMatches = {}
			ctx.matchedSettingsInstancesByService[serviceName] = serviceMatches
		end
		for settingsId, instance in byId do
			serviceMatches[settingsId] = if instance then replacements[instance] or instance else nil
		end
		if type(ctx.settingsIdLookupByService) == "table" then
			ctx.settingsIdLookupByService[serviceName] = nil
		end
	end
	local ids = ctx.matchedSettingsIdByInstance
	if ids ~= nil then
		for instance in former.byInstance do
			ids[instance] = nil
		end
		for instance, settingsId in former.byInstance do
			if settingsId then
				ids[replacements[instance] or instance] = settingsId
			end
		end
		ctx.matchedSettingsIdVersion = (tonumber(ctx.matchedSettingsIdVersion) or 0) + 1
	end
end

-- Parent indices keep identity metadata linear even for deeply nested imports.
-- Validate before importing; resolving it later never accepts an approximate path.
-- The strings arrive as one base64 text joined by NUL, with their count, or
-- as an array when one of them holds NUL.
local function validatedImportIdentities(raw: any, rootCount: number, budget: (((number) -> ())?) -> boolean): any
	if raw == nil then return nil end
	if type(raw) ~= "table" or type(raw.nodes) ~= "string" then
		error("Invalid imported instance identities")
	end
	local observeWait, finishWork = BridgeConnection.profileWaitObserver(
		"import identity metadata: scheduler yield", "import identity metadata: validation work")
	local strings, stringCount
	if type(raw.stringText) == "string" then
		stringCount = raw.stringCount
		if type(stringCount) ~= "number" or stringCount < 0 or stringCount % 1 ~= 0 then
			error("Imported identity string count is invalid")
		end
		strings = if stringCount == 0 then {} else string.split(
			buffer.tostring(EncodingService:Base64Decode(buffer.fromstring(raw.stringText))), "\0")
		if #strings ~= stringCount then
			error("Imported identity strings do not match their count")
		end
	else
		local isArray
		isArray, stringCount = denseArrayLength(raw.strings)
		if not isArray then
			error("Imported identity strings must be an array")
		end
		strings = raw.strings
		for _, value in ipairs(strings) do
			budget(observeWait)
			if type(value) ~= "string" then
				error("Imported identity strings must be strings")
			end
		end
	end
	local nodes = EncodingService:Base64Decode(buffer.fromstring(raw.nodes))
	local bytes = buffer.len(nodes)
	if bytes == 0 or bytes % 20 ~= 0 then
		error("Imported identity tree is truncated")
	end
	local ids = {}
	for offset = 0, bytes - 20, 20 do
		budget(observeWait)
		local parent, ordinal = buffer.readu32(nodes, offset), buffer.readu32(nodes, offset + 4)
		if parent >= offset / 20 + 1 or ordinal == 0 or (parent == 0 and ordinal > rootCount) then
			error("Invalid imported identity parent or ordinal")
		end
		for field = 8, 16, 4 do
			if buffer.readu32(nodes, offset + field) >= stringCount then
				error("Imported identity string index is out of range")
			end
		end
		local id = strings[buffer.readu32(nodes, offset + 16) + 1]
		if id ~= "" then
			if ids[id] then
				error("Duplicate imported settings id")
			end
			ids[id] = true
		end
	end
	if finishWork then
		finishWork()
	end
	return { strings = strings, nodes = nodes }
end

-- A row takes the one addition the import observed under the row's parent
-- with the row's name when no other row under that parent has the name and
-- the addition's parent, name and class agree: the creation receipt proved
-- the import created it. Only Studio's child order tells same-named siblings
-- apart, so their rows, and any row no single addition answers, are found
-- among their parent's children. `additions` maps each receipted addition of
-- the group's service to the parent it arrived under. An empty `byParent` is
-- first filled with those additions by parent and name (false for a name two
-- of them share); the service's other groups reuse it.
local function prepareImportedIdentities(group: any, budget: (((number) -> ())?) -> boolean,
	additions: { [Instance]: Instance }?, byParent: { [Instance]: { [string]: any } }?)
	local identities = group.instanceIdentities
	if identities == nil then return end
	local nodes, strings = identities.nodes, identities.strings
	local bytes = buffer.len(nodes)
	local readu32 = buffer.readu32
	local instances, childrenByParent, seen, repeated = table.create(bytes // 20), {}, {}, {}
	for offset = 4, bytes - 16, 20 do
		if readu32(nodes, offset) > 1 then
			local parent = readu32(nodes, offset - 4)
			local names = repeated[parent] or {}
			repeated[parent] = names
			names[readu32(nodes, offset + 4)] = true
		end
	end
	local started = os.clock()
	local childCalls, arrived = 0, 0
	local observeWait, finishWork = BridgeConnection.profileWaitObserver(
		"import live identities: scheduler yield", "import live identities: validation work")
	if byParent ~= nil and next(byParent) == nil then
		for addition, parent in pairs(additions or {}) do
			budget(observeWait)
			local named = byParent[parent]
			if named == nil then
				named = {}
				byParent[parent] = named
			end
			local additionName = addition.Name
			named[additionName] = if named[additionName] == nil then addition else false
		end
	end
	for offset = 0, bytes - 20, 20 do
		budget(observeWait)
		local parent, ordinal = readu32(nodes, offset), readu32(nodes, offset + 4)
		local nameIndex = readu32(nodes, offset + 8)
		local name, class = strings[nameIndex + 1], strings[readu32(nodes, offset + 12) + 1]
		local instance = nil
		if parent ~= 0 and byParent ~= nil then
			local repeatedParent = repeated[parent]
			local named = if not (repeatedParent ~= nil and repeatedParent[nameIndex])
				then byParent[instances[parent]] else nil
			local candidate = if named ~= nil then named[name] else nil
			if candidate and not seen[candidate] and candidate.ClassName == class and candidate.Parent == instances[parent] then
				instance = candidate
				arrived += 1
			end
		end
		if instance == nil then
			if parent == 0 then
				instance = group.incomingByPayloadIndex[ordinal]
			else
				local byName = childrenByParent[parent]
				if byName == nil then
					byName = {}
					childCalls += 1
					for _, child in ipairs(instances[parent]:GetChildren()) do
						budget(observeWait)
						local childName = child.Name
						local siblings = byName[childName]
						if siblings == nil then
							byName[childName] = child
						elseif typeof(siblings) == "Instance" then
							byName[childName] = { siblings, child }
						else
							siblings[#siblings + 1] = child
						end
					end
					childrenByParent[parent] = byName
				end
				local siblings = byName[name]
				instance = if typeof(siblings) == "Instance" then (if ordinal == 1 then siblings else nil)
					else siblings and siblings[ordinal]
			end
			if instance == nil or instance.Name ~= name or instance.ClassName ~= class or seen[instance]
				or (parent ~= 0 and instance.Parent ~= instances[parent]) then
				if #name > 100 then
					error(`Instance name has {#name} bytes and Studio keeps 100: {string.sub(name, 1, 40)}...`)
				end
				local parentObj = if parent == 0 then group.target else instances[parent]
				local parentDesc = if parentObj == nil then "nil"
					elseif type(parentObj.GetFullName) == "function" then parentObj:GetFullName()
					else tostring(parentObj.Name)
				local actualDesc = if instance == nil then "nil"
					else `{instance.Name} ({instance.ClassName}) seen={tostring(seen[instance] == true)}`
				error(`Imported instance identity does not match the payload: expected {name} ({class}) #{ordinal} under {parentDesc}, got {actualDesc}`)
			end
		end
		seen[instance] = true
		instances[#instances + 1] = instance
	end
	group.importedSettingsInstances = instances
	if finishWork then
		finishWork()
	end
	BridgeConnection.profileStep("import live identity traversal", started,
		{ instances = #instances, calls = childCalls, arrived = arrived })
end

-- Bind actual imported objects before any later rename/reparent can change a
-- path. Retention may substitute a live package object for a staged duplicate.
-- Imported rows bind their ids here as rememberMatchedSettingsInstance binds
-- one; an id without surrounding whitespace needs no trimming.
local function rememberImportedIdentities(prepared: { any }, ctx: { [string]: any }, aliases: { [Instance]: Instance }?,
	budget: (((number) -> ())?) -> boolean, session: { [string]: any }?)
	local observeWait, finishWork = BridgeConnection.profileWaitObserver(
		"import identity registration: scheduler yield", "import identity registration: binding work")
	local readu32 = buffer.readu32
	local strByte = string.byte
	local strSub = string.sub
	local yielded = false
	for _, group in ipairs(prepared) do
		for index, settingsId in ipairs(group.rootSettingsIds or {}) do
			if budget(observeWait) then
				yielded = true
			end
			local instance = group.incomingByPayloadIndex[index]
			if settingsId ~= "" and instance ~= nil then
				rememberMatchedSettingsInstance(group.serviceName, settingsId, if aliases then aliases[instance] or instance else instance, ctx, session)
			end
		end
		local imported = group.importedSettingsInstances
		if imported == nil or #imported == 0 then
			continue
		end
		-- Other requests may replace these tables while the loop yields.
		local serviceMatches, byInstance, lookup
		local function readTables()
			if type(ctx.matchedSettingsInstancesByService) ~= "table" then
				ctx.matchedSettingsInstancesByService = {}
			end
			serviceMatches = ctx.matchedSettingsInstancesByService[group.serviceName]
			if type(serviceMatches) ~= "table" then
				serviceMatches = {}
				ctx.matchedSettingsInstancesByService[group.serviceName] = serviceMatches
			end
			if type(ctx.matchedSettingsIdByInstance) ~= "table" then
				ctx.matchedSettingsIdByInstance = setmetatable({}, { __mode = "k" })
			end
			byInstance = ctx.matchedSettingsIdByInstance
			local cached = if type(ctx.settingsIdLookupByService) == "table" then ctx.settingsIdLookupByService[group.serviceName] else nil
			lookup = if type(cached) == "table" and type(cached.lookup) == "table" then cached.lookup else nil
		end
		readTables()
		local nodes, strings = group.instanceIdentities.nodes, group.instanceIdentities.strings
		local versionBumps = 0
		for index, instance in ipairs(imported) do
			if not instance then
				continue
			end
			if budget(observeWait) then
				yielded = true
				readTables()
			end
			local raw = strings[readu32(nodes, (index - 1) * 20 + 16) + 1]
			local first, last = strByte(raw, 1), strByte(raw, -1)
			if first == nil then
				continue
			end
			local settingsId = if first > 32 and last > 32
				then raw else settingsIdText(raw)
			local target = if aliases then aliases[instance] or instance else instance
			if settingsId == nil or ((yielded or aliases ~= nil) and liveInstance(target) == nil) then
				continue
			end
			local previous = serviceMatches[settingsId]
			-- A new instance goes with the push that made it, and its id with it.
			if session ~= nil and (previous ~= nil and previous ~= target
				or byInstance[target] ~= nil and byInstance[target] ~= settingsId) then
				BridgeEditorSync._keepIdentity(session, group.serviceName, settingsId, target, ctx)
			end
			if previous ~= nil and previous ~= target and byInstance[previous] == settingsId and liveInstance(previous) ~= nil then
				byInstance[previous] = nil
				versionBumps += 1
			end
			serviceMatches[settingsId] = target
			if settingsId ~= "1" and (first ~= 100 or strSub(settingsId, 1, 6) ~= "debug:") and byInstance[target] ~= settingsId then
				if byInstance[target] ~= nil then
					BridgeEditorSync._giveUpId(session, group.serviceName, target, ctx)
				end
				byInstance[target] = settingsId
				versionBumps += 1
			end
			if lookup then
				lookup[settingsId] = target
			end
		end
		if versionBumps > 0 then
			ctx.matchedSettingsIdVersion = (tonumber(ctx.matchedSettingsIdVersion) or 0) + versionBumps
		end
	end
	if finishWork then
		finishWork()
	end
end

-- The store identity a capture reports for an instance a push identified. The
-- identity is one of a single service's store, so it is reported only while
-- the instance is inside that service: moved to another service it is a new
-- instance of that store, where the same id may name something else.
local function capturedSettingsId(instance: Instance, ctx: { [string]: any }): string?
	local byInstance = ctx.matchedSettingsIdByInstance
	local settingsId = if type(byInstance) == "table" then settingsIdText(byInstance[instance]) else nil
	if
		settingsId == nil
		or liveInstance(instance) == nil
		or type(ctx.matchedSettingsInstancesByService) ~= "table"
	then
		return nil
	end
	for serviceName, serviceMatches in pairs(ctx.matchedSettingsInstancesByService) do
		if serviceMatches[settingsId] == instance and instance:IsDescendantOf(game:GetService(serviceName)) then
			return settingsId
		end
	end
	return nil
end

local function clearMatchedSettingsInstances(serviceName: string, ctx: { [string]: any })
	if type(ctx.matchedSettingsInstancesByService) == "table" then
		local serviceMatches = ctx.matchedSettingsInstancesByService[serviceName]
		if type(serviceMatches) == "table" and type(ctx.matchedSettingsIdByInstance) == "table" then
			local service = game:GetService(serviceName)
			for settingsId, candidate in pairs(serviceMatches) do
				local instance = liveInstance(candidate)
				if
					instance ~= nil
					and instance:IsDescendantOf(service)
					and ctx.matchedSettingsIdByInstance[instance] == settingsId
				then
					if ctx.editorTransaction ~= nil then
						BridgeEditorSync._keepIdentity(ctx.editorTransaction, serviceName, settingsId, instance, ctx)
					end
					ctx.matchedSettingsIdByInstance[instance] = nil
					ctx.matchedSettingsIdVersion = (tonumber(ctx.matchedSettingsIdVersion) or 0) + 1
				end
			end
		end
		ctx.matchedSettingsInstancesByService[serviceName] = nil
	end
	if type(ctx.settingsIdLookupByService) == "table" then
		ctx.settingsIdLookupByService[serviceName] = nil
	end
end

local function getStateForService(serviceName: string, ctx: { [string]: any }): any
	if serviceName == "" then
		return nil
	end
	return ctx.getState(serviceName)
end

local function parseInstanceIndexId(settingsId: string, identityModule: any): number?
	local index = identityModule.parseInstanceIndexId(settingsId)
	if type(index) == "number" then
		return index
	end
	return tonumber(settingsId, 16)
end

local function settingsIdLookupForService(serviceName: string, ctx: { [string]: any })
	if serviceName == "" then
		return nil, nil
	end
	if type(ctx.settingsIdLookupByService) ~= "table" then
		ctx.settingsIdLookupByService = {}
	end
	local cached = ctx.settingsIdLookupByService[serviceName]
	if type(cached) == "table" then
		return cached.lookup, cached.state
	end

	local lookup = {}
	local state = getStateForService(serviceName, ctx)
	if state ~= nil and type(state.instances) == "table" then
		local identityModule = ctx.identityModule
		for index, candidate in ipairs(state.instances) do
			local instance = liveInstance(candidate)
			if instance ~= nil then
				lookup[string.format("%x", index)] = instance
				if type(state.instanceIdByInstance) == "table" then
					local instanceId = state.instanceIdByInstance[instance]
					if type(instanceId) == "number" and instanceId >= 1 then
						lookup[string.format("%x", instanceId)] = instance
					elseif type(instanceId) == "string" and instanceId ~= "" then
						lookup[instanceId] = instance
					end
				end
				-- Identity lookups read the live debug id; the snapshot's
				-- positional list may predate later tree changes.
				local debugId = identityModule.getDebugId(instance)
				if type(debugId) == "string" and debugId ~= "" then
					lookup["debug:" .. debugId] = instance
				end
			end
		end
	end
	if type(ctx.matchedSettingsInstancesByService) == "table" then
		local serviceMatches = ctx.matchedSettingsInstancesByService[serviceName]
		if type(serviceMatches) == "table" then
			for settingsId, candidate in pairs(serviceMatches) do
				local instance = liveInstance(candidate)
				if instance ~= nil then
					lookup[settingsId] = instance
				else
					serviceMatches[settingsId] = nil
				end
			end
		end
	end
	ctx.settingsIdLookupByService[serviceName] = {
		lookup = lookup,
		state = state,
	}
	return lookup, state
end

local function resolveInstanceBySettingsId(serviceName: string, rawSettingsId: any, ctx: { [string]: any }): Instance?
	local settingsId = settingsIdText(rawSettingsId)
	if settingsId == nil then
		return nil
	end
	local lookup = settingsIdLookupForService(serviceName, ctx)
	if type(lookup) ~= "table" then
		return nil
	end

	local instance = liveInstance(lookup[settingsId])
	if instance ~= nil then
		if not strongSettingsId(settingsId) or "debug:" .. tostring(instance:GetDebugId(32)) == settingsId then
			return instance
		end
		lookup[settingsId] = nil
		instance = nil
	end
	if strongSettingsId(settingsId) then
		local state = getStateForService(serviceName, ctx)
		if state ~= nil and type(state.instances) == "table" then
			-- One pass lists every instance of this state by its live id. An
			-- id that is still missing belongs to none of them, so the misses
			-- after it cost nothing until the state changes: a store pulled in
			-- an earlier Studio session misses on every id it holds.
			local cached = ctx.settingsIdLookupByService[serviceName]
			if
				type(cached) == "table"
				and (cached.listedState ~= state or cached.listedCount ~= #state.instances)
			then
				cached.listedState = state
				cached.listedCount = #state.instances
				for _, candidate in ipairs(state.instances) do
					local live = liveInstance(candidate)
					if live ~= nil then
						lookup["debug:" .. tostring(live:GetDebugId(32))] = live
					end
				end
			end
			return liveInstance(lookup[settingsId])
		end
		return nil
	end
	local index = parseInstanceIndexId(settingsId, ctx.identityModule)
	if index and index >= 1 then
		instance = liveInstance(lookup[string.format("%x", index)])
		if instance ~= nil then
			return instance
		end
	end
	return nil
end

local function instanceMatchesExpectedClass(instance: Instance, expectedClassName: any): boolean
	local className = tostring(expectedClassName or "")
	return className == "" or instance.ClassName == className
end

local function instanceMatchesExpectedName(instance: Instance, pathSegments: any): boolean
	if type(pathSegments) ~= "table" then
		return true
	end
	local expectedName = pathSegments[#pathSegments]
	return type(expectedName) ~= "string" or instance.Name == expectedName
end

local function matchingChangeInstance(
	instance: Instance?,
	change: { [string]: any },
	allowClassMismatch: boolean?
): Instance?
	if
		instance ~= nil
		and instanceMatchesExpectedName(instance, change.pathSegments)
		and (allowClassMismatch or instanceMatchesExpectedClass(instance, change.className))
	then
		return instance
	end
	return nil
end

local function resolveInstance(
	change: { [string]: any },
	ctx: { [string]: any },
	allowClassMismatch: boolean?
): Instance?
	local serviceName = tostring(change.service or "")
	local pathSegments = change.pathSegments
	if type(pathSegments) == "table" and #pathSegments > 0 then
		if #pathSegments == 1 and tostring(pathSegments[1]) == serviceName then
			local service = game:GetService(serviceName)
			if service ~= nil and instanceMatchesExpectedClass(service, change.className) then
				return service
			end
		end
	end
	if type(pathSegments) == "table" and ctx.resolveStagedPath ~= nil then
		local staged, isLive = ctx.resolveStagedPath(pathSegments, change.pathOrdinals, ctx.resolveChildIndex)
		staged = if isLive then nil else matchingChangeInstance(staged, change, allowClassMismatch)
		if staged ~= nil then
			return staged
		end
	end
	local persistent = matchingChangeInstance(
		matchedSettingsInstance(serviceName, change.settingsId, ctx, pathSegments, change.pathOrdinals, ctx.resolveCache),
		change,
		allowClassMismatch
	)
	-- A replaced service parks its outgoing children in the transaction's
	-- staging folder. An identity that now points there names the old copy;
	-- the path below finds the imported one.
	if persistent ~= nil and persistent:IsDescendantOf(game:GetService(serviceName)) then
		return persistent
	end
	if type(pathSegments) == "table" and #pathSegments > 0 then
		local pathInstance =
			resolvePathSegments(pathSegments, ctx.resolveCache, change.pathOrdinals, ctx.resolveChildIndex)
		if
			pathInstance ~= nil and (allowClassMismatch or instanceMatchesExpectedClass(pathInstance, change.className))
		then
			return pathInstance
		end
		return nil
	end
	return matchingChangeInstance(
		resolveInstanceBySettingsId(serviceName, change.settingsId, ctx),
		change,
		allowClassMismatch
	)
end

local function parentPathOrdinals(pathOrdinals: any): { any }
	local out = {}
	if type(pathOrdinals) ~= "table" then
		return out
	end
	for i = 1, #pathOrdinals - 1 do
		out[i] = pathOrdinals[i]
	end
	return out
end

local function resolveParent(change: { [string]: any }, resolveCache: { [string]: any }?): Instance?
	local pathSegments = cloneArray(change.pathSegments)
	if #pathSegments <= 1 then
		return nil
	end
	table.remove(pathSegments, #pathSegments)
	return resolvePathSegments(pathSegments, resolveCache, parentPathOrdinals(change.pathOrdinals))
end

local function parentPathSegments(pathSegments: { any }): { any }
	local out = table.create(math.max(#pathSegments - 1, 0))
	for i = 1, #pathSegments - 1 do
		out[i] = tostring(pathSegments[i])
	end
	return out
end

local function entryParentKey(entry: { [string]: any }): string
	return pathCacheKey(parentPathSegments(entry.pathSegments), parentPathOrdinals(entry.pathOrdinals))
end

local function resolveEntryParent(
	entry: { [string]: any },
	resolvedEntries: { [string]: any }?,
	ctx: { [string]: any }
): Instance?
	local parentKey = entryParentKey(entry)
	if type(resolvedEntries) == "table" then
		-- The parent can have come with an earlier batch of the same rows.
		local parent = liveInstance(resolvedEntries[parentKey])
			or matchedSettingsInstance(
				tostring(entry.pathSegments[1]),
				entry.parentSettingsId,
				ctx,
				parentPathSegments(entry.pathSegments),
				parentPathOrdinals(entry.pathOrdinals)
			)
		if parent ~= nil then
			return parent
		end
	end
	return resolvePathSegments(
		parentPathSegments(entry.pathSegments),
		nil,
		parentPathOrdinals(entry.pathOrdinals),
		ctx.resolveChildIndex
	)
end

local function syncEntryPlacement(
	entry: { [string]: any },
	instance: Instance,
	stats: { [string]: any },
	resolvedEntries: { [string]: any }?,
	ctx: { [string]: any }
)
	local parent = resolveEntryParent(entry, resolvedEntries, ctx)
	if parent == nil then
		error("Cannot place instance; parent path was not found: " .. tostring(entry.key))
	end
	if instance.Parent ~= parent then
		setParentForSync(instance, parent, ctx)
		stats.propertyUpdated += 1
	end
	local nextName = tostring(entry.pathSegments[#entry.pathSegments] or instance.Name)
	if nextName ~= "" and instance.Name ~= nextName then
		setNameForSync(instance, nextName, ctx)
		stats.propertyUpdated += 1
	end
end

local function instanceSettingsIdKeys(
	serviceName: string,
	instance: Instance,
	ctx: { [string]: any }
): { [string]: boolean }
	local keys = {}
	local state = getStateForService(serviceName, ctx)
	if state == nil then
		return keys
	end
	if type(state.instanceIdByInstance) == "table" then
		local instanceId = state.instanceIdByInstance[instance]
		if type(instanceId) == "number" and instanceId >= 1 then
			keys[string.format("%x", instanceId)] = true
		elseif type(instanceId) == "string" and instanceId ~= "" then
			keys[instanceId] = true
		end
	end
	if type(state.instanceIndexByInstance) == "table" then
		local instanceIndex = state.instanceIndexByInstance[instance]
		if type(instanceIndex) == "number" and instanceIndex >= 1 then
			keys[string.format("%x", instanceIndex)] = true
		end
	end
	local identityModule = ctx.identityModule
	local index = identityModule.getCachedInstanceIndex(state, instance)
	if type(index) == "number" and index >= 1 then
		keys[string.format("%x", index)] = true
	end
	local debugId = identityModule.getCachedDebugId(state, instance)
	if type(debugId) == "string" and debugId ~= "" then
		keys["debug:" .. debugId] = true
	end
	return keys
end

local function rememberReplacementIdentity(
	serviceName: string,
	rawSettingsId: any,
	oldInstance: Instance,
	replacement: Instance,
	ctx: { [string]: any }
)
	rememberMatchedSettingsInstance(serviceName, rawSettingsId, replacement, ctx)
	local state = getStateForService(serviceName, ctx)
	if state == nil then
		return
	end
	local keys = instanceSettingsIdKeys(serviceName, oldInstance, ctx)
	local settingsId = settingsIdText(rawSettingsId)
	if settingsId ~= nil then
		keys[settingsId] = true
	end

	local parsedIndex = if settingsId ~= nil then parseInstanceIndexId(settingsId, ctx.identityModule) else nil
	local index = if type(parsedIndex) == "number" and parsedIndex >= 1 then parsedIndex else nil
	if type(state.instances) == "table" then
		local indexedInstance = if index then liveInstance(state.instances[index]) else nil
		if not index or indexedInstance ~= oldInstance then
			for candidateIndex, candidate in ipairs(state.instances) do
				if candidate == oldInstance then
					index = candidateIndex
					break
				end
			end
		end
		if index then
			state.instances[index] = replacement
			keys[string.format("%x", index)] = true
		end
	end

	if type(state.instanceIdByInstance) == "table" then
		local oldId = state.instanceIdByInstance[oldInstance]
		if oldId ~= nil then
			state.instanceIdByInstance[replacement] = oldId
		end
	end
	if type(state.instanceIndexByInstance) == "table" then
		local oldIndex = state.instanceIndexByInstance[oldInstance]
		if oldIndex ~= nil then
			state.instanceIndexByInstance[replacement] = oldIndex
		elseif index then
			state.instanceIndexByInstance[replacement] = index
		end
	end
	if type(state.pathByInstance) == "table" then
		state.pathByInstance[replacement] = nil
	end
	if type(state.pathSegmentsByInstance) == "table" then
		state.pathSegmentsByInstance[replacement] = nil
	end

	if type(ctx.settingsIdLookupByService) == "table" then
		local cached = ctx.settingsIdLookupByService[serviceName]
		if type(cached) == "table" and type(cached.lookup) == "table" then
			for key in pairs(keys) do
				cached.lookup[key] = replacement
			end
		end
	end
end

local function recordDesiredStableEntry(
	entry: { [string]: any },
	serviceName: string,
	instance: Instance?,
	ctx: { [string]: any },
	desiredSettingsIds: { [string]: boolean },
	desiredStableKeys: { [string]: boolean }
)
	local settingsId = entry.settingsId
	if settingsId == nil then
		return
	end
	if instance == nil then
		return
	end
	desiredSettingsIds[settingsId] = true
	for key in pairs(instanceSettingsIdKeys(serviceName, instance, ctx)) do
		desiredSettingsIds[key] = true
	end
	desiredStableKeys[entry.key] = true
end

local function instanceMatchesDesiredSettingsId(
	serviceName: string,
	instance: Instance,
	ctx: { [string]: any },
	desiredSettingsIds: { [string]: boolean }
): boolean
	if not next(desiredSettingsIds) then
		return false
	end
	for key in pairs(instanceSettingsIdKeys(serviceName, instance, ctx)) do
		if desiredSettingsIds[key] then
			return true
		end
	end
	return false
end

local function shouldKeepInstanceByDesiredEntry(
	serviceName: string,
	instance: Instance,
	pathSegments: any,
	pathOrdinals: any,
	ctx: { [string]: any },
	desiredKeys: { [string]: boolean },
	desiredSettingsIds: { [string]: boolean },
	desiredStableKeys: { [string]: boolean }
): boolean
	if instanceMatchesDesiredSettingsId(serviceName, instance, ctx, desiredSettingsIds) then
		return true
	end
	local key = pathSegments and pathCacheKey(pathSegments, pathOrdinals) or ""
	if key ~= "" and desiredStableKeys[key] then
		return false
	end
	return key ~= "" and desiredKeys[key] or false
end

local function assertAllowedService(serviceName: string, ctx: { [string]: any }): Instance
	if serviceName == "" or not ctx.allowedServices[serviceName] then
		error("Refusing editor mutation outside an allowed service: " .. tostring(serviceName))
	end
	return game:GetService(serviceName)
end

local function validateChangePath(change: { [string]: any }, serviceName: string, ctx: { [string]: any })
	local pathSegments = change.pathSegments
	if pathSegments == nil then
		return
	end
	if type(pathSegments) ~= "table" or #pathSegments == 0 then
		error("Editor mutation path must be a non-empty array")
	end
	if #pathSegments > (tonumber(ctx.maxPathSegments) or 128) then
		error("Editor mutation path has too many segments")
	end
	if tostring(pathSegments[1]) ~= serviceName then
		error("Editor mutation path root does not match service: " .. pathKey(pathSegments))
	end
	-- Roblox allows empty instance names; paths identify them with ordinals.
	for _, segment in ipairs(pathSegments) do
		if type(segment) ~= "string" or #segment > 255 then
			error("Editor mutation path contains an invalid segment")
		end
	end
end

local function validatedChangeService(change: any, ctx: { [string]: any }): (string, Instance)
	if type(change) ~= "table" then
		error("Editor mutation entry must be an object")
	end
	local serviceName = tostring(change.service or "")
	local service = assertAllowedService(serviceName, ctx)
	validateChangePath(change, serviceName, ctx)
	return serviceName, service
end

local function assertInstanceInService(instance: Instance, service: Instance)
	if instance ~= service and not instance:IsDescendantOf(service) then
		error("Refusing editor mutation outside service root: " .. instance:GetFullName())
	end
end

local function assertChangeInstanceInService(instance, service, change, ctx)
	local staged = if ctx.resolveStagedPath ~= nil
		then ctx.resolveStagedPath(change.pathSegments, change.pathOrdinals, ctx.resolveChildIndex)
		else nil
	if staged ~= instance then
		assertInstanceInService(instance, service)
	end
end

local function isProtectedWorkspaceCameraInstance(instance: Instance?): boolean
	return instance ~= nil and instance == Workspace.CurrentCamera
end

-- A reference names its target by the settings id the target has in the store
-- of the path's service, or of the holder's service when it has no path. An id
-- this session has matched comes before the stored path, as it does in a place
-- build: another instance can sit at a path the target has left. A debug id can
-- be of an earlier Studio session and name another instance in this one, so
-- before the path it only tells instances of the same path names apart. An
-- instance the same push stages at the path is the target, and an id the
-- service only knows by position never precedes the path. Finding such an id
-- lists the whole service, so it waits until the path leads nowhere.
local function decodeRefValue(raw: { [string]: any }, ctx: { [string]: any }?, serviceName: string?): any
	local hasPath = type(raw.pathSegments) == "table"
	local targetServiceName = if hasPath and #raw.pathSegments > 0
		then tostring(raw.pathSegments[1])
		else serviceName
	if ctx ~= nil and ctx.resolveStagedPath ~= nil and hasPath then
		local staged, isLive = ctx.resolveStagedPath(raw.pathSegments, raw.pathOrdinals, ctx.resolveChildIndex)
		if staged ~= nil and not isLive then
			return staged
		end
	end
	local settingsInstance: Instance? = nil
	local settingsId = nil
	local serviceScoped = ctx ~= nil and type(targetServiceName) == "string" and targetServiceName ~= ""
	if serviceScoped then
		settingsId = raw.settingsId
			or raw.instanceId
			or (if type(raw.debugId) == "string" and raw.debugId ~= "" then "debug:" .. raw.debugId else nil)
		local persistent = matchedSettingsInstance(targetServiceName, settingsId, ctx, raw.pathSegments, raw.pathOrdinals)
		if persistent ~= nil and persistent:IsDescendantOf(game:GetService(targetServiceName)) then
			return persistent
		end
		if hasPath and strongSettingsId(settingsId) then
			settingsInstance = resolveInstanceBySettingsId(targetServiceName, settingsId, ctx)
			if settingsInstance ~= nil and BridgeIdentity.hasPathNames(settingsInstance, raw.pathSegments) then
				return settingsInstance
			end
		end
	end
	if hasPath then
		local instance = resolvePathSegments(
			raw.pathSegments,
			nil,
			raw.pathOrdinals,
			if ctx ~= nil then ctx.resolveChildIndex else nil
		)
		if instance ~= nil then
			return instance
		end
	end
	if serviceScoped and settingsInstance == nil then
		settingsInstance = resolveInstanceBySettingsId(targetServiceName, settingsId, ctx)
	end
	-- A path says which service's store the id is of, so another service's
	-- instance with the same id is not the target. Only an id that is unique
	-- in the place still finds an instance Studio moved to another service.
	local anyService = not hasPath or strongSettingsId(settingsId)
	if ctx ~= nil and serviceScoped and anyService and settingsInstance == nil and type(ctx.allowedServices) == "table" then
		for candidateServiceName, allowed in pairs(ctx.allowedServices) do
			if allowed and candidateServiceName ~= targetServiceName then
				local candidate = resolveInstanceBySettingsId(candidateServiceName, settingsId, ctx)
				if candidate ~= nil then
					if settingsInstance ~= nil and settingsInstance ~= candidate then
						return nil
					end
					settingsInstance = candidate
				end
			end
		end
	end
	return settingsInstance
end

local function decodeValue(raw: any, enumHint: string?, ctx: { [string]: any }?, serviceName: string?): (boolean, any)
	return BridgeValueCodec.decode(raw, enumHint, decodeRefValue, ctx, serviceName)
end

local function enumHintForProperty(instance: Instance, propertyName: string): string?
	local descriptor = RbxDomModule.findCanonicalPropertyDescriptor(instance.ClassName, propertyName)
	if descriptor ~= nil and type(descriptor.enumType) == "string" and descriptor.enumType ~= "" then
		return descriptor.enumType
	end
	local okRead, current = pcall(function()
		return (instance :: any)[propertyName]
	end)
	if okRead and typeof(current) == "EnumItem" then
		return tostring(current.EnumType)
	end
	return propertyName
end

local runtimePropertiesByClass = {}

local function classHasProperty(instance: Instance, propertyName: string): boolean
	if instance:IsA("Model") or instance:IsA("WorldModel") then
		if
			propertyName == "Scale"
			or propertyName == "WorldPivot"
			or propertyName == "WorldPivotData"
			or propertyName == "Origin"
		then
			return true
		end
	end
	local className = instance.ClassName
	if RbxDomModule.findCanonicalPropertyDescriptor(className, propertyName) ~= nil then
		return true
	end
	local known = runtimePropertiesByClass[className]
	if known ~= nil and known[propertyName] then
		return true
	end
	local ok, value = pcall(function()
		return (instance :: any)[propertyName]
	end)
	if not ok then
		return false
	end
	local kind = typeof(value)
	if kind == "function" or kind == "RBXScriptSignal" then
		return false
	end
	-- Instance-valued lookup can also find a named child, so do not cache it
	-- as a class property. The actual setter still validates every mutation.
	if kind ~= "Instance" then
		if known == nil then
			known = {}
			runtimePropertiesByClass[className] = known
		end
		known[propertyName] = true
	end
	return true
end

local function decodePropertyValue(
	instance: Instance,
	propertyName: string,
	rawValue: any,
	ctx: { [string]: any },
	serviceName: string
): (boolean, any)
	if type(rawValue) == "table" and rawValue._type == nil then
		local descriptor = RbxDomModule.findCanonicalPropertyDescriptor(instance.ClassName, propertyName)
		if descriptor ~= nil and descriptor.dataType == "Attributes" then
			local values = {}
			for name, value in rawValue do
				local ok, decoded = decodeValue(value, nil, ctx, serviceName)
				if not ok then
					return false, decoded
				end
				values[name] = decoded
			end
			return true, values
		end
		local okCurrent, current = pcall(function()
			return (instance :: any)[propertyName]
		end)
		if okCurrent and typeof(current) == "NumberRange" then
			rawValue = table.clone(rawValue)
			rawValue._type = "NumberRange"
		end
	end
	local ok, value = decodeValue(rawValue, enumHintForProperty(instance, propertyName), ctx, serviceName)
	if ok and type(value) == "string" and BridgeEditorSync._quietValues.isPacked(instance, propertyName) then
		return pcall(BridgeEditorSync._quietValues.unpack, instance, propertyName, value)
	end
	return ok, value
end

local valuesEqual = BridgeValueEquality.valuesEqual
local exactValuesEqual = BridgeValueEquality.exactValuesEqual

-- Studio keeps Lighting.TimeOfDay within one day: "-10:35:20" reads back as
-- 13:24:40.
local function timeOfDaySeconds(text: string): number?
	local sign, hours, minutes, seconds = string.match(text, "^%s*(-?)(%d+):?(%d*):?(%d*)%s*$")
	if hours == nil then
		return nil
	end
	local total = tonumber(hours) * 3600 + (tonumber(minutes) or 0) * 60 + (tonumber(seconds) or 0)
	if sign == "-" then
		total = -total
	end
	return total % 86400
end

-- Studio keeps a HumanoidDescription's accessory lists in its own order.
local function sortedIdList(text: string): string
	local ids = {}
	for _, entry in string.split(text, ",") do
		local id = string.match(entry, "^%s*(.-)%s*$") :: string
		if id ~= "" then
			ids[#ids + 1] = id
		end
	end
	table.sort(ids)
	return table.concat(ids, ",")
end

-- The whole bytes that the files and a saved place mean by a part's color, whose
-- product is a Float32 too: 0.7 is 179 and not 178. Studio itself cuts down.
local function nearestBytes(color: Color3): Vector3
	local bytes = Vector3.new(color.R, color.G, color.B) * 255
	return Vector3.new(
		math.round(math.clamp(bytes.X, 0, 255)), math.round(math.clamp(bytes.Y, 0, 255)), math.round(math.clamp(bytes.Z, 0, 255))
	)
end

local function inBytes(color: Color3): Color3
	local bytes = nearestBytes(color)
	return Color3.fromRGB(bytes.X, bytes.Y, bytes.Z)
end

local function propertyValuesEqual(instance: Instance, name: string, current: any, expected: any): boolean
	if
		name == "Color"
		and instance:IsA("BasePart")
		and typeof(current) == "Color3"
		and typeof(expected) == "Color3"
		and nearestBytes(current) == nearestBytes(expected)
	then
		return true
	end
	-- Box and Default are one value on a solid operation: its CSG data decides,
	-- and it reports Box until its mesh is loaded.
	if
		name == "CollisionFidelity"
		and instance:IsA("TriangleMeshPart")
		and not instance:IsA("MeshPart")
		and (current == Enum.CollisionFidelity.Box or current == Enum.CollisionFidelity.Default)
		and (expected == Enum.CollisionFidelity.Box or expected == Enum.CollisionFidelity.Default)
	then
		return true
	end
	if type(current) == "string" and type(expected) == "string" then
		local descriptor = RbxDomModule.findCanonicalPropertyDescriptor(instance.ClassName, name)
		if descriptor ~= nil and (descriptor.dataType == "Content" or descriptor.dataType == "ContentId") then
			return BridgeValueEquality.assetTextsEqual(current, expected)
		end
	end
	if name == "Contents" and instance:IsA("LocalizationTable") then
		local ok, same = pcall(BridgeValueEquality.localizationsEqual, current, expected)
		return ok and same
	end
	-- A DragDetector holds the angle of a half turn as -180 degrees.
	if name == "Orientation" and typeof(current) == "Vector3" and typeof(expected) == "Vector3" then
		local turns = (current - expected) / 360
		return (turns - Vector3.new(math.round(turns.X), math.round(turns.Y), math.round(turns.Z))).Magnitude < 1e-6
	end
	if name == "TimeOfDay" and type(current) == "string" and type(expected) == "string" then
		local currentSeconds = timeOfDaySeconds(current)
		if currentSeconds ~= nil and currentSeconds == timeOfDaySeconds(expected) then
			return true
		end
	end
	if
		type(current) == "string"
		and type(expected) == "string"
		and string.sub(name, -9) == "Accessory"
		and instance:IsA("HumanoidDescription")
		and sortedIdList(current) == sortedIdList(expected)
	then
		return true
	end
	if type(current) == "number" and type(expected) == "number" then
		local descriptor = RbxDomModule.findCanonicalPropertyDescriptor(instance.ClassName, name)
		if descriptor == nil or descriptor.dataType ~= "Float32" then
			return exactValuesEqual(current, expected)
		end
	end
	return valuesEqual(current, expected)
end

BridgeEditorSync.decodeValue = decodeValue

local function readProperty(instance: Instance, propertyName: string): (boolean, any)
	if propertyName == "CollisionGroupData" and instance == Workspace then
		return true, BridgeCollisionGroups.read()
	end
	if propertyName == "Tags" then
		return true, CollectionService:GetTags(instance)
	end
	local isSavedPivot = propertyName == "WorldPivot" or propertyName == "WorldPivotData"
	if (isSavedPivot or propertyName == "Scale" or propertyName == "Origin")
		and (instance:IsA("Model") or instance:IsA("WorldModel")) then
		if isSavedPivot then
			return true, (instance :: any).WorldPivot
		elseif propertyName == "Scale" then
			return true, (instance :: any):GetScale()
		end
		return true, (instance :: any):GetPivot()
	end
	local isMaterialOverride, materialOverride = BridgeMaterialService.readOverride(instance, propertyName)
	if isMaterialOverride then
		return true, materialOverride
	end
	if BridgeEditorSync._quietValues.isPacked(instance, propertyName) then
		return pcall(BridgeEditorSync._quietValues.get, instance, propertyName)
	end
	local okCall, okRead, value = pcall(RbxDomModule.readProperty, instance, propertyName)
	if okCall and okRead then
		return true, value
	end
	return pcall(function()
		return (instance :: any)[propertyName]
	end)
end

local function candidateBucketsForParent(parent: Instance, ctx: { [string]: any }): { [string]: any }
	if type(ctx.matchCandidateBuckets) ~= "table" then
		ctx.matchCandidateBuckets = {}
	end
	local cached = ctx.matchCandidateBuckets[parent]
	if type(cached) == "table" then
		return cached
	end
	local buckets = {}
	for _, child in ipairs(parent:GetChildren()) do
		local name = child.Name
		local className = child.ClassName
		local byClass = buckets[name]
		if byClass == nil then
			byClass = {}
			buckets[name] = byClass
		end
		local candidates = byClass[className]
		if candidates == nil then
			candidates = { unclaimed = 1 }
			byClass[className] = candidates
		end
		candidates[#candidates + 1] = child
	end
	ctx.matchCandidateBuckets[parent] = buckets
	return buckets
end

local function rememberEntryResolution(
	entry: { [string]: any },
	serviceName: string,
	instance: Instance,
	claimedInstances: { [Instance]: any },
	ctx: { [string]: any }
)
	claimedInstances[instance] = entry.key or true
	if entry.settingsId ~= nil then
		rememberMatchedSettingsInstance(serviceName, entry.settingsId, instance, ctx)
	end
end

-- The instance the reconciler's capture gave this identity: a matched one, or
-- the debug id of an instance no push has identified. Any other id is the
-- files' own and says nothing here. A debug id that is not `atPath` is looked
-- up in an index of the service.
local function capturedIdentityInstance(
	serviceName: string,
	settingsId: string,
	atPath: Instance?,
	ctx: { [string]: any }
): Instance?
	if not strongSettingsId(settingsId) then
		return matchedSettingsInstance(serviceName, settingsId, ctx)
	end
	if atPath ~= nil and "debug:" .. tostring(atPath:GetDebugId(32)) == settingsId then
		return atPath
	end
	local lookups = ctx.capturedIdentityLookups
	if lookups == nil then
		lookups = {}
		ctx.capturedIdentityLookups = lookups
	end
	local lookup = lookups[serviceName]
	if lookup == nil then
		lookup = {}
		for _, descendant in ipairs(game:GetService(serviceName):GetDescendants()) do
			lookup["debug:" .. tostring(descendant:GetDebugId(32))] = descendant
		end
		lookups[serviceName] = lookup
	end
	return liveInstance(lookup[settingsId])
end

local function describeUnresolvedPrevious(entry: { [string]: any }, claimedInstances: { [Instance]: any }): string
	local instance = resolvePathSegments(entry.previousPathSegments, nil, entry.previousPathOrdinals)
	if instance == nil then
		if entry.previousSettingsId ~= nil then
			return `no instance at the previous path and identity {entry.previousSettingsId} is not in Studio`
		end
		return "no instance at the previous path"
	end
	if claimedInstances[instance] then
		return `{instance:GetFullName()} is already claimed by entry {tostring(claimedInstances[instance])}`
	end
	local wanted = tostring(entry.className)
	if entry.previousClassName ~= nil then
		wanted ..= ` or {tostring(entry.previousClassName)}`
	end
	return `{instance:GetFullName()} is a {instance.ClassName}, not {wanted}`
end

local function matchedEntryInstance(entry: { [string]: any }, serviceName: string, ctx: { [string]: any }): Instance?
	local moved = #entry.previousPathSegments > 0
	return matchedSettingsInstance(
		serviceName,
		entry.settingsId,
		ctx,
		if moved then entry.previousPathSegments else entry.pathSegments,
		if moved then entry.previousPathOrdinals else entry.pathOrdinals
	)
end

local function resolveEntryInstance(
	entry: { [string]: any },
	serviceName: string,
	ctx: { [string]: any },
	resolvedEntries: { [string]: any },
	claimedInstances: { [Instance]: any }
): Instance?
	local previousClassName = tostring(entry.previousClassName or "")
	local function classCompatible(candidate: Instance): boolean
		return entry.className == ""
			or candidate.ClassName == entry.className
			or (previousClassName ~= "" and candidate.ClassName == previousClassName)
	end
	if entry.recreate then
		-- The reconciler found no Studio counterpart for this identity. A
		-- same-named sibling that no other entry claimed is another instance,
		-- so this one is created rather than matched. Only what a push made
		-- here under this identity since the reconciler looked is this one.
		local since = matchedSettingsInstance(serviceName, entry.settingsId, ctx)
		return if since ~= nil
				and since.Name == entry.pathSegments[#entry.pathSegments]
				and since.Parent == resolveEntryParent(entry, resolvedEntries, ctx)
				and not claimedInstances[since]
				and classCompatible(since)
			then since
			else nil
	end
	local parent = resolveEntryParent(entry, resolvedEntries, ctx)
	-- A matched duplicate ancestor can have a different live ordinal. Resolve
	-- its child inside that actual parent, not the old absolute ancestor path.
	-- Read only where no identity names the instance: finding the Nth of many
	-- same-named siblings walks them all.
	local atPath, atPathRead = nil, false
	local function instanceAtPath(): Instance?
		if not atPathRead then
			atPathRead = true
			atPath = if parent ~= nil and #entry.pathSegments > 1
				then resolveOrdinalChild(
					parent,
					entry.pathSegments[#entry.pathSegments],
					entry.pathOrdinals[#entry.pathSegments] or 1,
					ctx.resolveChildIndex
				)
				else resolvePathSegments(entry.pathSegments, nil, entry.pathOrdinals, ctx.resolveChildIndex)
		end
		return atPath
	end
	local persistent = matchedEntryInstance(entry, serviceName, ctx)
	if persistent ~= nil and not claimedInstances[persistent]
		and (not entry.anchorOnly or classCompatible(persistent)) then
		return persistent
	end
	local previousPathInstance = nil
	if #entry.previousPathSegments > 0 then
		-- What moves is named by its place before the push, whose earlier
		-- requests may have taken siblings of it away.
		local moves = ctx.editorTransaction ~= nil
			and pathCacheKey(entry.previousPathSegments, entry.previousPathOrdinals)
				~= pathCacheKey(entry.pathSegments, entry.pathOrdinals)
		previousPathInstance = resolvePathSegments(entry.previousPathSegments, nil, entry.previousPathOrdinals,
			if moves then ctx.editorTransaction.placements.named else ctx.resolveChildIndex)
	end
	if entry.previousSettingsId ~= nil then
		-- The capture's own identity for the instance outranks its path: the
		-- capture can list same-named siblings in another order than Studio.
		local captured = capturedIdentityInstance(
			serviceName, entry.previousSettingsId, previousPathInstance or instanceAtPath(), ctx)
		if captured ~= nil and not claimedInstances[captured] and classCompatible(captured) then
			return captured
		end
	end
	if
		previousPathInstance ~= nil
		and not claimedInstances[previousPathInstance]
		and classCompatible(previousPathInstance)
	then
		return previousPathInstance
	end
	-- Lookup-only ancestors still carry the reconciler's established identity.
	-- Check it before falling back to a desired path that may have moved.
	if entry.anchorOnly and not entry.ambiguousSiblings then
		if instanceAtPath() ~= nil and not claimedInstances[instanceAtPath()] and classCompatible(instanceAtPath()) then
			return instanceAtPath()
		end
		return nil
	end
	if
		entry.exactPathIdentity
		and instanceAtPath() ~= nil
		and not claimedInstances[instanceAtPath()]
		and classCompatible(instanceAtPath())
	then
		return instanceAtPath()
	end
	if not entry.ambiguousSiblings then
		if instanceAtPath() ~= nil and not claimedInstances[instanceAtPath()] and classCompatible(instanceAtPath()) then
			return instanceAtPath()
		end
		return nil
	end

	local expectedName = tostring(entry.pathSegments[#entry.pathSegments] or "")
	local candidates = {}
	local included = {}
	local function include(candidate: Instance?)
		if not candidate or claimedInstances[candidate] or included[candidate] then
			return
		end
		if parent ~= nil and candidate.Parent ~= parent then
			return
		end
		if not classCompatible(candidate) then
			return
		end
		included[candidate] = true
		candidates[#candidates + 1] = candidate
	end
	include(instanceAtPath())
	if parent ~= nil then
		local byClass = candidateBucketsForParent(parent, ctx)[expectedName]
		if byClass ~= nil then
			-- What an earlier request of this push made is another entry's.
			local made = if ctx.editorTransaction then ctx.editorTransaction.createdInstances else {}
			for _, candidateClass in ipairs({ entry.className, previousClassName }) do
				local bucket = byClass[candidateClass]
				if candidateClass ~= "" and type(bucket) == "table" then
					-- Entries claim same-named siblings from the first on.
					while claimedInstances[bucket[bucket.unclaimed]] or made[bucket[bucket.unclaimed]] do
						bucket.unclaimed += 1
					end
					for index = bucket.unclaimed, #bucket do
						if #candidates > BridgeCandidateMatch.MOST_CANDIDATES then
							break
						end
						if not made[bucket[index]] then
							include(bucket[index])
						end
					end
				end
			end
		end
	end
	include(persistent)

	local chosen = BridgeCandidateMatch.choose(
		candidates,
		entry.matchProperties,
		entry.matchAttributes,
		function(candidate, propertyName, rawValue)
			if not classHasProperty(candidate, propertyName) then
				return false
			end
			local okRead, current = readProperty(candidate, propertyName)
			local okDecode, decoded = decodePropertyValue(candidate, propertyName, rawValue, ctx, serviceName)
			return okRead and okDecode and propertyValuesEqual(candidate, propertyName, current, decoded)
		end,
		function(candidate, attributeName, rawValue)
			local okDecode, decoded = decodeValue(rawValue, nil, ctx, serviceName)
			return okDecode and exactValuesEqual(candidate:GetAttribute(attributeName), decoded)
		end,
		function(candidate, propertyName, rawValue)
			if not classHasProperty(candidate, propertyName) then
				return false
			end
			local okRead, current = readProperty(candidate, propertyName)
			local okDecode, decoded = decodePropertyValue(candidate, propertyName, rawValue, ctx, serviceName)
			return okRead and okDecode and exactValuesEqual(current, decoded)
		end
	)
	if chosen == nil and instanceAtPath() ~= nil and included[instanceAtPath()] then
		-- Identical duplicate siblings have no semantic discriminator. Their exact
		-- pulled ordinal is the only stable local identity and is safe as a tie-break.
		chosen = instanceAtPath()
	end
	if chosen == nil and #candidates == 1 then
		-- Earlier duplicate matches may consume this entry's original ordinal.
		-- The sole unclaimed sibling is unambiguous even when its values differ.
		chosen = candidates[1]
	end
	if chosen == nil and #candidates > 0 then
		-- Name the values that failed to single out a sibling; the daemon log
		-- shows the reconciler's expectation against what Studio holds.
		local details = {}
		for index, candidate in ipairs(candidates) do
			if index > 3 then
				details[#details + 1] = "and more"
				break
			end
			local parts = {}
			for propertyName, rawValue in pairs(entry.matchProperties or {}) do
				local okRead, current = readProperty(candidate, propertyName)
				local okDecode, decoded = decodePropertyValue(candidate, propertyName, rawValue, ctx, serviceName)
				local same = okRead and okDecode and propertyValuesEqual(candidate, propertyName, current, decoded)
				if not same then
					parts[#parts + 1] = `{propertyName}={tostring(current)} vs {tostring(decoded)}`
				end
			end
			for attributeName, rawValue in pairs(entry.matchAttributes or {}) do
				local okDecode, decoded = decodeValue(rawValue, nil, ctx, serviceName)
				local current = candidate:GetAttribute(attributeName)
				if not (okDecode and exactValuesEqual(current, decoded)) then
					parts[#parts + 1] = `@{attributeName}={tostring(current)} vs {tostring(decoded)}`
				end
			end
			details[#details + 1] = `#{index} {candidate:GetFullName()}: {table.concat(parts, ", ")}`
		end
		error(
			`Could not uniquely identify {table.concat(entry.pathSegments, ".")} ({if #candidates > BridgeCandidateMatch.MOST_CANDIDATES then `over {BridgeCandidateMatch.MOST_CANDIDATES}` else #candidates} unmatched siblings: {table.concat(details, "; ")}); reconcile before retrying`
		)
	end
	if
		chosen == nil
		and instanceAtPath() ~= nil
		and not claimedInstances[instanceAtPath()]
		and not classCompatible(instanceAtPath())
	then
		error(`Ambiguous class replacement at {entry.key}; reconcile before replacing it`)
	end
	return chosen
end

local function writeProperty(instance: Instance, propertyName: string, value: any): (boolean, any)
	if propertyName == "Color" and typeof(value) == "Color3" and instance:IsA("BasePart") then
		value = inBytes(value)
	end
	if instance == Workspace and propertyName == "CollisionGroupData" then
		return pcall(BridgeCollisionGroups.write, value)
	end
	if type(value) == "string" and BridgeContent.isOfSession(value) then
		local okRead, current = readProperty(instance, propertyName)
		if okRead and typeof(current) == "Content" then
			value = BridgeContent.ofSession(value)
		end
	end
	local writableInstance = instance :: any
	if instance:IsA("Model") or instance:IsA("WorldModel") then
		if propertyName == "Scale" then
			return pcall(writableInstance.ScaleTo, instance, value)
		elseif propertyName == "Origin" then
			return pcall(writableInstance.PivotTo, instance, value)
		elseif propertyName == "WorldPivot" or propertyName == "WorldPivotData" then
			return pcall(function()
				writableInstance.WorldPivot = value
			end)
		end
	end
	local isMaterialOverride, materialOverrideError = BridgeMaterialService.writeOverride(instance, propertyName, value)
	if isMaterialOverride then
		return true, nil
	elseif materialOverrideError ~= nil then
		return false, materialOverrideError
	end
	if BridgeEditorSync._quietValues.isPacked(instance, propertyName) then
		return pcall(BridgeEditorSync._quietValues.set, instance, propertyName, value)
	end
	local okCall, okDomWrite = pcall(RbxDomModule.writeProperty, instance, propertyName, value)
	if okCall and okDomWrite then
		return true, nil
	end
	local okWrite, writeErr = pcall(function()
		writableInstance[propertyName] = value
	end)
	if okWrite then
		return true, nil
	end
	if type(value) == "string" and Content ~= nil and (Content :: any).fromUri ~= nil then
		local okContent = pcall(function()
			writableInstance[propertyName] = if value == ""
				then (Content :: any).none
				else (Content :: any).fromUri(value)
		end)
		if okContent then
			return true, nil
		end
	end
	return false, writeErr
end

local function jointHoldingPart(part: Instance): Instance?
	if not part:IsA("BasePart") then
		return nil
	end
	local okJoints, joints = pcall(function()
		return (part :: BasePart):GetJoints()
	end)
	if not okJoints or type(joints) ~= "table" then
		return nil
	end
	for _, joint in ipairs(joints) do
		if joint:IsA("JointInstance") or joint:IsA("WeldConstraint") then
			return joint
		end
	end
	return nil
end

local function writePropertyForSync(
	instance: Instance,
	propertyName: string,
	value: any,
	ctx: { [string]: any }?
): (boolean, any)
	if ctx and ctx.assertSessionOwnership then
		ctx.assertSessionOwnership()
	end
	if instance:IsA("PackageLink") then
		return false, "PackageLink properties are read-only"
	end
	if propertyName == "ColorMapContent" and instance:IsA("Decal") then
		propertyName = "TextureContent" -- the name Studio saves it under
	end
	if typeof(value) == "Font" then
		local okRead, current = readProperty(instance, propertyName)
		if okRead and valuesEqual(current, value) then
			-- Studio compares only the public Font fields, so an equal-looking
			-- assignment cannot replace a different serialized cached face.
			local intermediate = Font.new(value.Family, value.Weight,
				if value.Style == Enum.FontStyle.Normal then Enum.FontStyle.Italic else Enum.FontStyle.Normal)
			local ok, err = writePropertyForSync(instance, propertyName, intermediate, ctx)
			if not ok then
				return false, err
			end
		end
	end
	if propertyName == "LineDirection" and (instance :: any).RelativeTo ~= Enum.ActuatorRelativeTo.World then
		-- Studio takes no other LineDirection while it is not one in the world.
		local relativeTo = (instance :: any).RelativeTo
		local ok, result = writePropertyForSync(instance, "RelativeTo", Enum.ActuatorRelativeTo.World, ctx)
		if ok then
			ok, result = writePropertyForSync(instance, propertyName, value, ctx)
			local isBack, err = writePropertyForSync(instance, "RelativeTo", relativeTo, ctx)
			return ok and isBack, if ok then err else result
		end
		return false, result
	end
	local isScale = propertyName == "Scale" and instance:IsA("Model")
	local followers = if ctx == nil then nil else ctx.followers or isScale and BridgeFollowers.new() or nil
	local okBefore, before = false, nil
	if propertyName == "CFrame" then
		if followers ~= nil and next(followers.joints) ~= nil and not followers.isLoose and instance:IsA("BasePart") then
			BridgeFollowers.loosen(followers, BridgeEditorSync._partWriter(ctx))
		end
		okBefore, before = readProperty(instance, propertyName)
	end
	local alone = followers ~= nil
		and BridgeFollowers.beforeWrite(followers, instance, propertyName, value, readProperty, ctx.getPropertySchema, ctx.noteWriting)
	local token = if ctx ~= nil then ctx.expectPropertyEvent(instance, propertyName, value) else nil
	if token ~= nil then
		-- An event that arrives inside the setter is of this write, also when
		-- Studio keeps another value than the wanted one.
		token.writing = true
	end
	local beside, besideOld = nil, nil
	if ctx ~= nil then
		beside, besideOld = BridgeFollowers.beside(instance, propertyName, readProperty)
	end
	if beside ~= nil then
		ctx.noteWriting(instance, beside)
	end
	local ok, result
	if alone then
		ok, result = pcall(BridgeFollowers.place, instance, value, ctx.noteWriting)
	else
		ok, result = writeProperty(instance, propertyName, value)
	end
	if beside ~= nil and followers ~= nil then
		BridgeFollowers.noteBeside(followers, instance, beside, besideOld, readProperty)
	end
	if ctx ~= nil and propertyName == "CollisionGroupData" then
		ctx.noteCollisionGroups()
	end
	if token ~= nil then
		token.writing = nil
	end
	if not ok then
		cancelExpectedEvent(ctx, token)
		return false, result
	end
	if isScale and followers ~= nil then
		BridgeFollowers.expectScaled(followers, instance, readProperty, ctx.expectPropertyEvent)
	end
	markLiveMutation(ctx, instance)
	local okRead, current = readProperty(instance, propertyName)
	local isCooked = (propertyName == "CollisionFidelity" or propertyName == "FluidFidelity")
		and instance:IsA("TriangleMeshPart")
	if isCooked then
		-- Collision geometry is cooked asynchronously for MeshParts and Unions,
		-- even when assignment succeeds, and a Union recook queues behind the
		-- other cooks of a large push. Keep its expected event alive until the
		-- engine exposes the requested value.
		local deadline = os.clock() + 10
		while
			okRead
			and not propertyValuesEqual(instance, propertyName, current, value)
			and os.clock() < deadline
		do
			if ctx ~= nil then
				ctx.assertSessionOwnership()
			end
			RunService.Heartbeat:Wait()
			okRead, current = readProperty(instance, propertyName)
		end
	end
	if okRead and propertyName == "CanvasPosition" and instance:IsA("ScrollingFrame") then
		-- The engine clamps the scroll offset to the laid-out canvas; whatever it kept is the result.
		return true, result
	end
	if not okRead or not propertyValuesEqual(instance, propertyName, current, value) then
		cancelExpectedEvent(ctx, token)
		if ctx ~= nil and okRead then
			-- The write may have changed the value even so, and that is not an edit.
			ctx.expectPropertyEvent(instance, propertyName, current)
		end
		if okBefore and okRead and propertyValuesEqual(instance, propertyName, current, before) then
			local joint = jointHoldingPart(instance)
			if joint ~= nil then
				return false,
					`Roblox did not retain CFrame; the part is held by {joint:GetFullName()}, so move the assembly root or recreate the model instead`
			end
		end
		-- An answer carries text alone.
		local function shown(held: any): string
			return if type(held) == "string" and utf8.len(held) == nil then `{#held} bytes` else tostring(held)
		end
		local detail = `wanted {shown(value)}; has {shown(current)}`
		if propertyName == "CFrame" then
			detail ..= `; had {tostring(before)}; anchored {tostring((instance :: any).Anchored)}`
		end
		return false, `Roblox did not retain {propertyName} ({detail})`
	end
	if isCooked and ctx ~= nil then
		-- Cooking may finish after the deferred pre-write signal, with no final
		-- signal. Consume our exact expectation before its settle window expires.
		ctx.samplePropertyChange(instance, propertyName)
	end
	return true, result
end

-- Sets one value of a column, or sets it back, and notes in `followers` what
-- Studio changes beside it.
local function setColumnValue(instance: any, propName: string, value: any, followers: any, ctx: { [string]: any })
	local beside, besideOld = BridgeFollowers.beside(instance, propName, readProperty)
	ctx.noteWriting(instance, beside or BridgeFollowers.otherName(instance, propName))
	if propName == "LineDirection" then
		local ok, err = writePropertyForSync(instance, propName, value, ctx)
		if not ok then
			error(err, 0)
		end
	elseif propName == "Color" and typeof(value) == "Color3" and instance:IsA("BasePart") then
		instance.Color = inBytes(value)
	else
		instance[propName] = value
	end
	if beside ~= nil and followers ~= nil then
		BridgeFollowers.noteBeside(followers, instance, beside, besideOld, readProperty)
	end
end

local function setAttributeForSync(
	instance: Instance,
	attributeName: string,
	value: any,
	ctx: { [string]: any }?
): (boolean, any)
	if ctx and ctx.assertSessionOwnership then
		ctx.assertSessionOwnership()
	end
	if instance:IsA("PackageLink") then
		return false, "PackageLink attributes are read-only"
	end
	local token = if ctx ~= nil then ctx.expectAttributeEvent(instance, attributeName, value) else nil
	local ok, result = pcall(instance.SetAttribute, instance, attributeName, value)
	if not ok then
		cancelExpectedEvent(ctx, token)
		return false, result
	end
	markLiveMutation(ctx, instance)
	if not exactValuesEqual(instance:GetAttribute(attributeName), value) then
		cancelExpectedEvent(ctx, token)
		if ctx ~= nil then
			ctx.expectAttributeEvent(instance, attributeName, instance:GetAttribute(attributeName))
		end
		return false, `Roblox did not retain attribute {attributeName}`
	end
	return true, result
end

-- Undo uses an already serialized donor; ordinary mesh writes use protected setters.
local function restoreMeshGeometry(instance: MeshPart, source: MeshPart, ctx): (boolean, any)
	local size, texture = instance.Size, instance.TextureContent
	local tokens = {}
	if instance:IsDescendantOf(game) then
		for _, name in ipairs({
			"MeshId", "MeshContent", "MeshSize", "TextureID", "TextureContent", "Size",
			"CollisionFidelity", "RenderFidelity", "FluidFidelity",
		}) do
			tokens[#tokens + 1] = ctx.expectPropertyEvent(instance, name, (source :: any)[name])
		end
	end
	local ok, err = pcall(instance.ApplyMesh, instance, source)
	if not ok then
		for _, token in ipairs(tokens) do
			cancelExpectedEvent(ctx, token)
		end
		return false, err
	end
	local okSize, sizeError = writePropertyForSync(instance, "Size", size, ctx)
	if not okSize then return false, sizeError end
	return writePropertyForSync(instance, "TextureContent", texture, ctx)
end

-- A natively written MeshId never runs the engine's mesh load, and a part
-- imported without the size of its mesh takes its own for it. Either one
-- renders at the asset's native scale. Loading the asset through AssetService
-- and applying it cooks the mesh like a file load, once for all parts that
-- share it. A part that lost its mesh so still has the shape of it, until it is
-- given that of an empty one. Gives what could not be loaded.
local function cookMeshParts(meshes: { { [string]: any } }, ctx): { { [string]: any } }
	local assets, order = {}, {}
	for _, mesh in meshes do
		local part = mesh.instance :: MeshPart
		local content = part.MeshContent
		if content.SourceType ~= Enum.ContentSourceType.Object then
			local options = {
				CollisionFidelity = if mesh.fidelity then (Enum.CollisionFidelity :: any)[mesh.fidelity] else part.CollisionFidelity,
				RenderFidelity = part.RenderFidelity,
				FluidFidelity = part.FluidFidelity,
			}
			local key = `{content.Uri} {options.CollisionFidelity} {options.RenderFidelity} {options.FluidFidelity}`
			if assets[key] == nil then
				assets[key] = { content = content, options = options }
				order[#order + 1] = assets[key]
			end
			mesh.asset = assets[key]
		end
	end
	local loading = #order
	local function load(asset)
		asset.ok, asset.donor = pcall(function()
			if (asset.content.Uri or "") == "" then
				return Instance.new("MeshPart")
			end
			return game:GetService("AssetService"):CreateMeshPartAsync(asset.content, asset.options)
		end)
		loading -= 1
	end
	for at = 2, #order do
		task.spawn(load, order[at])
	end
	if order[1] then
		load(order[1])
	end
	while loading > 0 do
		task.wait()
	end
	local failed = {}
	-- Studio ownership can change while the asset service yields; a donor
	-- built under a revoked owner is discarded, never applied.
	local applied, applyError = pcall(BridgeEditorSync._undoHistory.withSuppressed, true, function()
		for _, mesh in meshes do
			local asset = mesh.asset
			if asset then
				if ctx.assertSessionOwnership then
					ctx.assertSessionOwnership()
				end
				local ok, err = asset.ok, asset.donor
				if ok then
					ok, err = restoreMeshGeometry(mesh.instance, asset.donor, ctx)
				end
				if not ok then
					failed[#failed + 1] = { index = mesh.index, error = tostring(err) }
				end
			end
		end
	end)
	for _, asset in order do
		if asset.ok then
			asset.donor:Destroy()
		end
	end
	if not applied then
		error(applyError, 0)
	end
	return failed
end

local function setTagForSync(instance: Instance, tag: string, added: boolean, ctx: { [string]: any })
	if ctx.assertSessionOwnership then
		ctx.assertSessionOwnership()
	end
	if instance:IsA("PackageLink") then
		error("PackageLink tags are read-only")
	end
	local token = ctx.expectTagChange(instance, tag, added)
	local ok, result = pcall(function()
		if added then
			CollectionService:AddTag(instance, tag)
		else
			CollectionService:RemoveTag(instance, tag)
		end
	end)
	if not ok then
		cancelExpectedEvent(ctx, token)
		error(result, 0)
	end
	markLiveMutation(ctx, instance)
	if CollectionService:HasTag(instance, tag) ~= added then
		cancelExpectedEvent(ctx, token)
		error(`Roblox did not retain tag {tag} on {instance:GetFullName()}`, 0)
	end
end

local function applyTags(instance: Instance, rawTags: any, stats: { [string]: any }, ctx: { [string]: any })
	local desired = {}
	if type(rawTags) == "table" then
		for _, tag in pairs(rawTags) do
			if type(tag) == "string" and tag ~= "" then
				desired[tag] = true
			end
		end
	end

	local changed = false
	for _, tag in ipairs(CollectionService:GetTags(instance)) do
		if not desired[tag] then
			setTagForSync(instance, tag, false, ctx)
			changed = true
		end
		desired[tag] = nil
	end
	for tag in pairs(desired) do
		setTagForSync(instance, tag, true, ctx)
		changed = true
	end
	if changed then
		stats.propertyUpdated += 1
	else
		stats.noops += 1
	end
end

local function replaceInstanceClass(
	instance: Instance,
	className: string,
	stats: { [string]: any },
	selectionReplacements: { [Instance]: Instance }?,
	ctx: { [string]: any },
	loaded: Instance?
): Instance
	if instance.ClassName == className then
		stats.noops += 1
		return instance
	end
	if containsPackageLink(instance) then
		error(`Ordinary sync cannot replace package-bearing instance {instance:GetFullName()}`)
	end

	local primaryParts = BridgeInstanceSwap.primaryParts(instance.Parent, {})
	local replacement = BridgeInstanceSwap.replace(
		instance,
		className,
		CollectionService,
		function(target)
			removeInstanceForUndo(target, ctx)
		end,
		function(name)
			return loaded or Instance.new(name)
		end,
		function(target, parent)
			setParentForSync(target, parent, ctx)
		end
	)
	if selectionReplacements ~= nil then
		selectionReplacements[instance] = replacement
	end
	BridgeInstanceSwap.restorePrimaryParts(primaryParts, { [instance] = replacement }, function(owner, name, part)
		writePropertyForSync(owner, name, part, ctx)
	end)
	stats.instanceReplaced += 1
	-- What the push imports below the instance comes at the commit.
	local import = if ctx.editorTransaction then ctx.editorTransaction.nativeUndo else nil
	for _, group in if import then import.prepared else {} do
		if group.target == instance then
			group.target = replacement
		end
	end
	return replacement
end

local function retargetReplacementReferences(
	replacements: { [Instance]: Instance },
	ctx: { [string]: any },
	stats: { [string]: any }
)
	if not next(replacements) then
		return
	end
	local roots = {}
	for serviceName, allowed in pairs(ctx.allowedServices) do
		if allowed then
			roots[#roots + 1] = game:GetService(serviceName)
		end
	end
	local updated, failed, failures = BridgeReferenceRetarget.apply(
		roots,
		replacements,
		RbxDomModule.getReferencePropertyNames,
		readProperty,
		function(instance, propertyName, value)
			return writePropertyForSync(instance, propertyName, value, ctx)
		end,
		nil,
		ctx.yieldForBudget
	)
	stats.propertyUpdated += updated
	if failed > 0 then
		local first = failures[1]
		error(
			`Could not retarget {failed} references after class replacement; first failure: {first.instance:GetFullName()}.{first.propertyName}: {first.error}`
		)
	end
end

local readScriptSource = BridgeScriptDocuments.readSource
local setSource = BridgeScriptDocuments.setSource
local normalizedSource = BridgeScriptDocuments.normalizedSource
local ScriptDocumentState = BridgeScriptDocuments

local ReferenceOverlay = BridgeReferenceOverlay.create({
	isProtectedWorkspaceCameraInstance = isProtectedWorkspaceCameraInstance,
	BridgeIdentity = BridgeIdentity,
	BridgeReferenceRetarget = BridgeReferenceRetarget,
	CollectionService = CollectionService,
	RbxDomModule = RbxDomModule,
	captureExplorerSelection = function()
		return Selection:Get()
	end,
	containsPackageLink = containsPackageLink,
	pathCacheKey = pathCacheKey,
	readProperty = readProperty,
	removeInstanceForUndo = removeInstanceForUndo,
	resolveOrdinalChild = resolveOrdinalChild,
	resolvePathSegments = resolvePathSegments,
	restoreExplorerSelection = restoreExplorerSelection,
	setAttributeForSync = setAttributeForSync,
	setCurrentCameraForSync = setCurrentCameraForSync,
	setParentForSync = setParentForSync,
	setTagForSync = setTagForSync,
	valuesEqual = valuesEqual,
	writePropertyForSync = writePropertyForSync,
})

local function syncOptions(ctx: { [string]: any }): { [string]: any }
	return ctx.getSyncOptions()
end

local function liveHydrateEnabled(ctx: { [string]: any }): boolean
	return syncOptions(ctx).liveHydrate ~= false
end

local function keepUnknownsEnabled(ctx: { [string]: any }): boolean
	return syncOptions(ctx).keepUnknowns == true
end

local isEngineManagedContainerInstance: (string, Instance) -> boolean

local function includeManagedInstance(ctx: { [string]: any }, serviceName: string, instance: Instance): boolean
	return ctx.includeExportInstance(serviceName, instance)
end

local function ensureSourceParentPath(
	change: { [string]: any },
	service: Instance,
	stats: { [string]: any },
	ctx: { [string]: any }
): Instance?
	local pathSegments = change.pathSegments
	if type(pathSegments) ~= "table" or #pathSegments < 2 then
		return nil
	end
	local current = service
	for i = 2, #pathSegments - 1 do
		local name = tostring(pathSegments[i])
		local ordinal = if type(change.pathOrdinals) == "table" then tonumber(change.pathOrdinals[i]) or 1 else 1
		local child = resolveOrdinalChild(current, name, ordinal)
		if child == nil then
			local existing = 0
			for _, sibling in ipairs(current:GetChildren()) do
				if sibling.Name == name then
					existing += 1
				end
			end
			while existing < ordinal do
				local folder = Instance.new("Folder")
				setNameForSync(folder, name, ctx)
				setParentForSync(folder, current, ctx)
				stats.instanceCreated += 1
				existing += 1
				child = folder
			end
		end
		current = child
	end
	return current
end

-- Whether a reader of the script finds it written.
local function verifySourceWrite(instance: Instance, expectedSource: string): boolean
	local okRead, appliedSource = readScriptSource(instance)
	if not okRead then
		error(`Failed to verify Source for {instance:GetFullName()}: {appliedSource}`)
	end
	if normalizedSource(appliedSource) == normalizedSource(expectedSource) then
		return true
	end
	-- An editor tab restored on reopen can lag behind the property it shows;
	-- the property is what the write targeted and what the place saves.
	local okProperty, propertySource = BridgeScriptDocuments.readPropertySource(instance)
	if okProperty and normalizedSource(propertySource) == normalizedSource(expectedSource) then
		return false
	end
	error(
		`Source verification failed for {instance:GetFullName()}: expected {#expectedSource} bytes, got {#appliedSource} bytes`
	)
end

local function assertSourceContainer(instance: Instance, ctx: { [string]: any })
	if not ctx.luaSourceClass[instance.ClassName] then
		error("Target is not a Lua source container: " .. instance:GetFullName())
	end
end

local function writeSourceIfChanged(
	instance: Instance,
	nextSource: string,
	action: string,
	ctx: { [string]: any }
): (boolean, boolean)
	local okRead, currentSource = readScriptSource(instance)
	if okRead and normalizedSource(currentSource) == normalizedSource(nextSource) then
		return false, true
	end

	local okWrite, writeError = setSource(instance, nextSource, ctx)
	if not okWrite then
		error(`Failed to {action} Source for {instance:GetFullName()}: {writeError}`)
	end
	markLiveMutation(ctx, instance)
	return true, verifySourceWrite(instance, nextSource)
end

local function applySourceChange(
	change: { [string]: any },
	ctx: { [string]: any },
	stats: { [string]: any },
	touchedServices: { [string]: boolean }
)
	local serviceName, service = validatedChangeService(change, ctx)
	touchedServices[serviceName] = true
	if type(change.source) == "string" and #change.source > (tonumber(ctx.maxSourceBytes) or 8 * 1024 * 1024) then
		error("Editor source mutation exceeds safe size limit")
	end

	local instance = resolveInstance(change, ctx, true)
	if instance ~= nil then
		assertChangeInstanceInService(instance, service, change, ctx)
	end
	if change.deleted == true then
		if instance == nil then
			stats.noops += 1
			return
		end
		assertSourceContainer(instance, ctx)
		if writeSourceIfChanged(instance, "", "clear", ctx) then
			stats.sourceDeleted += 1
		else
			stats.noops += 1
		end
		return
	end

	if instance == nil then
		if not liveHydrateEnabled(ctx) then
			stats.noops += 1
			return
		end
		local parent = resolveParent(change, ctx.resolveCache) or ensureSourceParentPath(change, service, stats, ctx)
		if parent == nil then
			error("Cannot create source instance; parent path was not found")
		end
		assertInstanceInService(parent, service)
		local okCreate, created = pcall(Instance.new, tostring(change.className or "ModuleScript"))
		if not okCreate or created == nil then
			error("Cannot create source instance: " .. tostring(created))
		end
		local pathSegments = cloneArray(change.pathSegments)
		setNameForSync(created, tostring(pathSegments[#pathSegments] or created.ClassName), ctx)
		setParentForSync(created, parent, ctx)
		if type(ctx.resolveCache) == "table" then
			ctx.resolveCache[pathCacheKey(change.pathSegments, change.pathOrdinals)] = created
		end
		instance = created
		stats.sourceCreated += 1
	end

	if instance.ClassName == "Folder" and ctx.luaSourceClass[tostring(change.className or "")] then
		local oldInstance = instance
		instance = replaceInstanceClass(instance, tostring(change.className), stats, ctx.selectionReplacements, ctx)
		rememberReplacementIdentity(serviceName, change.settingsId, oldInstance, instance, ctx)
		if type(ctx.resolveCache) == "table" then
			ctx.resolveCache[pathCacheKey(change.pathSegments, change.pathOrdinals)] = instance
		end
	end
	assertSourceContainer(instance, ctx)

	local nextSource = tostring(change.source or "")
	local written, held = writeSourceIfChanged(instance, nextSource, "write", ctx)
	if written then
		stats.sourceUpdated += 1
	else
		stats.noops += 1
	end
	if held then
		stats.sourcesHeld += 1
	end
end

local appendPreserveKeys

-- Parents first, then same-named siblings by numeric ordinal, so the live
-- sibling order matches the ordinals once a batch has created them: a later
-- batch of the same push resolves its parents live by those ordinals.
local function entryApplyOrder(a: { [string]: any }, b: { [string]: any }): boolean
	if #a.pathSegments ~= #b.pathSegments then
		return #a.pathSegments < #b.pathSegments
	end
	for i = 1, #a.pathSegments do
		local left, right = tostring(a.pathSegments[i]), tostring(b.pathSegments[i])
		if left ~= right then
			return left < right
		end
	end
	for i = 1, #a.pathSegments do
		local left, right = tonumber(a.pathOrdinals[i]) or 1, tonumber(b.pathOrdinals[i]) or 1
		if left ~= right then
			return left < right
		end
	end
	return a.key < b.key
end

function BridgeEditorSync._instanceEntry(raw: { [string]: any }, exactPathIdentity: boolean): { [string]: any }
	local pathSegments = cloneArray(raw.pathSegments)
	return {
		pathSegments = pathSegments,
		pathOrdinals = cloneArray(raw.pathOrdinals),
		previousPathSegments = cloneArray(raw.previousPathSegments),
		previousPathOrdinals = cloneArray(raw.previousPathOrdinals),
		key = pathCacheKey(pathSegments, raw.pathOrdinals),
		className = tostring(raw.className or "Folder"),
		previousClassName = if type(raw.previousClassName) == "string" then raw.previousClassName else nil,
		previousSettingsId = settingsIdText(raw.previousSettingsId),
		settingsId = settingsIdText(raw.settingsId),
		parentSettingsId = settingsIdText(raw.parentSettingsId),
		ambiguousSiblings = raw.ambiguousSiblings == true,
		exactPathIdentity = exactPathIdentity,
		anchorOnly = raw.anchorOnly == true,
		recreate = raw.recreate == true,
		matchProperties = if type(raw.matchProperties) == "table" then raw.matchProperties else {},
		matchAttributes = if type(raw.matchAttributes) == "table" then raw.matchAttributes else {},
	}
end

local function sortedInstanceEntries(
	change: { [string]: any },
	serviceName: string,
	maximumEntries: number?,
	limitError: string?
)
	local rawInstances = change.instances
	local entries = {}
	if type(rawInstances) ~= "table" then
		return entries
	end
	if #rawInstances > (maximumEntries or 5000) then
		error(limitError or "Editor instance mutation has too many entries")
	end

	local loaded = BridgeInstanceSwap.load(change.model)
	for number, raw in ipairs(rawInstances) do
		if type(raw) == "table" then
			local entry = BridgeEditorSync._instanceEntry(raw, change.mode == "deleteInstances")
			entry.loaded = loaded[tostring(number)]
			if #entry.pathSegments > 0 then
				if tostring(entry.pathSegments[1]) ~= serviceName then
					error("Instance path root does not match service: " .. pathKey(entry.pathSegments))
				end
				if
					#entry.pathSegments > 1
					and entry.className ~= serviceName
					and (entry.className ~= "PackageLink" or change.mode == "deleteInstances")
				then
					entries[#entries + 1] = entry
				end
			end
		end
	end

	table.sort(entries, entryApplyOrder)
	local holders = {}
	for _, entry in entries do
		if entry.parentSettingsId ~= nil then
			holders[entry.parentSettingsId] = true
		end
	end
	for _, entry in entries do
		entry.isHolder = entry.settingsId ~= nil and holders[entry.settingsId] == true
	end
	return entries
end

local function syncDesiredEntry(
	entry: { [string]: any },
	serviceName: string,
	ctx: { [string]: any },
	stats: { [string]: any },
	resolvedEntries: { [string]: any },
	claimedInstances: { [Instance]: any },
	createMissing: boolean
): Instance?
	local instance = liveInstance(resolvedEntries[entry.key])
	if instance == nil then
		instance = resolveEntryInstance(entry, serviceName, ctx, resolvedEntries, claimedInstances)
	end
	if entry.anchorOnly and instance == nil then
		if entry.ambiguousSiblings and not entry.isHolder then
			-- It was to tell its namesakes apart, which Studio does without.
			stats.noops += 1
			return nil
		end
		local missing = table.concat(entry.pathSegments, ".")
		error(`Studio does not have {missing}, which holds what this push sends; "rbx ps" sends both`, 0)
	end
	if entry.anchorOnly or isProtectedWorkspaceCameraInstance(instance) then
		stats.noops += 1
	elseif instance == nil and not createMissing then
		stats.noops += 1
		return nil
	elseif instance == nil then
		local parent = resolveEntryParent(entry, resolvedEntries, ctx)
		if parent == nil then
			error("Cannot create instance; parent path was not found: " .. entry.key)
		end
		local okCreate, created = true, entry.loaded
		if created == nil then
			okCreate, created = pcall(Instance.new, entry.className)
		end
		if not okCreate or created == nil then
			error(`Cannot create {entry.className} at {pathKey(entry.pathSegments)}: {created}`)
		end
		created.Name = tostring(entry.pathSegments[#entry.pathSegments])
		if ctx.editorTransaction then
			ctx.editorTransaction.createdInstances[created] = if entry.loaded then "loaded" else "new"
			-- New parts all stand at the origin until their rows place them, and
			-- Studio pairs up every loose part of such a pile each time one is
			-- anchored or moved. An anchored part costs none of that: it stays
			-- anchored until its row has placed it, or until the commit.
			local heldAnchored = ctx.editorTransaction.heldAnchored
			if heldAnchored ~= nil and created:IsA("BasePart") then
				created.Anchored = true
				heldAnchored[created] = true
			end
		end
		setParentForSync(created, parent, ctx)
		instance = created
		stats.instanceCreated += 1
	else
		local parent = resolveEntryParent(entry, resolvedEntries, ctx)
		if parent == nil then
			error("Cannot place instance; parent path was not found: " .. tostring(entry.key))
		end
		syncEntryPlacement(entry, instance, stats, resolvedEntries, ctx)
		if instance.ClassName ~= entry.className then
			local oldInstance = instance
			instance = replaceInstanceClass(instance, entry.className, stats, ctx.selectionReplacements, ctx, entry.loaded)
			if ctx.editorTransaction then
				ctx.editorTransaction.createdInstances[instance] = if entry.loaded then "loaded" else "new"
			end
			rememberReplacementIdentity(serviceName, entry.settingsId, oldInstance, instance, ctx)
		end
	end

	resolvedEntries[entry.key] = instance
	rememberEntryResolution(entry, serviceName, instance, claimedInstances, ctx)
	return instance
end

local function removeUnknownInstances(
	serviceName: string,
	service: Instance,
	ctx: { [string]: any },
	stats: { [string]: any },
	preserveKeys: { [string]: boolean },
	desiredKeys: { [string]: boolean },
	desiredSettingsIds: { [string]: boolean },
	desiredStableKeys: { [string]: boolean }
)
	local descendants = service:GetDescendants()
	local unknown = {}
	local removedCount = 0
	local pathSnapshot = BridgeIdentity.newPathSnapshot()
	for _, instance in descendants do
		if ctx.yieldForBudget and ctx.yieldForBudget() then
			pathSnapshot = BridgeIdentity.newPathSnapshot()
		end
		local pathSegments, pathOrdinals = BridgeIdentity.getRefPathParts(instance, pathSnapshot)
		local key = if pathSegments then pathCacheKey(pathSegments, pathOrdinals) else ""
		if
			key ~= ""
			and not instance:IsA("PackageLink")
			and not preserveKeys[key]
			and includeManagedInstance(ctx, serviceName, instance)
			and not shouldKeepInstanceByDesiredEntry(
				serviceName,
				instance,
				pathSegments,
				pathOrdinals,
				ctx,
				desiredKeys,
				desiredSettingsIds,
				desiredStableKeys
			)
			and not isProtectedWorkspaceCameraInstance(instance)
			and not isEngineManagedContainerInstance(serviceName, instance)
		then
			unknown[instance] = true
			removedCount += 1
		end
	end
	for instance in unknown do
		if ctx.yieldForBudget then
			ctx.yieldForBudget()
		end
		if not unknown[instance.Parent] then
			removeInstanceForUndo(instance, ctx)
		end
	end
	stats.instanceDeleted += removedCount
end

local function applyInstanceReconcile(
	change: { [string]: any },
	ctx: { [string]: any },
	stats: { [string]: any },
	touchedServices: { [string]: boolean }
)
	local serviceName, service = validatedChangeService(change, ctx)
	touchedServices[serviceName] = true
	if tostring(change.mode or "reconcileService") ~= "reconcileService" then
		error("Unsupported instance sync mode: " .. tostring(change.mode))
	end
	clearMatchedSettingsInstances(serviceName, ctx)

	local rawInstances = change.instances
	if type(rawInstances) ~= "table" then
		return
	end

	local beforeCreated = stats.instanceCreated
	local beforeDeleted = stats.instanceDeleted
	local beforeReplaced = stats.instanceReplaced
	local beforePropertyUpdated = stats.propertyUpdated
	local desiredKeys = {}
	local desiredSettingsIds = {}
	local desiredStableKeys = {}
	local desiredEntries = sortedInstanceEntries(
		change,
		serviceName,
		tonumber(ctx.maxInstanceEntriesPerChange) or 5000,
		"Editor instance reconcile has too many entries"
	)
	local preserveKeys = {}
	appendPreserveKeys(preserveKeys, change, serviceName)

	local resolvedEntries = {}
	local claimedInstances = {}
	for _, entry in ipairs(desiredEntries) do
		if ctx.yieldForBudget then
			ctx.yieldForBudget()
		end
		desiredKeys[entry.key] = true
		local instance = syncDesiredEntry(entry, serviceName, ctx, stats, resolvedEntries, claimedInstances, true)
		if instance ~= nil then
			recordDesiredStableEntry(entry, serviceName, instance, ctx, desiredSettingsIds, desiredStableKeys)
		end
	end

	if change.allowDeletes == true and not keepUnknownsEnabled(ctx) then
		removeUnknownInstances(
			serviceName,
			service,
			ctx,
			stats,
			preserveKeys,
			desiredKeys,
			desiredSettingsIds,
			desiredStableKeys
		)
	end
	if
		stats.instanceCreated == beforeCreated
		and stats.instanceDeleted == beforeDeleted
		and stats.instanceReplaced == beforeReplaced
		and stats.propertyUpdated == beforePropertyUpdated
	then
		stats.noops += 1
	end
end

local function reconcileSessionKey(serviceName: string, sessionId: any): string
	return serviceName .. PATH_SEPARATOR .. tostring(sessionId or "default")
end

appendPreserveKeys = function(target: { [string]: boolean }, change: { [string]: any }, serviceName: string)
	for _, raw in ipairs(change.preserveInstances or {}) do
		if type(raw) == "table" then
			local pathSegments = cloneArray(raw.pathSegments)
			if #pathSegments > 1 and tostring(pathSegments[1]) == serviceName then
				target[pathCacheKey(pathSegments, raw.pathOrdinals)] = true
			end
		end
	end
	for _, raw in ipairs(change.instances or {}) do
		if type(raw) == "table" and raw.className == "PackageLink" then
			local pathSegments = cloneArray(raw.pathSegments)
			if #pathSegments > 1 and tostring(pathSegments[1]) == serviceName then
				target[pathCacheKey(pathSegments, raw.pathOrdinals)] = true
			end
		end
	end
end

local function applyInstanceReconcileChunk(
	change: { [string]: any },
	ctx: { [string]: any },
	stats: { [string]: any },
	touchedServices: { [string]: boolean }
)
	local serviceName, service = validatedChangeService(change, ctx)
	touchedServices[serviceName] = true

	local mode = tostring(change.mode or "")
	local sessionKey = reconcileSessionKey(serviceName, change.reconcileSession)
	pruneExpiredSessions(reconcileSessions)
	if mode == "beginReconcileService" then
		if reconcileSessions[sessionKey] == nil and countEntries(reconcileSessions) >= MAX_RECONCILE_SESSIONS then
			error("Too many active editor reconcile sessions")
		end
		reconcileSessions[sessionKey] = {
			serviceName = serviceName,
			desiredKeys = {},
			desiredSettingsIds = {},
			desiredStableKeys = {},
			preserveKeys = {},
			resolvedEntries = {},
			claimedInstances = {},
			failed = false,
			updatedAt = os.clock(),
		}
		clearMatchedSettingsInstances(serviceName, ctx)
	elseif reconcileSessions[sessionKey] == nil then
		error("Editor reconcile session was not found or expired; restart the reconcile")
	end
	local session = reconcileSessions[sessionKey]
	appendPreserveKeys(session.preserveKeys, change, serviceName)
	armSessionExpiry(reconcileSessions, sessionKey, session)
	if session.failed then
		if mode == "finishReconcileService" then
			reconcileSessions[sessionKey] = nil
		end
		error("Skipping reconcile chunk after an earlier chunk failed")
	end

	local beforeCreated = stats.instanceCreated
	local beforeDeleted = stats.instanceDeleted
	local beforeReplaced = stats.instanceReplaced
	local beforePropertyUpdated = stats.propertyUpdated
	local entries = sortedInstanceEntries(change, serviceName)
	for _, entry in ipairs(entries) do
		if ctx.yieldForBudget then
			ctx.yieldForBudget()
		end
		session.desiredKeys[entry.key] = true
		local instance = syncDesiredEntry(
			entry,
			serviceName,
			ctx,
			stats,
			session.resolvedEntries,
			session.claimedInstances,
			true
		)
		if instance ~= nil then
			recordDesiredStableEntry(
				entry,
				serviceName,
				instance,
				ctx,
				session.desiredSettingsIds,
				session.desiredStableKeys
			)
		end
	end

	if mode == "finishReconcileService" then
		if not keepUnknownsEnabled(ctx) then
			removeUnknownInstances(
				serviceName,
				service,
				ctx,
				stats,
				session.preserveKeys,
				session.desiredKeys,
				session.desiredSettingsIds,
				session.desiredStableKeys
			)
		end
		reconcileSessions[sessionKey] = nil
	end

	if
		stats.instanceCreated == beforeCreated
		and stats.instanceDeleted == beforeDeleted
		and stats.instanceReplaced == beforeReplaced
		and stats.propertyUpdated == beforePropertyUpdated
	then
		stats.noops += 1
	end
end

local TransactionState = {}

-- Calls `visit` for each item, with a pause between items when a frame's
-- share of work is spent. The paths `visit` resolves list the children of a
-- parent once, until something is added, removed, renamed or moved, and
-- whatever runs during a pause sees the caller's index, not this one. An item
-- that `changes` the hierarchy resolves without it, and what was listed before
-- is forgotten.
function TransactionState.eachResolving(
	items: { any },
	ctx: { [string]: any },
	visit: (any, number) -> (),
	changes: ((any) -> boolean)?
)
	local outerBudget, outerChildIndex = ctx.yieldForBudget, ctx.resolveChildIndex
	local budget = outerBudget or BridgeParallel.newWorkBudget()
	local childIndex = BridgeIdentity.newChildIndex()
	local generation = nil
	local function forget()
		table.clear(childIndex)
		if ctx.resolveCache ~= nil then
			table.clear(ctx.resolveCache)
		end
	end
	local function pause(): boolean
		ctx.resolveChildIndex, ctx.yieldForBudget = outerChildIndex, outerBudget
		local paused = budget()
		local now = if ctx.hierarchyGeneration then ctx.hierarchyGeneration() else nil
		if now ~= generation or paused and now == nil then
			generation = now
			forget()
		end
		ctx.resolveChildIndex, ctx.yieldForBudget = childIndex, pause
		return paused
	end
	local ok, visitError = pcall(function()
		for index, item in ipairs(items) do
			pause()
			if changes ~= nil and changes(item) then
				forget()
				ctx.resolveChildIndex, ctx.yieldForBudget = outerChildIndex, outerBudget
			end
			visit(item, index)
		end
	end)
	ctx.resolveChildIndex, ctx.yieldForBudget = outerChildIndex, outerBudget
	if not ok then
		error(visitError, 0)
	end
end

local function applyInstanceUpserts(
	change: { [string]: any },
	ctx: { [string]: any },
	stats: { [string]: any },
	touchedServices: { [string]: boolean }
)
	local serviceName = validatedChangeService(change, ctx)
	touchedServices[serviceName] = true

	local beforeCreated = stats.instanceCreated
	local beforeReplaced = stats.instanceReplaced
	local beforePropertyUpdated = stats.propertyUpdated
	local entries = sortedInstanceEntries(change, serviceName)
	local resolvedEntries = {}
	local claimedInstances = {}
	ctx.matchCandidateBuckets = {}
	local createMissing = liveHydrateEnabled(ctx)
	local verified = 0
	-- One of several namesakes that Studio knows by its identity is no other
	-- entry's, wherever it stands among them.
	for _, entry in entries do
		if entry.ambiguousSiblings then
			local known = matchedEntryInstance(entry, serviceName, ctx)
			if known ~= nil and known.ClassName == entry.className and not claimedInstances[known] then
				resolvedEntries[entry.key] = known
				rememberEntryResolution(entry, serviceName, known, claimedInstances, ctx)
			end
		end
	end
	-- A replaced instance goes behind its siblings, which gives its namesakes
	-- other numbers, so every entry is found before the first is replaced.
	local replaces = false
	for _, entry in entries do
		replaces = replaces or entry.previousClassName ~= nil
	end
	TransactionState.eachResolving(entries, ctx, function(entry)
		local moved = #entry.previousPathSegments > 0
		if not moved and not replaces or resolvedEntries[entry.key] ~= nil then
			return
		end
		local instance = resolveEntryInstance(entry, serviceName, ctx, resolvedEntries, claimedInstances)
		if instance ~= nil then
			resolvedEntries[entry.key] = instance
			rememberEntryResolution(entry, serviceName, instance, claimedInstances, ctx)
		elseif moved then
			error(
				`Could not identify the previous instance at {entry.key} ({describeUnresolvedPrevious(entry, claimedInstances)}); Studio was not changed`
			)
		end
	end)
	local function isPlaced(entry: any, instance: Instance?): boolean
		return instance ~= nil and instance.ClassName == entry.className
			and instance.Name == entry.pathSegments[#entry.pathSegments]
			and instance.Parent == resolveEntryParent(entry, resolvedEntries, ctx)
	end
	TransactionState.eachResolving(entries, ctx, function(entry)
		if isPlaced(entry, syncDesiredEntry(entry, serviceName, ctx, stats, resolvedEntries, claimedInstances, createMissing)) then
			verified += 1
		end
	end, function(entry)
		if entry.anchorOnly then
			return false
		end
		local instance = liveInstance(resolvedEntries[entry.key])
			or resolveEntryInstance(entry, serviceName, ctx, resolvedEntries, claimedInstances)
		resolvedEntries[entry.key] = instance
		return not isPlaced(entry, instance)
	end)
	stats.instancesVerified = stats.instancesVerified or {}
	stats.instancesVerified[serviceName] = (stats.instancesVerified[serviceName] or 0) + verified

	if
		stats.instanceCreated == beforeCreated
		and stats.instanceReplaced == beforeReplaced
		and stats.propertyUpdated == beforePropertyUpdated
	then
		stats.noops += 1
	end
end

local function applyInstanceDeletes(
	change: { [string]: any },
	ctx: { [string]: any },
	stats: { [string]: any },
	touchedServices: { [string]: boolean }
)
	local serviceName = validatedChangeService(change, ctx)
	touchedServices[serviceName] = true

	local beforeDeleted = stats.instanceDeleted
	local targets = {}
	local verified = 0
	local seenTargets = {}
	local resolvedEntries = {}
	local claimedInstances = {}
	TransactionState.eachResolving(sortedInstanceEntries(change, serviceName), ctx, function(entry)
		if #entry.pathSegments <= 1 then
			error("Refusing to delete service root: " .. entry.key)
		end
		local instance = resolveEntryInstance(entry, serviceName, ctx, resolvedEntries, claimedInstances)
		if instance == nil then
			stats.noops += 1
			verified += 1
			return
		end
		if isProtectedWorkspaceCameraInstance(instance)
			or isEngineManagedContainerInstance(serviceName, instance)
			or seenTargets[instance]
		then
			stats.noops += 1
		elseif instance:IsA("PackageLink") then
			error(`PackageLink instances cannot be removed directly: {instance:GetFullName()}`)
		else
			rememberEntryResolution(entry, serviceName, instance, claimedInstances, ctx)
			seenTargets[instance] = true
			targets[#targets + 1] = instance
		end
	end)
	for _, instance in ipairs(targets) do
		if ctx.yieldForBudget then
			ctx.yieldForBudget()
		end
		stats.instanceDeleted += 1 + #instance:GetDescendants()
		removeInstanceForUndo(instance, ctx)
		if instance.Parent ~= nil then
			error(`Studio did not remove {instance:GetFullName()}`)
		end
		verified += 1
	end
	stats.instancesVerified = stats.instancesVerified or {}
	stats.instancesVerified[serviceName] = (stats.instancesVerified[serviceName] or 0) + verified

	if stats.instanceDeleted == beforeDeleted then
		stats.noops += 1
	end
end

local function applyInstanceChange(
	change: { [string]: any },
	ctx: { [string]: any },
	stats: { [string]: any },
	touchedServices: { [string]: boolean }
)
	local mode = tostring(change.mode or "reconcileService")
	if mode == "reconcileService" then
		applyInstanceReconcile(change, ctx, stats, touchedServices)
	elseif mode == "beginReconcileService" or mode == "reconcileServiceChunk" or mode == "finishReconcileService" then
		applyInstanceReconcileChunk(change, ctx, stats, touchedServices)
	elseif mode == "upsertInstances" or mode == "replaceInstances" then
		applyInstanceUpserts(change, ctx, stats, touchedServices)
	elseif mode == "deleteInstances" then
		applyInstanceDeletes(change, ctx, stats, touchedServices)
	else
		error("Unsupported instance sync mode: " .. mode)
	end
end

local function recordProtectedWrite(stats, change, kind, name, value, deleted)
	local row = {
		kind = kind,
		service = change.service,
		settingsId = change.settingsId,
		pathSegments = change.pathSegments,
		pathOrdinals = change.pathOrdinals,
		className = change.className,
		name = name,
	}
	if value ~= nil then
		row.value = value
	end
	if deleted then
		row.deleted = true
	end
	table.insert(stats.protectedWrites, row)
	return row
end

local function errorContains(err, phrases)
	local errText = string.lower(tostring(err))
	for _, phrase in ipairs(phrases) do
		if string.find(errText, phrase, 1, true) then
			return true
		end
	end
	return false
end

local PROTECTED_WRITE_ERRORS = {
	property = {
		"read only",
		"lacking capability",
		"not accessible",
		"not a valid member",
	},
	attribute = {
		"corescript permission required",
		"read only",
	},
}

-- A value Studio keeps another one for does not end the push, which names it
-- as `notKept`; neither does one a script cannot set, nor one without a
-- `detail`, which the class does not have. The row tells what `instance`
-- `holds` instead: anything else found there later is an edit.
local function recordRefusedWrite(stats, change, kind, name, value, detail, message, instance, ctx)
	local kept = detail ~= nil and string.find(tostring(detail), "did not retain", 1, true) == nil
	if kept and not errorContains(detail, PROTECTED_WRITE_ERRORS[kind]) then
		error(message)
	end
	local row = recordProtectedWrite(stats, change, kind, name, value, value == nil)
	if not kept then
		row.notKept = message
	end
	local okRead, held = detail ~= nil, nil
	if kind == "attribute" then
		held = instance:GetAttribute(name)
	elseif okRead then
		okRead, held = readProperty(instance, name)
	end
	row.holds = if okRead then ctx.serializeValue(held) else nil
	stats.noops += 1
end

-- The names in the order they are written. A read-back passes
-- `forVerification` to also get the names a write leaves to the engine.
local function changedPropertyNames(properties, forVerification)
	local names = {}
	for propertyName in pairs(properties) do
		if propertyName ~= "MeshId" and propertyName ~= "MeshContent" and BridgeFollowers.leads(propertyName) then
			names[#names + 1] = propertyName
		end
	end
	-- Of two that change each other the finer one comes last: Steer, SteerFloat.
	table.sort(names)
	if properties.MeshId ~= nil then
		names[#names + 1] = "MeshId"
	end
	if properties.MeshContent ~= nil then
		names[#names + 1] = "MeshContent"
	end
	if properties.MeshSize ~= nil then
		names[#names + 1] = "MeshSize"
	end
	-- A CFrame written to an unanchored part is re-solved through its joints,
	-- which drags the part off the requested value; anchoring first keeps it.
	if properties.Anchored ~= nil then
		names[#names + 1] = "Anchored"
	end
	for propertyName in pairs(properties) do
		propertyName = tostring(propertyName)
		if not BridgeFollowers.leads(propertyName) and propertyName ~= "MeshSize"
			and propertyName ~= "Anchored" and propertyName ~= "Part1"
			and (propertyName ~= "TextScaled" or properties.TextWrapped == nil)
			and (propertyName ~= "TextWrapped" or properties.TextScaled ~= true or forVerification) then
			names[#names + 1] = propertyName
		end
	end
	-- TextScaled=true turns TextWrapped on and TextWrapped=false turns
	-- TextScaled off, so the wrapping value is written first and scaling wins;
	-- next to TextScaled=true the wrapping value is Studio's own and is not
	-- written at all, which keeps the engine's flips out of the change journal.
	if properties.TextScaled ~= nil and properties.TextWrapped ~= nil then
		names[#names + 1] = "TextScaled"
	end
	-- A joint moves what it holds with every offset it gets after both parts.
	if properties.Part1 ~= nil then
		names[#names + 1] = "Part1"
	end
	return names
end

local function writeDecodedProperty(instance, propertyName, decoded, ctx, stats, nativeFont)
	local okRead, current = readProperty(instance, propertyName)
	-- A CFrame that only differs by Float32 rounding is what readback would
	-- accept anyway; rewriting it would re-solve joints and move neighbours.
	-- Content that names nothing is an empty text in the files.
	if not nativeFont and okRead and (exactValuesEqual(current, decoded)
		or (propertyName == "CFrame" or decoded == "") and propertyValuesEqual(instance, propertyName, current, decoded)) then
		stats.noops += 1
		return true, nil
	end
	local okWrite, err = writePropertyForSync(instance, propertyName, decoded, ctx)
	if not okWrite then
		return false, err
	end
	if propertyName == "CollisionGroup" then
		BridgeCollisionGroups.noteWrite(stats, decoded)
	end
	stats.propertyUpdated += 1
	return true, nil
end

local function isMeshGeometryProperty(propertyName: string): boolean
	return propertyName == "UnscaledCofm" or propertyName == "UnscaledVolInertiaDiags"
		or propertyName == "UnscaledVolInertiaOffDiags" or propertyName == "UnscaledVolume"
end

local function isNativeRootProperty(instance: Instance, propertyName: string): boolean
	return propertyName == "SourceAssetId"
		or propertyName == "Scale" and (instance.ClassName == "Model" or instance.ClassName == "WorldModel")
		or instance.ClassName == "MeshPart" and (
		propertyName == "MeshId" or propertyName == "MeshContent" or propertyName == "MeshSize"
		or propertyName == "CollisionFidelity" or propertyName == "RenderFidelity" or propertyName == "FluidFidelity"
	) or (propertyName == "LightingStyle" or propertyName == "PrioritizeLightingQuality")
		and instance == game:GetService("Lighting")
		or propertyName == "TexturePack" and instance.ClassName == "SurfaceAppearance"
		or propertyName == "State" and instance.ClassName == "WeldConstraint"
		or propertyName == "ChatVersion" and instance == game:GetService("TextChatService")
		or propertyName == "Use2022Materials" and instance == game:GetService("MaterialService")
		or (propertyName == "ModelStreamingBehavior" or propertyName == "StreamOutBehavior"
			or propertyName == "StreamingIntegrityMode" or propertyName == "StreamingTargetRadius"
			or propertyName == "UseNewLuauTypeSolver") and instance == Workspace
		or propertyName == "GameSettingsAvatar" and instance == game:GetService("StarterPlayer")
		or (propertyName == "Decoration" or propertyName == "AcquisitionMethod" or propertyName == "SmoothGrid" or propertyName == "PhysicsGrid") and instance.ClassName == "Terrain" and instance.Parent == Workspace
end

local function queueNativeRootWrite(instance, propertyName, rawValue, change, ctx, stats)
	local session = ctx.editorTransaction
	if session == nil or session.historyRecording == nil and session.nativePropertiesAvailable ~= false then
		error(`Studio's undo history did not answer in time, and writing {propertyName} on {instance:GetFullName()} needs it. Run the command again`)
	end
	if propertyName == "Scale" and not (session.createdInstances and session.createdInstances[instance]) then
		error("Native initialization requires an instance created by this transaction")
	end
	local isTerrain = instance.ClassName == "Terrain" and (propertyName == "SmoothGrid" or propertyName == "PhysicsGrid")
	local value = rawValue
	if isTerrain then
		if rawValue._type == "BinaryString" then
			rawValue = { [propertyName] = rawValue }
		end
		propertyName = "SmoothGrid"
		value = rawValue
	else
		local okDecode, decoded = decodePropertyValue(instance, propertyName, rawValue, ctx, change.service)
		if not okDecode then
			error(`Failed to decode {propertyName}: {decoded}`)
		end
		value = decoded
	end
	local okRead, current = readProperty(instance, propertyName)
	if typeof(current) == "EnumItem" and type(value) == "string" then
		value = current.EnumType:FromName(value) -- so that its event is known as this write's
	end
	-- What plugins cannot read is in an instance that was loaded with it. The
	-- host reads it back.
	local held = if okRead
		then propertyValuesEqual(instance, propertyName, current, value)
		else session.createdInstances ~= nil and session.createdInstances[instance] == "loaded"
	-- The mesh an import named is still to load, and the State of a weld went as
	-- its parts were set. Without the native setter that one stays as it is.
	local kept = if propertyName == "State" then session.nativePropertiesAvailable == false
		else held and propertyName ~= "MeshId" and propertyName ~= "MeshContent"
	if kept then
		stats.noops += 1
		return
	end
	if session.nativePropertiesAvailable == false then
		-- The host proved that its native locator is unavailable before starting
		-- this transaction. Accessible fields still use the checked plugin setter;
		-- blocked saved fields follow the existing protected snapshot workflow.
		-- Initial Scale is saved metadata: ScaleTo would resize the new children.
		if not isTerrain and propertyName ~= "Scale" then
			local okWrite, err = writeDecodedProperty(instance, propertyName, value, ctx, stats, false)
			if okWrite then return end
			if not errorContains(err, PROTECTED_WRITE_ERRORS.property) then
				error(`Failed to write {propertyName} on {instance:GetFullName()}: {err}`)
			end
		end
		if isTerrain then
			for name, grid in pairs(rawValue) do
				recordProtectedWrite(stats, change, "property", name, grid)
			end
		else
			recordProtectedWrite(stats, change, "property", propertyName, rawValue)
		end
		stats.noops += 1
		return
	end
	local writes = session.nativeRootWrites or {}
	session.nativeRootWrites = writes
	local index = #writes + 1
	writes[index] = { index = index, instance = instance, name = propertyName, value = value, change = change }
	stats.nativeRootWrites = stats.nativeRootWrites or {}
	table.insert(stats.nativeRootWrites, {
		index = index, className = instance.ClassName, pathSegments = change.pathSegments,
		pathOrdinals = change.pathOrdinals or table.create(#change.pathSegments, 1), name = propertyName, value = rawValue,
	})
	markLiveMutation(ctx, instance)
	stats.propertyUpdated += 1
end

local function applyChangedProperty(instance, propertyName, rawValue, change, ctx, stats, unreadableNames, serviceName)
	if propertyName == "Source" or instance == Workspace and propertyName == "CurrentCamera" then
		stats.noops += 1
		return
	end
	if propertyName == "Parent" then
		-- An instance's place in the tree is its path. A Parent value would
		-- move it wherever a reference resolves, outside the synced services too.
		error("Parent is not a property a push sets; " .. instance:GetFullName() .. " moves by its path")
	end
	if propertyName == "ClassName" then
		if tostring(rawValue) == instance.ClassName then
			stats.noops += 1
			return
		end
		error("ClassName changes are not supported for " .. instance:GetFullName())
	end
	if propertyName == "Name" then
		local nextName = tostring(rawValue)
		if instance.Name == nextName then
			stats.noops += 1
		else
			setNameForSync(instance, nextName, ctx)
			stats.propertyUpdated += 1
		end
		return
	end
	if propertyName == "Tags" then
		applyTags(instance, rawValue, stats, ctx)
		return
	end
	if isNativeRootProperty(instance, propertyName)
		and (propertyName ~= "Scale" or ctx.editorTransaction and ctx.editorTransaction.createdInstances[instance])
		and (propertyName ~= "MeshContent" or type(rawValue) == "string") then
		queueNativeRootWrite(instance, propertyName, rawValue, change, ctx, stats)
		return
	end
	if not classHasProperty(instance, propertyName) then
		if instance.Parent == game then
			-- Saved places carry service fields Studio never exposes to plugins.
			stats.noops += 1
			return
		end
		recordRefusedWrite(stats, change, "property", propertyName, rawValue, nil,
			`{propertyName} is not a property of {instance.ClassName}`)
		return
	end
	if instance:IsA("MeshPart") and isMeshGeometryProperty(propertyName) then
		if ctx.editorTransaction == nil then
			error("Mesh geometry sync requires an active transaction")
		end
		if ctx.editorTransaction.createdInstances[instance] == "loaded" then
			stats.noops += 1
			return
		end
		if ctx.editorTransaction.nativePropertiesAvailable == false then
			recordProtectedWrite(stats, change, "property", propertyName, rawValue)
			stats.noops += 1
			return
		end
		-- The native writer targets this part by path, and duplicate sibling
		-- names can order differently in Studio than in the store, so the
		-- recorded path must be the one Studio resolves to this instance now.
		local staged = if ctx.resolveStagedPath ~= nil
			then ctx.resolveStagedPath(change.pathSegments, change.pathOrdinals)
			else nil
		local pathSegments, pathOrdinals = change.pathSegments, change.pathOrdinals
		if staged ~= instance and resolvePathSegments(pathSegments, nil, pathOrdinals) ~= instance then
			local liveSegments, liveOrdinals = BridgeIdentity.getRefPathParts(instance)
			if liveSegments == nil or resolvePathSegments(liveSegments, nil, liveOrdinals) ~= instance then
				error("Mesh geometry target is not addressable in the DataModel; retry the sync")
			end
			pathSegments, pathOrdinals = liveSegments, liveOrdinals
		end
		stats.nativeGeometryWrites = stats.nativeGeometryWrites or {}
		table.insert(stats.nativeGeometryWrites, {
			className = instance.ClassName, pathSegments = pathSegments,
			pathOrdinals = pathOrdinals, name = propertyName, value = rawValue,
		})
		markLiveMutation(ctx, instance)
		stats.propertyUpdated += 1
		return
	end
	if type(unreadableNames) == "table" and unreadableNames[propertyName] then
		recordProtectedWrite(stats, change, "property", propertyName, rawValue)
		stats.noops += 1
		return
	end
	local nativeFont = type(rawValue) == "table" and rawValue._nativeFont ~= nil
	local assertActive = if nativeFont then ctx.assertEditorMutationActive else nil
	local parentBefore = if nativeFont then instance.Parent else nil
	local nameBefore = if nativeFont then instance.Name else nil
	local okDecode, decoded = decodePropertyValue(instance, propertyName, rawValue, ctx, serviceName)
	if not okDecode then
		error(`Failed to decode {propertyName}: {decoded}`)
	end
	if nativeFont then
		-- Native deserialization may yield. Recheck the captured operation and
		-- target before entering the synchronous setter, not after the write.
		assertActive()
		if instance.Parent ~= parentBefore or instance.Name ~= nameBefore then
			error("Font target moved while its native value was decoding; retry the sync")
		end
	end
	-- A reference stays as it is where Studio lacks its new target and still
	-- has the old one, unless the files lack that target too.
	local lacksTarget = decoded == nil and type(rawValue) == "table" and type(rawValue.pathSegments) == "table"
		and not rawValue.lost
	local stays = false
	if lacksTarget then
		local okRead, held = readProperty(instance, propertyName)
		stays = okRead and typeof(held) == "Instance" and held:IsDescendantOf(game)
	end
	local okWrite, err = true, nil
	if stays then
		stats.noops += 1
	else
		okWrite, err = writeDecodedProperty(instance, propertyName, decoded, ctx, stats, nativeFont)
	end
	if okWrite then
		if lacksTarget then
			local row = recordProtectedWrite(stats, change, "property", propertyName, rawValue)
			row.missing = true
			row.stays = stays or nil
			row.notKept = `Studio does not have {table.concat(rawValue.pathSegments, ".")}; \`rbx ps\` sends both`
		end
		return
	end
	recordRefusedWrite(stats, change, "property", propertyName, rawValue, err,
		`Failed to write {propertyName} on {instance:GetFullName()}: {err}`, instance, ctx)
end

local resetValues: { [string]: { [string]: { value: any } } } = {}

-- What a new instance of the class holds under the name, or why nothing tells.
local function newInstanceValue(className: string, propertyName: string): (boolean, any)
	local ofClass = resetValues[className] or {}
	resetValues[className] = ofClass
	if ofClass[propertyName] == nil then
		local okCreate, made = pcall(Instance.new, className)
		if not okCreate or made == nil then
			return false, `Cannot determine the default value of {propertyName} on {className}`
		end
		local okDefault, value = readProperty(made, propertyName)
		made:Destroy()
		if not okDefault then
			return false, `Cannot read the default value of {propertyName} on {className}`
		end
		ofClass[propertyName] = { value = value }
	end
	return true, ofClass[propertyName].value
end

local function resetProperty(instance, propertyName, change, ctx, stats, unreadableNames)
	if propertyName == "Parent" then
		error("Parent is not a property a push resets; " .. instance:GetFullName() .. " is removed by its path")
	end
	if propertyName == "Tags" then
		applyTags(instance, {}, stats, ctx)
		return
	end
	if propertyName == "Source" or propertyName == "ClassName" or propertyName == "Name"
		or instance == Workspace and propertyName == "CurrentCamera"
	then
		error(`Property {propertyName} cannot be reset`)
	end
	local function refuse(message: string)
		recordRefusedWrite(stats, change, "property", propertyName, nil, nil, message)
	end
	if not classHasProperty(instance, propertyName) then
		refuse(`{propertyName} is not a property of {instance.ClassName}`)
		return
	end
	if type(unreadableNames) == "table" and unreadableNames[propertyName] then
		refuse(`Cannot reset unreadable property {propertyName} on {instance:GetFullName()}`)
		return
	end
	local isKnown, defaultValue = newInstanceValue(instance.ClassName, propertyName)
	if not isKnown then
		refuse(defaultValue)
		return
	end
	if isNativeRootProperty(instance, propertyName) then
		queueNativeRootWrite(instance, propertyName, ctx.serializeValue(defaultValue), change, ctx, stats)
		return
	end
	local okRead, current = readProperty(instance, propertyName)
	if okRead and exactValuesEqual(current, defaultValue) then
		stats.noops += 1
		return
	end
	local okWrite, err = writePropertyForSync(instance, propertyName, defaultValue, ctx)
	if not okWrite then
		recordRefusedWrite(stats, change, "property", propertyName, ctx.serializeValue(defaultValue), err,
			`Failed to reset {propertyName} on {instance:GetFullName()}: {err}`, instance, ctx)
		return
	end
	stats.propertyUpdated += 1
end

local function deleteAttribute(instance, attributeName, change, ctx, stats)
	if instance:GetAttribute(attributeName) == nil then
		stats.noops += 1
		return
	end
	local okWrite, err = setAttributeForSync(instance, attributeName, nil, ctx)
	if okWrite then
		stats.attributeUpdated += 1
		return
	end
	recordRefusedWrite(stats, change, "attribute", attributeName, nil, err,
		`Failed to delete attribute {attributeName} on {instance:GetFullName()}: {err}`, instance, ctx)
end

local function applyChangedAttribute(instance, attributeName, rawValue, change, ctx, stats)
	if isEngineManagedAttribute(attributeName) then
		stats.noops += 1
		return
	end
	local okDecode, decoded = decodeValue(rawValue, nil)
	if not okDecode then
		error(`Failed to decode attribute {attributeName}: {decoded}`)
	end
	if exactValuesEqual(instance:GetAttribute(attributeName), decoded) then
		stats.noops += 1
		return
	end
	local okWrite, err = setAttributeForSync(instance, attributeName, decoded, ctx)
	if okWrite then
		stats.attributeUpdated += 1
		return
	end
	recordRefusedWrite(stats, change, "attribute", attributeName, rawValue, err,
		`Failed to write attribute {attributeName} on {instance:GetFullName()}: {err}`, instance, ctx)
end

local function recordVerifyMismatch(stats, change, name: string, detail: string)
	stats.verifyMismatches[#stats.verifyMismatches + 1] =
		`{table.concat(change.pathSegments, ".")}.{name}{detail}`
end

-- `isReset` asks for the value of a new instance in place of `rawValue`.
local function verifyChangedProperty(instance, propertyName, rawValue, change, ctx, stats, unreadableNames, serviceName, isReset)
	if propertyName == "Source" or instance == Workspace and propertyName == "CurrentCamera" then
		return
	end
	if propertyName == "ClassName" or propertyName == "Name" then
		if instance[propertyName] ~= tostring(rawValue) then
			recordVerifyMismatch(stats, change, propertyName, "")
		else
			stats.verified += 1
		end
		return
	end
	if propertyName == "Tags" then
		local desired = {}
		for _, tag in pairs(if type(rawValue) == "table" then rawValue else {}) do
			if type(tag) == "string" and tag ~= "" then
				desired[tag] = true
			end
		end
		for _, tag in ipairs(CollectionService:GetTags(instance)) do
			if not desired[tag] then
				recordVerifyMismatch(stats, change, propertyName, ` has unexpected tag {tag}`)
				return
			end
			desired[tag] = nil
		end
		if next(desired) ~= nil then
			recordVerifyMismatch(stats, change, propertyName, ` is missing tag {next(desired)}`)
		else
			stats.verified += 1
		end
		return
	end
	-- TextScaled keeps TextWrapped on, so a wrapping value next to it reads
	-- back as the engine's and counts as retained.
	if propertyName == "TextWrapped" and select(2, readProperty(instance, "TextScaled")) == true then
		stats.verified += 1
		return
	end
	-- The host removes fields covered by exact native readback. A native
	-- setter that was already equal still needs its readable value checked.
	if instance:IsA("MeshPart") and isMeshGeometryProperty(propertyName)
		or type(unreadableNames) == "table" and unreadableNames[propertyName] then
		return
	end
	if not classHasProperty(instance, propertyName) then
		if not isReset then
			recordVerifyMismatch(stats, change, propertyName, " is not a property")
		end
		return
	end
	local okDecode, decoded
	if isReset then
		okDecode, decoded = newInstanceValue(instance.ClassName, propertyName)
		if not okDecode then
			return
		end
	else
		okDecode, decoded = decodePropertyValue(instance, propertyName, rawValue, ctx, serviceName)
		if not okDecode then
			error(`Failed to decode {propertyName}: {decoded}`)
		end
	end
	local okRead, current = readProperty(instance, propertyName)
	if not okRead then
		-- Serialized-only fields need native snapshot readback. An unreadable
		-- field contributes no verification credit; it is not a failed write.
		return
	elseif propertyValuesEqual(instance, propertyName, current, decoded) then
		stats.verified += 1
	else
		recordVerifyMismatch(stats, change, propertyName, "")
	end
end

local function verifyPropertyChange(instance, change, ctx, stats, unreadableNames, serviceName)
	local names, resets = changedPropertyNames(change.properties or {}, true), change.resetProperties or {}
	local sent = #names
	table.move(resets, 1, #resets, sent + 1, names)
	for index, propertyName in ipairs(names) do
		local before, mismatches = stats.verified, #stats.verifyMismatches
		local isReset = index > sent
		local wanted = if isReset then nil else change.properties[propertyName]
		verifyChangedProperty(instance, propertyName, wanted, change, ctx, stats, unreadableNames, serviceName, isReset)
		if stats.verified == before and #stats.verifyMismatches == mismatches then
			stats.unverifiedProperties[#stats.unverifiedProperties + 1] = { row = stats.verificationRow, name = propertyName }
		end
	end
	for attributeName, rawValue in pairs(change.attributes or {}) do
		attributeName = tostring(attributeName)
		if isEngineManagedAttribute(attributeName) then
			continue
		end
		local okDecode, decoded = decodeValue(rawValue, nil)
		if not okDecode then
			error(`Failed to decode attribute {attributeName}: {decoded}`)
		end
		if exactValuesEqual(instance:GetAttribute(attributeName), decoded) then
			stats.verified += 1
		else
			recordVerifyMismatch(stats, change, attributeName, " (attribute)")
		end
	end
	for _, attributeName in ipairs(change.deletedAttributes or {}) do
		if instance:GetAttribute(attributeName) == nil then
			stats.verified += 1
		else
			recordVerifyMismatch(stats, change, attributeName, " (attribute not removed)")
		end
	end
end

local function expectContainerSettings(rows: { any }, ctx: { [string]: any }, tokens: { any })
	for _, change in ipairs(rows) do
		local serviceName = validatedChangeService(change, ctx)
		local instance = resolveInstance(change, ctx)
		if instance == nil then
			error(`Native container was not found: {table.concat(change.pathSegments, ".")}`)
		end
		for propertyName, rawValue in pairs(change.properties or {}) do
			if propertyName == "Tags" then
				local desired = {}
				for _, tag in pairs(if type(rawValue) == "table" then rawValue else {}) do
					if type(tag) == "string" and tag ~= "" then
						desired[tag] = true
					end
				end
				for _, tag in ipairs(CollectionService:GetTags(instance)) do
					if not desired[tag] then
						tokens[#tokens + 1] = ctx.expectTagChange(instance, tag, false)
					end
					desired[tag] = nil
				end
				for tag in pairs(desired) do
					tokens[#tokens + 1] = ctx.expectTagChange(instance, tag, true)
				end
			elseif propertyName ~= "Source" and propertyName ~= "ClassName"
				and not (instance == Workspace and propertyName == "CurrentCamera")
				and not isNativeRootProperty(instance, propertyName)
				and classHasProperty(instance, propertyName) then
				local okDecode, decoded = decodePropertyValue(instance, propertyName, rawValue, ctx, serviceName)
				if okDecode then
					tokens[#tokens + 1] = ctx.expectPropertyEvent(instance, propertyName, decoded)
				end
			end
		end
		local desiredAttributes = change.attributes or {}
		for attributeName in pairs(instance:GetAttributes()) do
			if desiredAttributes[attributeName] == nil then
				tokens[#tokens + 1] = ctx.expectAttributeEvent(instance, attributeName, nil)
			end
		end
		for attributeName, rawValue in pairs(desiredAttributes) do
			local okDecode, decoded = decodeValue(rawValue, nil)
			if not okDecode then
				error(`Failed to decode attribute {attributeName}: {decoded}`)
			end
			tokens[#tokens + 1] = ctx.expectAttributeEvent(instance, attributeName, decoded)
		end
	end
end

local function applyPropertyChange(
	change: { [string]: any },
	ctx: { [string]: any },
	stats: { [string]: any },
	touchedServices: { [string]: boolean }
)
	local serviceName, service = validatedChangeService(change, ctx)
	if not stats.verifyOnly then
		touchedServices[serviceName] = true
	end
	if tostring(change.className or "") == "PackageLink" then
		error("PackageLink instances are read-only")
	end

	local instance = resolveInstance(change, ctx)
	if instance == nil then
		error(
			`Target instance was not found: {table.concat(cloneArray(change.pathSegments), ".")} [{change.className or ""}]`
		)
	end
	assertChangeInstanceInService(instance, service, change, ctx)
	if isProtectedWorkspaceCameraInstance(instance) then
		stats.noops += 1
		return
	end
	local unreadableNames = if type(ctx.unreadablePropertyNames) == "table"
		then ctx.unreadablePropertyNames[instance]
		else nil
	if stats.verifyOnly then
		local mismatches = #stats.verifyMismatches
		verifyPropertyChange(instance, change, ctx, stats, unreadableNames, serviceName)
		if #stats.verifyMismatches > mismatches and (change.extremes or ctx.isInIncomingCharacter(instance)) then
			-- Studio's own value: left unproven, so that the readback names it.
			for index = #stats.verifyMismatches, mismatches + 1, -1 do
				stats.verifyMismatches[index] = nil
			end
		end
		return
	end
	local properties = change.properties
	local followers = ctx.followers
	local joint = if followers ~= nil then followers.joints[instance] else nil
	local function gives(propertyName: string): boolean
		return type(properties) == "table" and properties[propertyName] ~= nil
			or table.find(change.resetProperties or {}, propertyName) ~= nil
	end
	if joint ~= nil and (gives("Part0") or gives("Part1")) then
		BridgeFollowers.loosen(followers, BridgeEditorSync._partWriter(ctx), instance)
	end
	local heldAnchored = if ctx.editorTransaction then ctx.editorTransaction.heldAnchored else nil
	local placesHeld = heldAnchored ~= nil and heldAnchored[instance] == true
	local function reset(leads: boolean)
		for _, propertyName in ipairs(change.resetProperties or {}) do
			if BridgeFollowers.leads(propertyName) == leads and not (placesHeld and propertyName == "Anchored") then
				resetProperty(instance, propertyName, change, ctx, stats, unreadableNames)
			end
		end
	end
	reset(true)
	if joint ~= nil then
		reset(false)
	end
	if type(properties) == "table" then
		if instance:IsA("Terrain") and (properties.SmoothGrid ~= nil or properties.PhysicsGrid ~= nil) then
			queueNativeRootWrite(instance, "SmoothGrid", {
				SmoothGrid = properties.SmoothGrid, PhysicsGrid = properties.PhysicsGrid,
			}, change, ctx, stats)
		end
		for _, propertyName in ipairs(changedPropertyNames(properties)) do
			if instance:IsA("Terrain") and (propertyName == "SmoothGrid" or propertyName == "PhysicsGrid")
				or placesHeld and propertyName == "Anchored" then
				continue
			end
			applyChangedProperty(
				instance,
				propertyName,
				properties[propertyName],
				change,
				ctx,
				stats,
				unreadableNames,
				serviceName
			)
		end
	end
	if placesHeld then
		heldAnchored[instance] = nil
		if type(properties) == "table" and properties.Anchored ~= nil then
			applyChangedProperty(instance, "Anchored", properties.Anchored, change, ctx, stats, unreadableNames, serviceName)
		else
			-- No row value: the part has the value of a new part again.
			local okWrite, writeError = writePropertyForSync(instance, "Anchored", false, ctx)
			if not okWrite then
				error(`Failed to write Anchored on {instance:GetFullName()}: {writeError}`)
			end
		end
	end

	if joint == nil then
		reset(false)
	else
		joint.isComing = false
		if gives("Part1") then
			joint.part = nil
		end
		BridgeFollowers.fasten(followers, BridgeEditorSync._partWriter(ctx), instance)
	end

	local deletedAttributes = change.deletedAttributes
	if type(deletedAttributes) == "table" then
		for _, attributeName in ipairs(deletedAttributes) do
			deleteAttribute(instance, attributeName, change, ctx, stats)
		end
	end

	local attributes = change.attributes
	if change.attributesComplete == true then
		local desired = if type(attributes) == "table" then attributes else {}
		for attributeName in pairs(instance:GetAttributes()) do
			if desired[attributeName] == nil and string.sub(attributeName, 1, 4) ~= "RBX_" then
				deleteAttribute(instance, attributeName, change, ctx, stats)
			end
		end
	end
	if type(attributes) == "table" then
		for attributeName, rawValue in pairs(attributes) do
			attributeName = tostring(attributeName)
			applyChangedAttribute(instance, attributeName, rawValue, change, ctx, stats)
		end
	end
end

local function validateObjectTable(raw: any, label: string)
	if type(raw) ~= "table" then
		error(label .. " must be an object")
	end
	for key in pairs(raw) do
		if type(key) ~= "string" or key == "" then
			error(label .. " must use non-empty string keys")
		end
	end
end

local function validateMutationPath(
	change: { [string]: any },
	serviceName: string,
	label: string,
	ctx: { [string]: any }
)
	local pathIsArray, pathLength = denseArrayLength(change.pathSegments)
	if not pathIsArray or pathLength == 0 then
		error(label .. " pathSegments must be a non-empty array")
	end
	if pathLength > (tonumber(ctx.maxPathSegments) or 128) then
		error(label .. " path has too many segments")
	end
	for index, segment in ipairs(change.pathSegments) do
		if type(segment) ~= "string" or #segment > 255 then
			error(string.format("%s path segment %d must be a string of at most 255 bytes", label, index))
		end
	end
	if change.pathSegments[1] ~= serviceName then
		error(label .. " path root does not match its service")
	end
	if change.pathOrdinals ~= nil then
		local ordinalsAreArray, ordinalCount = denseArrayLength(change.pathOrdinals)
		if not ordinalsAreArray or ordinalCount > pathLength then
			error(label .. " pathOrdinals must be a path-sized array")
		end
		for index, ordinal in ipairs(change.pathOrdinals) do
			if type(ordinal) ~= "number" or ordinal < 1 or ordinal % 1 ~= 0 then
				error(string.format("%s path ordinal %d must be a positive integer", label, index))
			end
		end
	end
end

local function validatedPackageDescriptors(
	rawDescriptors: any,
	label: string,
	serviceName: string,
	targetPath: { string },
	count: number,
	ctx: { [string]: any }
): { any }
	if rawDescriptors == nil then
		return {}
	end
	local descriptorsAreArray, descriptorCount = denseArrayLength(rawDescriptors)
	if not descriptorsAreArray or descriptorCount > count then
		error("Invalid " .. label)
	end
	local descriptors = {}
	local keys = {}
	for descriptorIndex, descriptor in ipairs(rawDescriptors) do
		validateObjectTable(descriptor, label)
		validateMutationPath(descriptor, serviceName, `{label} {descriptorIndex}`, ctx)
		local pathLength = #descriptor.pathSegments
		local className = descriptor.className
		if
			#descriptor.pathOrdinals ~= pathLength
			or pathLength ~= #targetPath + 1
			or type(className) ~= "string"
			or className == ""
		then
			error("Invalid " .. label)
		end
		for index = 1, #targetPath do
			if descriptor.pathSegments[index] ~= targetPath[index] then
				error(label .. " is outside its target")
			end
		end
		local key = pathCacheKey(descriptor.pathSegments, descriptor.pathOrdinals)
		if keys[key] then
			error("Duplicate " .. label)
		end
		keys[key] = true
		descriptors[#descriptors + 1] = {
			pathSegments = table.clone(descriptor.pathSegments),
			pathOrdinals = table.clone(descriptor.pathOrdinals),
			className = className,
		}
	end
	return descriptors
end

local function validateCreatableClass(className: any, cache: { [string]: boolean }, label: string): string
	if type(className) ~= "string" or className == "" then
		error(label .. " className must be a non-empty string")
	end
	if not cache[className] then
		local okCreate, instance = pcall(Instance.new, className)
		if not okCreate or instance == nil then
			error(`{label} className is not creatable: {className}`)
		end
		instance:Destroy()
		cache[className] = true
	end
	return className
end

local ENGINE_MANAGED_CONTAINERS = {
	Workspace = { "Terrain" },
	StarterPlayer = { "StarterPlayerScripts", "StarterCharacterScripts" },
	TextChatService = {
		"ChatWindowConfiguration", "ChatInputBarConfiguration", "BubbleChatConfiguration", "ChannelTabsConfiguration",
	},
}

isEngineManagedContainerInstance = function(serviceName: string, instance: Instance): boolean
	local classes = ENGINE_MANAGED_CONTAINERS[serviceName]
	return classes ~= nil
		and instance.Parent == game:GetService(serviceName)
		and table.find(classes, instance.ClassName) ~= nil
end

local function isEngineManagedContainerEntry(serviceName: string, entry: { [string]: any }): boolean
	local classes = ENGINE_MANAGED_CONTAINERS[serviceName]
	if classes == nil or type(entry.pathSegments) ~= "table" or #entry.pathSegments ~= 2 then
		return false
	end
	local className = entry.className
	return table.find(classes, className) ~= nil
		and entry.pathSegments[2] == className
end

local INSTANCE_CHANGE_MODES = {
	reconcileService = true,
	beginReconcileService = true,
	reconcileServiceChunk = true,
	finishReconcileService = true,
	upsertInstances = true,
	replaceInstances = true,
	deleteInstances = true,
}

local CHUNKED_RECONCILE_MODES = {
	beginReconcileService = true,
	reconcileServiceChunk = true,
	finishReconcileService = true,
}

local function validateInstanceChange(change, serviceName, ctx, classCache)
	local mode = change.mode
	if not INSTANCE_CHANGE_MODES[mode] then
		error("Editor instance change has an unsupported mode")
	end
	if change.allowDeletes ~= nil and type(change.allowDeletes) ~= "boolean" then
		error("Editor instance allowDeletes must be a boolean")
	end
	if CHUNKED_RECONCILE_MODES[mode] and (type(change.reconcileSession) ~= "string" or change.reconcileSession == "") then
		error("Editor chunked reconcile requires a session id")
	end
	local maxEntries = tonumber(ctx.maxInstanceEntriesPerChange) or 5000
	local instancesAreArray, instanceCount = denseArrayLength(change.instances)
	if not instancesAreArray or instanceCount > maxEntries then
		error("Editor instance entries must be a bounded array")
	end
	local preserveInstances = change.preserveInstances or {}
	local preservesAreArray, preserveCount = denseArrayLength(preserveInstances)
	if not preservesAreArray or preserveCount > maxEntries then
		error("Editor preserve entries must be a bounded array")
	end
	for preserveIndex, preserve in ipairs(preserveInstances) do
		if type(preserve) ~= "table" then
			error(string.format("Editor preserve entry %d must be an object", preserveIndex))
		end
		validateMutationPath(
			preserve,
			serviceName,
			string.format("Editor preserve entry %d", preserveIndex),
			ctx
		)
	end
	for entryIndex, entry in ipairs(change.instances) do
		if type(entry) ~= "table" then
			error(string.format("Editor instance entry %d must be an object", entryIndex))
		end
		validateMutationPath(
			{
				pathSegments = entry.pathSegments,
				pathOrdinals = entry.pathOrdinals,
			},
			serviceName,
			string.format("Editor instance entry %d", entryIndex),
			ctx
		)
		if entry.className == "PackageLink" and mode ~= "reconcileService" then
			error("PackageLink instances cannot be created, replaced, or removed directly")
		end
		local deleteByPath = change.mode == "deleteInstances" and entry.className == ""
		if
			entry.anchorOnly ~= true
			and entry.className ~= "PackageLink"
			and not deleteByPath
			and not isEngineManagedContainerEntry(serviceName, entry)
		then
			validateCreatableClass(entry.className, classCache, "Editor instance entry")
		end
		if entry.matchProperties ~= nil then
			validateObjectTable(entry.matchProperties, "Editor instance matchProperties")
		end
		if entry.matchAttributes ~= nil then
			validateObjectTable(entry.matchAttributes, "Editor instance matchAttributes")
		end
	end
end

local function validateSourceChange(change, ctx, classCache, requireSourcePayload: boolean)
	local className = validateCreatableClass(change.className, classCache, "Editor source change")
	if not ctx.luaSourceClass[className] then
		error("Editor source class is not a Lua source container")
	end
	if change.deleted ~= nil and type(change.deleted) ~= "boolean" then
		error("Editor source deleted must be a boolean")
	end
	if requireSourcePayload and change.deleted ~= true and type(change.source) ~= "string" then
		error("Editor source must be a string")
	end
	if type(change.source) == "string" and #change.source > (tonumber(ctx.maxSourceBytes) or 8 * 1024 * 1024) then
		error("Editor source mutation exceeds safe size limit")
	end
end

local function validateExclusiveNames(values, changed, label, itemLabel, conflictLabel, conflictAction)
	if values == nil then
		return
	end
	local valuesAreArray = denseArrayLength(values)
	if not valuesAreArray then
		error(`Editor {label} must be an array`)
	end
	local seen = {}
	for index, name in ipairs(values) do
		if type(name) ~= "string" or name == "" then
			error(string.format("Editor %s %d must be a non-empty string", itemLabel, index))
		end
		if seen[name] then
			error(`Editor {label} must not contain duplicates`)
		end
		if type(changed) == "table" and changed[name] ~= nil then
			error(`Editor {conflictLabel} cannot be updated and {conflictAction} in one change`)
		end
		seen[name] = true
	end
end

local function validatePropertyChange(change, serviceName, ctx)
	if change.className == "PackageLink" then
		error("PackageLink instances are read-only")
	end
	if type(change.className) ~= "string" then
		error("Editor property className must be a string")
	end
	if change.properties ~= nil then
		validateObjectTable(change.properties, "Editor properties")
	end
	validateExclusiveNames(
		change.resetProperties,
		change.properties,
		"resetProperties",
		"reset property",
		"property",
		"reset"
	)
	if change.attributes ~= nil then
		validateObjectTable(change.attributes, "Editor attributes")
		for attributeName, rawValue in pairs(change.attributes) do
			local okDecode, decoded = decodeValue(rawValue, nil, ctx, serviceName)
			if not okDecode then
				error(`Editor attribute {attributeName} is invalid: {decoded}`)
			end
			if decoded ~= nil and typeof(decoded) == "table" then
				error(`Editor attribute {attributeName} has an unsupported value`)
			end
		end
	end
	validateExclusiveNames(
		change.deletedAttributes,
		change.attributes,
		"deletedAttributes",
		"deleted attribute",
		"attribute",
		"deleted"
	)
end

local function validateChangeList(
	rawChanges,
	kind,
	ctx,
	serviceSet,
	classCache,
	maxChanges,
	requireSourcePayload: boolean
)
	if rawChanges == nil then
		return
	end
	local changesAreArray, changeCount = denseArrayLength(rawChanges)
	if not changesAreArray then
		error(`Editor {kind} changes must be an array`)
	end
	if changeCount > maxChanges then
		error(`Editor mutation request has too many {kind} changes`)
	end
	for changeIndex, change in ipairs(rawChanges) do
		if type(change) ~= "table" then
			error(string.format("Editor %s change %d must be an object", kind, changeIndex))
		end
		if type(change.service) ~= "string" or not ctx.allowedServices[change.service] then
			error(string.format("Editor %s change %d has an invalid service", kind, changeIndex))
		end
		local serviceName = change.service
		serviceSet[serviceName] = true
		if kind ~= "instance" then
			validateMutationPath(
				change,
				serviceName,
				string.format("Editor %s change %d", kind, changeIndex),
				ctx
			)
		end
		if kind == "instance" then
			validateInstanceChange(change, serviceName, ctx, classCache)
		elseif kind == "source" then
			validateSourceChange(change, ctx, classCache, requireSourcePayload)
		else
			validatePropertyChange(change, serviceName, ctx)
		end
	end
end

local function validateMutationRequest(
	params: any,
	ctx: { [string]: any },
	requireSourcePayload: boolean?
): { string }
	if type(params) ~= "table" then
		error("Editor mutation request must be an object")
	end
	if params.verifyOnly ~= nil and type(params.verifyOnly) ~= "boolean" then
		error("Editor mutation verifyOnly must be a boolean")
	end
	local serviceSet = {}
	local classCache = {}
	local sourcePayloadRequired = requireSourcePayload ~= false
	-- Transaction metadata aggregates many bounded mutation batches. The wire
	-- batch limit still applies when validating an actual mutation payload.
	local maxChanges = if sourcePayloadRequired
		then tonumber(ctx.maxChangesPerRequest) or 5000
		else math.huge
	validateChangeList(params.instanceChanges, "instance", ctx, serviceSet, classCache, maxChanges, sourcePayloadRequired)
	validateChangeList(params.sourceChanges, "source", ctx, serviceSet, classCache, maxChanges, sourcePayloadRequired)
	validateChangeList(params.propertyChanges, "property", ctx, serviceSet, classCache, maxChanges, sourcePayloadRequired)
	local services = {}
	for serviceName in pairs(serviceSet) do
		table.insert(services, serviceName)
	end
	table.sort(services)
	return services
end

local function addSnapshotMetadataTarget(targets: { any }, seen: { [Instance]: boolean }, instance: Instance?)
	if instance ~= nil and not seen[instance] then
		seen[instance] = true
		table.insert(targets, instance)
	end
end

local function serializeSnapshotRoots(roots: { Instance }, nonArchivable: { Instance }, ctx: { [string]: any })
	local changed = {}
	if #nonArchivable > 0 then
		ctx.beginStudioChangeSuppression(0)
	end
	local ok, payload = xpcall(function()
		for _, instance in ipairs(nonArchivable) do
			if instance.Parent ~= nil and not instance.Archivable then
				ctx.savedArchivable[instance] = "writing"
				local okWrite, writeError = writePropertyForSync(instance, "Archivable", true, ctx)
				if not okWrite then
					error(writeError, 0)
				end
				changed[#changed + 1] = instance
			end
		end
		return SerializationService:SerializeInstancesAsync(roots)
	end, debug.traceback)
	local restoreError
	for index = #changed, 1, -1 do
		local restored, result = pcall(function()
			local okWrite, writeError = writePropertyForSync(changed[index], "Archivable", false, ctx)
			if not okWrite then
				error(writeError, 0)
			end
			ctx.savedArchivable[changed[index]] = "restored"
		end)
		if not restored and restoreError == nil then
			restoreError = result
		end
	end
	if #nonArchivable > 0 then
		ctx.endStudioChangeSuppression()
	end
	if restoreError ~= nil then
		error(restoreError, 0)
	end
	if not ok then
		error(payload, 0)
	end
	return payload
end

-- A value to look instances up by. Studio returns some numbers a hair off.
function BridgeEditorSync._valueKey(value: any): string
	if type(value) == "string" then
		return value
	elseif typeof(value) == "Color3" then
		return value:ToHex()
	end
	return (string.gsub(tostring(value), "%-?%d[%d%.]*e?%-?%d*", function(number)
		return tostring(math.round((tonumber(number) or 0) * 1000) / 1000 + 0)
	end))
end

-- Tells `rows` of one class and name below one parent apart among the
-- `instances` that could be theirs: by each value that one row and one
-- instance alone have, the most telling first, and what is left by the most
-- values. Among instances that are the same in all of these the place tells.
-- Gives a row false where no instance is left for it, and nothing where several
-- could be it, or where Studio may have it `unplaced` in another order and no
-- instance alone has all its values.
function BridgeEditorSync._tellApart(
	rows: { any },
	instances: { any },
	serviceName: string,
	ctx: { [string]: any }
): { [any]: any }
	local found, keys, fields = {}, {}, {}
	for _, row in ipairs(rows) do
		local held = {}
		keys[row] = held
		for name, raw in pairs(row.matchProperties) do
			if classHasProperty(instances[1], name) then
				local ok, value = decodePropertyValue(instances[1], name, raw, ctx, serviceName)
				held[name] = if ok then BridgeEditorSync._valueKey(value) else nil
			end
		end
		for name, raw in pairs(row.matchAttributes) do
			local ok, value = decodeValue(raw, nil, ctx, serviceName)
			held["@" .. name] = if ok then BridgeEditorSync._valueKey(value) else nil
		end
		for name in pairs(held) do
			fields[name] = 0
		end
		for _, name in ipairs(row.edited) do
			fields[name] = 0
		end
	end
	for _, instance in ipairs(instances) do
		local held = {}
		keys[instance] = held
		for name in pairs(fields) do
			local ok, value = true, nil
			if string.sub(name, 1, 1) == "@" then
				value = instance:GetAttribute(string.sub(name, 2))
			else
				ok, value = readProperty(instance, name)
			end
			held[name] = if ok then BridgeEditorSync._valueKey(value) else nil
		end
	end

	-- The one of `list` with each value of a field, false where several have it.
	local function only(list: { any }, name: string): ({ [string]: any }, number)
		local by, count = {}, 0
		for _, one in ipairs(list) do
			local key = keys[one][name]
			if key ~= nil and found[one] == nil then
				count += if by[key] == nil then 1 else 0
				by[key] = if by[key] == nil then one else false
			end
		end
		return by, count
	end
	local order = {}
	for name in pairs(fields) do
		local _, count = only(rows, name)
		fields[name] = count
		order[#order + 1] = name
	end
	table.sort(order, function(a, b)
		return if fields[a] == fields[b] then a < b else fields[a] > fields[b]
	end)
	for _, name in ipairs(order) do
		local byRow, byInstance = only(rows, name), only(instances, name)
		for key, row in pairs(byRow) do
			local instance = byInstance[key]
			if row and instance then
				found[row], found[instance] = instance, row
			end
		end
	end

	-- What is left of `list`, in lists of those that are the same.
	local function kinds(list: { any }): { { any } }
		local by, all = {}, {}
		for _, one in ipairs(list) do
			if found[one] == nil then
				local parts = {}
				for index, name in ipairs(order) do
					parts[index] = tostring(keys[one][name])
				end
				local key = table.concat(parts, "\0")
				if by[key] == nil then
					by[key] = {}
					all[#all + 1] = by[key]
				end
				table.insert(by[key], one)
			end
		end
		return all
	end
	local rowKinds, instanceKinds = kinds(rows), kinds(instances)
	if #rowKinds * #instanceKinds > 100000 then
		return found
	end
	local function best(row: any): ({ any }?, number)
		local most, kind = -1, nil
		for _, candidates in ipairs(instanceKinds) do
			if #candidates > 0 then
				local same = 0
				for name, key in pairs(keys[row]) do
					same += if keys[candidates[1]][name] == key then 1 else 0
				end
				if same > most then
					most, kind = same, candidates
				elseif same == most then
					kind = nil
				end
			end
		end
		return kind, most
	end
	local unlike = {}
	for _, kind in ipairs(rowKinds) do
		local _, same = best(kind[1])
		unlike[kind] = -same
		for _ in pairs(keys[kind[1]]) do
			unlike[kind] += 1
		end
	end
	table.sort(rowKinds, function(a, b)
		return if unlike[a] == unlike[b] then a[1].number < b[1].number else unlike[a] < unlike[b]
	end)
	local untold = {}
	for _, kind in ipairs(rowKinds) do
		local candidates = best(kind[1])
		if kind[1].unplaced and candidates ~= nil and math.max(#kind, #candidates) > 1 then
			table.move(kind, 1, #kind, #untold + 1, untold)
		end
		for _, row in ipairs(kind) do
			if candidates == nil or #candidates == 0 then
				candidates = best(row)
			end
			if candidates == nil then
				break
			end
			local atPath = resolveOrdinalChild(
				candidates[1].Parent,
				row.pathSegments[#row.pathSegments],
				row.pathOrdinals[#row.pathOrdinals] or 1,
				ctx.resolveChildIndex
			)
			local instance = table.remove(candidates, table.find(candidates, atPath) or 1)
			found[row], found[instance] = instance, row
		end
	end
	for _, row in ipairs(rows) do
		if row.unplaced and found[row] then
			for name, key in pairs(keys[found[row]]) do
				if keys[row][name] ~= nil and keys[row][name] ~= key then
					untold[#untold + 1] = row
					break
				end
			end
		end
	end
	for _, row in ipairs(untold) do
		found[row] = nil
	end
	local left = #untold
	for _, kind in ipairs(instanceKinds) do
		left += #kind
	end
	for _, row in ipairs(if left == 0 then rows else {}) do
		found[row] = found[row] or false
	end
	return found
end

-- The instance of each row to `lookUp` among `targets` by its number, false
-- where Studio has none: by its identity, or with its namesakes by its values.
-- One that several could be, or whose values are not given, is left out and
-- so is what stands below it. The others are known by their identities from
-- then on.
function BridgeEditorSync._lookUp(targets: { any }, ctx: { [string]: any }): { [number]: any }
	local groups, byKey = {}, {}
	for number, raw in ipairs(targets) do
		if raw.lookUp == true then
			local entry = BridgeEditorSync._instanceEntry(raw, false)
			entry.number = number
			entry.edited = cloneArray(raw.edited)
			entry.told = raw.matchProperties ~= nil
			entry.unplaced = raw.unplaced == true
			entry.parentKey = entryParentKey(entry)
			entry.alone = not entry.ambiguousSiblings
				or entry.previousSettingsId ~= nil
				or entry.previousClassName ~= nil
				or #entry.previousPathSegments > 0
			local key = if entry.alone
				then number
				else table.concat({ entry.parentKey, entry.pathSegments[#entry.pathSegments], entry.className }, "\0")
			if byKey[key] == nil then
				byKey[key] = {}
				groups[#groups + 1] = byKey[key]
			end
			table.insert(byKey[key], entry)
		end
	end
	local found, resolved, claimed, unsure = {}, {}, {}, {}
	ctx.matchCandidateBuckets = {}
	TransactionState.eachResolving(groups, ctx, function(rows)
		local first = rows[1]
		local serviceName = first.pathSegments[1]
		local function take(row: any, instance: any)
			if instance then
				resolved[row.key] = instance
				rememberEntryResolution(row, serviceName, instance, claimed, ctx)
			elseif instance == nil then
				unsure[row.key] = true
			end
			found[row.number] = instance
		end
		local left = {}
		for _, row in ipairs(rows) do
			local known = matchedEntryInstance(row, serviceName, ctx)
			if known ~= nil and not claimed[known] and (not row.anchorOnly or known.ClassName == row.className) then
				take(row, known)
			else
				left[#left + 1] = row
			end
		end
		if #left == 0 then
			return
		end
		local told: { [any]: any } = {}
		if first.alone and not unsure[first.parentKey] then
			told[first] = resolveEntryInstance(first, serviceName, ctx, resolved, claimed) or false
		elseif not unsure[first.parentKey] then
			local parent = resolveEntryParent(first, resolved, ctx)
			local named = if parent ~= nil
				then candidateBucketsForParent(parent, ctx)[first.pathSegments[#first.pathSegments]]
				else nil
			local instances = {}
			for _, instance in ipairs(named and named[first.className] or {}) do
				if not claimed[instance] then
					instances[#instances + 1] = instance
				end
			end
			if #instances == 0 then
				for _, row in ipairs(left) do
					told[row] = false
				end
			elseif first.told then
				told = BridgeEditorSync._tellApart(left, instances, serviceName, ctx)
			end
		end
		for _, row in ipairs(left) do
			take(row, told[row])
		end
	end)
	return found
end

TransactionState.defaultsByClass = {}

-- What a new instance of a class holds, by the names its properties are saved
-- under: nothing for a class that has no new ones. A `direct` one is read as it
-- is, without `readProperty`.
function TransactionState.classDefaults(className: string, ctx: { [string]: any }): { any }
	local defaults = TransactionState.defaultsByClass[className]
	if defaults == nil then
		local isMade, new = pcall(Instance.new, className)
		defaults = { { name = "Tags", value = {} } }
		local function add(name: string)
			local value = if isMade then select(2, readProperty(new, name)) else nil
			local isRead, direct = pcall(function()
				return new[name]
			end)
			defaults[#defaults + 1] = { name = name, value = value, direct = isMade and isRead and direct == value }
		end
		for _, entry in ipairs(ctx.getPropertySchema(className)) do
			if not BridgeFollowers.isView(className, entry[1]) then
				add(entry[1])
			end
		end
		-- Those that Studio is ahead of the reflection data with.
		for _, property in ipairs(ReflectionService:GetPropertiesOfClass(className) or {}) do
			if property.Serialized and RbxDomModule.findCanonicalPropertyDescriptor(className, property.Name) == nil then
				add(property.Name)
			end
		end
		if isMade then
			new:Destroy()
		end
		TransactionState.defaultsByClass[className] = defaults
	end
	return defaults
end

-- The `defaults` that `instance` may hold something else than.
function TransactionState.unlikeDefaults(instance: any, defaults: { any }): { any }
	local unlike = {}
	for _, default in ipairs(defaults) do
		if not default.direct or instance[default.name] ~= default.value then
			unlike[#unlike + 1] = default
		end
	end
	return unlike
end

-- What `instance` holds under `names`, an attribute's with `@` before it and all
-- of them for `@` alone, and those it holds nothing under. For `*` it is also
-- what else a new instance does not hold. One that cannot be read is in neither.
function TransactionState.heldValues(instance: any, names: { string }, ctx: { [string]: any }): { [string]: any }
	local values, none = {}, {}
	-- The files have no type for an enum item under a name the reflection data
	-- lacks, only its number.
	local function saved(name: string, value: any): any
		if type(value) == "table" then
			return value
		elseif typeof(value) == "EnumItem" and string.sub(name, 1, 1) ~= "@"
			and RbxDomModule.findCanonicalPropertyDescriptor(instance.ClassName, name) == nil then
			return { _type = "EnumItem", name = tostring(value.Value) }
		end
		return ctx.serializeValue(value)
	end
	for _, name in ipairs(names) do
		local okRead, value = true, nil
		if name == "@" then
			for attribute, held in pairs(instance:GetAttributes()) do
				if string.sub(attribute, 1, 4) ~= "RBX_" then
					values["@" .. attribute] = ctx.serializeValue(held)
				end
			end
			continue
		elseif name == "*" then
			local defaults = TransactionState.classDefaults(instance.ClassName, ctx)
			local isTold, unlike = pcall(TransactionState.unlikeDefaults, instance, defaults)
			for _, default in ipairs(if isTold then unlike else defaults) do
				local isRead, other = readProperty(instance, default.name)
				if isRead and other ~= nil and values[default.name] == nil and not exactValuesEqual(other, default.value) then
					values[default.name] = saved(default.name, other)
				end
			end
			continue
		elseif string.sub(name, 1, 1) == "@" then
			value = instance:GetAttribute(string.sub(name, 2))
		else
			okRead, value = readProperty(instance, name)
		end
		if okRead and (value == nil or type(value) == "table" and next(value) == nil) then
			none[#none + 1] = name
		elseif okRead then
			values[name] = saved(name, value)
		end
	end
	return { values = if next(values) ~= nil then values else nil, none = none }
end

-- The instance each change names, or false where Studio holds none.
function TransactionState.resolved(changes: { any }, ctx: { [string]: any }): { any }
	local instances = table.create(#changes, false)
	TransactionState.eachResolving(changes, ctx, function(change, index)
		instances[index] = resolveInstance(change, ctx, true) or false
	end)
	return instances
end

function TransactionState.captureSources(sourceChanges: { any }, ctx: { [string]: any }): ({ any }, { [string]: boolean })
	local sources = {}
	local sourceKeys = {}
	local sourceSeen = {}
	local instances = TransactionState.resolved(sourceChanges, ctx)
	local yieldForBudget = BridgeParallel.newWorkBudget()
	for index, change in ipairs(sourceChanges) do
		yieldForBudget()
		sourceKeys[pathCacheKey(change.pathSegments, change.pathOrdinals)] = true
		local instance = instances[index]
		if instance and ctx.luaSourceClass[instance.ClassName] and not sourceSeen[instance] then
			local okRead, source = readScriptSource(instance)
			if not okRead then
				error(`Could not snapshot Source for {instance:GetFullName()}: {source}`)
			end
			sourceSeen[instance] = true
			sources[#sources + 1] = { instance = instance, source = source }
		end
	end
	return sources, sourceKeys
end

-- One payload for all of them: each serialization costs Studio a frame.
function TransactionState.captureMeshGeometry(meshes: { MeshPart }): buffer
	local yieldForBudget = BridgeParallel.newWorkBudget()
	local copies = table.create(#meshes)
	local ok, payload = pcall(function()
		for index, mesh in ipairs(meshes) do
			yieldForBudget()
			copies[index] = Instance.new("MeshPart")
			copies[index]:ApplyMesh(mesh)
		end
		return SerializationService:SerializeInstancesAsync(copies)
	end)
	for _, copy in ipairs(copies) do
		copy:Destroy()
	end
	if not ok then
		error(`Could not snapshot mesh geometry for {meshes[#copies]:GetFullName()}: {payload}`)
	end
	return payload
end

function TransactionState.captureProperty(
	instance: Instance,
	propertyName: string,
	seenNames: { [string]: boolean },
	properties: { any },
	unreadablePropertyNames: { [Instance]: { [string]: boolean } },
	meshes: { MeshPart }
)
	if seenNames[propertyName] then
		return
	end
	-- ApplyMesh preserves the engine's serialized mass/inertia fields even though
	-- plugins cannot read them. Store bytes, not retained temporary instances.
	if instance:IsA("MeshPart") and not seenNames.__meshGeometry and (
		isMeshGeometryProperty(propertyName) or propertyName == "MeshId" or propertyName == "MeshContent" or propertyName == "MeshSize"
		or propertyName == "CollisionFidelity" or propertyName == "RenderFidelity" or propertyName == "FluidFidelity"
	) then
		seenNames.__meshGeometry = true
		meshes[#meshes + 1] = instance :: MeshPart
	end
	local okRead, value = readProperty(instance, propertyName)
	if okRead then
		seenNames[propertyName] = true
		properties[#properties + 1] = { instance = instance, name = propertyName, value = value }
		return
	end
	local unreadableNames = unreadablePropertyNames[instance]
	if unreadableNames == nil then
		unreadableNames = {}
		unreadablePropertyNames[instance] = unreadableNames
	end
	unreadableNames[propertyName] = true
end

function TransactionState.captureProperties(
	changes: { any },
	metadataTargets: { Instance },
	metadataSeen: { [Instance]: boolean },
	followers: any,
	ctx: { [string]: any }
): ({ any }, { [Instance]: { [string]: boolean } }, { MeshPart })
	local properties = {}
	local propertySeen = {}
	local unreadablePropertyNames = {}
	local meshes = {}
	local instances = TransactionState.resolved(changes, ctx)
	local yieldForBudget = BridgeParallel.newWorkBudget()
	for index, change in ipairs(changes) do
		yieldForBudget()
		local instance = instances[index]
		if instance then
			addSnapshotMetadataTarget(metadataTargets, metadataSeen, instance)
			local seenNames = propertySeen[instance] or {}
			propertySeen[instance] = seenNames
			for rawPropertyName in pairs(change.properties or {}) do
				local propertyName = tostring(rawPropertyName)
				if propertyName ~= "Tags" then
					BridgeFollowers.expectWrite(followers, instance, propertyName, true)
					TransactionState.captureProperty(
						instance,
						propertyName,
						seenNames,
						properties,
						unreadablePropertyNames,
						meshes
					)
				end
			end
			for _, rawPropertyName in ipairs(change.resetProperties or {}) do
				BridgeFollowers.expectWrite(followers, instance, tostring(rawPropertyName), true)
				TransactionState.captureProperty(
					instance,
					tostring(rawPropertyName),
					seenNames,
					properties,
					unreadablePropertyNames,
					meshes
				)
			end
		end
	end
	return properties, unreadablePropertyNames, meshes
end

function TransactionState.captureMetadata(metadataTargets: { Instance }): { any }
	local metadata = table.create(#metadataTargets)
	for index, instance in ipairs(metadataTargets) do
		metadata[index] = {
			instance = instance,
			attributes = instance:GetAttributes(),
			tags = CollectionService:GetTags(instance),
		}
	end
	return metadata
end

function TransactionState.captureSnapshot(serviceNames: { string }, params: { [string]: any }, ctx: { [string]: any })
	local metadataTargets = {}
	local followers = BridgeFollowers.new()
	local sources, sourceKeys = TransactionState.captureSources(params.sourceChanges, ctx)
	local properties, unreadablePropertyNames, meshes =
		TransactionState.captureProperties(params.propertyChanges, metadataTargets, {}, followers, ctx)
	return {
		metadata = TransactionState.captureMetadata(metadataTargets),
		properties = properties,
		meshes = meshes,
		meshGeometry = if #meshes > 0 then TransactionState.captureMeshGeometry(meshes) else nil,
		sources = sources,
		unreadablePropertyNames = unreadablePropertyNames,
		currentCamera = Workspace.CurrentCamera,
		currentCameraParent = if Workspace.CurrentCamera then Workspace.CurrentCamera.Parent else nil,
		followers = followers,
		scriptDocuments = ScriptDocumentState.capture(
			serviceNames,
			if params.captureAllScriptDocuments then nil else sourceKeys
		),
	}
end

function TransactionState.followerCount(session: any): number?
	local followers = if session ~= nil then session.snapshot.followers else nil
	return if followers ~= nil and #followers.instances > 0 then #followers.instances else nil
end

function TransactionState.followerRows(session: { [string]: any }, first: number, ctx: { [string]: any }): ({ any }, number?)
	local changed, nextFollower =
		BridgeFollowers.changed(session.snapshot.followers, first, 2000, readProperty, propertyValuesEqual)
	local paths = BridgeIdentity.newPathSnapshot()
	local rows = {}
	for _, entry in ipairs(changed) do
		local pathSegments, pathOrdinals = BridgeIdentity.getRefPathParts(entry.instance, paths)
		if pathSegments == nil then
			continue
		end
		local before, after, beside = {}, {}, {}
		local isBeside = session.snapshot.followers.beside[entry.instance] or {}
		for name, value in pairs(entry.after) do
			before[name], after[name] = ctx.serializeValue(entry.before[name]), ctx.serializeValue(value)
			if isBeside[name] then
				table.insert(beside, name)
			end
		end
		rows[#rows + 1] = {
			className = entry.instance.ClassName, pathSegments = pathSegments, pathOrdinals = pathOrdinals,
			before = before, after = after, beside = beside,
		}
	end
	return rows, nextFollower
end

-- Runs after the written values are back, so that what followed them followed
-- them back; only what still differs is written. Joints come last: Studio fits
-- them to their parts.
function TransactionState.restoreFollowers(followers: any, replacements: { [Instance]: Instance }, ctx)
	if followers == nil then
		return
	end
	local function restore(places: boolean)
		for _, original in ipairs(followers.instances) do
			local instance: any = replacements[original] or original
			for name, value in pairs(followers.before[original]) do
				if (name == "CFrame" and instance:IsA("BasePart")) ~= places or not instance:IsDescendantOf(game) then
					continue
				end
				local okRead, current = readProperty(instance, name)
				if okRead and not propertyValuesEqual(instance, name, current, value) then
					local ok, err
					if places then
						ctx.expectPropertyEvent(instance, name, value)
						ok, err = pcall(BridgeFollowers.place, instance, value, ctx.noteWriting)
					else
						ok, err = writePropertyForSync(instance, name, value, ctx)
					end
					if not ok then
						error(`Could not restore {instance:GetFullName()}.{name}: {err}`)
					end
				end
			end
		end
	end
	restore(true)
	restore(false)
end

-- Writes the part a joint holds, for BridgeFollowers.
function BridgeEditorSync._partWriter(ctx: { [string]: any })
	return function(joint: Instance, name: string, part: Instance?)
		local ok, err = writePropertyForSync(joint, name, part, ctx)
		if not ok then
			error(`Could not fasten {joint:GetFullName()}: {err}`, 0)
		end
	end
end

-- No joint stays unfastened past a push whose row for it never came.
function TransactionState.fastenLeft(followers: any, ctx)
	if followers == nil then
		return
	end
	for instance, joint in pairs(followers.joints) do
		joint.isComing = false
		if not instance:IsDescendantOf(game) then
			joint.part = nil
		end
	end
	BridgeFollowers.fasten(followers, BridgeEditorSync._partWriter(ctx))
end

-- Unfastens the joints that the push wrote to while a rollback puts the parts
-- back, and fastens each to the part it held after it.
function TransactionState.restoreJoints(followers: any, replacements: { [Instance]: Instance }, isHeld: boolean, ctx)
	if followers == nil then
		return
	end
	for original, joint in pairs(followers.joints) do
		local instance: any = replacements[original] or original
		local part = if isHeld and joint.was ~= nil then replacements[joint.was] or joint.was else nil
		if instance.Part1 ~= part and instance:IsDescendantOf(game) then
			BridgeEditorSync._partWriter(ctx)(instance, "Part1", part)
		end
	end
end

function TransactionState.restoreMetadata(
	snapshot: { [string]: any },
	replacements: { [Instance]: Instance },
	ctx: { [string]: any }
)
	TransactionState.restoreJoints(snapshot.followers, replacements, false, ctx)
	for _, entry in ipairs(snapshot.metadata) do
		local instance = replacements[entry.instance] or entry.instance
		local desiredAttributes = entry.attributes
		-- RBX_ attributes belong to the engine and cannot be written by plugins.
		for name in pairs(instance:GetAttributes()) do
			if desiredAttributes[name] == nil and not string.find(name, "^RBX_") then
				local okWrite, writeError = setAttributeForSync(instance, name, nil, ctx)
				if not okWrite then
					error(`Could not restore {instance:GetFullName()}.{name}: {writeError}`)
				end
			end
		end
		for name, value in pairs(desiredAttributes) do
			if not string.find(name, "^RBX_") and not exactValuesEqual(instance:GetAttribute(name), value) then
				local okWrite, writeError = setAttributeForSync(instance, name, value, ctx)
				if not okWrite then
					error(`Could not restore {instance:GetFullName()}.{name}: {writeError}`)
				end
			end
		end
		local desiredTags = {}
		for _, tag in ipairs(entry.tags) do
			desiredTags[tag] = true
		end
		for _, tag in ipairs(CollectionService:GetTags(instance)) do
			if not desiredTags[tag] then
				setTagForSync(instance, tag, false, ctx)
			end
		end
		for tag in pairs(desiredTags) do
			if not CollectionService:HasTag(instance, tag) then
				setTagForSync(instance, tag, true, ctx)
			end
		end
	end
	if snapshot.meshGeometry ~= nil then
		local copies = SerializationService:DeserializeInstancesAsync(snapshot.meshGeometry)
		if #copies ~= #snapshot.meshes then
			error("Invalid mesh geometry rollback snapshot")
		end
		for index, mesh in ipairs(snapshot.meshes) do
			local instance = replacements[mesh] or mesh
			local ok, result = restoreMeshGeometry(instance, copies[index], ctx)
			copies[index]:Destroy()
			if not ok then
				error(`Could not restore mesh geometry for {instance:GetFullName()}: {result}`)
			end
		end
	end
	local entries, following = {}, {}
	for _, entry in ipairs(snapshot.properties) do
		table.insert(if BridgeFollowers.leads(entry.name) then entries else following, entry)
	end
	table.sort(entries, function(a, b)
		return a.name < b.name
	end)
	table.move(following, 1, #following, #entries + 1, entries)
	for _, entry in ipairs(entries) do
		if entry.name == "Part1" and snapshot.followers ~= nil and snapshot.followers.joints[entry.instance] ~= nil then
			continue
		end
		local instance = replacements[entry.instance] or entry.instance
		local value = if typeof(entry.value) == "Instance"
			then replacements[entry.value] or entry.value
			else entry.value
		local okRead, current = readProperty(instance, entry.name)
		if typeof(value) == "Font" or not okRead or not propertyValuesEqual(instance, entry.name, current, value) then
			local okWrite, writeError = writePropertyForSync(instance, entry.name, value, ctx)
			if not okWrite then
				-- A weld-held part keeps the engine's value; when that already is
				-- the journaled value within tolerance, the restore is complete.
				local okAgain, after = readProperty(instance, entry.name)
				if typeof(value) == "Font"
					or not (okAgain and propertyValuesEqual(instance, entry.name, after, value)) then
					error(`Could not restore {instance:GetFullName()}.{entry.name}: {writeError}`)
				end
			end
		end
	end
	-- The bounds of a value come back before it, or it would not fit between them.
	local held = snapshot.bulkProperties or {}
	local bulkProps = {}
	for _, leads in { true, false } do
		for entryIndex = #held, 1, -1 do
			if BridgeFollowers.leads(held[entryIndex].propertyName) == leads then
				table.insert(bulkProps, held[entryIndex])
			end
		end
	end
	if #bulkProps > 0 then
		local bulkExpected: { [string]: any } = {}
		local activeBulkWrite: { any } = { nil, nil, nil, nil }
		if ctx.setBulkExpectedProperties then
			ctx.setBulkExpectedProperties(bulkExpected, activeBulkWrite)
		end
		local okBulkRestore, bulkRestoreErr = pcall(function()
			for _, entry in ipairs(bulkProps) do
				local entryKind = entry.kind or "property"
				local propName = entry.propertyName
				local instances = entry.instances
				local oldValues = entry.oldValues
				local nilSentinel = entry.nilSentinel
				local itemCount = entry.count or #instances
				if entryKind == "tag" then
					local bulkTags = bulkExpected["@tags"]
					if bulkTags == nil then
						bulkTags = {}
						bulkExpected["@tags"] = bulkTags
					end
					local expectedForTag = bulkTags[propName]
					if expectedForTag == nil then
						expectedForTag = {}
						bulkTags[propName] = expectedForTag
					end
					for itemIndex = 1, itemCount do
						local instance = replacements[instances[itemIndex]] or instances[itemIndex]
						local oldHas = oldValues[itemIndex] == true
						if instance ~= nil and instance.Parent ~= nil then
							if CollectionService:HasTag(instance, propName) ~= oldHas then
								expectedForTag[instance] = oldHas
								if oldHas then
									CollectionService:AddTag(instance, propName)
								else
									CollectionService:RemoveTag(instance, propName)
								end
							end
						end
					end
				elseif entryKind == "attribute" then
					if not isEngineManagedAttribute(propName) then
						local expectedAttrs = bulkExpected["@attributes"]
						if expectedAttrs == nil then
							expectedAttrs = {}
							bulkExpected["@attributes"] = expectedAttrs
						end
						for itemIndex = 1, itemCount do
							local instance = replacements[instances[itemIndex]] or instances[itemIndex]
							local rawOld = oldValues[itemIndex]
							local oldVal = if rawOld == nilSentinel then nil else rawOld
							if instance ~= nil and instance.Parent ~= nil then
								local perInst = expectedAttrs[instance]
								if perInst == nil then
									perInst = { keys = {}, relayPending = 0, relaySnapshot = nil, nilSentinel = nilSentinel }
									expectedAttrs[instance] = perInst
								end
								if perInst.relaySnapshot == nil then
									perInst.relaySnapshot = instance:GetAttributes()
								end
								perInst.keys[propName] = if oldVal == nil then nilSentinel else oldVal
								activeBulkWrite[1] = instance
								activeBulkWrite[2] = "@attribute"
								activeBulkWrite[3] = propName
								activeBulkWrite[4] = oldVal
								activeBulkWrite[5] = false
								instance:SetAttribute(propName, oldVal)
								local syncRelayConsumed = activeBulkWrite[5] == true
								activeBulkWrite[1] = nil
								perInst.relaySnapshot[propName] = oldVal
								if not syncRelayConsumed then
									perInst.relayPending += 1
								end
							end
						end
					end
				elseif entryKind == "attributes_replace" then
					local expectedAttrs = bulkExpected["@attributes"]
					if expectedAttrs == nil then
						expectedAttrs = {}
						bulkExpected["@attributes"] = expectedAttrs
					end
					for itemIndex = 1, itemCount do
						local instance = replacements[instances[itemIndex]] or instances[itemIndex]
						local oldMap = oldValues[itemIndex]
						if instance ~= nil and instance.Parent ~= nil and type(oldMap) == "table" then
							local perInst = expectedAttrs[instance]
							if perInst == nil then
								perInst = { keys = {}, relayPending = 0, relaySnapshot = nil, nilSentinel = nilSentinel }
								expectedAttrs[instance] = perInst
							end
							local curAttrs = instance:GetAttributes()
							if perInst.relaySnapshot == nil then
								perInst.relaySnapshot = table.clone(curAttrs)
							end
							local asyncWrites = 0
							for key in pairs(curAttrs) do
								if not isEngineManagedAttribute(key) and oldMap[key] == nil then
									perInst.keys[key] = nilSentinel
									activeBulkWrite[1] = instance
									activeBulkWrite[2] = "@attribute"
									activeBulkWrite[3] = key
									activeBulkWrite[4] = nil
									activeBulkWrite[5] = false
									instance:SetAttribute(key, nil)
									if activeBulkWrite[5] ~= true then
										asyncWrites += 1
									end
									activeBulkWrite[1] = nil
									perInst.relaySnapshot[key] = nil
								end
							end
							for key, val in pairs(oldMap) do
								if not isEngineManagedAttribute(key) and not exactValuesEqual(curAttrs[key], val) then
									perInst.keys[key] = val
									activeBulkWrite[1] = instance
									activeBulkWrite[2] = "@attribute"
									activeBulkWrite[3] = key
									activeBulkWrite[4] = val
									activeBulkWrite[5] = false
									instance:SetAttribute(key, val)
									if activeBulkWrite[5] ~= true then
										asyncWrites += 1
									end
									activeBulkWrite[1] = nil
									perInst.relaySnapshot[key] = val
								end
							end
							if asyncWrites > 0 then
								perInst.relayPending += asyncWrites
							end
						end
					end
				else
					local expectedForProp = bulkExpected[propName]
					if expectedForProp == nil then
						expectedForProp = {}
						bulkExpected[propName] = expectedForProp
					end
					for itemIndex = 1, itemCount do
						local instance = replacements[instances[itemIndex]] or instances[itemIndex]
						local oldValue = oldValues[itemIndex]
						if instance ~= nil and instance.Parent ~= nil then
							local okRead, current = readProperty(instance, propName)
							if not okRead or (current ~= oldValue and not propertyValuesEqual(instance, propName, current, oldValue)) then
								expectedForProp[instance] = oldValue
								activeBulkWrite[1] = instance
								activeBulkWrite[2] = propName
								activeBulkWrite[3] = oldValue
								if string.find(instance.ClassName, "Description", 1, true) then
									ctx.expectPropertyEvent(instance, propName, oldValue)
								end
								local okWrite, writeError = pcall(setColumnValue, instance, propName, oldValue, nil, ctx)
								activeBulkWrite[1] = nil
								if not okWrite then
									expectedForProp[instance] = nil
									error(`Could not restore {instance:GetFullName()}.{propName}: {writeError}`)
								end
							end
						end
					end
				end
			end
		end)
		activeBulkWrite[1] = nil
		if ctx.setBulkExpectedProperties then
			ctx.setBulkExpectedProperties(nil)
		end
		if not okBulkRestore then
			error(bulkRestoreErr, 0)
		end
	end
	TransactionState.restoreFollowers(snapshot.followers, replacements, ctx)
	TransactionState.restoreJoints(snapshot.followers, replacements, true, ctx)
	for _, entry in ipairs(snapshot.sources or {}) do
		local instance = replacements[entry.instance] or entry.instance
		local okRead, currentSource = readScriptSource(instance)
		if not okRead or currentSource ~= entry.source then
			local okWrite, writeError = setSource(instance, entry.source, ctx)
			if not okWrite then
				error(`Could not restore {instance:GetFullName()}.Source: {writeError}`)
			end
		end
	end
end

function TransactionState.restoreSnapshotState(
	snapshot: { [string]: any },
	replacements: { [Instance]: Instance },
	ctx: { [string]: any }
)
	TransactionState.restoreMetadata(snapshot, replacements, ctx)
	if snapshot.currentCamera ~= nil then
		local parent = replacements[snapshot.currentCameraParent] or snapshot.currentCameraParent
		if parent ~= nil then
			setParentForSync(snapshot.currentCamera, parent, ctx)
		end
		setCurrentCameraForSync(replacements[snapshot.currentCamera] or snapshot.currentCamera, ctx)
	end
	ScriptDocumentState.apply(snapshot.scriptDocuments or {}, nil, nil, replacements, nil, nil, ctx)
end

function TransactionState.destroyOwned(instance: Instance, ctx: { [string]: any })
	if ctx.assertSessionOwnership then
		ctx.assertSessionOwnership()
	end
	local tokens = { ctx.expectParentChange(instance, nil) }
	-- Destroy also unparents every child. Those inverse writes belong to the
	-- transaction; they must not be replayed onto the restored originals.
	for _, child in ipairs(instance:GetDescendants()) do
		tokens[#tokens + 1] = ctx.expectPropertyEvent(child, "Parent", nil)
	end
	local ok, result = pcall(instance.Destroy, instance)
	if not ok then
		for _, token in ipairs(tokens) do
			cancelExpectedEvent(ctx, token)
		end
		error(result, 0)
	end
end

-- Puts what the transaction moved, renamed or removed back where it stood and
-- destroys what it made.
function TransactionState.putBack(
	session: { [string]: any },
	replacements: { [Instance]: Instance },
	ctx: { [string]: any }
)
	local placements = session.placements
	local pause = BridgeParallel.newWorkBudget(nil, nil, BridgeEditorSync._undoHistory.withUnpaused)
	local made = BridgeInstanceSwap.putBack(placements, session.snapshot.currentCamera, function(instance, parent)
		setParentForSync(instance, parent, ctx)
	end, function(instance, name)
		setNameForSync(instance, name, ctx)
	end, pause)
	BridgeInstanceSwap.restorePrimaryParts(placements.primaryParts, {}, function(model, name, part)
		writePropertyForSync(model, name, part, ctx)
	end)
	local originals = {}
	for original, replacement in pairs(session.instanceReplacements) do
		if BridgeInstanceSwap.made(placements, replacement) then
			originals[replacement] = original
			replacements[replacement] = original
		end
	end
	retargetReplacementReferences(originals, ctx, { propertyUpdated = 0 })
	for _, root in ipairs(made) do
		pause()
		TransactionState.destroyOwned(root, ctx)
	end
end

local function resolveReplacement(instance: Instance?, replacements: { [Instance]: Instance }): Instance?
	local current = instance
	local seen = {}
	while current ~= nil and replacements[current] ~= nil and not seen[current] do
		seen[current] = true
		current = replacements[current]
	end
	return current
end

function TransactionState.appendJournalRecords(session: { [string]: any }, records: { any })
	-- Retain drained records before resolving identities: a failed path read must
	-- not drop outside edits whose observer has already handed them to us.
	local journal = session.changeJournal
	if journal == nil then
		journal = {}
		session.changeJournal = journal
	end
	if #records > 0 then
		table.move(records, 1, #records, #journal + 1, journal)
	end
	local pathSnapshot = BridgeIdentity.newPathSnapshot()
	local placements = session.placements
	for _, record in ipairs(records) do
		local instance = resolveReplacement(record.instance, session.instanceReplacements) or record.instance
		record.currentInstance = instance
		local primary = placements.primaryParts[record.instance]
		local cleared = if primary ~= nil then record.properties.PrimaryPart else nil
		-- The model let go of it as the push took it out.
		if cleared ~= nil and cleared.value == nil
			and (placements.before[primary] ~= nil or not primary:IsDescendantOf(record.instance)) then
			record.properties.PrimaryPart = nil
		end
		record.parent = instance.Parent
		if record.parent ~= nil then
			record.parentPathSegments, record.parentPathOrdinals = BridgeIdentity.getRefPathParts(record.parent, pathSnapshot)
		end
		if record.tagsChanged then
			local okTags, tags = pcall(CollectionService.GetTags, CollectionService, instance)
			if okTags then
				record.tags = tags
			end
		end
	end
end

function TransactionState.drainJournal(session: { [string]: any }, ctx: { [string]: any }): { any }
	if not session.journalActive then
		return {}
	end
	local records = ctx.drainStudioChangeJournal(session.transactionId)
	TransactionState.appendJournalRecords(session, records)
	return records
end

-- The first of `records` that is an edit. A solid operation also reports a
-- change of its CollisionFidelity once its mesh is loaded, which is none, and
-- a record can hold only what the push itself brought about. What somebody does
-- in an instance the push has just made stays, and is Studio's own.
function TransactionState.firstEdit(records: { any }, session: { [string]: any }): any
	for _, record in ipairs(records) do
		local instance = record.instance
		local first = next(record.properties)
		local loaded = first == nil or instance:IsA("PartOperation")
			and first == "CollisionFidelity"
			and next(record.properties, first) == nil
			and propertyValuesEqual(instance, "CollisionFidelity", instance.CollisionFidelity, Enum.CollisionFidelity.Default)
		if not loaded or next(record.attributes) ~= nil
			or record.attributesSnapshot or record.tagsChanged or record.structural then
			local current = record.currentInstance
			if not current:IsDescendantOf(game) or not TransactionState.isCreatedByTransaction(current, session) then
				return record
			end
			session.editedCreated = true
		end
	end
	return nil
end

function TransactionState.finishJournal(session: { [string]: any }, ctx: { [string]: any }): { any }
	if session.journalActive then
		local records = ctx.finishStudioChangeJournal(session.transactionId)
		session.journalActive = false
		TransactionState.appendJournalRecords(session, records)
	end
	return session.changeJournal or {}
end

function TransactionState.isCreatedByTransaction(instance: Instance, session: { [string]: any }): boolean
	if BridgeInstanceSwap.leaves(session.placements, instance) then
		return true
	end
	if session.nativeUndo ~= nil then
		for _, group in ipairs(session.nativeUndo.prepared) do
			for _, root in ipairs(group.incoming) do
				if instance == root or instance:IsDescendantOf(root) then
					return true
				end
			end
		end
		for _, merge in ipairs(session.nativeUndo.packageMerges or {}) do
			for _, root in ipairs(merge.incoming or {}) do
				if instance == root or instance:IsDescendantOf(root) then
					return true
				end
			end
		end
	end
	return false
end

function TransactionState.prepareJournalRollback(session: { [string]: any }, records: { any }, ctx: { [string]: any })
	local baseline = {}
	if session.nativeUndo ~= nil then
		for original, replacement in pairs(session.nativeUndo.replacements) do
			baseline[original] = true
			baseline[replacement] = true
		end
	end
	local engineCreatedById = session.nativeEngineCreatedById
	local candidates = {}
	for _, record in ipairs(records) do
		local instance = record.currentInstance
		if instance ~= nil then
			record.instanceExistedBeforeTransaction = baseline[instance] == true
		end
		if
			instance ~= nil
			and engineCreatedById ~= nil
			and record.parent ~= nil
			and not baseline[record.parent]
			and TransactionState.isCreatedByTransaction(record.parent, session)
		then
			local okId, dbgId = pcall(instance.GetDebugId, instance, 32)
			if okId and type(dbgId) == "string" and engineCreatedById[dbgId] == true then
				record.engineCreatedUnderTransaction = true
			end
		end
		if
			instance ~= nil
			and record.structural
			and instance.Parent ~= nil
			and not baseline[instance]
			and not record.engineCreatedUnderTransaction
			and TransactionState.isCreatedByTransaction(instance, session)
		then
			candidates[instance] = true
		end
	end
	local roots = {}
	for instance in pairs(candidates) do
		local ancestor = instance.Parent
		local nested = false
		while ancestor ~= nil do
			if candidates[ancestor] then
				nested = true
				break
			end
			ancestor = ancestor.Parent
		end
		if not nested then
			roots[#roots + 1] = instance
		end
	end
	session.preservedJournalRoots = session.preservedJournalRoots or {}
	for _, root in ipairs(roots) do
		session.preservedJournalRoots[root] = true
		setParentForSync(root, nil, ctx)
	end
	for _, record in ipairs(records) do
		-- What it was put into goes with the push: it stays above that.
		if record.currentInstance ~= nil and session.preservedJournalRoots[record.currentInstance] then
			while record.parent ~= nil and TransactionState.isCreatedByTransaction(record.parent, session) do
				record.parent = record.parent.Parent
			end
		end
	end
end

function TransactionState.isJournalInstanceLive(instance: Instance?, serviceName: string): boolean
	if instance == nil then
		return false
	end
	return instance == game:GetService(serviceName)
		or (instance.Parent ~= nil and instance:IsDescendantOf(game))
end

function TransactionState.resolveJournalParent(record: { [string]: any }, replacements: { [Instance]: Instance }): Instance?
	-- A recorded removal must stay a removal, even if an older path is retained.
	if record.parent == nil then
		return nil
	end
	local parent = resolveReplacement(record.parent, replacements)
	if TransactionState.isJournalInstanceLive(parent, record.service) then
		return parent
	end
	local pathSegments = record.parentPathSegments
	-- A path can now name a different object. Only the original identity or a
	-- replacement proven by this rollback is an acceptable parent.
	-- Substituting a surviving ancestor flattens orphaned descendants into the
	-- service root. Keep recovery pending instead of silently changing hierarchy.
	local path = if type(pathSegments) == "table" then table.concat(pathSegments, ".") else record.parent.Name
	local properties = {}
	for name in pairs(record.properties or {}) do
		properties[#properties + 1] = name
	end
	table.sort(properties)
	error(`Could not preserve concurrent Studio edit: original parent {path} is missing during rollback (properties: {table.concat(properties, ", ")}; structural: {tostring(record.structural)})`)
end

function TransactionState.markJournalServices(record: { [string]: any }, changedServices: { [string]: boolean })
	for serviceName in pairs(record.services or { [record.service] = true }) do
		changedServices[serviceName] = true
	end
end

function TransactionState.replayJournalPlacement(
	record: { [string]: any },
	replacements: { [Instance]: Instance },
	ctx: { [string]: any }
): boolean
	local instance = resolveReplacement(record.currentInstance, replacements)
	if instance == nil then
		return false
	end
	if not record.structural then
		-- Only its values changed. One the push had brought in left with the
		-- rollback and took them along.
		return TransactionState.isJournalInstanceLive(instance, record.service)
	end
	if
		record.parent ~= nil
		and record.engineCreatedUnderTransaction == true
		and record.instanceExistedBeforeTransaction ~= true
	then
		local resolvedParent = resolveReplacement(record.parent, replacements)
		if not TransactionState.isJournalInstanceLive(resolvedParent, record.service) then
			if instance.Parent ~= nil then
				setParentForSync(instance, nil, ctx)
			end
			TransactionState.destroyOwned(instance, ctx)
			return false
		end
	end
	local okParent, parent = pcall(TransactionState.resolveJournalParent, record, replacements)
	if not okParent then
		-- Detached roots may be the only surviving copy of an outside edit.
		error(parent, 0)
	end
	if instance.Parent ~= parent then
		setParentForSync(instance, parent, ctx)
	end
	return true
end

function TransactionState.remapJournalValue(value: any, replacements: { [Instance]: Instance }): any
	if typeof(value) == "Instance" then
		return resolveReplacement(value, replacements) or value
	end
	if typeof(value) == "Content" and value.SourceType == Enum.ContentSourceType.Object and value.Object ~= nil then
		local target = resolveReplacement(value.Object, replacements)
		if target ~= nil then
			return Content.fromObject(target)
		end
	end
	return value
end

function TransactionState.replayJournalProperty(
	instance: Instance,
	propertyName: string,
	value: any,
	ctx: { [string]: any },
	beforeWrite: (() -> ())?
)
	local sourceProperty = propertyName == "Source" and instance:IsA("LuaSourceContainer")
	local okCurrent, current
	if sourceProperty then
		okCurrent, current = readScriptSource(instance)
	else
		okCurrent, current = readProperty(instance, propertyName)
	end
	if okCurrent and exactValuesEqual(current, value) then
		return
	end
	local okWrite, writeError
	if sourceProperty then
		okWrite, writeError = setSource(instance, value, ctx, beforeWrite)
	else
		okWrite, writeError = writePropertyForSync(instance, propertyName, value, ctx)
	end
	if not okWrite then
		error(`Could not preserve concurrent Studio edit to {instance:GetFullName()}.{propertyName}: {writeError}`)
	end
end

function TransactionState.replayJournalAttributes(
	instance: Instance,
	attributes: { [string]: any },
	ctx: { [string]: any },
	progress: any?
)
	for attributeName, entry in pairs(attributes) do
		if progress then
			progress.check()
		end
		if entry.captured and not exactValuesEqual(instance:GetAttribute(attributeName), entry.value) then
			local okWrite, writeError = setAttributeForSync(instance, attributeName, entry.value, ctx)
			if not okWrite then
				error(
					`Could not preserve concurrent Studio edit to {instance:GetFullName()}.{attributeName}: {writeError}`
				)
			end
		end
		if progress and entry.captured then
			progress.guard.attributes[attributeName] = entry.value
		end
	end
end

function TransactionState.replayJournalTags(instance: Instance, tags: { string }, ctx: { [string]: any }, progress: any?)
	local desired = {}
	for _, tag in ipairs(tags) do
		desired[tag] = true
	end
	for _, tag in ipairs(CollectionService:GetTags(instance)) do
		if not desired[tag] then
			if progress then
				progress.check()
			end
			setTagForSync(instance, tag, false, ctx)
			if progress then
				table.remove(progress.guard.tags, table.find(progress.guard.tags, tag))
			end
		end
		desired[tag] = nil
	end
	for tag in pairs(desired) do
		if progress then
			progress.check()
		end
		setTagForSync(instance, tag, true, ctx)
		if progress then
			table.insert(progress.guard.tags, tag)
			table.sort(progress.guard.tags)
		end
	end
end

function TransactionState.replayJournalValues(
	record: { [string]: any },
	replacements: { [Instance]: Instance },
	ctx: { [string]: any },
	progress: any?
)
	local instance = resolveReplacement(record.currentInstance, replacements)
	if instance == nil or (instance.Parent == nil and instance ~= game:GetService(record.service)) then
		return
	end
	for propertyName, entry in pairs(record.properties) do
		if entry.captured then
			if progress then
				progress.check()
			end
			ctx.assertSessionOwnership()
			TransactionState.replayJournalProperty(
				instance,
				propertyName,
				TransactionState.remapJournalValue(entry.value, replacements),
				ctx,
				if progress then progress.check else nil
			)
			if progress then
				local ok, value
				if propertyName == "Source" and instance:IsA("LuaSourceContainer") then
					ok, value = readScriptSource(instance)
				else
					ok, value = readProperty(instance, propertyName)
				end
				if not ok or not propertyValuesEqual(instance, propertyName, value,
					TransactionState.remapJournalValue(entry.value, replacements)) then
					error("Recovery property readback did not match its write")
				end
				progress.guard.properties[propertyName] = { value = value }
			end
		end
	end
	if record.attributesSnapshot ~= nil then
		local snapshot = {}
		for name in pairs(instance:GetAttributes()) do
			snapshot[name] = { captured = true }
		end
		for name, value in pairs(record.attributesSnapshot) do
			snapshot[name] = { captured = true, value = value }
		end
		-- The journal's individual edits supersede its earlier whole snapshot.
		for name, entry in pairs(record.attributes) do
			snapshot[name] = entry
		end
		TransactionState.replayJournalAttributes(instance, snapshot, ctx, progress)
	else
		TransactionState.replayJournalAttributes(instance, record.attributes, ctx, progress)
	end
	if record.tags ~= nil then
		TransactionState.replayJournalTags(instance, record.tags, ctx, progress)
	end
end

function TransactionState.replayJournal(
	records: { any },
	replacements: { [Instance]: Instance },
	ctx: { [string]: any }
): { [string]: boolean }
	local changedServices, placed = {}, {}
	for _, record in ipairs(records) do
		if TransactionState.replayJournalPlacement(record, replacements, ctx) then
			TransactionState.markJournalServices(record, changedServices)
			placed[#placed + 1] = record
		end
	end
	for _, record in ipairs(placed) do
		TransactionState.replayJournalValues(record, replacements, ctx)
	end
	return changedServices
end

function TransactionState.rollback(
	session: { [string]: any },
	ctx: { [string]: any },
	beforeReplace: (() -> ())?
): { [Instance]: Instance }
	local incoming = {}
	local replacements = session.rollbackReplacements or {}
	session.rollbackReplacements = replacements
	if session.nativeUndo ~= nil then
		for original, replacement in pairs(session.nativeUndo.replacements) do
			replacements[replacement] = original
		end
		incoming = ReferenceOverlay.rollbackNative(session.nativeUndo, ctx)
	end
	if beforeReplace ~= nil then
		beforeReplace()
	end
	TransactionState.putBack(session, replacements, ctx)
	TransactionState.restoreSnapshotState(session.snapshot, replacements, ctx)
	if beforeReplace ~= nil then
		beforeReplace()
	end
	for _, instance in ipairs(incoming) do
		if not session.preservedJournalRoots or not session.preservedJournalRoots[instance] then
			TransactionState.destroyOwned(instance, ctx)
		end
	end
	return replacements
end

function TransactionState.expectSnapshotUndo(snapshot: { [string]: any }, ctx: { [string]: any }): { any }
	local tokens = {}
	for _, entry in ipairs(snapshot.metadata or {}) do
		local current = entry.instance:GetAttributes()
		for name, value in pairs(current) do
			if not exactValuesEqual(value, entry.attributes[name]) then
				tokens[#tokens + 1] = ctx.expectAttributeEvent(entry.instance, name, entry.attributes[name])
			end
		end
		for name, value in pairs(entry.attributes) do
			if current[name] == nil then
				tokens[#tokens + 1] = ctx.expectAttributeEvent(entry.instance, name, value)
			end
		end
	end
	for _, entry in ipairs(snapshot.properties or {}) do
		local okRead, current = readProperty(entry.instance, entry.name)
		if okRead and not exactValuesEqual(current, entry.value) then
			tokens[#tokens + 1] = ctx.expectPropertyEvent(entry.instance, entry.name, entry.value)
		end
	end
	return tokens
end

function TransactionState.rollbackSession(session: { [string]: any }, ctx: { [string]: any }): { [Instance]: Instance }
	ctx.assertSessionOwnership(session.ownershipGeneration)
	if session.commitFence then
		error("Committed transaction cannot enter structural rollback")
	end
	if session.nativeServiceImport ~= nil and not session.nativeServiceImport.readerFinished then
		error("Studio has not returned the native insertion result; old contents are still retained")
	end
	if session.pendingNativeRootWrites ~= nil then
		error("A native root setter is still in flight; rollback remains pending")
	end
	for _, write in ipairs(session.nativeRootWrites or {}) do
		cancelExpectedEvent(ctx, write.token)
	end
	for _, token in ipairs(session.nativeSettingTokens or {}) do
		cancelExpectedEvent(ctx, token)
	end
	session.nativeSettingTokens = nil
	local undoTokens = {}
	local engineUndo = session.mutated == true and (
		(session.nativeUndo ~= nil and session.nativeUndo.explicitRollback ~= true)
		or #session.placements.order > 0
		or next(session.nativeRootWrites or {}) ~= nil
	)
	local ok, result = xpcall(function()
		-- Cancel emits inverse events. Freeze outside edits first and identify
		-- those inverse writes so they cannot replace the change journal.
		TransactionState.drainJournal(session, ctx)
		if session.bulkExpectedProperties ~= nil then
			if ctx.setBulkExpectedProperties then
				ctx.setBulkExpectedProperties(nil)
			end
			session.bulkExpectedProperties = nil
		end
		session.bulkTrees = nil
		-- Commit validation may already have drained the conflicting edits into
		-- the session. Preserve those objects before native rollback removes them.
		TransactionState.prepareJournalRollback(session, session.changeJournal or {}, ctx)
		-- Before our first write, every recorded change belongs to Studio.
		-- Cancel would undo those edits too, including voxels with no property
		-- event for the journal to replay.
		if engineUndo then
			undoTokens = TransactionState.expectSnapshotUndo(session.snapshot, ctx)
			finishHistoryRecording(session.historyRecording, Enum.FinishRecordingOperation.Cancel)
			session.historyRecording = nil
			if ctx.forgetTerrainProof then
				ctx.forgetTerrainProof()
			end
		elseif session.mutated ~= true then
			finishHistoryRecording(session.historyRecording)
			session.historyRecording = nil
		end
		local suppressUndo = session.nativeHistorySuppress == true
		local withSuppressed = if BridgeEditorSync and BridgeEditorSync._undoHistory
			then BridgeEditorSync._undoHistory.withSuppressed
			else function(_, callback, ...)
				return callback(...)
			end
		if session.mutated ~= true then
			local records = TransactionState.finishJournal(session, ctx)
			withSuppressed(suppressUndo, function()
				TransactionState.replayJournal(records, {}, ctx)
				session.changeJournal = nil
				if session.nativeUndo ~= nil then
					local incoming = ReferenceOverlay.rollbackNative(session.nativeUndo, ctx)
					for _, instance in ipairs(incoming) do
						if instance.Parent == nil then
							TransactionState.destroyOwned(instance, ctx)
						end
					end
					session.nativeUndo = nil
				end
			end)
			BridgeEditorSync._restoreIdentities(session, {}, ctx)
			return {}
		end
		ctx.assertSessionOwnership(session.ownershipGeneration)
		local function preservePendingJournalChanges()
			local records = TransactionState.drainJournal(session, ctx)
			TransactionState.prepareJournalRollback(session, records, ctx)
		end
		local replacements = withSuppressed(suppressUndo, function()
			return TransactionState.rollback(session, ctx, preservePendingJournalChanges)
		end)
		ctx.assertSessionOwnership(session.ownershipGeneration)
		-- A replay failure must not lose identities already restored by rollback.
		session.rollbackReplacements = replacements
		local records = TransactionState.finishJournal(session, ctx)
		withSuppressed(suppressUndo, function()
			TransactionState.replayJournal(records, replacements, ctx)
			if session.nativeUndo and session.nativeUndo.retainedParent then
				if #session.nativeUndo.retainedParent:GetChildren() > 0 then
					error("Rollback still owns roots in its holding folder")
				end
				session.nativeUndo.retainedParent:Destroy()
				session.nativeUndo.retainedParent = nil
			end
		end)
		finishHistoryRecording(session.historyRecording)
		session.historyRecording = nil
		if session.nativeUndo ~= nil then
			local stableFrames = 0
			local firstError
			for _ = 1, 4 do
				RunService.Heartbeat:Wait()
				ctx.assertSessionOwnership(session.ownershipGeneration)
				local stable = true
				for _, group in ipairs(session.nativeUndo.prepared) do
					for _, instance in ipairs(group.outgoing) do
						if instance.Parent ~= group.target then
							stable = false
							local restored, restoreError = pcall(withSuppressed, suppressUndo, setParentForSync, instance, group.target, ctx)
							if not restored then
								firstError = firstError or restoreError
							end
						end
					end
					for _, instance in ipairs(group.retainedLiveRoots or {}) do
						if instance.Parent ~= group.target then
							stable = false
							local restored, restoreError = pcall(withSuppressed, suppressUndo, setParentForSync, instance, group.target, ctx)
							if not restored then
								firstError = firstError or restoreError
							end
						end
					end
				end
				if stable then
					stableFrames += 1
					if stableFrames == 2 then
						break
					end
				else
					stableFrames = 0
				end
			end
			if stableFrames < 2 then
				error(`Editor rollback did not stabilize native roots: {firstError or "roots remained detached"}`)
			end
		end
		session.changeJournal = nil
		BridgeEditorSync._restoreIdentities(session, replacements, ctx)
		return replacements
	end, debug.traceback)
	for _, token in ipairs(undoTokens) do
		cancelExpectedEvent(ctx, token)
	end
	if not ok then
		if session.journalActive then
			TransactionState.cleanupStep(session, "recovery journal finish", function()
				TransactionState.finishJournal(session, ctx)
			end)
		end
		error(result, 0)
	end
	return result
end


-- Retired transactions never run structural rollback again: it could undo a
-- newer push. Only identity-owned roots and journal edits can be recovered.
function TransactionState.cleanupStep(session, operation, callback): boolean
	local ok, detail = pcall(function()
		if session.assertOwnership then
			session.assertOwnership()
		end
		callback()
	end)
	session.cleanupPending = session.cleanupPending or {}
	session.cleanupPending[operation] = if ok then nil else callback
	if not ok then
		session.cleanupErrors = session.cleanupErrors or {}
		local previous = session.cleanupErrors[operation]
		session.cleanupErrors[operation] = {
			error = tostring(detail), atUnix = os.time(),
			attempts = if previous then previous.attempts + 1 else 1,
		}
		recordCleanupFailure(operation, detail)
	end
	return ok
end

function TransactionState.recoverySummary(session)
	local holding = session.nativeUndo and session.nativeUndo.retainedParent
	return {
		transactionId = session.transactionId,
		state = if session.recoveryStopped then "stopped" else "retained",
		lifetime = "pluginSession",
		pluginSessionId = session.pluginSessionId,
		lossWarning = "Recovery data is retained only in this plugin session and can be lost on plugin reload or Studio close",
		retentionSeconds = RECOVERY_RETENTION_SECONDS,
		expiresAtUnix = session.recoveryExpiresAtUnix,
		retryLimit = MAX_RECOVERY_ATTEMPTS,
		retryStopped = session.recoveryStopped == true,
		retirementReason = session.retirementReason,
		ownershipGeneration = session.ownershipGeneration,
		retiredUnderGeneration = session.retiredUnderGeneration,
		attempts = session.recoveryAttempts or 0,
		unreplayedEdits = #(session.changeJournal or {}),
		detachedRoots = countEntries(session.preservedJournalRoots or {}),
		retainedNativeRoots = if holding then #holding:GetChildren() else 0,
		unresolvedNativeRoots = countEntries(session.pendingNativeRecovery or {}),
		snapshotRetained = session.snapshot ~= nil,
		replacementIdentities = countEntries(session.rollbackReplacements or {}),
		holdingFolder = holding ~= nil,
		historyPending = session.historyRecording ~= nil,
		journalPending = session.journalActive == true,
		expectationPending = session.expectationPending == true,
		cleanupErrors = session.cleanupErrors or {},
		pendingCleanup = countEntries(session.cleanupPending or {}),
	}
end

function TransactionState.captureRecoveryGuard(record, replacements)
	local instance = resolveReplacement(record.currentInstance, replacements)
	if instance == nil then
		error("Recovery edit has no original instance")
	end
	local guard = { instance = instance, parent = instance.Parent, properties = {} }
	for name, entry in pairs(record.properties or {}) do
		if entry.captured then
			local ok, value
			if name == "Source" and instance:IsA("LuaSourceContainer") then
				ok, value = readScriptSource(instance)
			else
				ok, value = readProperty(instance, name)
			end
			if not ok then
				error(`Cannot inspect retained edit property {name}: {value}`)
			end
			guard.properties[name] = { value = value }
		end
	end
	if record.attributesSnapshot ~= nil or next(record.attributes or {}) ~= nil then
		guard.attributes = instance:GetAttributes()
	end
	if record.tags ~= nil then
		guard.tags = CollectionService:GetTags(instance)
		table.sort(guard.tags)
	end
	return guard
end

function TransactionState.recoveryChildren(parent)
	local children = {}
	for _, child in ipairs(parent:GetChildren()) do
		children[child] = child.Name
	end
	return children
end

function TransactionState.beginRecovery(session, ctx)
	if session.recoveryInitialized then return end
	session.recoveryExpiresAtUnix = os.time() + RECOVERY_RETENTION_SECONDS
	session.pendingNativeRecovery = {}
	session.recoveryGuards = {}
	for _, record in ipairs(session.changeJournal or {}) do
		session.recoveryGuards[record] = false
		TransactionState.cleanupStep(session, "recovery guard " .. tostring(record.currentInstance), function()
			session.recoveryGuards[record] = TransactionState.captureRecoveryGuard(record, session.rollbackReplacements or {})
		end)
	end
	session.recoveryInitialized = true
	local undo = session.nativeUndo
	if not undo then return end
	local targets = {}
	local generations, exportGenerations, attributes = {}, {}, {}
	for _, serviceName in ipairs(session.serviceNames) do
		generations[serviceName] = ctx.studioChangeGeneration(serviceName)
		exportGenerations[serviceName] = ctx.nativeExportGeneration(serviceName)
		local observation = ctx.attributeObservation(serviceName)
		attributes[serviceName] = if observation then { observation = observation, generation = observation.generation } else false
	end
	for _, groups in ipairs({undo.packageMerges or {}, undo.prepared or {}}) do
		for _, group in ipairs(groups) do
			local target = targets[group.target]
			if not target then
				target = { children = TransactionState.recoveryChildren(group.target),
					generations = generations, exportGenerations = exportGenerations, attributes = attributes }
				targets[group.target] = target
			end
			for _, root in ipairs(group.outgoing or {}) do
				if root.Parent ~= group.target or not root:IsDescendantOf(game) then
					session.pendingNativeRecovery[root] = { parent = group.target, target = target }
				end
			end
		end
	end
end

function TransactionState.recoverSession(session, ctx)
	session.recoveryAttempts = (session.recoveryAttempts or 0) + 1
	if session.takeEndedRead and not TransactionState.cleanupStep(session,
		"ended native read", session.takeEndedRead) then return end
	if session.journalActive then
		TransactionState.cleanupStep(session, "recovery journal finish", function()
			TransactionState.finishJournal(session, ctx)
		end)
	end
	if session.historyRecording ~= nil then
		TransactionState.cleanupStep(session, "recovery history finish", function()
			-- Cancel may undo unrelated edits. Retire the recording without undo.
			finishHistoryRecording(session.historyRecording)
			session.historyRecording = nil
		end)
	end
	local replacements = session.rollbackReplacements or {}
	local undo = session.nativeUndo
	if undo then
		for original, replacement in pairs(undo.replacements or {}) do
			replacements[replacement] = replacements[original] or original
		end
		for root, pending in pairs(session.pendingNativeRecovery or {}) do
			local recovered = TransactionState.cleanupStep(session, "recovery native root " .. tostring(root), function()
				if root.Parent ~= nil and root.Parent ~= undo.retainedParent and root.Parent ~= pending.parent then
					error("Retained root was moved outside recovery ownership")
				end
				local parent = resolveReplacement(pending.parent, replacements)
				if parent ~= pending.parent or not parent:IsDescendantOf(game) then
					error("Original native root parent is unavailable")
				end
				local children = TransactionState.recoveryChildren(parent)
				if not exactValuesEqual(children, pending.target.children) then
					error("Native recovery target has newer contents; retain both versions for reconciliation")
				end
				for serviceName, generation in pairs(pending.target.generations) do
					local attributeGuard = pending.target.attributes[serviceName]
					if ctx.studioChangeGeneration(serviceName) ~= generation
						or ctx.nativeExportGeneration(serviceName) ~= pending.target.exportGenerations[serviceName]
						or not attributeGuard or not attributeGuard.observation.active
						or attributeGuard.observation.generation ~= attributeGuard.generation then
						error("Native recovery target service changed; retain both versions for reconciliation")
					end
				end
				setParentForSync(root, parent, ctx)
				if root.Parent ~= parent then
					error("Native recovery placement was not retained")
				end
				pending.target.children[root] = root.Name
				-- Parenting does not yield. Advance the serialized-content counter for
				-- this verified own insertion only; outside edits keep their old guard.
				for serviceName, generation in pairs(pending.target.generations) do
					local service = game:GetService(serviceName)
					if (parent == service or parent:IsDescendantOf(service))
						and ctx.studioChangeGeneration(serviceName) == generation
						and exactValuesEqual(TransactionState.recoveryChildren(parent), pending.target.children) then
						pending.target.exportGenerations[serviceName] = ctx.nativeExportGeneration(serviceName)
					end
				end
			end)
			if recovered then
				session.pendingNativeRecovery[root] = nil
			end
		end
	end
	local remaining = {}
	session.recoveryGuards = session.recoveryGuards or {}
	for _, record in ipairs(session.changeJournal or {}) do
		local recovered = TransactionState.cleanupStep(session, "recovery journal " .. tostring(record.currentInstance or record.instance), function()
			if session.recoveryGuards[record] == false then
				error("Initial recovery guard could not be captured; retain edit for reconciliation")
			end
			local current = TransactionState.captureRecoveryGuard(record, replacements)
			local guard = session.recoveryGuards[record] or current
			session.recoveryGuards[record] = guard
			local function check()
				session.assertOwnership()
				if not exactValuesEqual(guard, TransactionState.captureRecoveryGuard(record, replacements)) then
					error("Retained edit changed since recovery began; keep both versions for reconciliation")
				end
			end
			check()
			local parent = TransactionState.resolveJournalParent(record, replacements)
			if parent ~= nil and not parent:IsDescendantOf(game) then
				error("Original journal parent is outside the place")
			end
			if not TransactionState.replayJournalPlacement(record, replacements, ctx) then
				error("Original journal instance is unavailable")
			end
			if current.instance.Parent ~= parent then
				error("Recovery placement was not retained")
			end
			guard.parent = parent
			TransactionState.replayJournalValues(record, replacements, ctx, { guard = guard, check = check })
			check()
		end)
		if recovered then
			session.recoveryGuards[record] = nil
			if session.preservedJournalRoots then
				session.preservedJournalRoots[record.currentInstance] = nil
			end
		else
			remaining[#remaining + 1] = record
		end
	end
	session.changeJournal = remaining
	if undo and undo.retainedParent then
		TransactionState.cleanupStep(session, "recovery holding folder", function()
			if #undo.retainedParent:GetChildren() == 0 then
				undo.retainedParent:Destroy()
				undo.retainedParent = nil
			end
		end)
	end
end

local NativeSerialization = {}
-- What Studio writes in one short frame.
NativeSerialization.PART_LIMIT = 40000

function NativeSerialization.updateStatus(session: { [string]: any })
	if session.serializationScheduleReady and session.pendingPayloads == 0 then
		session.status = if session.error or next(session.payloadErrors) then "failed" else "ready"
	end
end

function NativeSerialization.completePayload(
	session: { [string]: any },
	payloadKey: string?,
	generations: { [string]: number }?,
	ok: boolean,
	payload: any
)
	if session.cancelled then
		session.pendingPayloads = math.max(0, session.pendingPayloads - 1)
		session.updatedAt = os.clock()
		session.payloadReadyEvent:Fire()
		return
	end
	if not ok then
		if payloadKey then
			session.payloadErrors[payloadKey] = tostring(payload)
		else
			session.error = tostring(payload)
		end
	else
		local totalBytes = buffer.len(payload)
		if payloadKey then
			local payloadHash = buffer.tostring(
				EncodingService:Base64Encode(EncodingService:ComputeBufferHash(payload, Enum.HashAlgorithm.Blake3))
			)
			session.payloads[payloadKey] = payload
			session.payloadHashes[payloadKey] = payloadHash
			if generations ~= nil then
				local unchanged = true
				for serviceName, generation in pairs(generations) do
					if
						not session.ctx.isStudioChangeTracking(serviceName)
						or session.ctx.nativeExportGeneration(serviceName) ~= generation
					then
						unchanged = false
						break
					end
				end
				if unchanged then
					nativePayloadProofs[payloadKey] = {
						payloadHash = payloadHash,
						totalBytes = totalBytes,
						generations = generations,
					}
				end
			end
		else
			session.payload = payload
			session.totalBytes = totalBytes
			session.payloadHash = buffer.tostring(
				EncodingService:Base64Encode(EncodingService:ComputeBufferHash(payload, Enum.HashAlgorithm.Blake3))
			)
		end
	end
	session.pendingPayloads -= 1
	NativeSerialization.updateStatus(session)
	session.updatedAt = os.clock()
	session.payloadReadyEvent:Fire()
end

local NO_INSTANCES = {}

function NativeSerialization.runJob(session: { [string]: any }, job: { [string]: any })
	if session.cancelled then
		return
	end
	session.activeSerializations += 1
	session.activeInstances += job.instanceCount
	local nonArchivableInstances = job.nonArchivableInstances or NO_INSTANCES
	local ok, payload = xpcall(function()
		return serializeSnapshotRoots(job.roots, nonArchivableInstances, session.ctx)
	end, debug.traceback)
	session.activeSerializations -= 1
	session.activeInstances -= job.instanceCount
	NativeSerialization.completePayload(session, job.payloadKey, job.generations, ok, payload)
	if session.snapshotCleanupPending and session.activeSerializations == 0 then
		session.cleanupSnapshot()
	end
end

function NativeSerialization.captureGenerations(
	session: { [string]: any },
	services: { string }
): { [string]: number }?
	-- A payload of chosen instances would pass for that of their whole service.
	if session.chosen then
		return nil
	end
	local generations = {}
	for _, serviceName in ipairs(services) do
		-- Voxel edits do not emit the property events behind this generation.
		-- A Workspace export must serialize fresh Terrain bytes. Other services
		-- can still reuse their completely observed payloads.
		if serviceName == "Workspace" then
			return nil
		end
		if not session.ctx.isStudioChangeTracking(serviceName) then
			return nil
		end
		generations[serviceName] = session.ctx.nativeExportGeneration(serviceName)
	end
	return generations
end

function NativeSerialization.proofMatches(session: { [string]: any }, proof: { [string]: any }): boolean
	for serviceName, generation in pairs(proof.generations) do
		if
			not session.ctx.isStudioChangeTracking(serviceName)
			or session.ctx.nativeExportGeneration(serviceName) ~= generation
		then
			return false
		end
	end
	return true
end

function NativeSerialization.generationsMatch(
	left: { [string]: number },
	right: { [string]: number }
): boolean
	for serviceName, generation in pairs(left) do
		if right[serviceName] ~= generation then
			return false
		end
	end
	for serviceName in pairs(right) do
		if left[serviceName] == nil then
			return false
		end
	end
	return true
end

function NativeSerialization.invalidateProofs(serviceName: string)
	for payloadKey, proof in pairs(nativePayloadProofs) do
		if proof.generations[serviceName] ~= nil then
			nativePayloadProofs[payloadKey] = nil
		end
	end
end

function NativeSerialization.materializeCachedPayload(session: { [string]: any }, payloadKey: string)
	local cached = session.cachedPayloadProofs[payloadKey]
	if cached == nil then
		return
	end
	if not NativeSerialization.proofMatches(session, cached.proof) then
		nativePayloadProofs[payloadKey] = nil
		error("Studio changed the place during native export; retry the sync")
	end
	session.cachedPayloadProofs[payloadKey] = nil
	session.payloads[payloadKey] = nil
	session.payloadHashes[payloadKey] = nil
	session.pendingPayloads += 1
	session.status = "pending"
	NativeSerialization.runJob(session, cached.job)
end

function NativeSerialization.startWorkers(session: { [string]: any }, workerCount: number)
	local nextSerializationIndex = 0
	for _ = 1, workerCount do
		task.spawn(function()
			while not session.cancelled do
				local job = session.serializationJobs[nextSerializationIndex + 1]
				-- Studio writes what is asked of it at once in one frame.
				if
					job ~= nil
					and (
						session.activeSerializations == 0
						or session.activeInstances + job.instanceCount <= NativeSerialization.PART_LIMIT
					)
				then
					nextSerializationIndex += 1
					NativeSerialization.runJob(session, job)
				elseif job == nil and session.serializationScheduleReady then
					break
				else
					session.payloadReadyEvent.Event:Wait()
				end
			end
		end)
	end
end

function NativeSerialization.appendJob(
	session: { [string]: any },
	payloadKey: string,
	services: { string },
	roots: { Instance },
	nonArchivableInstances: { Instance },
	instanceCount: number
)
	session.payloadKeys[payloadKey] = true
	for _, instance in ipairs(nonArchivableInstances) do
		session.originalNonArchivableInstances[instance] = true
	end
	local job = {
		instanceCount = instanceCount,
		payloadKey = payloadKey,
		generations = NativeSerialization.captureGenerations(session, services),
		roots = roots,
		nonArchivableInstances = nonArchivableInstances,
	}
	local proof = nativePayloadProofs[payloadKey]
	if
		job.generations ~= nil
		and proof ~= nil
		and NativeSerialization.generationsMatch(job.generations, proof.generations)
		and NativeSerialization.proofMatches(session, proof)
	then
		session.cachedPayloadProofs[payloadKey] = {
			job = job,
			proof = proof,
		}
		session.payloadHashes[payloadKey] = proof.payloadHash
		session.payloadSizes[payloadKey] = proof.totalBytes
		return
	end
	session.serializationJobs[#session.serializationJobs + 1] = job
	session.pendingPayloads += 1
	session.payloadReadyEvent:Fire()
end

function NativeSerialization.nonArchivableInstances(session: { [string]: any }, services: { string }): { Instance }
	local instances = {}
	for _, serviceName in ipairs(services) do
		for _, instance in ipairs(session.nonArchivableByService[serviceName] or NO_INSTANCES) do
			instances[#instances + 1] = instance
		end
	end
	return instances
end

function NativeSerialization.appendIdentityCarriers(
	group: { [string]: any },
	pool: { [string]: any },
	roots: { Instance },
	instances: { Instance },
	structureGeneration: number?
)
	local prefix = `__ReniumNativeIdentity:{group.service}:`
	local carrierCount = math.ceil(math.max(#instances - 1, 0) / #NATIVE_IDENTITY_CARRIER_SLOTS)
	local canReuse = structureGeneration ~= nil
		and pool.identityStructureGeneration == structureGeneration
		and pool.identityInstanceCount == #instances
	if not canReuse then
		local firstChangedIndex = 2
		local previousInstances = pool.identityInstances
		if previousInstances ~= nil then
			local commonCount = math.min(#previousInstances, #instances)
			while firstChangedIndex <= commonCount and previousInstances[firstChangedIndex] == instances[firstChangedIndex] do
				firstChangedIndex += 1
			end
		end
		local firstCarrierIndex = math.floor(math.max(firstChangedIndex - 2, 0) / #NATIVE_IDENTITY_CARRIER_SLOTS) + 1
		local instanceIndex = (firstCarrierIndex - 1) * #NATIVE_IDENTITY_CARRIER_SLOTS + 2
		for carrierIndex = firstCarrierIndex, carrierCount do
			local carrier = pool.carriers[carrierIndex]
			local fresh = carrier == nil
			if fresh then
				carrier = Instance.new(NATIVE_IDENTITY_CARRIER_CLASS)
				carrier.Name = prefix .. tostring(carrierIndex)
				pool.carriers[carrierIndex] = carrier
			end
			local writableCarrier = carrier :: any
			for _, propertyName in ipairs(NATIVE_IDENTITY_CARRIER_SLOTS) do
				local target = instances[instanceIndex]
				if fresh or writableCarrier[propertyName] ~= target then
					writableCarrier[propertyName] = target
				end
				if target == nil then
					continue
				end
				instanceIndex += 1
			end
		end
		pool.identityStructureGeneration = structureGeneration
		pool.identityInstanceCount = #instances
		pool.identityInstances = instances
	end
	for carrierIndex = 1, carrierCount do
		roots[#roots + 1] = pool.carriers[carrierIndex] :: Instance
	end
	-- Model serialization omits joints whose endpoints leave the selected
	-- roots unless the joint itself is explicitly selected. Studio keeps the
	-- original parent; the reference overlay restores external endpoints.
	for _, instance in ipairs(instances) do
		if instance:IsA("JointInstance") or instance:IsA("Constraint") or instance:IsA("WeldConstraint") then
			roots[#roots + 1] = instance
		end
	end
	group.identityCarrierClass = NATIVE_IDENTITY_CARRIER_CLASS
	group.identityCarrierPrefix = prefix
	group.identityCarrierSlots = NATIVE_IDENTITY_CARRIER_SLOTS
	group.identityCarrierCount = carrierCount
end

-- Cuts a service's instances, which come parents first, into ranges that are
-- each written in one short frame. A container larger than that goes as a copy
-- without its children, which then are roots of their own.
function NativeSerialization.partition(instances: { Instance }): { any }?
	local count = #instances
	local parents, lasts, open = table.create(count, 1), table.create(count, count), { 1 }
	for index = 2, count do
		local parent = instances[index].Parent
		while instances[open[#open]] ~= parent do
			if #open == 1 then
				return nil
			end
			lasts[table.remove(open) :: number] = index - 1
		end
		parents[index] = open[#open]
		open[#open + 1] = index
	end
	local parts, part = {}, nil
	local index = 2
	while index <= count do
		local root, last = instances[index], lasts[index]
		if last - index >= NativeSerialization.PART_LIMIT then
			local copied, copy = pcall(Instance.fromExisting, root)
			if copied then
				copy.Archivable = true
				root, last = copy, index
			end
		end
		if part == nil or #part.instances + last - index >= NativeSerialization.PART_LIMIT then
			part = { first = index, instances = { instances[1] }, roots = {}, parents = {} }
			parts[#parts + 1] = part
		end
		local run = part.parents[#part.parents]
		if run ~= nil and run[1] == parents[index] then
			run[2] += 1
		else
			part.parents[#part.parents + 1] = { parents[index], 1 }
		end
		part.roots[#part.roots + 1] = root
		part.instances[#part.instances + 1] = root
		table.move(instances, index + 1, last, #part.instances + 1, part.instances)
		index = last + 1
	end
	return parts
end

-- The instances an export takes of a service in place of all it holds.
function NativeSerialization.chosenRoots(chosen: { any }): { Instance }
	local roots = table.create(#chosen)
	for index, place in ipairs(chosen) do
		local instance = resolvePathSegments(place.pathSegments, nil, place.pathOrdinals)
		if instance == nil or instance:GetDebugId(32) ~= place.debugId then
			error("A chosen instance is gone or stands elsewhere")
		end
		roots[index] = instance
	end
	return roots
end

function NativeSerialization.prepareRoots(
	session: { [string]: any },
	group: { [string]: any },
	roots: { Instance },
	state: { [string]: any },
	pause: () -> boolean
)
	local pool = if session.chosen then { carriers = {} } else nativeSnapshotPools[group.service]
	local parts = if session.partitioned and #state.instances > NativeSerialization.PART_LIMIT
		then NativeSerialization.partition(state.instances)
		else nil
	if parts == nil then
		pause()
		NativeSerialization.appendIdentityCarriers(group, pool, roots, state.instances, state.nativeStructureGeneration)
		return
	end
	local previousPools = pool.parts or {}
	pool.parts, group.parts = table.create(#parts), table.create(#parts)
	session.partsByService[group.service] = parts
	local nonArchivable, nonArchivableIndex = state.nativeNonArchivableIndices or {}, 1
	for partIndex, part in ipairs(parts) do
		pause()
		local rootCount = #part.roots
		table.insert(part.roots, 1, roots[1])
		pool.parts[partIndex] = previousPools[partIndex] or { carriers = {} }
		NativeSerialization.appendIdentityCarriers(group, pool.parts[partIndex], part.roots, part.instances)
		group.parts[partIndex] = {
			count = rootCount,
			instanceCount = #part.instances,
			identityCarrierCount = group.identityCarrierCount,
			parents = part.parents,
		}
		part.nonArchivableInstances = {}
		local nextFirst = part.first + #part.instances - 1
		while nonArchivable[nonArchivableIndex] ~= nil and nonArchivable[nonArchivableIndex] < nextFirst do
			local instance = part.instances[nonArchivable[nonArchivableIndex] - part.first + 2]
			if not instance.Archivable then
				table.insert(part.nonArchivableInstances, instance)
			end
			nonArchivableIndex += 1
		end
	end
end

function NativeSerialization.snapshotMarker(serviceName: string, service: Instance): Instance
	local pool = nativeSnapshotPools[serviceName]
	if pool == nil then
		pool = {
			marker = Instance.new("Folder"),
			carriers = {},
		}
		pool.marker.Name = serviceName
		nativeSnapshotPools[serviceName] = pool
	end
	local marker = pool.marker
	local attributes = service:GetAttributes()
	for name, value in pairs(marker:GetAttributes()) do
		if name:sub(1, 3) == "RBX" or attributes[name] == nil then
			marker:SetAttribute(name, nil)
		elseif attributes[name] == value then
			attributes[name] = nil
		end
	end
	for name, value in pairs(attributes) do
		if name:sub(1, 3) ~= "RBX" then
			marker:SetAttribute(name, value)
		end
	end
	local tags = {}
	for _, tag in ipairs(CollectionService:GetTags(service)) do
		tags[tag] = true
		if not CollectionService:HasTag(marker, tag) then
			CollectionService:AddTag(marker, tag)
		end
	end
	for _, tag in ipairs(CollectionService:GetTags(marker)) do
		if not tags[tag] then
			CollectionService:RemoveTag(marker, tag)
		end
	end
	return marker
end

function NativeSerialization.appendServiceJobs(
	session: { [string]: any },
	service: string,
	roots: { Instance },
	instanceCount: number
)
	local parts = session.partsByService[service]
	if parts == nil then
		NativeSerialization.appendJob(
			session,
			service,
			{ service },
			roots,
			NativeSerialization.nonArchivableInstances(session, { service }),
			instanceCount
		)
		return
	end
	for index, part in ipairs(parts) do
		NativeSerialization.appendJob(
			session,
			if index == 1 then service else `{service}/{index}`,
			{ service },
			part.roots,
			part.nonArchivableInstances,
			#part.instances
		)
	end
end

function NativeSerialization.appendGroups(
	session: { [string]: any },
	groups: { any },
	rootsByService: { [string]: { Instance } }
)
	if #groups == 1 then
		local group = groups[1]
		NativeSerialization.appendServiceJobs(session, group.service, rootsByService[group.service], group.instanceCount)
		return
	end

	local roots = {}
	local services = table.create(#groups)
	local instanceCount = 0
	for index, group in ipairs(groups) do
		local groupRoots = rootsByService[group.service]
		instanceCount += group.instanceCount
		services[index] = group.service
		for _, root in ipairs(groupRoots) do
			roots[#roots + 1] = root
		end
	end
	-- Its bytes hold these services in this order, and are reused by this name.
	local batchId = table.concat(services, "+")
	session.serializationBatches[#session.serializationBatches + 1] = {
		id = batchId,
		services = services,
	}
	NativeSerialization.appendJob(
		session,
		batchId,
		services,
		roots,
		NativeSerialization.nonArchivableInstances(session, services),
		instanceCount
	)
end

function NativeSerialization.finishSchedule(
	session: { [string]: any },
	groups: { any },
	rootsByService: { [string]: { Instance } },
	startIndex: number
)
	local pendingGroups = {}
	local pendingInstanceCount = 0
	local function flushPendingGroups()
		if #pendingGroups > 0 then
			NativeSerialization.appendGroups(session, pendingGroups, rootsByService)
		end
		pendingGroups = {}
		pendingInstanceCount = 0
	end
	for index = startIndex, #groups do
		local group = groups[index]
		if group.instanceCount < NATIVE_SERIALIZATION_SERVICE_LIMIT then
			if pendingInstanceCount + group.instanceCount > NATIVE_SERIALIZATION_BATCH_LIMIT then
				flushPendingGroups()
			end
			pendingGroups[#pendingGroups + 1] = group
			pendingInstanceCount += group.instanceCount
		else
			flushPendingGroups()
			NativeSerialization.appendServiceJobs(session, group.service, rootsByService[group.service], group.instanceCount)
		end
	end
	flushPendingGroups()
	session.serializationScheduleReady = true
	NativeSerialization.updateStatus(session)
	session.payloadReadyEvent:Fire()
end

function BridgeEditorSync.create(ctx: { [string]: any })
	local api = {}
	local cancellationGeneration = 0
	local activeOperation = nil
	local currentRequestLeaseId, assertRequestLeaseActive = ctx.leases.current, ctx.leases.assertActive
	local transactionOutcomes = BridgeConnection.createTransactionOutcomeStore(
		TRANSACTION_OUTCOME_TTL_SECONDS,
		MAX_TRANSACTION_OUTCOMES
	)
	local filterCandidateSnapshots = {}
	local filterCandidateSnapshotCounter = 0
	local filterCandidateSnapshotTtlSeconds = 15
	local maxFilterCandidateSnapshots = 8
	local function invalidateEditorService(serviceName: string, keepStructure: boolean?)
		NativeSerialization.invalidateProofs(serviceName)
		ctx.invalidateService(serviceName, keepStructure)
	end

	local function pruneFilterCandidateSnapshots()
		local now = os.clock()
		local retained = {}
		for id, snapshot in pairs(filterCandidateSnapshots) do
			if snapshot.expiresAt <= now then
				filterCandidateSnapshots[id] = nil
			else
				retained[#retained + 1] = snapshot
			end
		end
		table.sort(retained, function(a, b)
			return a.createdAt < b.createdAt
		end)
		for index = 1, math.max(0, #retained - maxFilterCandidateSnapshots) do
			filterCandidateSnapshots[retained[index].id] = nil
		end
	end
	api.stats = ctx.stats
	ctx.stats.cleanupFailures = cleanupFailures
	ctx.stats.transactionRecoveries = {}

	local function beginTrackedOperation(kind: string)
		local now = os.clock()
		local operation = {
			kind = kind,
			phase = "starting",
			startedAt = now,
			phaseStartedAt = now,
		}
		activeOperation = operation
		return operation
	end

	local function setTrackedOperationPhase(operation, phase: string)
		if activeOperation == operation then
			BridgeConnection.profileStep(`{operation.kind}: {operation.phase}`, operation.phaseStartedAt)
			operation.phase = phase
			operation.phaseStartedAt = os.clock()
		end
	end

	local function finishTrackedOperation(operation)
		if activeOperation == operation then
			BridgeConnection.profileStep(`{operation.kind}: {operation.phase}`, operation.phaseStartedAt)
			activeOperation = nil
		end
	end

	function api.operationState(): { [string]: any }?
		local operation = activeOperation
		if operation == nil then
			return nil
		end
		local now = os.clock()
		return {
			kind = operation.kind,
			phase = operation.phase,
			elapsedMs = (now - operation.startedAt) * 1000,
			phaseMs = (now - operation.phaseStartedAt) * 1000,
		}
	end

	local function transactionOutcomeOrNotFound(transactionId: string): { [string]: any }
		local recovery = transactionRecoveries[transactionId]
		if recovery ~= nil then
			local outcome = table.clone(recovery.outcome)
			outcome.recovery = TransactionState.recoverySummary(recovery.session)
			return outcome
		end
		if recoveryDiagnostics[transactionId] then return recoveryDiagnostics[transactionId] end
		local outcome = transactionOutcomes.get(transactionId)
		if outcome ~= nil then
			return outcome
		end
		return {
			ok = true,
			found = false,
			transactionId = transactionId,
			state = "notFound",
			committed = false,
			rolledBack = false,
			pluginSessionId = ctx.runtimeId,
			recoveryDataMayBeLost = true,
		}
	end

	local function assertTransactionLease(session: { [string]: any }, allowFailed: boolean?)
		session.assertOwnership()
		if session.expiring then
			error("Editor transaction recovery is in progress")
		end
		if session.rollbackFailed ~= nil and not allowFailed then
			error("Editor transaction has a failed rollback retained for recovery")
		end
		local leaseId = currentRequestLeaseId()
		if session.leaseId ~= nil and session.leaseId ~= leaseId then
			error("Editor transaction belongs to another request lease")
		end
		assertRequestLeaseActive(session.leaseId or leaseId)
	end

	local function recordTransactionOutcome(
		session,
		state: string,
		response: { [string]: any }
	): { [string]: any }
		local transactionId = session.transactionId
		-- Publishing is irreversible. An older yielding cleanup cannot replace it.
		local outcome = transactionOutcomes.get(transactionId)
		if outcome == nil then
			outcome = transactionOutcomes.record(transactionId, state, response)
		end
		local recovery = transactionRecoveries[transactionId]
		if recovery then
			recovery.outcome = outcome
		end
		-- Retain the retry callback and pending result until the cache accepts
		-- publication. Release the active lock before expectation cleanup yields.
		session.onExpire = nil
		editorTransactions[transactionId] = nil
		session.pendingTerminal = nil
		local ok, detail = pcall(ctx.finishEditorTransactionExpectation, transactionId)
		if not ok then
			recordCleanupFailure("transaction expectation finish", detail)
			outcome.cleanupError = tostring(detail)
			if recovery then
				recovery.session.expectationPending = true
				recovery.session.cleanupErrors["transaction expectation finish"] = {
					error = tostring(detail), atUnix = os.time(), attempts = 1,
				}
			end
		end
		return outcome
	end

	local retireInvalidatedTransaction
	local function scheduleTransactionExpiry(session, callback)
		-- Callers may already own the exclusive gate (prune/end operation).
		-- Queue outside that stack rather than waiting on our own gate.
		task.defer(function()
			local ok, detail = pcall(ctx.afterBridgeExclusiveIdle, function()
				local recovery = transactionRecoveries[session.transactionId]
				if editorTransactions[session.transactionId] ~= session and (not recovery or recovery.session ~= session) then return end
				if retireInvalidatedTransaction(session) then return end
				return session.withOwnership(callback)
			end)
			if not ok then
				recordCleanupFailure("background transaction ownership", detail)
				-- A timer may run between release and reacquire. Keep a local
				-- retirement opportunity without rebinding the old scene work.
				if editorTransactions[session.transactionId] == session and (not nativeWorkPending(session)
					or session.nativeServiceImport and not session.nativeServiceImport.invocationAuthorized) then
					armSessionExpiry(editorTransactions, session.transactionId, session)
				end
			end
		end)
	end

	local function expireRecoveryData(transactionId, recovery)
		if transactionRecoveries[transactionId] ~= recovery then return end
		local session = recovery.session
		if (session.activeOperations or 0) > 0 or nativeWorkPending(session) then return end
		for _, import in pairs(binaryImports) do
			if import.transaction == session and ((import.activeOperations or 0) > 0 or nativeWorkPending(import)) then
				return
			end
		end
		-- This only drops local recovery ownership. Never destroy or reparent
		-- retained instances when the retention limit or Studio ownership ends.
		local summary = TransactionState.recoverySummary(recovery.session)
		summary.finalCleanupErrors = {}
		-- These release local observers/expectations only, never scene contents;
		-- they remain safe when the captured Studio generation was revoked.
		for operation, callback in pairs({
			journal = ctx.expireStudioChangeJournal,
			expectation = ctx.finishEditorTransactionExpectation,
		}) do
			local ok, detail = pcall(callback, transactionId)
			if not ok then
				summary.finalCleanupErrors[operation] = tostring(detail)
			end
		end
		for importId, import in pairs(binaryImports) do
			if import.transaction == session and binaryImports[importId] == import then
				binaryImports[importId] = nil
				-- Timers may still hold this import table. Relinquish payloads,
				-- native graphs and transaction-bound callbacks immediately.
				table.clear(import)
			end
		end
		summary.state = "expired"
		summary.recoveryDataMayBeLost = true
		summary.snapshotRetained = false
		local outcome = table.clone(recovery.outcome)
		outcome.recovery = summary
		recoveryDiagnostics[transactionId] = outcome
		transactionRecoveries[transactionId] = nil
		ctx.stats.transactionRecoveries[transactionId] = nil
		-- A delayed callback may still own the session table after waiting for
		-- the gate. Leave only scalar diagnostics, not its snapshot or closures.
		for key, value in pairs(session) do
			if type(value) ~= "string" and type(value) ~= "number" and type(value) ~= "boolean" then
				session[key] = nil
			end
		end
		recordCleanupFailure("recovery retention expired", `Transaction {transactionId}: {summary.unreplayedEdits} edits, {summary.unresolvedNativeRoots} native roots, {summary.detachedRoots} detached roots unresolved; recovery data released after 30 minutes`)
		local ids = {}
		for id, diagnostic in pairs(recoveryDiagnostics) do
			table.insert(ids, { id = id, at = diagnostic.recovery.expiresAtUnix })
		end
		table.sort(ids, function(a, b)
			return a.at < b.at
		end)
		for index = 1, math.max(0, #ids - 64) do
			recoveryDiagnostics[ids[index].id] = nil
		end
	end

	local function retryTransactionRecovery(transactionId, recovery)
		if transactionRecoveries[transactionId] ~= recovery then return end
		local session = recovery.session
		session.assertOwnership()
		if session.recoveryStopped then return end
		session.recoveryTicks = (session.recoveryTicks or 0) + 1
		if next(editorTransactions) == nil then
			if recovery.outcome.state == "abandoned" then
				TransactionState.cleanupStep(session, "transaction recovery", function()
					runWithStudioChangeSuppression(ctx, function()
						TransactionState.recoverSession(session, ctx)
					end)
				end)
			else
				for operation, callback in pairs(table.clone(session.cleanupPending or {})) do
					TransactionState.cleanupStep(session, operation, callback)
				end
			end
			if session.expectationPending then
				TransactionState.cleanupStep(session, "recovery expectation finish", function()
					ctx.finishEditorTransactionExpectation(transactionId)
					session.expectationPending = nil
				end)
			end
			for _, serviceName in ipairs(session.serviceNames) do
				TransactionState.cleanupStep(session, "recovery invalidate " .. serviceName, function()
					invalidateEditorService(serviceName)
				end)
			end
			for importId, import in pairs(binaryImports) do
				if import.transactionId == transactionId then
					TransactionState.cleanupStep(session, "recovery import " .. importId, function()
						if not expireSession(binaryImports, importId, import) then
							error("Import resource remains retained")
						end
					end)
				end
			end
			ctx.stats.transactionRecoveries[transactionId] = TransactionState.recoverySummary(session)
		end
		if recovery.outcome.state ~= "abandoned" and next(session.cleanupPending or {}) == nil and not session.expectationPending then
			transactionRecoveries[transactionId] = nil
			ctx.stats.transactionRecoveries[transactionId] = nil
			return
		end
		if session.recoveryTicks >= MAX_RECOVERY_ATTEMPTS then
			session.recoveryStopped = true
			ctx.stats.transactionRecoveries[transactionId] = TransactionState.recoverySummary(session)
			recordCleanupFailure("recovery retry limit", `Transaction {transactionId}: automatic recovery stopped after {MAX_RECOVERY_ATTEMPTS} attempts; session-only recovery data expires after 30 minutes`)
			return
		end
		task.delay(SESSION_TTL_SECONDS, function()
			scheduleTransactionExpiry(session, function()
				retryTransactionRecovery(transactionId, recovery)
			end)
		end)
	end

	local function publishTerminalTransaction(session, state, response)
		local transactionId = session.transactionId
		local retentionToken = {}
		local recovery = { session = session, retentionToken = retentionToken }
		transactionRecoveries[transactionId] = recovery
		session.recoveryExpiresAtUnix = session.recoveryExpiresAtUnix or os.time() + RECOVERY_RETENTION_SECONDS
		-- Arm retention before any yielding publication/cleanup. Capture only
		-- the id/token, so successful cleanup releases the large session immediately.
		task.delay(RECOVERY_RETENTION_SECONDS, function()
			ctx.afterBridgeExclusiveIdle(function()
				local retained = transactionRecoveries[transactionId]
				if retained and retained.retentionToken == retentionToken then
					expireRecoveryData(transactionId, retained)
				end
			end)
		end)
		session.cleanupErrors = session.cleanupErrors or {}
		response.cleanupErrors = session.cleanupErrors
		recovery.outcome = recordTransactionOutcome(session, state, response)
		return recovery
	end

	local function finishTerminalTransaction(session, state, response)
		local transactionId = session.transactionId
		if editorTransactions[transactionId] ~= session then return transactionOutcomeOrNotFound(transactionId) end
		-- The first completed result wins, including when error handling tries
		-- publication a second time after the commit boundary.
		session.pendingTerminal = session.pendingTerminal or { state = state, response = response }
		state, response = session.pendingTerminal.state, session.pendingTerminal.response
		ctx.assertSessionOwnership(session.ownershipGeneration)
		if state == "abandoned" then
			TransactionState.beginRecovery(session, ctx)
		end
		local recovery = publishTerminalTransaction(session, state, response)
		-- Publish before cleanup; keep failed resources reachable until released.
		if state == "committed" and session.nativeUndo then
			local undo = session.nativeUndo
			local function retireRoot(instance, operation)
				TransactionState.cleanupStep(session, operation, function()
					if instance.Parent ~= nil and instance.Parent ~= undo.retainedParent then
						error("Committed staging root moved outside cleanup ownership")
					end
					-- Detached staging trees have no active transaction journal.
					-- Preserve the original constant-work destruction path.
					instance:Destroy()
				end)
			end
			for groupIndex, groups in ipairs({undo.packageMerges or {}, undo.prepared or {}}) do
				for index, group in ipairs(groups) do
					for rootIndex, instance in ipairs(group.outgoing) do
						retireRoot(instance, `committed root {groupIndex}/{index}/{rootIndex}`)
					end
				end
			end
			for index, instance in ipairs(undo.retainedDuplicates or {}) do
				retireRoot(instance, `committed duplicate {index}`)
			end
			if undo.retainedParent then
				TransactionState.cleanupStep(session, "committed holding folder", function()
					if #undo.retainedParent:GetChildren() > 0 then
						error("Holding folder still owns retained roots")
					end
					undo.retainedParent:Destroy()
					undo.retainedParent = nil
				end)
			end
		end
		for importId, import in pairs(binaryImports) do
			if import.transactionId == transactionId then
				TransactionState.cleanupStep(session, "recovery import " .. importId, function()
					if not expireSession(binaryImports, importId, import) then
						error("Import resource remains retained")
					end
				end)
			end
		end
		local keepStructure = state == "committed"
		for _, serviceName in ipairs(session.serviceNames) do
			TransactionState.cleanupStep(session, "recovery invalidate " .. serviceName, function()
				invalidateEditorService(serviceName, keepStructure)
			end)
		end
		recovery.outcome.cleanupErrors = session.cleanupErrors
		if state == "abandoned" then
			local ok, detail = pcall(retryTransactionRecovery, transactionId, recovery)
			if not ok then
				recordCleanupFailure("transaction recovery ownership", detail)
			end
		elseif next(session.cleanupPending or {}) ~= nil or session.expectationPending then
			ctx.stats.transactionRecoveries[transactionId] = TransactionState.recoverySummary(session)
			task.delay(SESSION_TTL_SECONDS, function()
				scheduleTransactionExpiry(session, function()
					retryTransactionRecovery(transactionId, recovery)
				end)
			end)
		else
			transactionRecoveries[transactionId] = nil
		end
		if transactionRecoveries[transactionId] == recovery then
			recovery.outcome.recovery = TransactionState.recoverySummary(session)
		end
		return recovery.outcome
	end

	local function resumeTerminalTransaction(session)
		local pending = session.pendingTerminal
		return finishTerminalTransaction(session, if pending then pending.state else "committed",
			if pending then pending.response else { commitWarning = "Commit completed before terminal publication" })
	end

	local function retainTransactionRecovery(transactionId, session)
		if editorTransactions[transactionId] ~= session then return end
		if session.pendingTerminal or session.commitFence then return resumeTerminalTransaction(session) end
		finishTerminalTransaction(session, "abandoned", {
			rollbackError = session.rollbackFailed, idleRollbackFailures = session.idleRollbackFailures,
		})
	end

	retireInvalidatedTransaction = function(session)
		local transactionId = session.transactionId
		if editorTransactions[transactionId] ~= session then return false end
		local generation = ctx.currentSessionOwnership()
		if generation == nil or generation == session.ownershipGeneration then return false end
		-- The new owner can relinquish local bookkeeping, never replay the old
		-- generation's rollback, history or retained scene cleanup.
		return ctx.withSessionOwnership(generation, function()
			local native = session.nativeServiceImport
			local import = if native then binaryImports[native.importId] else nil
			if not session.expiring and native and native.operationFence and not native.invocationAuthorized
				and session.activeOperations == 1 and import and import.transaction == session and import.activeOperations == 1 then
				-- The revoked generation can never grant invoke permission. Only
				-- these two preparation fences are held; no native write can run.
				native.readerFinished = true
				native.operationFence = nil
				session.activeOperations -= 1
				import.activeOperations -= 1
			end
			if session.expiring or (session.activeOperations or 0) > 0 or nativeWorkPending(session) then
				session.invalidatedGeneration = generation
				return false
			end
			for _, retainedImport in pairs(binaryImports) do
				if retainedImport.transaction == session and ((retainedImport.activeOperations or 0) > 0 or nativeWorkPending(retainedImport)) then
					return false
				end
			end
			if session.journalActive then
				local records = ctx.retireStudioChangeJournal(transactionId)
				session.changeJournal = session.changeJournal or {}
				table.move(records, 1, #records, #session.changeJournal + 1, session.changeJournal)
				session.journalActive = false
			end
			session.recoveryStopped = true
			session.retiredUnderGeneration = generation
			session.retirementReason = `Studio ownership changed from generation {session.ownershipGeneration} to {generation}; old rollback and cleanup will not be replayed. Unresolved contents are retained only in this plugin session until the recovery deadline`
			local pending = session.pendingTerminal
			local state = if pending then pending.state elseif session.commitFence then "committed" else "abandoned"
			if state == "abandoned" and session.nativeUndo then
				session.pendingNativeRecovery = {}
				for _, groups in ipairs({ session.nativeUndo.packageMerges or {}, session.nativeUndo.prepared or {} }) do
					for _, group in ipairs(groups) do
						for _, root in ipairs(group.outgoing or {}) do
							if root.Parent ~= group.target then
								session.pendingNativeRecovery[root] = { parent = group.target }
							end
						end
					end
				end
			end
			local response = if pending then pending.response else { rollbackError = session.rollbackFailed }
			response.retirementReason = session.retirementReason
			local recovery = publishTerminalTransaction(session, state, response)
			recovery.outcome.recovery = TransactionState.recoverySummary(session)
			ctx.stats.transactionRecoveries[transactionId] = recovery.outcome.recovery
			return true
		end)
	end

	local function captureStudioGenerations(serviceNames: { string }): { [string]: number }
		local generations = {}
		for _, serviceName in ipairs(serviceNames) do
			generations[serviceName] = ctx.studioChangeGeneration(serviceName)
		end
		return generations
	end

	local function studioGenerationsChanged(generations: { [string]: number }): boolean
		for serviceName, generation in pairs(generations) do
			if ctx.studioChangeGeneration(serviceName) ~= generation then
				return true
			end
		end
		return false
	end

	local function queuedNativeRootWrite(session, index: any)
		local write = if session.nativeRootWrites then session.nativeRootWrites[index] else nil
		if write == nil then
			error(`Native root write {index} is no longer queued`)
		end
		if not isNativeRootProperty(write.instance, write.name) then
			error(`Native root write target is no longer valid: {write.name} on {write.instance:GetFullName()}`)
		end
		if not write.instance:IsDescendantOf(game) then
			error(`Native root write target left the place: {write.name} on {write.instance:GetFullName()}`)
		end
		return write
	end

	-- Earlier changes of the push can shift sibling ordinals: gives the paths
	-- of the queued instances that differ from those the writes were queued with.
	local function describeNativeRootTargets(session, indices)
		if not denseArrayLength(indices) then
			error("Native target preparation requires a dense index list")
		end
		assertTransactionLease(session)
		if session.pendingNativeRootWrites ~= nil then
			error("Finish the current native write before preparing targets")
		end
		local generations = captureStudioGenerations(session.serviceNames)
		local snapshot = BridgeIdentity.newPathSnapshot()
		local childIndex = BridgeIdentity.newChildIndex()
		local resolveCache = {}
		local budget = BridgeParallel.newWorkBudget()
		local targets = {}
		for _, index in ipairs(indices) do
			if budget() then
				assertTransactionLease(session)
				if studioGenerationsChanged(generations) then
					error("Studio changed during native target preparation; retry the push")
				end
			end
			local write = queuedNativeRootWrite(session, index)
			local segments, ordinals = BridgeIdentity.getRefPathParts(write.instance, snapshot)
			if segments == nil or BridgeIdentity.resolvePathSegments(segments, resolveCache, ordinals, childIndex) ~= write.instance then
				error("Native target moved or left the place; retry the push")
			end
			if pathCacheKey(segments, ordinals) ~= pathCacheKey(write.change.pathSegments, write.change.pathOrdinals) then
				targets[#targets + 1] = { index = index, pathSegments = segments, pathOrdinals = ordinals }
			end
		end
		assertTransactionLease(session)
		if studioGenerationsChanged(generations) then
			error("Studio changed during native target preparation; retry the push")
		end
		-- The first fence confirms that the host's lookup saw the same hierarchy.
		-- Every native call checks where its targets stand.
		session.nativeRootPreparation = generations
		return targets
	end

	local function beginNativeRootWrites(transactionId: string, session, indices)
		if session.pendingNativeRootWrites ~= nil then
			error("Native root write was already started")
		end
		if session.nativeRootPreparation ~= nil and studioGenerationsChanged(session.nativeRootPreparation) then
			error("Studio changed while native targets were resolved; retry the push")
		end
		session.nativeRootPreparation = nil
		local pending = table.create(#indices)
		local meshServices = {}
		for _, index in ipairs(indices) do
			local write = queuedNativeRootWrite(session, index)
			if write.finished then
				error("Native root write was already started")
			end
			pending[#pending + 1] = write
			if write.instance:IsA("MeshPart") then
				meshServices[write.change.service] = true
			end
		end
		session.pendingNativeRootWrites = pending
		if ctx.beginNativeRootWindow then
			ctx.beginNativeRootWindow(meshServices)
		end
		beginSessionOperation(session)
		local expected, expectError = pcall(function()
			local yieldForBudget = BridgeParallel.newWorkBudget()
			for _, write in ipairs(pending) do
				yieldForBudget()
				write.token = ctx.expectPropertyEvent(write.instance, write.name, write.value)
			end
		end)
		-- Keep rollback fenced across the native call, including a
		-- disconnected/killed daemon.
		task.delay(if expected then NATIVE_WRITE_SECONDS else 0, function()
			session.scheduleExpiry(function()
				if session.pendingNativeRootWrites ~= pending then return end
				session.pendingNativeRootWrites = nil
				if ctx.endNativeRootWindow then
					ctx.endNativeRootWindow()
				end
				for _, write in ipairs(pending) do
					cancelExpectedEvent(ctx, write.token)
				end
				session.expireRequested = true
				endSessionOperation(editorTransactions, transactionId, session)
			end)
		end)
		if not expected then
			error(expectError, 0)
		end
	end

	-- Ends the fence. Writes not named in `indices` can be started again.
	local function finishNativeRootWrites(transactionId: string, session, indices, changedIndices): { number }
		local finished, changed = {}, {}
		for _, index in ipairs(indices) do
			finished[index] = true
		end
		for _, index in ipairs(changedIndices) do
			changed[index] = true
		end
		local pending = session.pendingNativeRootWrites or {}
		local found = 0
		for _, write in ipairs(pending) do
			found += if finished[write.index] then 1 else 0
		end
		if found ~= #indices or #pending == 0 then
			error("Native root write is no longer in flight")
		end
		session.pendingNativeRootWrites = nil
		if ctx.endNativeRootWindow then
			ctx.endNativeRootWindow()
		end
		local needsMeshCook = {}
		local yieldForBudget = BridgeParallel.newWorkBudget()
		for _, write in ipairs(pending) do
			yieldForBudget()
			if ctx.forgetTerrainProof and write.instance:IsA("Terrain") then
				ctx.forgetTerrainProof()
			end
			if changed[write.index] then
				-- Some setters finish after their only pre-write signal.
				ctx.samplePropertyChange(write.instance, write.name)
			else
				cancelExpectedEvent(ctx, write.token)
			end
			if finished[write.index] then
				write.finished = true
				if write.instance:IsA("MeshPart") and (write.name == "MeshId" or write.name == "MeshContent")
					and (write.instance :: MeshPart).MeshSize.Magnitude == 0 then
					needsMeshCook[#needsMeshCook + 1] = write.index
				end
			end
		end
		endSessionOperation(editorTransactions, transactionId, session)
		return needsMeshCook
	end

	local function clearTerrainChunks(session, write, chunks)
		if session.pendingNativeRootWrites == nil or session.pendingNativeRootWrites[1] ~= write
			or write.instance ~= Workspace.Terrain or write.name ~= "SmoothGrid" then
			error("Terrain chunk clear requires an in-flight Terrain write")
		end
		if type(chunks) ~= "table" or #chunks > 64 then
			error("Invalid Terrain chunk clear list")
		end
		local terrain = write.instance :: Terrain
		if ctx.beginOwnTerrainClear then
			ctx.beginOwnTerrainClear()
		end
		local okClear, clearErr = pcall(BridgeEditorSync._undoHistory.withSuppressed, true, function()
			for _, chunk in ipairs(chunks) do
				local cx, cy, cz = chunk[1], chunk[2], chunk[3]
				if type(cx) ~= "number" or type(cy) ~= "number" or type(cz) ~= "number" then
					error("Invalid Terrain chunk coordinate")
				end
				local minV = Vector3.new(cx * 128, cy * 128, cz * 128)
				local maxV = Vector3.new((cx + 1) * 128, (cy + 1) * 128, (cz + 1) * 128)
				terrain:FillRegion(Region3.new(minV, maxV), 4, Enum.Material.Air)
			end
		end)
		if ctx.endOwnTerrainClear then
			ctx.endOwnTerrainClear()
		end
		if not okClear then
			error(clearErr, 0)
		end
	end

	function api.getTransactionState(params: { [string]: any }): { [string]: any }
		local transactionId = tostring(params.transactionId or "")
		if transactionId == "" then
			error("Invalid editor transaction id")
		end
		local session = editorTransactions[transactionId]
		if type(session) == "table" then
			local native = session.nativeServiceImport
			local unknownNative = native ~= nil and native.invocationAuthorized and not native.readerFinished
				or session.pendingNativeRootWrites ~= nil and session.invalidatedGeneration ~= nil
			local state = if unknownNative then "nativeOutcomeUnknown"
				elseif session.rollbackFailed ~= nil then "rollbackFailed" else tostring(session.state or "open")
			if params.nativeRootWrites == nil and params.nativeRootWrite == nil and params.loadMeshes == nil
				and params.nativeTerrainBaseline == nil
				and (state == "open" or state == "prepared") then
				armSessionExpiry(editorTransactions, transactionId, session)
			end
			if params.nativeTerrainBaseline ~= nil then
				assertTransactionLease(session)
				if type(params.nativeTerrainBaseline) ~= "string" or #params.nativeTerrainBaseline ~= 88
					or (params.nativeRootWrites == nil and (session.terrainBaseline ~= nil or session.mutated))
					or (params.nativeRootWrites ~= nil and params.finishNativeRootWrites ~= true) then
					error("Invalid Terrain transaction baseline")
				end
			end
			if params.describeNativeRootWrites ~= nil then
				if state ~= "open" and state ~= "prepared" or session.historyRecording == nil then
					error("Native target preparation requires an active undo recording")
				end
				return { transactionId = transactionId, state = state,
					nativeRootTargets = describeNativeRootTargets(session, params.describeNativeRootWrites) }
			end
			if params.terrainPayloadStart ~= nil then
				assertTransactionLease(session)
				local held, start = session.terrainPayload, params.terrainPayloadStart
				if held == nil then
					error("The Terrain readback was already taken")
				end
				local last = math.min(#held, start + params.maxLen - 1)
				if last == #held then
					session.terrainPayload = nil
				end
				return { start = start, nextStart = last + 1, total = #held, chunk = string.sub(held, start, last) }
			end
			local needsMeshCook: { number }? = nil
			if params.nativeRootWrites ~= nil or params.nativeRootWrite ~= nil or params.loadMeshes ~= nil then
				assertTransactionLease(session)
				if state ~= "open" and state ~= "prepared" or session.historyRecording == nil then
					error("Native root sync requires an active undo recording")
				end
			end
			if params.nativeRootWrite ~= nil then
				local write = queuedNativeRootWrite(session, params.nativeRootWrite)
				clearTerrainChunks(session, write, params.clearTerrainChunks)
				assertTransactionLease(session)
				return { transactionId = transactionId, state = state }
			elseif params.loadMeshes ~= nil then
				local meshes = {}
				for _, mesh in params.loadMeshes do
					local write = queuedNativeRootWrite(session, mesh.index)
					if not write.finished or not write.instance:IsA("MeshPart") then
						error("Native root write has not finished")
					end
					meshes[#meshes + 1] = { index = mesh.index, instance = write.instance, fidelity = mesh.fidelity }
				end
				local failed = runSessionOperation(editorTransactions, transactionId, session, function()
					return cookMeshParts(meshes, ctx)
				end)
				assertTransactionLease(session)
				return { transactionId = transactionId, state = state, failedMeshes = failed }
			elseif params.finishNativeRootWrites == true then
				if params.nativeTerrainBaseline ~= nil then
					local write = queuedNativeRootWrite(session, params.nativeRootWrites[1])
					if write.instance ~= Workspace.Terrain or write.name ~= "SmoothGrid" then
						error("Terrain baseline does not match the native root write")
					end
				end
				needsMeshCook = finishNativeRootWrites(transactionId, session, params.nativeRootWrites, params.nativeRootChanged)
			elseif params.nativeRootWrites ~= nil then
				beginNativeRootWrites(transactionId, session, params.nativeRootWrites)
			end
			if params.nativeTerrainBaseline ~= nil then
				session.terrainBaseline = params.nativeTerrainBaseline
			end
			local geometry = nil
			if params.meshGeometry ~= nil then
				assertTransactionLease(session)
				if state ~= "open" and state ~= "prepared" then
					error("Mesh geometry readback requires an active transaction")
				end
				local childIndex = BridgeIdentity.newChildIndex()
				local meshes = {}
				for index, target in ipairs(params.meshGeometry) do
					if not table.find(session.serviceNames, target.service) then
						error("Mesh geometry readback is outside its transaction services")
					end
					validateMutationPath(target, target.service, "Mesh geometry readback", ctx)
					local instance = resolvePathSegments(target.pathSegments, nil, target.pathOrdinals, childIndex)
					if instance == nil or instance.ClassName ~= "MeshPart" then
						error("Mesh geometry target was removed or changed class")
					end
					meshes[index] = instance :: MeshPart
				end
				geometry = buffer.tostring(EncodingService:Base64Encode(TransactionState.captureMeshGeometry(meshes)))
				assertTransactionLease(session)
			end
			local followers, nextFollower = nil, nil
			if params.followers ~= nil then
				assertTransactionLease(session)
				followers, nextFollower = TransactionState.followerRows(session, params.followers, ctx)
			end
			local terrainPayload = nil
			if params.captureTerrainPayload == true then
				assertTransactionLease(session)
				if state ~= "open" and state ~= "prepared" then
					error("Terrain readback requires an active transaction")
				end
				local terrain = Workspace:FindFirstChildOfClass("Terrain")
				if terrain ~= nil then
					local payload = SerializationService:SerializeInstancesAsync({ terrain })
					terrainPayload = buffer.tostring(EncodingService:Base64Encode(payload))
				end
				assertTransactionLease(session)
				-- What is too much for one answer is read in parts.
				if terrainPayload ~= nil and #terrainPayload > 4 * 1024 * 1024 then
					session.terrainPayload, terrainPayload = terrainPayload, nil
				end
			end
			return {
				ok = true,
				found = true,
				transactionId = transactionId,
				state = state,
				committed = false,
				rolledBack = false,
				rollbackError = session.rollbackFailed,
				idleRollbackFailures = session.idleRollbackFailures or 0,
				nativePending = nativeWorkPending(session),
				nativeOperation = if unknownNative or native and not native.readerFinished then {
					state = if unknownNative then "invokedUnknown" else "preparedNotInvoked",
					importId = if native then native.importId else nil,
					reason = if unknownNative then NATIVE_UNKNOWN_REASON else "Native invocation has not been authorized; prepare expires after 120 seconds",
				} else nil,
				pendingTerminal = if session.pendingTerminal then session.pendingTerminal.state else nil,
				pluginSessionId = ctx.runtimeId,
				meshGeometry = geometry,
				terrainPayload = terrainPayload,
				terrainPayloadHeld = if session.terrainPayload ~= nil then true else nil,
				followers = followers,
				nextFollower = nextFollower,
				nativeRootWrites = if session.pendingNativeRootWrites then #session.pendingNativeRootWrites else nil,
				needsMeshCook = needsMeshCook,
				historyRecording = session.historyRecording,
				terrainBaseline = session.terrainBaseline,
			}
		end
		return transactionOutcomeOrNotFound(transactionId)
	end

	function api.cancelRequestLease(leaseId: string)
		for _, session in pairs(binaryExports) do
			if type(session) == "table" and session.leaseId == leaseId then
				session.cancelled = true
				session.payloadReadyEvent:Fire()
			end
		end
		for _, session in pairs(binaryImports) do
			if type(session) == "table" and session.leaseId == leaseId then
				session.cancelRequested = true
			end
		end
		for _, session in pairs(reconcileSessions) do
			if type(session) == "table" and session.leaseId == leaseId then
				session.cancelRequested = true
			end
		end
		for _, session in pairs(editorTransactions) do
			if type(session) == "table" and session.leaseId == leaseId and not session.commitFence then
				session.cancelRequested = true
			end
		end
	end

	function api.finishRequestLeaseCancellation(leaseId: string): { [string]: any }
		local rolledBack = 0
		local transactionIds = {}
		for exportId, session in pairs(binaryExports) do
			if type(session) == "table" and session.leaseId == leaseId then
				session.cancelled = true
				session.payloadReadyEvent:Fire()
				while session.activeSerializations > 0 do
					session.payloadReadyEvent.Event:Wait()
				end
				session.expireRequested = true
				expireSession(binaryExports, exportId, session)
			end
		end
		for importId, session in pairs(binaryImports) do
			if type(session) == "table" and session.leaseId == leaseId then
				session.cancelRequested = true
				session.expireRequested = true
				expireSession(binaryImports, importId, session)
			end
		end
		for sessionKey, session in pairs(reconcileSessions) do
			if type(session) == "table" and session.leaseId == leaseId then
				session.cancelRequested = true
				session.expireRequested = true
				expireSession(reconcileSessions, sessionKey, session)
			end
		end
		for transactionId, session in pairs(editorTransactions) do
			if session.leaseId == leaseId and session.endNativeRead then
				local ended, detail = pcall(session.withOwnership, session.endNativeRead)
				if not ended then
					recordCleanupFailure("ended native read", detail)
				end
			end
			if session.leaseId == leaseId and retireInvalidatedTransaction(session) then
				if transactionOutcomeOrNotFound(transactionId).rolledBack then
					rolledBack += 1
					transactionIds[#transactionIds + 1] = transactionId
				end
				continue
			end
			if
				type(session) == "table"
				and session.leaseId == leaseId
				and (session.activeOperations or 0) == 0
				and not nativeWorkPending(session)
			then
				beginSessionOperation(session)
				-- The protected scope includes terminal publication and cleanup.
				local ok, detail = pcall(session.withOwnership, session.onExpire)
				endSessionOperation(editorTransactions, transactionId, session)
				if ok and detail and detail.rolledBack then
					rolledBack += 1
					transactionIds[#transactionIds + 1] = transactionId
				elseif not ok then
					session.rollbackFailed = tostring(detail)
					recordCleanupFailure("request lease rollback", detail)
				end
			elseif session.leaseId == leaseId then
				session.expireRequested = true
			end
		end
		return {
			ok = true,
			rolledBack = rolledBack,
			transactionIds = transactionIds,
		}
	end

	function api.matchedSettingsId(instance: Instance): string?
		return capturedSettingsId(instance, ctx)
	end

	function api.matchedSettingsIdVersion(): number
		return tonumber(ctx.matchedSettingsIdVersion) or 0
	end

	function api.getLiveSourceBatch(params: { [string]: any }): { [string]: any }
		local transaction = if params.transactionId ~= nil then editorTransactions[params.transactionId] else nil
		if params.transactionId ~= nil then
			if transaction == nil or (transaction.state ~= "open" and transaction.state ~= "prepared") then
				error("Source verification requires an active editor transaction")
			end
			assertTransactionLease(transaction)
		end
		local selectors = params.selectors
		local dense, count = denseArrayLength(selectors)
		if not dense or count > ctx.maxChangesPerRequest then
			error("Live source batch is invalid")
		end
		local rows = table.create(count)
		for position, selector in ipairs(selectors) do
			local index = tonumber(selector.index) or position
			local serviceName = if type(selector.pathSegments) == "table" then tostring(selector.pathSegments[1]) else ""
			if transaction ~= nil then
				validateChangePath(selector, serviceName, ctx)
				if transaction.studioGenerations[serviceName] == nil then
					error("Source verification target is outside the editor transaction")
				end
			end
			local stagedService = transaction ~= nil and transaction.nativeImportServices[serviceName]
			local instance, isLive = nil, true
			if transaction ~= nil and transaction.resolveStagedPath ~= nil then
				instance, isLive = transaction.resolveStagedPath(selector.pathSegments, selector.pathOrdinals)
			end
			-- A new script can stand behind older ones of its name until the commit.
			if transaction ~= nil and selector.settingsId ~= nil and (instance == nil or isLive) and not stagedService then
				local known = matchedSettingsInstance(
					serviceName,
					selector.settingsId,
					ctx,
					selector.pathSegments,
					selector.pathOrdinals
				)
				if
					known ~= nil
					and instanceMatchesExpectedName(known, selector.pathSegments)
					and known:IsDescendantOf(game:GetService(serviceName))
				then
					instance = known
				end
			end
			if instance == nil and not stagedService then
				instance = resolvePathSegments(selector.pathSegments, nil, selector.pathOrdinals)
			end
			if instance == nil or not ctx.luaSourceClass[instance.ClassName] then
				rows[position] = { index = index, error = "Script was not found" }
			else
				local ok, source = readScriptSource(instance)
				if ok and type(source) == "string" then
					rows[position] = { index = index, source = source, className = instance.ClassName }
				else
					rows[position] = { index = index, error = tostring(source) }
				end
			end
		end
		return { rows = rows }
	end

	local function captureOperationCancellation()
		return {
			generation = cancellationGeneration,
			leaseId = currentRequestLeaseId(),
		}
	end

	local function assertSessionOwnership(operationGeneration)
		local generation = if type(operationGeneration) == "table"
			then operationGeneration.generation
			else operationGeneration
		if generation ~= nil and generation ~= cancellationGeneration then
			error("Renium operation was cancelled")
		end
		local leaseId = if type(operationGeneration) == "table"
			then operationGeneration.leaseId
			else currentRequestLeaseId()
		assertRequestLeaseActive(leaseId)
		ctx.assertSessionOwnership()
	end

	local function runWithSessionOwnership(operationGeneration, cancellationCheck, operation, ...)
		if ctx.yieldForBudget then
			ctx.yieldForBudget()
		end
		assertSessionOwnership(operationGeneration)
		cancellationCheck()
		local results = table.pack(pcall(operation, ...))
		cancellationCheck()
		assertSessionOwnership(operationGeneration)
		if not results[1] then
			error(results[2], 0)
		end
		return table.unpack(results, 2, results.n)
	end

	-- `childIndex` lists parents' children by name for the review that is
	-- being built, so its ordinal paths cost one child scan per parent.
	function api.resolveReviewInstance(change: { [string]: any }, childIndex: any?): Instance?
		local previous = ctx.resolveChildIndex
		if previous == nil then
			ctx.resolveChildIndex = childIndex
		end
		local moved = change.previousPathSegments ~= nil
		if moved then
			change = table.clone(change)
			change.pathSegments = change.previousPathSegments
			change.pathOrdinals = change.previousPathOrdinals
		end
		local resolved, instance = pcall(resolveInstance, change, ctx, moved)
		ctx.resolveChildIndex = previous
		if not resolved then
			error(instance, 0)
		end
		return instance
	end

	function api.decodeReviewValue(
		raw: any,
		name: string,
		serviceName: string?,
		childIndex: any?,
		instance: Instance?
	): (boolean, any)
		local enumHint = if instance then enumHintForProperty(instance, name) else name
		local previous = ctx.resolveChildIndex
		if previous == nil then
			ctx.resolveChildIndex = childIndex
		end
		local decoded = table.pack(pcall(decodeValue, raw, enumHint, ctx, serviceName))
		ctx.resolveChildIndex = previous
		if not decoded[1] then
			error(decoded[2], 0)
		end
		return decoded[2], decoded[3]
	end

	function api.readReviewProperty(instance: Instance, propertyName: string, ofDefault: boolean?): (boolean, any)
		return readProperty(if ofDefault then Instance.new(instance.ClassName) else instance, propertyName)
	end

	function api.getServiceChangeGenerations(params: { [string]: any }): { [string]: any }
		local servicesAreArray, serviceCount = denseArrayLength(params.services)
		if not servicesAreArray or serviceCount < 1 then
			error("Invalid service generation request")
		end
		if not denseArrayLength(params.roots or {}) then
			error("Invalid native root existence request")
		end
		-- The new roots a push wants to import, by service.
		local rootsByService = {}
		for _, above in ipairs(params.roots or {}) do
			if type(above) ~= "table" or type(above.service) ~= "string" or type(above.roots) ~= "table" then
				error("Invalid native root existence request")
			end
			rootsByService[above.service] = {}
		end
		local generations = {}
		local hasPackageLinks = {}
		local absentRoots = {}
		for _, rawServiceName in ipairs(params.services) do
			local serviceName = tostring(rawServiceName)
			if not ctx.allowedServices[serviceName] or generations[serviceName] ~= nil then
				error("Invalid service generation request")
			end
			generations[serviceName] = ctx.studioChangeGeneration(serviceName)
			-- New roots replace nothing, so no package there is kept for them.
			hasPackageLinks[serviceName] = rootsByService[serviceName] == nil
				and game:GetService(serviceName):FindFirstChildWhichIsA("PackageLink", true) ~= nil
		end
		for index, above in ipairs(params.roots or {}) do
			if generations[above.service] == nil then
				error("Invalid native root existence request")
			end
			local absent, roots = {}, rootsByService[above.service]
			absentRoots[index] = absent
			local parent = matchedSettingsInstance(above.service, above.settingsId, ctx)
				or resolvePathSegments(above.pathSegments, nil, above.pathOrdinals)
			local behind, standing, looked = above.behind or {}, nil, 0
			for name, ids in pairs(if parent ~= nil then above.roots else {}) do
				if type(name) ~= "string" or type(ids) ~= "table" then
					error("Invalid native root name")
				end
				-- A look for one name may pass every child, so many names are
				-- looked up among all.
				looked += 1
				if standing == nil and (looked > 16 or next(behind) ~= nil) then
					standing = {}
					for _, child in ipairs(parent:GetChildren()) do
						standing[child.Name] = (standing[child.Name] or 0) + 1
					end
				end
				roots[#roots + 1] = {
					name = name, ids = ids, parent = parent, absent = absent,
					present = if standing ~= nil then standing[name] ~= behind[name] else parent:FindFirstChild(name) ~= nil,
				}
			end
		end
		for serviceName, roots in pairs(rootsByService) do
			local wanted = {}
			for _, root in ipairs(roots) do
				-- A renamed root keeps its identity: it is present under its old name.
				-- The live match map wins over the cached lookup: a settings id
				-- is reused once its earlier instance was deleted.
				for _, settingsId in ipairs(if root.present then {} else root.ids) do
					if matchedSettingsInstance(serviceName, settingsId, ctx) ~= nil then
						root.present = true
						break
					end
				end
				for _, settingsId in ipairs(if root.present then {} else root.ids) do
					wanted[tostring(settingsId)] = false
				end
			end
			-- Each id still wanted is present when settingsIdLookupForService
			-- holds a live instance under it. A cached lookup answers as it is;
			-- otherwise only the asked ids are looked for, by each way that
			-- lookup lists an instance: its position, its state id, its live
			-- debug id, or the match map. The state lists it by the first three
			-- alone, and may take a pass over the whole service. A debug id of an
			-- earlier Studio session can be another instance's now, so what it
			-- finds is kept and only counts in the root's place or under its name.
			local cached = if type(ctx.settingsIdLookupByService) == "table" then ctx.settingsIdLookupByService[serviceName] else nil
			if next(wanted) ~= nil and type(cached) == "table" then
				for settingsId in pairs(wanted) do
					local found = liveInstance(cached.lookup[settingsId])
					wanted[settingsId] = if string.sub(settingsId, 1, 6) == "debug:" then found else found ~= nil
				end
			elseif next(wanted) ~= nil then
				local matches = if type(ctx.matchedSettingsInstancesByService) == "table"
					then ctx.matchedSettingsInstancesByService[serviceName] else nil
				local byPosition, byDebugId, debugIdsLeft = {}, {}, 0
				for settingsId in pairs(wanted) do
					local index = tonumber(settingsId, 16)
					if index ~= nil and (index > 2 ^ 52 or string.format("%x", index) ~= settingsId) then
						index = nil
					end
					if type(matches) == "table" and liveInstance(matches[settingsId]) ~= nil then
						wanted[settingsId] = true
					elseif string.sub(settingsId, 1, 6) == "debug:" and #settingsId > 6 then
						byDebugId[string.sub(settingsId, 7)] = settingsId
						debugIdsLeft += 1
					elseif index ~= nil and index >= 1 then
						byPosition[index] = settingsId
					end
				end
				local state = if next(byPosition) ~= nil or debugIdsLeft > 0 then getStateForService(serviceName, ctx) else nil
				local instances = if state ~= nil and type(state.instances) == "table" then state.instances else {}
				local stateIds = if state ~= nil and type(state.instanceIdByInstance) == "table" then state.instanceIdByInstance else {}
				for index, settingsId in pairs(byPosition) do
					wanted[settingsId] = liveInstance(instances[index]) ~= nil
				end
				for instance, stateId in pairs(stateIds) do
					local settingsId = if type(stateId) == "number" then byPosition[stateId]
						elseif type(stateId) == "string" and wanted[stateId] == false then stateId else nil
					if settingsId ~= nil and liveInstance(instance) ~= nil
						and (instances[stateId] == instance or table.find(instances, instance) ~= nil) then
						wanted[settingsId] = true
					end
				end
				for _, candidate in ipairs(if debugIdsLeft > 0 then instances else {}) do
					local debugId = if typeof(candidate) == "Instance" then ctx.identityModule.getDebugId(candidate) else nil
					local settingsId = if debugId ~= nil then byDebugId[debugId] else nil
					if settingsId ~= nil and not wanted[settingsId] and liveInstance(candidate) ~= nil then
						wanted[settingsId] = candidate
						debugIdsLeft -= 1
						if debugIdsLeft == 0 then
							break
						end
					end
				end
			end
			for _, root in ipairs(roots) do
				for _, settingsId in ipairs(if root.present then {} else root.ids) do
					local found = wanted[tostring(settingsId)]
					if found == true or found and (found.Parent == root.parent or found.Name == root.name) then
						root.present = true
						break
					end
				end
				if not root.present then
					table.insert(root.absent, root.name)
				end
			end
		end
		return { generations = generations, hasPackageLinks = hasPackageLinks, absentRoots = absentRoots }
	end

	local function hasDirectPackageLink(instance: Instance): boolean
		return instance:FindFirstChildWhichIsA("PackageLink") ~= nil
	end

	local packageOwnershipCache: { [number]: any } = {}
	local ownGroupsCache: { [number]: boolean }? = nil

	-- Group ids this Studio account belongs to, fetched once: asking per
	-- package trips Roblox's rate limit on places with many packages.
	local function ownGroups(userId: number): { [number]: boolean }?
		if ownGroupsCache ~= nil then
			return ownGroupsCache
		end
		local okGroups, groups = pcall(function()
			return game:GetService("GroupService"):GetGroupsAsync(userId)
		end)
		if not okGroups or type(groups) ~= "table" then
			return nil
		end
		local ids = {}
		for _, group in groups do
			if type(group) == "table" and type(group.Id) == "number" then
				ids[group.Id] = true
			end
		end
		ownGroupsCache = ids
		return ids
	end

	-- Who published the package behind a root, and whether this Studio account
	-- can be its owner: the creator for a user package, group membership for a
	-- group package. Unknown (nil) when Roblox could not be asked.
	local function packageOwnership(packageLink: Instance): (any, boolean?)
		local okId, packageId = readProperty(packageLink, "PackageId")
		local assetId = okId and tonumber(string.match(tostring(packageId), "%d+")) or nil
		if assetId == nil then
			return nil, nil
		end
		local cached = packageOwnershipCache[assetId]
		if cached ~= nil then
			return cached.creator, cached.owned
		end
		local okInfo, info = pcall(function()
			return game:GetService("MarketplaceService"):GetProductInfo(assetId)
		end)
		if not okInfo or type(info) ~= "table" or type(info.Creator) ~= "table" then
			return nil, nil
		end
		local creator = {
			type = tostring(info.Creator.CreatorType),
			id = info.Creator.CreatorTargetId,
			name = info.Creator.Name,
			asset = info.Name,
		}
		local okUser, userId = pcall(function()
			return game:GetService("StudioService"):GetUserId()
		end)
		local owned: boolean? = nil
		if okUser and type(userId) == "number" then
			if creator.type == "User" then
				owned = creator.id == userId
			elseif creator.type == "Group" then
				local groups = ownGroups(userId)
				if groups ~= nil then
					owned = groups[creator.id] == true
				end
			end
		end
		packageOwnershipCache[assetId] = { creator = creator, owned = owned }
		return creator, owned
	end

	-- 0 for a link that names no package, as a project's files can hold one.
	local function directPackageVersion(instance: Instance): number
		local packageLink = instance:FindFirstChildWhichIsA("PackageLink")
		if packageLink == nil then
			error("Package root no longer contains a PackageLink")
		end
		local ok, version = readProperty(packageLink, "VersionNumber")
		if not ok or type(version) ~= "number" or version < 0 or version % 1 ~= 0 then
			error("PackageLink.VersionNumber is unavailable")
		end
		return version
	end

	local function tagsWouldChange(instance: Instance, rawTags: any): boolean
		local desired = {}
		for _, tag in pairs(if type(rawTags) == "table" then rawTags else {}) do
			if type(tag) == "string" and tag ~= "" then
				desired[tag] = true
			end
		end
		for _, tag in ipairs(CollectionService:GetTags(instance)) do
			if not desired[tag] then
				return true
			end
			desired[tag] = nil
		end
		return next(desired) ~= nil
	end

	local function propertyChangeWouldMutate(change: { [string]: any }): boolean
		local instance = resolveInstance(change, ctx)
		if instance == nil then
			return true
		end
		if isProtectedWorkspaceCameraInstance(instance) then
			return false
		end
		local serviceName = tostring(change.service or "")
		for _, propertyName in ipairs(changedPropertyNames(change.properties or {})) do
			if instance == Workspace and propertyName == "CurrentCamera" then
				continue
			end
			local rawValue = change.properties[propertyName]
			if propertyName == "Name" then
				if instance.Name ~= tostring(rawValue) then
					return true
				end
			elseif propertyName == "Tags" then
				if tagsWouldChange(instance, rawValue) then
					return true
				end
			elseif propertyName ~= "Source" then
				local okDecode, decoded = decodePropertyValue(instance, propertyName, rawValue, ctx, serviceName)
				local okRead, current = readProperty(instance, propertyName)
				if type(rawValue) == "table" and rawValue._nativeFont ~= nil
					or not okDecode or not okRead or not exactValuesEqual(current, decoded) then
					return true
				end
			end
		end
		for _, propertyName in ipairs(change.resetProperties or {}) do
			local okCreate, defaultInstance = pcall(Instance.new, instance.ClassName)
			if not okCreate or defaultInstance == nil then
				return true
			end
			local okDefault, defaultValue = readProperty(defaultInstance, propertyName)
			defaultInstance:Destroy()
			local okRead, current = readProperty(instance, propertyName)
			if not okDefault or not okRead or not exactValuesEqual(current, defaultValue) then
				return true
			end
		end
		for _, attributeName in ipairs(change.deletedAttributes or {}) do
			if instance:GetAttribute(attributeName) ~= nil then
				return true
			end
		end
		for attributeName, rawValue in pairs(change.attributes or {}) do
			local okDecode, decoded = decodeValue(rawValue, nil, ctx, serviceName)
			if not okDecode or not exactValuesEqual(instance:GetAttribute(attributeName), decoded) then
				return true
			end
		end
		return false
	end

	local function activeMutationPackageTargets(params: { [string]: any }): { any }
		local activePropertyPaths = {}
		TransactionState.eachResolving(params.propertyChanges or {}, ctx, function(change)
			if propertyChangeWouldMutate(change) then
				activePropertyPaths[pathCacheKey(change.pathSegments, change.pathOrdinals)] = true
			end
		end)
		local targets = {}
		for _, target in ipairs(params.mutationPackageTargets or {}) do
			if
				target.kind ~= "property"
				or activePropertyPaths[pathCacheKey(target.pathSegments, target.pathOrdinals)]
			then
				targets[#targets + 1] = target
			end
		end
		return targets
	end

	-- The packages that hold the targets, the numbers of the targets that Studio
	-- lacks and of those that several instances could be, and what those that name
	-- values as `held` hold there. A target to `lookUp` is an instance row; without
	-- `includeSelf` it only leads to others.
	local function mutationPackages(rawTargets: any, maxTargets: number): ({ any }, { number }, { number }, { any })
		local targetsAreArray, targetCount = denseArrayLength(rawTargets)
		if
			not targetsAreArray
			or targetCount > maxTargets
		then
			error("Invalid editor mutation package request")
		end
		local packages, missing, unsure, held = {}, {}, {}, {}
		local packageKeys, services, passed = {}, {}, {}
		TransactionState.eachResolving(rawTargets, ctx, function(descriptor, index)
			if type(descriptor) ~= "table" then
				error(`Editor mutation package target {index} must be an object`)
			end
			local serviceName = tostring(descriptor.service or "")
			if services[serviceName] == nil then
				local isService, service = pcall(game.FindService, game, serviceName)
				if not isService or service == nil then
					error(`Editor mutation package target {index} has an invalid service`)
				end
				services[serviceName] = service
			end
			validateMutationPath(descriptor, serviceName, `Editor mutation package target {index}`, ctx)
		end)
		local lookedUp = BridgeEditorSync._lookUp(rawTargets, ctx)
		TransactionState.eachResolving(rawTargets, ctx, function(descriptor, index)
			local serviceName = descriptor.service
			local service = services[serviceName]
			local pathSegments = table.clone(descriptor.pathSegments)
			local pathOrdinals = cloneArray(descriptor.pathOrdinals)
			local instance
			if descriptor.lookUp == true then
				if lookedUp[index] == nil then
					unsure[#unsure + 1] = index
					return
				end
				instance = lookedUp[index] or nil
				if descriptor.includeSelf == nil then
					if instance == nil then
						missing[#missing + 1] = index
					end
					return
				end
			else
				instance = matchedSettingsInstance(serviceName, descriptor.settingsId, ctx, pathSegments, pathOrdinals)
					or resolvePathSegments(pathSegments, nil, pathOrdinals, ctx.resolveChildIndex)
			end
			-- A push finds what it edits by its name.
			if descriptor.held ~= nil and instance ~= nil and #pathSegments > 1
				and not instanceMatchesExpectedName(instance, pathSegments) then
				instance = nil
			end
			if instance ~= nil and descriptor.held ~= nil then
				local values = TransactionState.heldValues(instance, descriptor.held, ctx)
				values.number = index
				held[#held + 1] = values
			end
			local exact = true
			while instance == nil and #pathSegments > 1 do
				exact = false
				table.remove(pathSegments)
				table.remove(pathOrdinals)
				instance = resolvePathSegments(pathSegments, nil, pathOrdinals, ctx.resolveChildIndex)
			end
			if exact and instance ~= nil and instance:IsA("PackageLink") then
				error("PackageLink instances are read-only")
			end
			if not exact or instance == nil or instance.ClassName ~= (descriptor.className or instance.ClassName) then
				missing[#missing + 1] = index
			end
			if exact and descriptor.includeSelf ~= true and instance ~= nil then
				instance = instance.Parent
			end
			while instance ~= nil and instance ~= service and not passed[instance] do
				passed[instance] = true
				local version = if hasDirectPackageLink(instance) then directPackageVersion(instance) else 0
				if version > 0 then
					local packageSegments, packageOrdinals = BridgeIdentity.getRefPathParts(instance)
					if packageSegments == nil then
						error("Package root has no stable Studio path")
					end
					local key = pathCacheKey(packageSegments, packageOrdinals)
					if not packageKeys[key] then
						packageKeys[key] = true
						packages[#packages + 1] = {
							pathSegments = packageSegments,
							pathOrdinals = packageOrdinals,
							expectedVersion = version,
							_key = key,
							_link = instance:FindFirstChildWhichIsA("PackageLink"),
						}
					end
				end
				instance = instance.Parent
			end
		end)
		table.sort(packages, function(left, right)
			return left._key < right._key
		end)
		for _, package in ipairs(packages) do
			-- Reading an owner can yield.
			package.creator, package.owned = packageOwnership(package._link)
			package._key, package._link = nil, nil
		end
		return packages, missing, unsure, held
	end

	function api.getMutationPackages(params: { [string]: any }): { [string]: any }
		local packages, missing, unsure, held = mutationPackages(params.targets, 5000)
		return { packages = packages, missing = missing, unsure = unsure, held = held }
	end

	api.namesakes = BridgeInstanceSwap.namesakes

	-- How a chunk of Renium's own changes the place: under a lease, which has it
	-- `expected`, as a push does, so that the change tracking takes none of it
	-- for an edit.
	function api.ownEdit(expected: boolean?): { [string]: any }
		return BridgeInstanceSwap.watched(if expected then {
			rename = function(instance: Instance, name: string)
				setNameForSync(instance, name, ctx)
			end,
			move = function(instance: Instance, parent: Instance?)
				setParentForSync(instance, parent, ctx)
			end,
			destroy = function(instance: Instance)
				TransactionState.destroyOwned(instance, ctx)
			end,
		} else {
			rename = function(instance: Instance, name: string)
				instance.Name = name
			end,
			move = function(instance: Instance, parent: Instance?)
				instance.Parent = parent
			end,
			destroy = function(instance: Instance)
				instance:Destroy()
			end,
		})
	end

	function api.storedInstance(serviceName: string, settingsId: string, instance: Instance?): Instance?
		if instance ~= nil then
			rememberMatchedSettingsInstance(serviceName, settingsId, instance, ctx)
		end
		return matchedSettingsInstance(serviceName, settingsId, ctx)
	end

	local function validatedTransactionServices(params: { [string]: any }): (string, { string }, { [string]: boolean })
		local transactionId = tostring(params.transactionId or "")
		local servicesAreArray, serviceCount = denseArrayLength(params.services)
		if transactionId == "" or not servicesAreArray or serviceCount < 1 then
			error("Invalid editor transaction")
		end
		local serviceNames = table.create(serviceCount)
		local includedServices = {}
		for index, rawServiceName in ipairs(params.services) do
			local serviceName = tostring(rawServiceName)
			if not ctx.allowedServices[serviceName] then
				error(`Renium does not sync {serviceName}; \`rbx access write {serviceName} PROPERTY VALUE\` changes a property of it`)
			elseif includedServices[serviceName] then
				error("Invalid editor transaction service")
			end
			includedServices[serviceName] = true
			serviceNames[index] = serviceName
		end
		return transactionId, serviceNames, includedServices
	end

	local function validateTransactionMetadata(
		params: { [string]: any },
		includedServices: { [string]: boolean }
	)
		local metadataServices = validateMutationRequest({
			sourceChanges = params.sourceChanges,
			propertyChanges = params.propertyChanges,
		}, ctx, false)
		for _, serviceName in ipairs(metadataServices) do
			if not includedServices[serviceName] then
				error("Editor transaction metadata is outside its declared services")
			end
		end
	end

	local function validatedPostCommitPropertyChanges(
		rawChanges: any,
		includedServices: { [string]: boolean }
	): { any }
		if rawChanges == nil then
			return {}
		end
		if not denseArrayLength(rawChanges) then
			error("Editor post-commit property changes must be an array")
		end
		for changeIndex, change in ipairs(rawChanges) do
			if type(change) ~= "table" then
				error(`Editor post-commit property change {changeIndex} must be an object`)
			end
			local serviceName = change.service
			if type(serviceName) ~= "string" or not includedServices[serviceName] then
				error(`Editor post-commit property change {changeIndex} has an invalid service`)
			end
			validateMutationPath(
				change,
				serviceName,
				`Editor post-commit property change {changeIndex}`,
				ctx
			)
			if change.className ~= "Model" then
				error("Editor post-commit property changes only support Model WorldPivot")
			end
			validateObjectTable(change.properties, "Editor post-commit properties")
			local propertyCount = 0
			for propertyName in pairs(change.properties) do
				propertyCount += 1
				if propertyName ~= "WorldPivot" then
					error("Editor post-commit property changes only support Model WorldPivot")
				end
			end
			if propertyCount ~= 1 or change.properties.WorldPivot == nil then
				error("Editor post-commit property changes require Model WorldPivot")
			end
			if
				change.resetProperties ~= nil
				or change.attributes ~= nil
				or change.deletedAttributes ~= nil
				or change.deleted ~= nil
			then
				error("Editor post-commit property change contains unsupported mutation fields")
			end
		end
		return rawChanges
	end

	local function studioMatchesTransactionExpectation(params: { [string]: any }, serviceNames: { string }): boolean
		local expectedGenerations = params.expectedStudioGenerations
		if expectedGenerations == nil then
			return true
		end
		if type(expectedGenerations) ~= "table" or tostring(params.expectedRuntimeId or "") ~= ctx.runtimeId then
			return false
		end
		for _, serviceName in ipairs(serviceNames) do
			local expected = tonumber(expectedGenerations[serviceName])
			if expected == nil or expected < ctx.studioChangeGeneration(serviceName) then
				return false
			end
		end
		return true
	end

	local function validateDestructiveTransactionServices(
		params: { [string]: any },
		includedServices: { [string]: boolean }
	)
		if params.nativeImport == true then
			return
		end
		local destructiveAreArray = denseArrayLength(params.destructiveServices or {})
		if not destructiveAreArray then
			error("Invalid destructive editor transaction services")
		end
		for _, serviceName in ipairs(params.destructiveServices or {}) do
			if
				not includedServices[serviceName]
				or game:GetService(serviceName):FindFirstChildWhichIsA("PackageLink", true) ~= nil
			then
				error(`A destructive {serviceName} change requires the staged Studio importer`)
			end
		end
	end

	local function captureChangedSources(
		changes: { any },
		includedServices: { [string]: boolean }
	): ({ [string]: boolean }, { [Instance]: boolean })
		local changedSourceKeys = {}
		local changedSourceInstances = {}
		local childIndex = BridgeIdentity.newChildIndex()
		for _, change in ipairs(changes) do
			local pathSegments = change.pathSegments
			if type(pathSegments) ~= "table" or not includedServices[tostring(change.service or "")] then
				error("Invalid editor transaction source")
			end
			changedSourceKeys[pathCacheKey(pathSegments, change.pathOrdinals)] = true
			local changedInstance = resolvePathSegments(pathSegments, nil, change.pathOrdinals, childIndex)
			if changedInstance ~= nil and changedInstance:IsA("LuaSourceContainer") then
				changedSourceInstances[changedInstance] = true
			end
		end
		return changedSourceKeys, changedSourceInstances
	end

	local function includedNativeImportServices(
		rawServices: any,
		includedServices: { [string]: boolean }
	): { [string]: boolean }
		local nativeImportServices = {}
		for _, serviceName in ipairs(rawServices or {}) do
			if includedServices[serviceName] then
				nativeImportServices[serviceName] = true
			end
		end
		return nativeImportServices
	end

	local function changesWithoutNativeImport(
		changes: { any },
		nativeImportServices: { [string]: boolean },
		keepContainerSettings: boolean?
	): { any }
		local filtered = {}
		for _, change in ipairs(changes) do
			local serviceName = tostring(change.service or "")
			local path = change.pathSegments or {}
			local containers = ENGINE_MANAGED_CONTAINERS[serviceName]
			if not nativeImportServices[serviceName] or keepContainerSettings and (
				#path == 1 or #path == 2 and containers and table.find(containers, change.className)
			) then
				filtered[#filtered + 1] = change
			end
		end
		return filtered
	end

	-- A failed rollback is tried once more when the next request needs Studio.
	-- What it still cannot restore is kept for recovery, and the request goes on.
	local function settleTransactions()
		for transactionId, session in pairs(editorTransactions) do
			-- Its Renium is gone from this Studio, so nothing else ends it.
			local program = if session.leaseId == nil then session.program else nil
			if program ~= nil and not ctx.programConnected(program) then
				expireSession(editorTransactions, transactionId, session)
			end
		end
		for _, session in pairs(editorTransactions) do
			retireInvalidatedTransaction(session)
		end
		pruneExpiredSessions(editorTransactions)
		for transactionId, session in pairs(editorTransactions) do
			if session.rollbackFailed ~= nil then
				session.idleRollbackFailures = 1
				session.updatedAt = -math.huge
				expireSession(editorTransactions, transactionId, session)
			end
		end
	end

	function api.beginTransaction(params: { [string]: any }): { [string]: any }
		local profileStarted = os.clock()
		settleTransactions()
		local operationCancellation = captureOperationCancellation()
		assertSessionOwnership(operationCancellation)
		local transactionId, serviceNames, includedServices = validatedTransactionServices(params)
		if transactionOutcomes.get(transactionId) ~= nil then
			error("Editor transaction id was already completed")
		end
		if transactionRecoveries[transactionId] ~= nil then
			error("Editor transaction id still owns recovery data")
		end
		for _, active in pairs(editorTransactions) do
			if active.pendingNativeRootWrites and active.invalidatedGeneration
				or active.nativeServiceImport and active.nativeServiceImport.invocationAuthorized and not active.nativeServiceImport.readerFinished then
				error(`{NATIVE_UNKNOWN_REASON} (transaction {active.transactionId})`)
			end
			if active.rollbackFailed ~= nil then
				error(`An earlier editor transaction could not be rolled back: {active.rollbackFailed}`)
			end
			error("Another editor transaction is already active; wait for its current operation to finish")
		end
		validateTransactionMetadata(params, includedServices)
		local postCommitPropertyChanges =
			validatedPostCommitPropertyChanges(params.postCommitPropertyChanges, includedServices)
		if not studioMatchesTransactionExpectation(params, serviceNames) then
			return { ok = false, studioChanged = true }
		end
		validateDestructiveTransactionServices(params, includedServices)
		-- The steps from here on pause between rows: whatever Studio changes
		-- during a pause ends the transaction before it begins.
		local studioGenerations = captureStudioGenerations(serviceNames)
		local changedSourceKeys, changedSourceInstances =
			captureChangedSources(params.sourceChanges or {}, includedServices)
		local nativeImport = params.nativeImport == true
		local nativeImportServices = includedNativeImportServices(params.nativeImportServices, includedServices)
		local mutationPackageRoots = mutationPackages(
			activeMutationPackageTargets(params),
			math.huge
		)
		local snapshotSourceChanges = changesWithoutNativeImport(params.sourceChanges or {}, nativeImportServices)
		local snapshotPropertyChanges = changesWithoutNativeImport(params.propertyChanges or {}, nativeImportServices, true)
		BridgeConnection.profileStep("transaction validation, paths and packages", profileStarted)
		profileStarted = os.clock()
		local snapshot = TransactionState.captureSnapshot(serviceNames, {
			captureAllScriptDocuments = nativeImport or params.hasInstanceChanges == true,
			sourceChanges = snapshotSourceChanges,
			propertyChanges = snapshotPropertyChanges,
		}, ctx)
		assertSessionOwnership(operationCancellation)
		BridgeConnection.profileStep("transaction rollback snapshot", profileStarted)
		profileStarted = os.clock()
		if
			not studioMatchesTransactionExpectation(params, serviceNames)
			or studioGenerationsChanged(studioGenerations)
		then
			return { ok = false, studioChanged = true }
		end
		local session = {
			transactionId = transactionId,
			ownershipGeneration = ctx.captureSessionOwnership(),
			pluginSessionId = ctx.runtimeId,
			leaseId = currentRequestLeaseId(),
			program = params.program,
			state = "open",
			serviceNames = serviceNames,
			changedSourceKeys = changedSourceKeys,
			changedSourceInstances = changedSourceInstances,
			instanceReplacements = {},
			createdInstances = {},
			heldAnchored = {},
			nativePropertiesAvailable = params.nativePropertiesAvailable ~= false,
			snapshot = snapshot,
			placements = BridgeInstanceSwap.placements(),
			mutated = false,
			nativeImport = nativeImport,
			nativeImportServices = nativeImportServices,
			postCommitPropertyChanges = postCommitPropertyChanges,
			studioGenerations = studioGenerations,
			nativeHistorySuppress = params.nativeHistorySuppress == true,
			historyRecording = if params.nativeHistorySuppress == true then `__RTx:{transactionId}` else nil,
			journalActive = false,
		}
		local okJournal, journalError = pcall(ctx.beginStudioChangeJournal, transactionId, serviceNames)
		if not okJournal then
			finishHistoryRecording(session.historyRecording)
			error(journalError, 0)
		end
		session.journalActive = true
		session.assertOwnership = function()
			ctx.assertSessionOwnership(session.ownershipGeneration)
		end
		session.withOwnership = function(callback)
			return ctx.withSessionOwnership(session.ownershipGeneration, callback)
		end
		session.scheduleExpiry = function(callback)
			scheduleTransactionExpiry(session, callback)
		end
		session.retireInvalidated = function()
			return retireInvalidatedTransaction(session)
		end
		session.retainRecovery = function()
			session.assertOwnership()
			retainTransactionRecovery(transactionId, session)
		end
		session.onExpire = function()
			session.assertOwnership()
			if session.pendingTerminal or session.commitFence then return resumeTerminalTransaction(session) end
			if session.takeEndedRead and not TransactionState.cleanupStep(session,
				"ended native read", session.takeEndedRead) then
				error("What Studio had read cannot be told from outside edits yet; both are kept")
			end
			local ok, result = pcall(runWithStudioChangeSuppression, ctx, function()
				return TransactionState.rollbackSession(session, ctx)
			end)
			if not ok then
				error(result, 0)
			end
			return finishTerminalTransaction(session, "rolledBack", { replacements = countEntries(result) })
		end
		editorTransactions[transactionId] = session
		armSessionExpiry(editorTransactions, transactionId, session)
		BridgeConnection.profileStep("transaction journal and history", profileStarted)
		return {
			ok = true,
			found = true,
			transactionId = transactionId,
			state = "open",
			packageMutation = #mutationPackageRoots > 0,
			pluginSessionId = ctx.runtimeId,
			mutationPackages = mutationPackageRoots,
			historyRecording = session.historyRecording,
		}
	end

	local function commitTransactionUnsafe(params: { [string]: any }, operation): { [string]: any }
		pruneExpiredSessions(editorTransactions)
		local transactionId = tostring(params.transactionId or "")
		local session = editorTransactions[transactionId]
		if type(session) ~= "table" then
			local outcome = transactionOutcomeOrNotFound(transactionId)
			if outcome.found then
				return outcome
			end
			error("Editor transaction was not found")
		end
		assertTransactionLease(session)
		if session.pendingNativeRootWrites ~= nil then
			error("A native root setter is still in flight")
		end
		if session.nativeServiceImport ~= nil and not session.nativeServiceImport.readerFinished then
			error("Native insertion has not finished")
		end
		for _, write in ipairs(session.nativeRootWrites or {}) do
			if not write.finished then
				error("A native root write was not completed")
			end
		end
		local operationCancellation = captureOperationCancellation()
		local function assertCommitActive()
			assertSessionOwnership(operationCancellation)
			if session.cancelRequested then
				error("Renium request lease was cancelled")
			end
		end
		assertCommitActive()
		TransactionState.fastenLeft(session.snapshot.followers, ctx)
		local function assertStudioUnchanged()
			for serviceName, generation in pairs(session.studioGenerations or {}) do
				local currentGeneration = ctx.studioChangeGeneration(serviceName)
				if currentGeneration ~= generation then
					TransactionState.drainJournal(session, ctx)
					local records = session.changeJournal or {}
					local record = TransactionState.firstEdit(records, session)
					if record == nil and #records > 0 then
						session.studioGenerations[serviceName] = currentGeneration
						continue
					end
					local detail = "no tracked event"
					if record ~= nil then
						local kinds = {}
						for propertyName in pairs(record.properties or {}) do
							kinds[#kinds + 1] = "property " .. propertyName
						end
						for attributeName in pairs(record.attributes or {}) do
							kinds[#kinds + 1] = "attribute " .. attributeName
						end
						if record.attributesSnapshot ~= nil then
							kinds[#kinds + 1] = "attributes"
						end
						if record.structural then
							kinds[#kinds + 1] = "structure"
						end
						if record.tagsChanged then
							kinds[#kinds + 1] = "tags"
						end
						local path = table.concat(record.pathSegments or {}, ".")
						if path == "" and record.instance ~= nil then
							path = `{record.instance.Name} [{record.instance.ClassName}]`
						end
						detail = `{path} ({table.concat(kinds, ", ")})`
					end
					error(
						`Studio changed {serviceName} while the filesystem transaction was staged ({generation} -> {currentGeneration}; {detail}); retry the sync`
					)
				end
			end
		end
		assertStudioUnchanged()
		local suppressUndo = session.nativeHistorySuppress == true
		local withSuppressed = BridgeEditorSync._undoHistory.withSuppressed
		if session.nativeUndo ~= nil and not session.commitPrepared then
			setTrackedOperationPhase(operation, "nativeCommit")
			ReferenceOverlay.chainReplacements(session.instanceReplacements, session.nativeUndo.replacements)
			TransactionState.drainJournal(session, ctx)
			-- Native commit can replace live roots before reporting an error.
			session.mutated = true
			-- Serialized roots remain available for explicit restoration. Other
			-- destructive/native writes still require the engine recording.
			session.nativeUndo.explicitRollback = not session.nativeUndo.nativeInserted
				and session.nativeServiceImport == nil
				and #session.placements.order == 0
				and next(session.nativeRootWrites or {}) == nil
			local budget = BridgeParallel.newRequestBudget(BridgeEditorSync._undoHistory.withUnpaused)
			local function noteWait(started: number)
				BridgeConnection.profileStep("native commit: scheduler yield", started)
			end
			withSuppressed(suppressUndo, ReferenceOverlay.commitNative, session.nativeUndo, ctx, function()
				budget(noteWait)
			end)
			assertCommitActive()
			-- Live native insertion already bound every validated identity in
			-- complete. Commit reparents staged imports; live insertion's objects
			-- and package aliases are unchanged, so its second walk adds nothing.
			if session.nativeServiceImport == nil or not session.nativeServiceImport.identitiesRegistered then
				rememberImportedIdentities(session.nativeUndo.prepared, ctx, session.nativeUndo.packageAliases,
					BridgeParallel.newRequestBudget(), session)
			end
			for original, replacement in pairs(session.nativeUndo.replacements) do
				session.instanceReplacements[original] = replacement
			end
		end
		setTrackedOperationPhase(operation, "scriptDocuments")
		if not session.commitPrepared then
			ScriptDocumentState.apply(
				session.snapshot.scriptDocuments or {},
				session.changedSourceInstances,
				session.changedSourceKeys,
				session.instanceReplacements,
				session.resolveStagedPath,
				session.nativeImport
			)
		end
		assertCommitActive()
		setTrackedOperationPhase(operation, "postCommitProperties")
		if not session.commitPrepared then
			local releasedAnchored = false
			if next(session.heldAnchored) ~= nil then
				withSuppressed(suppressUndo, function()
					for instance in pairs(session.heldAnchored) do
						if instance.Parent ~= nil then
							local okWrite, writeError = writePropertyForSync(instance, "Anchored", false, ctx)
							if not okWrite then
								error(`Failed to write Anchored on {instance:GetFullName()}: {writeError}`)
							end
							releasedAnchored = true
						end
					end
				end)
				table.clear(session.heldAnchored)
			end
			if releasedAnchored and #session.postCommitPropertyChanges == 0 and task.defer ~= nil then
				local flushed = false
				local thread = coroutine.running()
				task.defer(function()
					flushed = true
					if coroutine.status(thread) == "suspended" then
						task.spawn(thread)
					end
				end)
				if not flushed then
					coroutine.yield()
				end
			end
		end
		local postCommitPropertyChanges = session.postCommitPropertyChanges
		if #postCommitPropertyChanges > 0 and not session.commitPrepared then
			local updated = 0
			local pivotStarted = os.clock()
			RunService.Heartbeat:Wait()
			assertCommitActive()
			-- The loop does not yield, and a write clears the index before any
			-- handler it triggers could have changed the hierarchy.
			local childIndex = BridgeIdentity.newChildIndex()
			ctx.resolveChildIndex = childIndex
			local okPivots, pivotError = pcall(withSuppressed, suppressUndo, function()
				for _, change in ipairs(postCommitPropertyChanges) do
					assertCommitActive()
					local _, service = validatedChangeService(change, ctx)
					local instance = resolveInstance(change, ctx)
					if instance == nil or not instance:IsA("Model") then
						error(`WorldPivot target was not found: {pathKey(change.pathSegments)}`)
					end
					assertInstanceInService(instance, service)
					local okRead, current = readProperty(instance, "WorldPivot")
					local rawValue = change.properties.WorldPivot
					-- Compare serialized components before constructing another CFrame:
					-- Studio's constructor can flush an already-correct subnormal to zero.
					if
						okRead
						and type(rawValue) == "table"
						and rawValue._type == "CFrame"
						and BridgeValueEquality.exactValuesEqual(
							BridgeValueCodec.encodeComponents(current:GetComponents()),
							rawValue.components
						)
					then
						continue
					end
					local okDecode, value = decodePropertyValue(
						instance,
						"WorldPivot",
						change.properties.WorldPivot,
						ctx,
						change.service
					)
					if not okDecode then
						error(`Failed to decode WorldPivot: {value}`)
					end
					if not okRead or current ~= value then
						local okWrite, writeError = writePropertyForSync(instance, "WorldPivot", value, ctx)
						if not okWrite then
							error(
								`Failed to write WorldPivot for {pathKey(change.pathSegments)} on {instance:GetFullName()}: {writeError}`
							)
						end
						updated += 1
						table.clear(childIndex)
					end
				end
			end)
			ctx.resolveChildIndex = nil
			BridgeConnection.profileStep("postCommitProperties: pivots", pivotStarted, {
				instances = #postCommitPropertyChanges,
				calls = updated,
			})
			if not okPivots then
				error(pivotError, 0)
			end
		end
		session.commitPrepared = true
		if params.prepareOnly == true then
			-- Make staged native contents visible to the full-place serializer,
			-- but retain undo and the outside-edit journal until publication.
			return { ok = true, transactionId = transactionId, state = "prepared", committed = false }
		end
		-- Bind the equality cache to the verified transaction state. A callback
		-- during FinishRecording can edit Studio after commit; capturing afterward
		-- would mistake those newer values for the files that were just pushed.
		local verifiedPushProof, pushProofUnavailable = nil, nil
		local deferTerrainForHistory = session.terrainBaseline ~= nil
			and params.deferTerrainProof ~= true
			and ctx.finishPushProofTerrain ~= nil
		setTrackedOperationPhase(operation, "verifiedPushProof")
		if ctx.capturePushProof then
			verifiedPushProof, pushProofUnavailable =
				ctx.capturePushProof(params.deferTerrainProof == true or deferTerrainForHistory)
		end
		setTrackedOperationPhase(operation, "commitFenceValidation")
		assertCommitActive()
		TransactionState.drainJournal(session, ctx)
		if session.bulkExpectedProperties ~= nil then
			if ctx.setBulkExpectedProperties then
				ctx.setBulkExpectedProperties(nil)
			end
			session.bulkExpectedProperties = nil
		end
		session.bulkTrees = nil
		assertStudioUnchanged()
		if session.editedCreated then
			verifiedPushProof, pushProofUnavailable = nil, "Studio changed what this push made"
		end
		setTrackedOperationPhase(operation, "journal")
		local records = TransactionState.finishJournal(session, ctx)
		if #records > 0 then
			withSuppressed(suppressUndo, TransactionState.replayJournal, records, session.instanceReplacements, ctx)
		end
		assertCommitActive()
		setTrackedOperationPhase(operation, "history")
		assertCommitActive()
		for _, token in ipairs(session.nativeSettingTokens or {}) do
			cancelExpectedEvent(ctx, token)
		end
		session.nativeSettingTokens = nil
		for _, write in ipairs(session.nativeRootWrites or {}) do
			cancelExpectedEvent(ctx, write.token)
		end
		finishHistoryRecording(session.historyRecording)
		if deferTerrainForHistory and verifiedPushProof ~= nil then
			if not ctx.finishPushProofTerrain(verifiedPushProof) then
				verifiedPushProof = nil
				pushProofUnavailable = "Terrain proof unavailable after history finish"
			end
		end
		session.commitFence = true
		session.historyRecording = nil
		if session.nativeStats ~= nil then
			ctx.stats.requests += session.nativeStats.requests
			ctx.stats.lastMs = session.nativeStats.lastMs
			ctx.stats.lastAtUnix = os.time()
			ctx.stats.lastOk = true
			ctx.stats.instanceCreated += session.nativeStats.instanceCreated
			ctx.updateStatus()
		end
		session.changeJournal = nil
		local jumped = BridgeInstanceSwap.jumped(session.placements, function()
			local ids = {}
			for _, matches in pairs(ctx.matchedSettingsInstancesByService or {}) do
				for settingsId, instance in pairs(matches) do
					ids[instance] = settingsId
				end
			end
			return ids
		end)
		setTrackedOperationPhase(operation, "cleanup")
		return finishTerminalTransaction(session, "committed", {
			verifiedPushProof = verifiedPushProof,
			pushProofUnavailable = pushProofUnavailable,
			jumped = jumped,
		})
	end

	function api.commitTransaction(params: { [string]: any }): { [string]: any }
		local transactionId = tostring(params.transactionId or "")
		local activeSession = editorTransactions[transactionId]
		if type(activeSession) == "table" then
			if retireInvalidatedTransaction(activeSession) then return transactionOutcomeOrNotFound(transactionId) end
			assertTransactionLease(activeSession, true)
			if activeSession.pendingTerminal or activeSession.commitFence then return resumeTerminalTransaction(activeSession) end
		end
		local operation = beginTrackedOperation("editorCommit")
		if type(activeSession) == "table" then
			beginSessionOperation(activeSession)
		end
		local ok, result = xpcall(commitTransactionUnsafe, debug.traceback, params, operation)
		if type(activeSession) == "table" then
			endSessionOperation(editorTransactions, transactionId, activeSession)
		end
		finishTrackedOperation(operation)
		if ok then
			return result
		end
		local session = editorTransactions[transactionId]
		if type(session) == "table" then
			if session.commitFence then
				return finishTerminalTransaction(session, "committed", {
					commitWarning = tostring(result),
				})
			end
			if nativeWorkPending(session) then
				error(`{result}\nNative work is pending; rollback has not been attempted`, 0)
			end
			beginSessionOperation(session)
			local rollbackOk, rollbackResult = pcall(runWithStudioChangeSuppression, ctx, function()
				return TransactionState.rollbackSession(session, ctx)
			end)
			if not rollbackOk then
				session.rollbackFailed = tostring(rollbackResult)
			end
			endSessionOperation(editorTransactions, transactionId, session)
			if editorTransactions[transactionId] ~= session then
				error(result, 0)
			end
			if rollbackOk then
				finishTerminalTransaction(session, "rolledBack", { replacements = countEntries(rollbackResult) })
			else
				armSessionExpiry(editorTransactions, transactionId, session)
				error(`{result}\nEditor rollback also failed: {rollbackResult}`, 0)
			end
		end
		error(result, 0)
	end

	function api.rollbackTransaction(params: { [string]: any }): { [string]: any }
		local transactionId = tostring(params.transactionId or "")
		local session = editorTransactions[transactionId]
		if type(session) ~= "table" then
			return transactionOutcomeOrNotFound(transactionId)
		end
		if retireInvalidatedTransaction(session) then return transactionOutcomeOrNotFound(transactionId) end
		assertTransactionLease(session, true)
		if session.pendingTerminal or session.commitFence then return resumeTerminalTransaction(session) end
		if session.endNativeRead then
			session.endNativeRead()
		end
		if nativeWorkPending(session) then
			error("Native work is pending; rollback has not been attempted")
		end
		local operation = beginTrackedOperation("editorRollback")
		beginSessionOperation(session)
		local ok, replacements = pcall(runWithStudioChangeSuppression, ctx, function()
			return TransactionState.rollbackSession(session, ctx)
		end)
		if not ok then
			session.rollbackFailed = tostring(replacements)
		end
		endSessionOperation(editorTransactions, transactionId, session)
		finishTrackedOperation(operation)
		if editorTransactions[transactionId] ~= session then return transactionOutcomeOrNotFound(transactionId) end
		if not ok then
			recordCleanupFailure("direct rollback", replacements)
			armSessionExpiry(editorTransactions, transactionId, session)
			error(replacements, 0)
		end
		return finishTerminalTransaction(session, "rolledBack", { replacements = countEntries(replacements) })
	end

	function api.beginBinaryExport(params: { [string]: any }): { [string]: any }
		local profileStarted = os.clock()
		settleTransactions()
		pruneExpiredSessions(binaryExports)
		local operationCancellation = captureOperationCancellation()
		assertSessionOwnership(operationCancellation)
		local exportLeaseId = currentRequestLeaseId()
		for _, active in pairs(editorTransactions) do
			if active.pendingNativeRootWrites and active.invalidatedGeneration
				or active.nativeServiceImport and active.nativeServiceImport.invocationAuthorized and not active.nativeServiceImport.readerFinished then
				error(`{NATIVE_UNKNOWN_REASON} (transaction {active.transactionId})`)
			end
			if active.rollbackFailed ~= nil then
				error(`An earlier editor transaction could not be rolled back: {active.rollbackFailed}`)
			end
			if active.mutated == true and not active.commitPrepared or active.leaseId ~= exportLeaseId then
				error("Another editor transaction is already active; wait for its current operation to finish")
			end
		end
		local exportId = tostring(params.exportId or "")
		local partitioned = params.partitioned == true
		local metadataOnly = params.metadataOnly == true
		local nativeCapture = params.nativeCapture == true
		if nativeCapture and (not partitioned or metadataOnly) then
			error("Native capture requires a partitioned full export")
		end
		if exportId == "" then
			error("Invalid native export id")
		end
		for key, previous in pairs(binaryExports) do
			binaryExports[key] = nil
			if type(previous) == "table" and type(previous.onExpire) == "function" then
				local okExpire, expireError = pcall(previous.onExpire)
				if not okExpire then
					recordCleanupFailure("native export cleanup", expireError)
				end
			end
		end
		local serviceNames = {}
		for serviceName, allowed in pairs(ctx.allowedServices) do
			if allowed then
				serviceNames[#serviceNames + 1] = serviceName
			end
		end
		table.sort(serviceNames)
		if params.serviceFilter ~= nil then
			local filterIsArray, filterCount = denseArrayLength(params.serviceFilter)
			if not filterIsArray or filterCount < 1 then
				error("Invalid native export service filter")
			end
			local allowedByName = {}
			for _, serviceName in ipairs(serviceNames) do
				allowedByName[serviceName] = true
			end
			local filteredNames = table.create(filterCount)
			local included = {}
			for index, rawServiceName in ipairs(params.serviceFilter) do
				local serviceName = tostring(rawServiceName)
				if not allowedByName[serviceName] or included[serviceName] then
					error("Invalid native export service filter")
				end
				included[serviceName] = true
				filteredNames[index] = serviceName
			end
			serviceNames = filteredNames
		end
		if partitioned and type(params.serviceOrder) == "table" then
			local allowedByName = {}
			for _, serviceName in ipairs(serviceNames) do
				allowedByName[serviceName] = true
			end
			local orderedNames = {}
			local included = {}
			for _, rawServiceName in ipairs(params.serviceOrder) do
				local serviceName = tostring(rawServiceName)
				if allowedByName[serviceName] and not included[serviceName] then
					included[serviceName] = true
					orderedNames[#orderedNames + 1] = serviceName
				end
			end
			for _, serviceName in ipairs(serviceNames) do
				if not included[serviceName] then
					orderedNames[#orderedNames + 1] = serviceName
				end
			end
			serviceNames = orderedNames
		end
		local roots = {}
		local markers = {}
		local groups = {}
		local groupByService = {}
		local rootsByService = {}
		for _, serviceName in ipairs(serviceNames) do
			assertSessionOwnership(operationCancellation)
			local service = game:GetService(serviceName)
			local marker = NativeSerialization.snapshotMarker(serviceName, service)
			markers[#markers + 1] = marker
			local children = if params.chosen
				then NativeSerialization.chosenRoots(params.chosen[serviceName])
				else service:GetChildren()
			local groupRoots = table.create(#children + 1)
			groupRoots[1] = marker
			for _, child in ipairs(children) do
				if ctx.includeExportInstance(serviceName, child) then
					groupRoots[#groupRoots + 1] = child
				end
			end
			rootsByService[serviceName] = groupRoots
			if not partitioned then
				for _, root in ipairs(groupRoots) do
					roots[#roots + 1] = root
				end
			end
			local group = {
				service = serviceName,
				targetPath = { serviceName },
				count = #groupRoots - 1,
			}
			groups[#groups + 1] = group
			groupByService[serviceName] = group
		end
		local session: { [string]: any } = {
			leaseId = currentRequestLeaseId(),
			groups = groups,
			serviceNames = serviceNames,
			nativeStates = {},
			partitioned = partitioned,
			chosen = params.chosen ~= nil,
			status = "pending",
			payloads = {},
			payloadHashes = {},
			payloadSizes = {},
			payloadErrors = {},
			cachedPayloadProofs = {},
			binaryBatchPayloads = {},
			payloadReadyEvent = Instance.new("BindableEvent"),
			serializationJobs = {},
			serializationBatches = {},
			payloadKeys = {},
			partsByService = {},
			originalNonArchivableInstances = {},
			snapshotRoots = table.clone(markers),
			activeSerializations = 0,
			activeInstances = 0,
			nonArchivableByService = {},
			serializationScheduleReady = not partitioned,
			pendingPayloads = if partitioned then 0 else 1,
			updatedAt = os.clock(),
			ctx = ctx,
		}
		local captureIgnoredProperties = { archivable = not nativeCapture }
		BridgeConnection.profileStep("export service selection and roots", profileStarted, { services = #serviceNames })
		profileStarted = os.clock()
		if not metadataOnly then
			local guardedServices = table.create(#serviceNames)
			for index, serviceName in ipairs(serviceNames) do
				guardedServices[index] = {
					serviceName = serviceName,
					service = game:GetService(serviceName),
				}
			end
			session.nativeGuard = ReferenceOverlay.beginNativeGuard(
				guardedServices, true, captureIgnoredProperties, ctx.attributeObservation,
				nativeCapture and params.nativeAttributeGuard == true)
		end
		session.cleanupSnapshot = function()
			if session.activeSerializations > 0 then
				session.snapshotCleanupPending = true
				return
			end
			session.snapshotCleanupPending = false
			table.clear(session.snapshotRoots)
		end
		BridgeConnection.profileStep("export observation guard", profileStarted)
		session.onExpire = function()
			if session.released then
				return
			end
			session.cancelled = true
			session.released = true
			session.serializationScheduleReady = true
			session.payloadReadyEvent:Fire()
			ReferenceOverlay.finishNativeGuard(session.nativeGuard)
			session.nativeGuard = nil
			session.cleanupSnapshot()
			table.clear(session.nativeStates)
			table.clear(session.binaryBatchPayloads)
			session.payloadReadyEvent:Destroy()
		end
		binaryExports[exportId] = session
		armSessionExpiry(binaryExports, exportId, session)
		local beginOk, beginResult = xpcall(function()
			if not metadataOnly then
				local documentsStarted = os.clock()
				local scriptSourcesByInstance = {}
				for _, entry in ipairs(ScriptDocumentState.capture(serviceNames)) do
					scriptSourcesByInstance[entry.instance] = entry.source
				end
				BridgeConnection.profileStep("export open script documents", documentsStarted)
				assertSessionOwnership(operationCancellation)
				local serializerWorkerCount = if partitioned and not nativeCapture
					then math.clamp(math.floor(tonumber(params.serializationWorkers) or #groups), 1, #groups)
					else 0
				if partitioned and not nativeCapture then
					session.firstUnscheduledSerializationGroup = serializerWorkerCount + 1
					session.serializerWorkerCount = serializerWorkerCount
					NativeSerialization.startWorkers(session, serializerWorkerCount)
				end
				local pause = BridgeParallel.newWorkBudget(0.1)
				for serviceIndex, serviceName in ipairs(serviceNames) do
					assertSessionOwnership(operationCancellation)
					local serviceStarted = os.clock()
					local state = ctx.prepareNativeState(serviceName, scriptSourcesByInstance,
						if session.chosen then rootsByService[serviceName] else nil)
					BridgeConnection.profileStep(`{serviceName}: enumerate native state`, serviceStarted, { instances = #state.instances })
					serviceStarted = os.clock()
					pause()
					-- ItemChanged does not cover every attribute edit. Subscribe to
					-- the already enumerated graph before its serializer can start.
					ReferenceOverlay.watchNativeDescendantAttributes(session.nativeGuard, serviceName, state.instances)
					session.nativeStates[serviceName] = state
					session.nonArchivableByService[serviceName] = state.nonArchivableInstances
					local group = groupByService[serviceName]
					if not nativeCapture then
						NativeSerialization.prepareRoots(session, group, rootsByService[serviceName], state, pause)
					end
					local values = ctx.readRootProperties(serviceName, state)
					if type(values) == "table" and next(values) then
						group.rootProperties = values
					end
					if partitioned and serviceIndex <= serializerWorkerCount then
						NativeSerialization.appendServiceJobs(session, serviceName, rootsByService[serviceName], #state.instances)
					end
					BridgeConnection.profileStep(`{serviceName}: attributes, identities and root properties`, serviceStarted)
				end
				if nativeCapture then
					session.serializationScheduleReady = true
					session.status = "ready"
				end
				ReferenceOverlay.assertNativeGuard(session.nativeGuard)
				if not partitioned then
					table.clear(roots)
					for _, serviceName in ipairs(serviceNames) do
						for _, root in ipairs(rootsByService[serviceName]) do
							roots[#roots + 1] = root
						end
					end
					local job = {
						roots = roots,
						instanceCount = 0,
						nonArchivableInstances = NativeSerialization.nonArchivableInstances(session, serviceNames),
					}
					for _, instance in ipairs(job.nonArchivableInstances) do
						session.originalNonArchivableInstances[instance] = true
					end
					task.spawn(NativeSerialization.runJob, session, job)
				end
			else
				session.pendingPayloads = 0
				session.serializationScheduleReady = true
				session.status = "ready"
			end
			local propertySchemaByClass = {}
			local schemaStarted = os.clock()
			local enumValueNamesByType = {}
			for _, serviceName in ipairs(serviceNames) do
				assertSessionOwnership(operationCancellation)
				local state = session.nativeStates[serviceName]
				if state == nil then
					state = ctx.getState(serviceName)
					session.nativeStates[serviceName] = state
				end
				state.originalNonArchivableInstances = session.originalNonArchivableInstances
				local instances = state.instances or {}
				local group = groupByService[serviceName]
				if group.rootProperties == nil then
					local values = ctx.readRootProperties(serviceName, state)
					if type(values) == "table" and next(values) then
						group.rootProperties = values
					end
				end
				group.instanceCount = #instances
				group.scriptCount = #(state.scriptObjects or {})
				group.classNames = state.classNames or {}
				group.nonArchivableIndices = state.nativeNonArchivableIndices or {}
				for _, className in ipairs(state.classNames or {}) do
					if propertySchemaByClass[className] == nil then
						local schema = ctx.getPropertySchema(className)
						propertySchemaByClass[className] = schema
						for _, entry in ipairs(schema) do
							local enumType = entry[3]
							if type(enumType) == "string" and enumValueNamesByType[enumType] == nil then
								local names = ctx.getEnumValueNames(enumType)
								if type(names) == "table" then
									enumValueNamesByType[enumType] = names
								end
							end
						end
					end
				end
			end
			BridgeConnection.profileStep("export class schemas and serialization schedule", schemaStarted)
			if partitioned and not nativeCapture then
				NativeSerialization.finishSchedule(
					session,
					groups,
					rootsByService,
					session.firstUnscheduledSerializationGroup
				)
			end
			return {
				ok = true,
				exportId = exportId,
				groups = groups,
				serializationBatches = session.serializationBatches,
				propertySchemaByClass = propertySchemaByClass,
				enumValueNamesByType = enumValueNamesByType,
				pending = session.status == "pending",
				nativeCapture = nativeCapture,
				supported = true,
			}
		end, debug.traceback)
		if not beginOk then
			binaryExports[exportId] = nil
			session.onExpire()
			error(beginResult, 0)
		end
		return beginResult
	end

	function api.getBinaryExportState(exportId: string, serviceName: string): any
		local session = binaryExports[exportId]
		if type(session) ~= "table" then
			error("Native export session was not found")
		end
		local requestLeaseId = currentRequestLeaseId()
		if session.leaseId ~= nil and requestLeaseId ~= nil and session.leaseId ~= requestLeaseId then
			error("Native export belongs to another request lease")
		end
		assertRequestLeaseActive(session.leaseId)
		local state = session.nativeStates and session.nativeStates[serviceName]
		if state == nil then
			error("Native export service state was not found")
		end
		ReferenceOverlay.assertNativeGuard(session.nativeGuard)
		return state
	end

	function api.validateBinaryExportState(exportId: string, serviceName: string)
		api.getBinaryExportState(exportId, serviceName)
	end

	local function binaryExportSession(params: { [string]: any }, requirePartitioned: boolean?): (string, string, any)
		pruneExpiredSessions(binaryExports)
		local exportId = tostring(params.exportId or "")
		local session = binaryExports[exportId]
		if type(session) ~= "table" or requirePartitioned and not session.partitioned then
			error(
				if requirePartitioned
					then "Partitioned native export session was not found"
					else "Native export session was not found"
			)
		end
		local requestLeaseId = currentRequestLeaseId()
		if session.leaseId ~= nil and requestLeaseId ~= nil and session.leaseId ~= requestLeaseId then
			error("Native export belongs to another request lease")
		end
		assertRequestLeaseActive(session.leaseId)
		armSessionExpiry(binaryExports, exportId, session)
		return exportId, tostring(params.service or ""), session
	end

	function api.awaitBinaryExport(params: { [string]: any }): { [string]: any }
		local exportId, serviceName, session = binaryExportSession(params)
		return runSessionOperation(binaryExports, exportId, session, function()
			local timeoutSeconds = math.clamp(tonumber(params.timeoutSeconds) or 30, 1, 120)
			local deadline = os.clock() + timeoutSeconds
			local partitionedService = session.partitioned and serviceName ~= ""
			if partitionedService and not session.payloadKeys[serviceName] then
				error("Native export service was not found")
			end
			local timeoutThread = task.delay(timeoutSeconds, function()
				if binaryExports[exportId] == session then
					session.payloadReadyEvent:Fire()
				end
			end)
			if partitionedService then
				while
					session.payloads[serviceName] == nil
					and session.cachedPayloadProofs[serviceName] == nil
					and session.payloadErrors[serviceName] == nil
					and not session.cancelled
					and os.clock() < deadline
				do
					session.payloadReadyEvent.Event:Wait()
				end
			else
				while session.status == "pending" and not session.cancelled and os.clock() < deadline do
					session.payloadReadyEvent.Event:Wait()
				end
			end
			if coroutine.status(timeoutThread) ~= "dead" then
				task.cancel(timeoutThread)
			end
			if session.cancelled then
				error("Native export was cancelled")
			end
			if
				(
					partitionedService
						and session.payloads[serviceName] == nil
						and session.cachedPayloadProofs[serviceName] == nil
						and session.payloadErrors[serviceName] == nil
				) or (not partitionedService and session.status == "pending")
			then
				error("Native export serialization timed out")
			end
			if partitionedService then
				local payloadError = session.payloadErrors[serviceName]
				if payloadError then
					error(payloadError, 0)
				end
				local payload = session.payloads[serviceName]
				return {
					ok = true,
					exportId = exportId,
					service = serviceName,
					totalBytes = if payload then buffer.len(payload) else session.payloadSizes[serviceName],
				}
			end
			if session.status ~= "ready" then
				error(session.error or "Native export serialization failed", 0)
			end
			return {
				ok = true,
				exportId = exportId,
				totalBytes = session.totalBytes,
			}
		end)
	end

	function api.readBinaryExport(params: { [string]: any }): { [string]: any }
		local exportId, serviceName, session = binaryExportSession(params)
		return runSessionOperation(binaryExports, exportId, session, function()
			local cached = if session.partitioned then session.cachedPayloadProofs[serviceName] else nil
			if cached ~= nil then
				if not NativeSerialization.proofMatches(session, cached.proof) then
					nativePayloadProofs[serviceName] = nil
					error("Studio changed the place during native export; retry the sync")
				end
				if
					params.rawBase64 == true
					and params.supportsPayloadCache == true
					and cached.proof.payloadHash == tostring(params.knownPayloadHash or "")
				then
					return {
						start = 1,
						nextStart = 1,
						total = cached.proof.totalBytes,
						chunk = "",
						pluginEncodeMs = 0,
						serializationComplete = session.status == "ready",
						payloadHash = cached.proof.payloadHash,
						payloadCacheHit = true,
					}
				end
				NativeSerialization.materializeCachedPayload(session, serviceName)
			end
			if params.waitForReady == true then
				api.awaitBinaryExport(params)
			end
			local payload = session.payload
			local totalBytes = session.totalBytes
			if session.partitioned then
				if serviceName == "" then
					error("Native export service is required")
				end
				local payloadError = session.payloadErrors[serviceName]
				if payloadError then
					error(payloadError, 0)
				end
				payload = session.payloads[serviceName]
				totalBytes = if payload then buffer.len(payload) else nil
			end
			if not payload or not totalBytes then
				error("Native export serialization is not ready")
			end
			local offset, length = binaryReadRange(params, totalBytes, "Native export")
			local payloadHash = if session.partitioned then session.payloadHashes[serviceName] else session.payloadHash
			if
				params.rawBase64 == true
				and params.supportsPayloadCache == true
				and offset == 0
				and payloadHash ~= nil
				and payloadHash == tostring(params.knownPayloadHash or "")
			then
				return encodeBinaryChunk(
					payload,
					0,
					totalBytes,
					totalBytes,
					session.status == "ready",
					payloadHash,
					payloadHash,
					true
				)
			end
			local chunk = if offset == 0 and length == totalBytes then payload else buffer.create(length)
			if chunk ~= payload then
				buffer.copy(chunk, 0, payload, offset, length)
			end
			if params.rawBase64 == true then
				return encodeBinaryChunk(
					chunk,
					offset,
					length,
					totalBytes,
					session.status == "ready",
					payloadHash,
					tostring(params.knownPayloadHash or ""),
					params.supportsPayloadCache == true
				)
			end
			return {
				ok = true,
				offset = offset,
				length = length,
				data = chunk,
			}
		end)
	end

	local function validatedBinaryExportBatchServices(params: { [string]: any }, session: { [string]: any }): { string }
		local denseServices, serviceCount = denseArrayLength(params.services)
		if not denseServices or serviceCount < 2 or serviceCount > #session.serviceNames then
			error("Invalid native export batch services")
		end
		local serviceNames = table.create(serviceCount)
		local included = {}
		for index, rawServiceName in ipairs(params.services) do
			local serviceName = tostring(rawServiceName)
			if serviceName == "" or included[serviceName] or session.nativeStates[serviceName] == nil then
				error("Invalid native export batch service")
			end
			included[serviceName] = true
			serviceNames[index] = serviceName
		end
		return serviceNames
	end

	local function binaryExportBatchPending(session: { [string]: any }, serviceNames: { string }): boolean
		for _, serviceName in ipairs(serviceNames) do
			if session.payloads[serviceName] == nil and session.payloadErrors[serviceName] == nil then
				return true
			end
		end
		return false
	end

	local function awaitBinaryExportBatchPayloads(
		exportId: string,
		session: { [string]: any },
		serviceNames: { string },
		timeoutSeconds: number
	)
		local deadline = os.clock() + timeoutSeconds
		local timeoutThread = task.delay(timeoutSeconds, function()
			if binaryExports[exportId] == session then
				session.payloadReadyEvent:Fire()
			end
		end)
		while not session.cancelled and os.clock() < deadline and binaryExportBatchPending(session, serviceNames) do
			session.payloadReadyEvent.Event:Wait()
		end
		if coroutine.status(timeoutThread) ~= "dead" then
			task.cancel(timeoutThread)
		end
		if session.cancelled then
			error("Native export was cancelled")
		end
	end

	local function buildBinaryExportBatch(session: { [string]: any }, serviceNames: { string }): { [string]: any }
		local lengths = table.create(#serviceNames)
		local batchedServices = table.create(#serviceNames)
		local payloadBytes = 0
		local batchCount = 0
		for _, serviceName in ipairs(serviceNames) do
			local payloadError = session.payloadErrors[serviceName]
			if payloadError then
				error(payloadError, 0)
			end
			local payload = session.payloads[serviceName]
			if payload == nil then
				error("Native export serialization timed out")
			end
			local payloadLength = buffer.len(payload)
			local nextCount = batchCount + 1
			local nextTotal = 4 + nextCount * 4 + payloadBytes + payloadLength
			if batchCount > 0 and nextTotal > 67108864 then
				break
			end
			batchCount = nextCount
			payloadBytes += payloadLength
			lengths[batchCount] = payloadLength
			batchedServices[batchCount] = serviceName
		end
		local header = buffer.create(4 + batchCount * 4)
		buffer.writeu32(header, 0, batchCount)
		for index, payloadLength in ipairs(lengths) do
			buffer.writeu32(header, 4 + (index - 1) * 4, payloadLength)
		end
		return {
			header = header,
			lengths = lengths,
			services = batchedServices,
			totalBytes = buffer.len(header) + payloadBytes,
		}
	end

	local function binaryExportBatch(
		exportId: string,
		session: { [string]: any },
		serviceNames: { string },
		timeoutSeconds: number
	): { [string]: any }
		for _, serviceName in ipairs(serviceNames) do
			NativeSerialization.materializeCachedPayload(session, serviceName)
		end
		local cacheKey = table.concat(serviceNames, PATH_SEPARATOR)
		local batch = session.binaryBatchPayloads[cacheKey]
		if batch ~= nil then
			return batch
		end
		awaitBinaryExportBatchPayloads(exportId, session, serviceNames, timeoutSeconds)
		batch = session.binaryBatchPayloads[cacheKey]
		if batch == nil then
			batch = buildBinaryExportBatch(session, serviceNames)
			session.binaryBatchPayloads[cacheKey] = batch
		end
		return batch
	end

	local function readBinaryExportBatchChunk(
		session: { [string]: any },
		batch: { [string]: any },
		offset: number,
		length: number
	): buffer
		local chunk = buffer.create(length)
		local chunkOffset = 0
		local logicalOffset = offset
		local remaining = length
		local headerLength = buffer.len(batch.header)
		if logicalOffset < headerLength then
			local copyLength = math.min(remaining, headerLength - logicalOffset)
			buffer.copy(chunk, chunkOffset, batch.header, logicalOffset, copyLength)
			chunkOffset += copyLength
			logicalOffset += copyLength
			remaining -= copyLength
		end
		if remaining > 0 then
			local payloadOffset = logicalOffset - headerLength
			for index, serviceName in ipairs(batch.services) do
				local payloadLength = batch.lengths[index]
				if payloadOffset >= payloadLength then
					payloadOffset -= payloadLength
				else
					local copyLength = math.min(remaining, payloadLength - payloadOffset)
					buffer.copy(chunk, chunkOffset, session.payloads[serviceName], payloadOffset, copyLength)
					chunkOffset += copyLength
					remaining -= copyLength
					payloadOffset = 0
					if remaining == 0 then
						break
					end
				end
			end
		end
		if remaining ~= 0 then
			error("Native export batch payload is incomplete")
		end
		return chunk
	end

	function api.readBinaryExportBatch(params: { [string]: any }): { [string]: any }
		local exportId, _, session = binaryExportSession(params, true)
		return runSessionOperation(binaryExports, exportId, session, function()
			local serviceNames = validatedBinaryExportBatchServices(params, session)
			local timeoutSeconds = math.clamp(tonumber(params.timeoutSeconds) or 30, 1, 120)
			local batch = binaryExportBatch(exportId, session, serviceNames, timeoutSeconds)
			local totalBytes = batch.totalBytes
			local offset, length = binaryReadRange(params, totalBytes, "Native export batch")
			local chunk = readBinaryExportBatchChunk(session, batch, offset, length)
			session.updatedAt = os.clock()
			return encodeBinaryChunk(chunk, offset, length, totalBytes, session.status == "ready")
		end)
	end

	function api.finishBinaryExport(params: { [string]: any }): { [string]: any }
		local exportId = tostring(params.exportId or "")
		local session = binaryExports[exportId]
		local found = session ~= nil
		if type(session) == "table" then
			if session.leaseId ~= nil and session.leaseId ~= currentRequestLeaseId() then
				error("Native export belongs to another request lease")
			end
			local changedService = if session.nativeGuard then ReferenceOverlay.changedNativeService(session.nativeGuard) else nil
			if params.nativeAttributeGuardFailed == true then
				for _, group in ipairs(session.groups) do
					NativeSerialization.invalidateProofs(group.service)
				end
			end
			session.cancelled = true
			session.payloadReadyEvent:Fire()
			expireSession(binaryExports, exportId, session)
			if changedService ~= nil then
				NativeSerialization.invalidateProofs(changedService)
				error(`Studio changed {changedService} during native export; retry the sync`)
			end
		end
		return { ok = true, found = found }
	end

	local function validatedBinaryImportSize(params: { [string]: any }): (string, number, number)
		local importId = tostring(params.importId or "")
		local totalBytes = tonumber(params.totalBytes)
		if importId == "" or not totalBytes or totalBytes < 1 or totalBytes % 1 ~= 0 then
			error("Invalid native import size")
		end
		local totalChunks = tonumber(params.totalChunks)
		if
			not totalChunks
			or totalChunks ~= math.ceil(totalBytes / BINARY_IMPORT_CHUNK_BYTES)
			or totalChunks < 1
			or totalChunks > 4096
			or totalChunks % 1 ~= 0
		then
			error("Invalid native import chunk count")
		end
		return importId, totalBytes, totalChunks
	end

	local function validatedBinaryImportInstanceCount(params: { [string]: any }): number
		local instanceCount = tonumber(params.instanceCount)
		if not instanceCount or instanceCount ~= instanceCount or instanceCount < 0 or instanceCount % 1 ~= 0 then
			error("Invalid native import instance count")
		end
		return instanceCount
	end

	local function assertBinaryImportCapacity(importId: string)
		if completedBinaryImports[importId] ~= nil then
			error("Native import id was already completed")
		end
		if binaryImports[importId] == nil and countEntries(binaryImports) >= MAX_BINARY_IMPORT_SESSIONS then
			error("Too many active native import sessions")
		end
	end

	local function validatedNativeImportTarget(
		rawGroup: { [string]: any }
	): (string, Instance, Instance, { string }, number)
		local serviceName, service = validatedChangeService({ service = rawGroup.service }, ctx)
		local targetPath = rawGroup.targetPath
		local targetPathIsArray, targetPathLength = denseArrayLength(targetPath)
		if
			not targetPathIsArray
			or targetPathLength < 1
			or targetPath[1] ~= serviceName
		then
			error("Invalid native import target path")
		end
		local target = service
		if targetPathLength > 1 then
			target = matchedSettingsInstance(serviceName, rawGroup.targetSettingsId, ctx)
				or resolvePathSegments(targetPath, nil, rawGroup.targetOrdinals)
			if target == nil then
				error("Native import target was not found")
			end
		end
		return serviceName, service, target, targetPath, targetPathLength
	end

	local function validateNativeImportChildPath(
		descriptor: { [string]: any },
		targetPath: { string },
		targetPathLength: number,
		lengthError: string,
		outsideError: string
	)
		if #descriptor.pathSegments ~= targetPathLength + 1 or #descriptor.pathOrdinals ~= #descriptor.pathSegments then
			error(lengthError)
		end
		for index = 1, targetPathLength do
			if descriptor.pathSegments[index] ~= targetPath[index] then
				error(outsideError)
			end
		end
	end

	local function validatedNativeImportRootPaths(
		rawGroup: { [string]: any },
		serviceName: string,
		targetPath: { string },
		targetPathLength: number,
		count: number
	): { any }
		local rootPathsAreArray, rootPathCount = denseArrayLength(rawGroup.rootPaths)
		if not rootPathsAreArray or rootPathCount ~= count then
			error("Invalid native import root paths")
		end
		local rootPaths = table.create(count)
		local rootPathKeys = {}
		for rootIndex, descriptor in ipairs(rawGroup.rootPaths) do
			validateObjectTable(descriptor, "Native import root path")
			validateMutationPath(descriptor, serviceName, `Native import root path {rootIndex}`, ctx)
			validateNativeImportChildPath(
				descriptor,
				targetPath,
				targetPathLength,
				"Native import root path has an invalid length",
				"Native import root path is outside its target"
			)
			local key = pathCacheKey(descriptor.pathSegments, descriptor.pathOrdinals)
			if rootPathKeys[key] then
				error("Duplicate native import root path")
			end
			rootPathKeys[key] = true
			rootPaths[rootIndex] = {
				pathSegments = table.clone(descriptor.pathSegments),
				pathOrdinals = table.clone(descriptor.pathOrdinals),
			}
		end
		return rootPaths
	end

	local function validatedNativeImportRetainedRoots(
		rawGroup: { [string]: any },
		serviceName: string,
		targetPath: { string },
		targetPathLength: number,
		count: number
	): { any }
		if rawGroup.retainedRoots == nil then
			return {}
		end
		local retainedAreArray, retainedCount = denseArrayLength(rawGroup.retainedRoots)
		if not retainedAreArray or retainedCount > count then
			error("Invalid native import retained roots")
		end
		local retainedRoots = table.create(retainedCount)
		local retainedPayloadIndexes = {}
		for retainedIndex, descriptor in ipairs(rawGroup.retainedRoots) do
			validateObjectTable(descriptor, "Native import retained root")
			validateMutationPath(descriptor, serviceName, `Native import retained root {retainedIndex}`, ctx)
			validateNativeImportChildPath(
				descriptor,
				targetPath,
				targetPathLength,
				"Native import retained root has an invalid path",
				"Native import retained root is outside its target"
			)
			local className = descriptor.className
			local payloadIndex = tonumber(descriptor.payloadIndex)
			local retainedInstanceCount = tonumber(descriptor.instanceCount)
			if
				type(className) ~= "string"
				or className == ""
				or not payloadIndex
				or payloadIndex < 1
				or payloadIndex > count
				or payloadIndex % 1 ~= 0
				or retainedPayloadIndexes[payloadIndex]
				or not retainedInstanceCount
				or retainedInstanceCount < 1
				or retainedInstanceCount % 1 ~= 0
			then
				error("Native import retained root is invalid")
			end
			retainedPayloadIndexes[payloadIndex] = true
			retainedRoots[retainedIndex] = {
				pathSegments = table.clone(descriptor.pathSegments),
				pathOrdinals = table.clone(descriptor.pathOrdinals),
				className = className,
				payloadIndex = payloadIndex,
				instanceCount = retainedInstanceCount,
				payloadOmitted = descriptor.payloadOmitted == true,
			}
		end
		return retainedRoots
	end

	local function validatedNativeImportGroup(
		rawGroup: { [string]: any },
		payloadRootNames: { [string]: boolean },
		wholeServices: boolean?,
		budget: (((number) -> ())?) -> boolean
	): { [string]: any }
		validateObjectTable(rawGroup, "Native import group")
		local serviceName, service, target, targetPath, targetPathLength = validatedNativeImportTarget(rawGroup)
		local count = tonumber(rawGroup.count)
		if not count or count < 0 or count % 1 ~= 0 then
			error("Invalid native import service count")
		end
		local rootPaths = validatedNativeImportRootPaths(rawGroup, serviceName, targetPath, targetPathLength, count)
		local rootSettingsIds = rawGroup.rootSettingsIds
		local instanceIdentities = validatedImportIdentities(rawGroup.instanceIdentities, count, budget)
		if rootSettingsIds ~= nil then
			local isArray, idCount = denseArrayLength(rootSettingsIds)
			if not isArray or idCount ~= #rootPaths then
				error("Native import root settings ids must match the root paths")
			end
			for _, settingsId in ipairs(rootSettingsIds) do
				if type(settingsId) ~= "string" then
					error("Native import root settings ids must be strings")
				end
			end
		end
		local additive = rawGroup.additive
		if additive ~= nil and type(additive) ~= "boolean" then
			error("Native import additive flag must be a boolean")
		end
		local viewportCamera = rawGroup.viewportCamera
		if viewportCamera ~= nil then
			validateObjectTable(viewportCamera, "Native import viewport")
			validateMutationPath(viewportCamera, serviceName, "Native import viewport", ctx)
			if serviceName ~= "Workspace" or targetPathLength ~= 1
				or #viewportCamera.pathSegments < 2
			then
				error("Native import viewport must be inside Workspace")
			end
		end
		local payloadRootName = rawGroup.payloadRootName
		if type(payloadRootName) ~= "string" or (not wholeServices and payloadRootName == "") then
			error("Invalid native import payload root")
		end
		if not wholeServices and payloadRootNames[payloadRootName] then
			error("Duplicate native import payload root")
		end
		payloadRootNames[payloadRootName] = true
		local retainedRoots =
			validatedNativeImportRetainedRoots(rawGroup, serviceName, targetPath, targetPathLength, count)
		local packageRoots = validatedPackageDescriptors(
			rawGroup.packageRoots,
			"native import package root",
			serviceName,
			targetPath,
			count,
			ctx
		)
		local changeGeneration = tonumber(rawGroup.changeGeneration)
		local expectedStructure = rawGroup.expectedStructure
		if expectedStructure ~= nil then
			validateObjectTable(expectedStructure, "Native payload structure")
			if not denseArrayLength(expectedStructure.strings) or type(expectedStructure.nodes) ~= "string" then
				error("Native payload structure is invalid")
			end
			for _, value in ipairs(expectedStructure.strings) do
				if type(value) ~= "string" then
					error("Native payload structure names must be strings")
				end
			end
			local nodes = EncodingService:Base64Decode(buffer.fromstring(expectedStructure.nodes))
			if buffer.len(nodes) == 0 or buffer.len(nodes) % 12 ~= 0 then
				error("Native payload structure is truncated")
			end
			expectedStructure = { strings = expectedStructure.strings, nodes = nodes }
		end
		if additive and (count == 0 or viewportCamera ~= nil or #retainedRoots > 0 or #packageRoots > 0) then
			error("Additive native import requires new roots without replacement roots")
		end
		if
			(additive or #retainedRoots > 0 or #packageRoots > 0)
			and (not changeGeneration or changeGeneration < 0 or changeGeneration % 1 ~= 0)
		then
			error("Native import retained roots require a Studio change generation")
		end
		return {
			serviceName = serviceName,
			additive = additive,
			service = service,
			target = target,
			targetPath = table.clone(targetPath),
			targetOrdinals = rawGroup.targetOrdinals,
			count = count,
			payloadRootName = payloadRootName,
			rootPaths = rootPaths,
			rootSettingsIds = rootSettingsIds,
			instanceIdentities = instanceIdentities,
			viewportCamera = viewportCamera,
			retainedRoots = retainedRoots,
			packageRoots = packageRoots,
			changeGeneration = changeGeneration,
			expectedStructure = expectedStructure,
		}
	end

	local function validatedNativeImportGroups(rawGroups: any, wholeServices: boolean?): { any }
		local groupsAreArray, groupCount = denseArrayLength(rawGroups)
		if not groupsAreArray or groupCount == 0 then
			error("Native import groups must be an array")
		end
		local groups = table.create(groupCount)
		local payloadRootNames, budget = {}, BridgeParallel.newRequestBudget()
		for index, rawGroup in ipairs(rawGroups) do
			groups[index] = validatedNativeImportGroup(rawGroup, payloadRootNames, wholeServices, budget)
		end
		return groups
	end

	local function prepareNativeServiceTargets(raw: any, groups: { any }, transaction, instanceCount: number): ({ [string]: any }, { [string]: any })
		validateObjectTable(raw, "Native service replacement")
		local bindingsAreArray, bindingCount = denseArrayLength(raw.bindings)
		if not bindingsAreArray or bindingCount > instanceCount then
			error("Invalid native service bindings")
		end
		local classesAreArray, classTotal = denseArrayLength(raw.classes)
		if not classesAreArray or classTotal > 4096 then
			error("Invalid native service classes")
		end
		local classes, classesByName, factoryCount = {}, {}, 0
		local untaggedClasses = {}
		for index, class in ipairs(raw.classes) do
			validateObjectTable(class, "Native service class")
			if type(class.name) ~= "string" or #class.name == 0 or #class.name > 255
				or classesByName[class.name] ~= nil or type(class.count) ~= "number"
				or class.count < 1 or class.count % 1 ~= 0
			then
				error("Invalid native service class count")
			end
			factoryCount += class.count
			if factoryCount > instanceCount then
				error("Native service classes exceed the payload size")
			end
			local entry = { name = class.name, count = class.count, used = buffer.create(math.ceil(class.count / 8)) }
			classes[index] = entry
			classesByName[class.name] = entry
			untaggedClasses[class.name] = class.tagsAbsent == true
		end
		local aliasesAreArray, aliasCount = denseArrayLength(raw.aliases or {})
		if not aliasesAreArray or aliasCount + bindingCount > factoryCount then
			error("Invalid native batch anchors")
		end
		local containers, outgoing, bound, boundPaths, additiveTargets = {}, {}, {}, {}, {}
		local targets = { containers = {}, outgoing = {}, bindings = {} }
		local paths = BridgeIdentity.newPathSnapshot()
		local function describe(instance: Instance)
			local segments, ordinals = BridgeIdentity.getRefPathParts(instance, paths)
			if segments == nil then
				error("Native service target left the place")
			end
			return {
				pathSegments = segments, pathOrdinals = ordinals,
				className = instance.ClassName, debugId = BridgeIdentity.getDebugId(instance),
			}
		end
		for _, group in ipairs(groups) do
			if #group.retainedRoots > 0 or #group.packageRoots > 0
				or not table.find(transaction.serviceNames, group.serviceName)
				or not group.additive and not transaction.nativeImportServices[group.serviceName]
			then
				error("Native service replacement does not match the editor transaction")
			end
			if containers[group.target] then
				error("Duplicate native service replacement target")
			end
			if ctx.studioChangeGeneration(group.serviceName) ~= group.changeGeneration then
				error(`Studio changed {group.serviceName} after native import planning; retry the sync`)
			end
			containers[group.target] = group.serviceName
			additiveTargets[group.target] = group.additive
			if group.additive then
				for _, descriptor in ipairs(group.rootPaths) do
					if descriptor.pathOrdinals[#descriptor.pathOrdinals] == 1
						and group.target:FindFirstChild(descriptor.pathSegments[#descriptor.pathSegments]) ~= nil
					then
						error("Native insertion target is no longer empty")
					end
				end
			end
			targets.containers[#targets.containers + 1] = describe(group.target)
		end
		-- A store may omit the containers the engine makes. Those stay in Studio
		-- with what they hold, as in every other push.
		for _, group in ipairs(groups) do
			if group.additive or #group.targetPath ~= 1 then continue end
			for _, instance in ipairs(group.target:GetChildren()) do
				if isEngineManagedContainerInstance(group.serviceName, instance) and not containers[instance] then
					containers[instance] = group.serviceName
					additiveTargets[instance] = true
				end
			end
		end
		local ordinalsByClass, binaryIds = {}, {}
		for _, binding in ipairs(raw.bindings) do
			validateObjectTable(binding, "Native service binding")
			local serviceName = binding.pathSegments and binding.pathSegments[1]
			if type(serviceName) ~= "string" or not table.find(transaction.serviceNames, serviceName) then
				error("Native service binding is outside the editor transaction")
			end
			validateMutationPath(binding, serviceName, "Native service binding", ctx)
			local ordinal, classCount, binaryId = binding.ordinal, binding.classCount, binding.binaryReferent
			local class = classesByName[binding.className]
			if type(binding.className) ~= "string" or type(binding.referenceOnly) ~= "boolean"
				or type(ordinal) ~= "number" or ordinal < 0 or ordinal % 1 ~= 0
				or type(classCount) ~= "number" or classCount <= ordinal or classCount % 1 ~= 0
				or type(binaryId) ~= "number" or binaryId < 0 or binaryId % 1 ~= 0 or binaryIds[binaryId]
				or class == nil or class.count ~= classCount
			then
				error("Invalid native service binding ordinal")
			end
			local viewport = binding.referenceOnly and binding.className == "Camera"
			local target = if viewport then Workspace.CurrentCamera
				else resolvePathSegments(binding.pathSegments, nil, binding.pathOrdinals)
			if target == nil or target.ClassName ~= binding.className or bound[target]
				or (viewport and serviceName ~= "Workspace")
				or (not viewport and not containers[target])
			then
				error("Native service binding does not match a retained object")
			end
			if viewport and target.Parent ~= Workspace then
				error("A nested active viewport requires the existing camera-rehoming pipeline")
			end
			local classOrdinals = ordinalsByClass[binding.className]
			if classOrdinals == nil then
				classOrdinals = { count = classCount }
				ordinalsByClass[binding.className] = classOrdinals
			end
			if classOrdinals.count ~= classCount or classOrdinals[ordinal] then
				error("Conflicting native service class bindings")
			end
			classOrdinals[ordinal] = true
			local byteIndex, bit = math.floor(ordinal / 8), bit32.lshift(1, ordinal % 8)
			buffer.writeu8(class.used, byteIndex, bit32.bor(buffer.readu8(class.used, byteIndex), bit))
			binaryIds[binaryId] = true
			bound[target] = true
			boundPaths[pathCacheKey(binding.pathSegments, binding.pathOrdinals)] = target
			if viewport and not binding.referenceOnly then
				error("The active viewport must retain its live settings")
			end
			if not containers[target] then
				containers[target] = serviceName
				targets.containers[#targets.containers + 1] = describe(target)
			end
			local descriptor = describe(target)
			descriptor.ordinal = ordinal
			descriptor.classCount = classCount
			descriptor.binaryReferent = binaryId
			descriptor.referenceOnly = binding.referenceOnly
			targets.bindings[#targets.bindings + 1] = descriptor
		end
		local aliasSources = {}
		for _, alias in ipairs(raw.aliases or {}) do
			validateObjectTable(alias, "Native batch anchor")
			local index, ordinal, source = alias.classIndex, alias.ordinal, alias.sourceOrdinal
			if type(index) ~= "number" or index % 1 ~= 0 or index < 0 or index >= classTotal
				or type(ordinal) ~= "number" or ordinal % 1 ~= 0
				or type(source) ~= "number" or source % 1 ~= 0 or source < 0 or source >= ordinal
			then
				error("Invalid native batch anchor ordinal")
			end
			local class = classes[index + 1]
			if ordinal >= class.count then
				error("Native batch anchor exceeds its class count")
			end
			local byteIndex, bit = math.floor(ordinal / 8), bit32.lshift(1, ordinal % 8)
			local used = buffer.readu8(class.used, byteIndex)
			if bit32.btest(used, bit) then
				error("Duplicate native batch anchor")
			end
			buffer.writeu8(class.used, byteIndex, bit32.bor(used, bit))
			aliasSources[`{index}:{ordinal}`] = true
		end
		for _, alias in ipairs(raw.aliases or {}) do
			if aliasSources[`{alias.classIndex}:{alias.sourceOrdinal}`] then
				error("Native batch anchors cannot form alias chains")
			end
		end
		for container, serviceName in pairs(containers) do
			if additiveTargets[container] then continue end
			for _, instance in ipairs(container:GetChildren()) do
				if not containers[instance] and not bound[instance]
					and instance ~= Workspace.CurrentCamera
					and includeManagedInstance(ctx, serviceName, instance)
				then
					outgoing[instance] = container
					targets.outgoing[#targets.outgoing + 1] = describe(instance)
				end
			end
		end
		-- Strong references belong to the same lease/expiry lifecycle as the
		-- existing import. Resolving paths later is not ownership of these objects.
		local retainedReferences = {}
		for instance in pairs(containers) do
			retainedReferences[instance] = true
		end
		targets.recording = transaction.historyRecording
		return targets, {
			containers = containers, outgoing = outgoing, bound = bound, boundPaths = boundPaths,
			referenceOverlay = ReferenceOverlay.capture(retainedReferences, true),
			classes = classes, createdById = {}, expectedCreated = factoryCount - bindingCount - aliasCount,
			receivedCreated = 0, untaggedClasses = untaggedClasses,
		}
	end

	local function validatedContainerSettings(raw: any, transaction): { any }
		if raw == nil then return {} end
		local services = validateMutationRequest({ propertyChanges = raw }, ctx, false)
		for _, serviceName in ipairs(services) do
			if not transaction.nativeImportServices[serviceName] then
				error("Native container settings are outside the native import")
			end
		end
		for _, change in ipairs(raw) do
			if #change.pathSegments ~= 1 and not isEngineManagedContainerEntry(change.service, change) then
				error("Native container settings must target a service or engine container")
			end
		end
		return raw
	end

	function api.beginBinaryImport(params: { [string]: any }): { [string]: any }
		pruneExpiredSessions(binaryImports)
		pruneCompletedBinaryImports()
		local importId = tostring(params.importId or "")
		local transactionId = tostring(params.transactionId or "")
		local transaction = editorTransactions[transactionId]
		if type(transaction) ~= "table" then
			error("Native import requires an active editor transaction")
		end
		assertTransactionLease(transaction)
		armSessionExpiry(editorTransactions, transactionId, transaction)
		local totalBytes, totalChunks
		importId, totalBytes, totalChunks = validatedBinaryImportSize(params)
		if type(params.externalReferencesPostApplied) ~= "boolean" then
			error("Native import external reference policy is invalid")
		end
		if params.viewportReferencesPostApplied ~= nil and type(params.viewportReferencesPostApplied) ~= "boolean" then
			error("Native import viewport reference policy is invalid")
		end
		local instanceCount = validatedBinaryImportInstanceCount(params)
		assertBinaryImportCapacity(importId)
		local wholeServices = params.nativeReplacement ~= nil
		if wholeServices and params.nativeHandoff ~= 1 then
			error("Update the Renium CLI for the native invocation handoff")
		end
		if wholeServices and params.nativeReceiptFormat ~= 2 then
			error("Update the Renium CLI to use compact native creation receipts")
		end
		local groups = validatedNativeImportGroups(params.groups, wholeServices)
		local nativeTargets, nativeHeld
		if wholeServices then
			nativeTargets, nativeHeld = prepareNativeServiceTargets(params.nativeReplacement, groups, transaction, instanceCount)
			nativeHeld.containerSettings = validatedContainerSettings(params.containerSettings, transaction)
		end
		binaryImports[importId] = {
			transaction = transaction,
			leaseId = transaction.leaseId,
			withOwnership = transaction.withOwnership,
			scheduleExpiry = transaction.scheduleExpiry,
			transactionId = transactionId,
			totalBytes = totalBytes,
			totalChunks = totalChunks,
			payload = if wholeServices then nil else buffer.create(totalBytes),
			received = table.create(totalChunks),
			receivedBytes = 0,
			receivedChunks = 0,
			instanceCount = instanceCount,
			groups = groups,
			externalReferencesPostApplied = params.externalReferencesPostApplied,
			viewportReferencesPostApplied = params.viewportReferencesPostApplied,
			updatedAt = os.clock(),
			nativeHeld = nativeHeld,
		}
		armSessionExpiry(binaryImports, importId, binaryImports[importId])
		if nativeHeld ~= nil then
			binaryImports[importId].onExpire = function()
				if nativeHeld.readerArmed and not nativeHeld.readerFinished then
					error("Native insertion result is pending; retain its original contents")
				end
			end
		end
		return { ok = true, importId = importId, nativeTargets = nativeTargets,
			nativeHandoff = if wholeServices then 1 else nil,
			nativeReceiptFormat = if wholeServices then 2 else nil,
			nativeInlineReceipt = if wholeServices then true else nil,
			nativeInlineReceiptChunks = if wholeServices then true else nil }
	end

	function api.appendBinaryImport(params: { [string]: any }): { [string]: any }
		pruneExpiredSessions(binaryImports)
		local importId = tostring(params.importId or "")
		local session = binaryImports[importId]
		if type(session) ~= "table" then
			error("Native import session was not found")
		end
		local transaction = editorTransactions[session.transactionId]
		if type(transaction) ~= "table" then
			error("Native import editor transaction was not found")
		end
		if params.nativeReceipt == true and session.nativeHeld and session.nativeHeld.invocationAuthorized then
			-- A replacement daemon may deliver the authoritative receipt using a
			-- new request lease, but must still own this exact Studio generation.
			transaction.assertOwnership()
		else
			assertTransactionLease(transaction)
			assertRequestLeaseActive(session.leaseId)
		end
		armSessionExpiry(editorTransactions, session.transactionId, transaction)
		armSessionExpiry(binaryImports, importId, session)
		local index = tonumber(params.index)
		local native = session.nativeHeld
		if native ~= nil then
			if not native.readerArmed then
				error("Native import is not accepting a creation receipt")
			end
			if params.nativeReceipt ~= true then
				error("Native service payloads use the native reader transport")
			end
			if not index or index < 1 or index % 1 ~= 0 or type(params.data) ~= "string" then
				error("Invalid native creation receipt chunk")
			end
			if session.received[index] ~= nil then
				if session.received[index] ~= params.data then
					error("Native creation receipt changed during upload")
				end
				return { ok = true, duplicate = true }
			end
			if index ~= session.receivedChunks + 1 or #params.data > math.ceil(BINARY_IMPORT_CHUNK_BYTES / 3) * 4 then
				error("Native creation receipt is out of order or oversized")
			end
			local decoded = EncodingService:Base64Decode(buffer.fromstring(params.data))
			local bytes = buffer.len(decoded)
			if bytes == 0 or bytes > BINARY_IMPORT_CHUNK_BYTES then
				error("Native creation receipt has an invalid size")
			end
			local offset, rows = 0, 0
			local readu16 = buffer.readu16
			local readu32 = buffer.readu32
			local readu8 = buffer.readu8
			local writeu8 = buffer.writeu8
			local readstring = buffer.readstring
			local rshift = bit32.rshift
			local lshift = bit32.lshift
			local band = bit32.band
			local btest = bit32.btest
			local bor = bit32.bor
			local classes = native.classes
			local createdById = native.createdById
			local expectedCreated = native.expectedCreated
			local baseReceived = native.receivedCreated
			while offset < bytes do
				if bytes - offset < 8 or baseReceived + rows >= expectedCreated then
					error("Native creation receipt is truncated or contains excess rows")
				end
				local classIndex, ordinal = readu16(decoded, offset), readu32(decoded, offset + 2)
				local length = readu8(decoded, offset + 6)
				local class = classes[classIndex + 1]
				if class == nil or ordinal >= class.count then
					error("Native creation receipt contains an unplanned class or ordinal")
				end
				if length == 0 or length >= 48 or offset + 7 + length > bytes then
					error("Native creation receipt contains an invalid identity")
				end
				local id = readstring(decoded, offset + 7, length)
				local byteIndex, bit = rshift(ordinal, 3), lshift(1, band(ordinal, 7))
				local used = readu8(class.used, byteIndex)
				if createdById[id] ~= nil or btest(used, bit) then
					error("Native creation receipt contains a duplicate or retained identity")
				end
				writeu8(class.used, byteIndex, bor(used, bit))
				createdById[id] = class.name
				offset += 7 + length
				rows += 1
			end
			native.receivedCreated += rows
			session.received[index] = params.data
			session.receivedChunks += 1
			return { ok = true, receivedCreated = native.receivedCreated }
		end
		if not index or index < 1 or index > session.totalChunks or index % 1 ~= 0 then
			error("Invalid native import chunk index")
		end
		if session.received[index] then
			return { ok = true, duplicate = true }
		end
		local data = tostring(params.data or "")
		local decoded = EncodingService:Base64Decode(buffer.fromstring(data))
		local decodedBytes = buffer.len(decoded)
		local offset = (index - 1) * BINARY_IMPORT_CHUNK_BYTES
		local expectedBytes = math.min(BINARY_IMPORT_CHUNK_BYTES, session.totalBytes - offset)
		if decodedBytes ~= expectedBytes then
			error("Native import chunk has the wrong decoded size")
		end
		buffer.copy(session.payload, offset, decoded, 0, decodedBytes)
		session.received[index] = true
		session.receivedBytes += decodedBytes
		session.receivedChunks += 1
		return { ok = true, receivedBytes = decodedBytes }
	end

	local function takeNativeRead(transaction, createdById, engineRemovedById, engineCreatedById)
		transaction.nativeEngineCreatedById = engineCreatedById
		local additions = ctx.finishNativeImportObservations(
			transaction.transactionId,
			createdById,
			engineRemovedById,
			engineCreatedById
		)
		local byTarget = {}
		for _, group in ipairs(transaction.nativeUndo.prepared) do
			byTarget[group.target] = group
		end
		for _, instances in pairs(additions) do
			for instance, parent in pairs(instances) do
				local group = byTarget[parent]
				if group ~= nil then
					group.incoming[#group.incoming + 1] = instance
				end
			end
		end
		return additions
	end

	-- The helper in Studio reads on when the one who asked for it is gone. It
	-- answers through the undo history, a part at a time.
	local function endReadInStudio(recording: string)
		local text = ""
		repeat
			local _, answer = pcall(
				ChangeHistoryService.FinishRecording,
				ChangeHistoryService,
				`__ReniumEndRead:{recording}:{#text}`,
				Enum.FinishRecordingOperation.Cancel
			)
			local part = string.match(tostring(answer), "^ReniumRead:(.*)$")
			if part == nil then
				error(`Studio did not say what it has read: {answer}`)
			end
			text ..= part
		until part == ""
		local created, engineRemoved, engineCreated = {}, {}, {}
		for kind, id, class in string.gmatch(text, "(%l)(%S+) (%w*)\n") do
			if kind == "c" then
				created[id] = class
			elseif kind == "r" then
				engineRemoved[id] = true
			else
				engineCreated[id] = true
			end
		end
		return created, engineRemoved, engineCreated
	end

	local function releaseNativeFence(session)
		local native = session.nativeHeld
		if native.operationFence and native.readerFinished then
			native.operationFence = nil
			endSessionOperation(binaryImports, native.importId, session)
			endSessionOperation(editorTransactions, session.transactionId, session.transaction)
		end
	end

	local function finishNativeServiceImport(session, transaction, params)
		local native = session.nativeHeld
		if params.nativePhase == "prepare" then
			if params.nativeHandoff ~= 1 then
				error("Native prepare requires the invocation handoff")
			end
			if native.readerArmed then
				error("Native insertion is already armed; do not run it twice")
			end
			if transaction.nativeUndo ~= nil then
				error("This transaction already has a prepared import")
			end
			local prepared, byTarget = {}, {}
			local paths = BridgeIdentity.newPathSnapshot()
			local phaseStarted = os.clock()
			for _, group in ipairs(session.groups) do
				if ctx.studioChangeGeneration(group.serviceName) ~= group.changeGeneration then
					error(`Studio changed {group.serviceName} before native insertion; retry the sync`)
				end
				local entry = table.clone(group)
				entry.incoming, entry.incomingByPayloadIndex, entry.incomingRootsByPath = {}, {}, {}
				entry.outgoing, entry.outgoingRootSet, entry.outgoingRootPaths = {}, {}, {}
				entry.retainedLiveRoots = {}
				prepared[#prepared + 1] = entry
				byTarget[group.target] = entry
			end
			for instance, parent in pairs(native.outgoing) do
				local group = byTarget[parent]
				if group == nil or instance.Parent ~= parent then
					error("Native insertion's old contents changed before replacement")
				end
				local segments, ordinals = BridgeIdentity.getRefPathParts(instance, paths)
				group.outgoing[#group.outgoing + 1] = instance
				group.outgoingRootSet[instance] = true
				group.outgoingRootPaths[instance] = { pathSegments = segments, pathOrdinals = ordinals }
			end
			local function resolveStagedPath(segments, ordinals, childIndex)
				local bound = native.boundPaths[pathCacheKey(segments, ordinals)]
				if bound ~= nil then return bound end
				for _, group in ipairs(prepared) do
					if pathKey(segments) == pathKey(group.targetPath) then return group.target end
				end
				return ReferenceOverlay.resolvePreparedPath(prepared, segments, ordinals, {}, childIndex)
			end
			local replacements = ReferenceOverlay.lazyReplacements(prepared, resolveStagedPath)
			for instance in pairs(native.containers) do
				replacements[instance] = instance
			end
			transaction.nativeUndo = {
				prepared = prepared, replacements = replacements, resolveStagedPath = resolveStagedPath,
				currentCamera = Workspace.CurrentCamera,
				currentCameraParent = if Workspace.CurrentCamera then Workspace.CurrentCamera.Parent else nil,
				generationsByService = table.clone(transaction.studioGenerations),
				referenceUpdates = 0, nativeInserted = true,
				needsReferenceRetarget = next(native.outgoing) ~= nil,
			}
			transaction.resolveStagedPath = resolveStagedPath
			transaction.mutated = true
			BridgeConnection.profileStep("native prepare: old root paths", phaseStarted)
			phaseStarted = os.clock()
			-- Keep the original trees themselves. No per-descendant undo copy.
			runWithStudioChangeSuppression(ctx, function()
				local function detachOutgoing()
					for _, group in ipairs(prepared) do
						for _, instance in ipairs(group.outgoing) do
							removeInstanceForUndo(instance, ctx)
						end
					end
				end
				if transaction.nativeHistorySuppress == true then
					BridgeEditorSync._undoHistory.withSuppressed(true, detachOutgoing)
				else
					detachOutgoing()
				end
			end)
			BridgeConnection.profileStep("native prepare: old roots detached", phaseStarted)
			for serviceName, generation in pairs(transaction.studioGenerations) do
				if ctx.studioChangeGeneration(serviceName) ~= generation then
					error(`Studio changed {serviceName} while preparing native insertion; retry the sync`)
				end
			end
			transaction.nativeSettingTokens = {}
			expectContainerSettings(native.containerSettings, ctx, transaction.nativeSettingTokens)
			local wholeReplacedServices = {}
			for _, group in ipairs(prepared) do
				if not group.additive then
					wholeReplacedServices[group.serviceName] = true
				end
			end
			ctx.beginNativeImportObservations(transaction.transactionId, native.untaggedClasses, wholeReplacedServices)
			native.started = os.clock()
			native.importId = params.importId
			native.prepareDeadline = os.clock() + NATIVE_PREPARE_SECONDS
			native.readerArmed = true
			transaction.nativeServiceImport = native
			-- Hold both resources from prepare through a verified terminal receipt,
			-- including the interval when no bridge request is running.
			native.operationFence = true
			beginSessionOperation(session)
			beginSessionOperation(transaction)
			-- Whatever Studio has read then is the push's own and goes with it.
			transaction.endNativeRead = function()
				if native.readerFinished then return end
				local created, engineRemoved, engineCreated = {}, nil, nil
				if native.invocationAuthorized then
					created, engineRemoved, engineCreated = endReadInStudio(transaction.historyRecording)
					-- Deferred signals tell of the last instances only then.
					RunService.Heartbeat:Wait()
				end
				native.readerFinished = true
				transaction.takeEndedRead = function()
					takeNativeRead(transaction, created, engineRemoved, engineCreated)
					transaction.takeEndedRead = nil
				end
				local taken = TransactionState.cleanupStep(transaction, "ended native read", transaction.takeEndedRead)
				transaction.expireRequested = true
				session.expireRequested = true
				releaseNativeFence(session)
				if not taken then
					error("What Studio had read cannot be told from outside edits yet; both are kept")
				end
			end
			task.delay(NATIVE_PREPARE_SECONDS, function()
				transaction.scheduleExpiry(function()
					if not native.invocationAuthorized then
						transaction.endNativeRead()
					end
				end)
			end)
			return { ok = true, nativeReaderReady = true, nativeHandoff = 1 }
		end
		if params.nativePhase == "invoke" then
			if not native.readerArmed or native.readerFinished or native.invocationAuthorized
				or os.clock() >= native.prepareDeadline then
				error("Native invocation permission expired or was already consumed")
			end
			native.invocationAuthorized = true
			return { ok = true, nativeInvocationAuthorized = true }
		end
		if params.nativePhase ~= "complete" or not native.readerArmed or native.readerFinished then
			error("Native insertion is not waiting for this completion")
		end
		if not native.invocationAuthorized then
			error("Native invocation was never authorized")
		end
		if type(params.nativeStatus) ~= "number" or type(params.nativeState) ~= "number"
			or params.nativeState < 0 or params.nativeState > 15 or params.nativeState % 1 ~= 0
			or params.nativeCreated ~= native.receivedCreated
			or not bit32.btest(params.nativeState, 8) then
			error("Native insertion did not return a complete creation receipt")
		end
		local timings, budget, byParentByService = {}, BridgeParallel.newRequestBudget(), {}
		local phaseStarted = os.clock()
		local function finishPhase(name: string)
			local now = os.clock()
			timings[name] = (now - phaseStarted) * 1000
			BridgeConnection.profileStep(`import complete: {name}`, phaseStarted)
			phaseStarted = now
		end
		local function stringIdSet(list: any): { [string]: boolean }?
			if type(list) ~= "table" or #list == 0 then
				return nil
			end
			local set: { [string]: boolean } = {}
			for _, id in ipairs(list) do
				if type(id) == "string" and id ~= "" then
					set[id] = true
				end
			end
			return set
		end
		local additions = takeNativeRead(
			transaction,
			native.createdById,
			stringIdSet(params.nativeEngineRemoved),
			stringIdSet(params.nativeEngineCreated)
		)
		finishPhase("observations")
		transaction.assertOwnership()
		native.readerFinished = true
		local undo = transaction.nativeUndo
		if params.nativeStatus ~= 4 or params.nativeState ~= 14 or native.receivedCreated ~= native.expectedCreated then
			error(`Native insertion failed: {tostring(params.nativeError or params.nativeStatus)}`)
		end
		finishPhase("roots")
		for _, group in ipairs(undo.prepared) do
			local byName, indices, ordered = {}, {}, {}
			local incomingSet = {}
			for _, instance in ipairs(group.incoming) do
				incomingSet[instance] = true
			end
			for _, instance in ipairs(group.target:GetChildren()) do
				if incomingSet[instance] then
					local list = byName[instance.Name] or {}
					byName[instance.Name] = list
					list[#list + 1] = instance
				end
			end
			for index, descriptor in ipairs(group.rootPaths) do
				local key = pathCacheKey(descriptor.pathSegments, descriptor.pathOrdinals)
				local instance = native.boundPaths[key]
				if instance == nil then
					local name = descriptor.pathSegments[#descriptor.pathSegments]
					local nextIndex = (indices[name] or 0) + 1
					indices[name] = nextIndex
					instance = byName[name] and byName[name][nextIndex]
					if instance == nil then
						if #name > 100 then
							error(`Instance name has {#name} bytes and Studio keeps 100: {string.sub(name, 1, 40)}...`)
						end
						error(`Native insertion is missing an expected root: Studio did not create "{name}" under {group.target:GetFullName()}; a class Studio reserves for its own code (such as Noise) cannot be inserted into an open place`)
					end
					ordered[#ordered + 1] = instance
				end
				group.incomingByPayloadIndex[index] = instance
				group.incomingRootsByPath[key] = instance
			end
			if #ordered ~= #group.incoming then
				error("Native insertion returned unexpected roots")
			end
			group.incoming = ordered
			local byParent = byParentByService[group.serviceName] or {}
			byParentByService[group.serviceName] = byParent
			prepareImportedIdentities(group, budget, additions[group.serviceName], byParent)
		end
		finishPhase("identityValidation")
		transaction.assertOwnership()
		rememberImportedIdentities(undo.prepared, ctx, undo.packageAliases, budget, transaction)
		native.identitiesRegistered = true
		finishPhase("identityRegistration")
		runWithStudioChangeSuppression(ctx, function()
			if transaction.nativeHistorySuppress == true then
				BridgeEditorSync._undoHistory.withSuppressed(true, ReferenceOverlay.apply, native.referenceOverlay, undo.replacements, ctx)
			else
				ReferenceOverlay.apply(native.referenceOverlay, undo.replacements, ctx)
			end
		end)
		finishPhase("references")
		transaction.state = "prepared"
		transaction.nativeStats = {
			requests = 1, instanceCreated = native.receivedCreated, lastMs = (os.clock() - native.started) * 1000,
		}
		return { ok = true, requests = 1, instanceCreated = native.receivedCreated,
			binaryBytes = session.totalBytes, nativeInserted = true, nativeCompleteTimings = timings }
	end

	function api.finishBinaryImport(params: { [string]: any }): { [string]: any }
		pruneExpiredSessions(binaryImports)
		pruneCompletedBinaryImports()
		local importId = tostring(params.importId or "")
		local completed = completedBinaryImports[importId]
		if type(completed) == "table" then
			if completed.leaseId ~= nil and completed.leaseId ~= currentRequestLeaseId() then
				error("Native import belongs to another request lease")
			end
			return completed.response
		end
		local session = binaryImports[importId]
		if type(session) ~= "table" then
			error("Native import session was not found")
		end
		if session.nativeHeld == nil and (session.receivedChunks ~= session.totalChunks or session.receivedBytes ~= session.totalBytes) then
			error("Native import is incomplete")
		end
		local transactionId = tostring(session.transactionId or "")
		local transaction = editorTransactions[transactionId]
		if type(transaction) ~= "table" then
			error("Native import editor transaction was not found")
		end
		if params.nativePhase == "complete" and session.nativeHeld and session.nativeHeld.invocationAuthorized then
			transaction.assertOwnership()
		else
			assertTransactionLease(transaction)
			assertRequestLeaseActive(session.leaseId)
		end
		local operationGeneration = captureOperationCancellation()
		assertSessionOwnership(operationGeneration)
		armSessionExpiry(binaryImports, importId, session)
		armSessionExpiry(editorTransactions, transactionId, transaction)
		if session.nativeHeld ~= nil then
			if params.nativeReceiptChunks ~= nil then
				if params.nativePhase ~= "complete" or type(params.nativeReceiptChunks) ~= "table" then
					error("Native creation receipts can only accompany completion")
				end
				for _, chunk in ipairs(params.nativeReceiptChunks) do
					if type(chunk) ~= "table" then
						error("Invalid native creation receipt chunk")
					end
					api.appendBinaryImport({ importId = importId, nativeReceipt = true,
						index = chunk.index, data = chunk.data })
				end
			end
			if params.nativeReceiptChunk ~= nil then
				if params.nativePhase ~= "complete" or type(params.nativeReceiptChunk) ~= "table" then
					error("Native creation receipts can only accompany completion")
				end
				api.appendBinaryImport({ importId = importId, nativeReceipt = true,
					index = params.nativeReceiptChunk.index, data = params.nativeReceiptChunk.data })
			end
			beginSessionOperation(session)
			beginSessionOperation(transaction)
			local ok, response = pcall(finishNativeServiceImport, session, transaction, params)
			releaseNativeFence(session)
			endSessionOperation(binaryImports, importId, session)
			endSessionOperation(editorTransactions, transactionId, transaction)
			if not ok then
				error(response, 0)
			end
			if params.nativePhase == "complete" then
				binaryImports[importId] = nil
				completedBinaryImports[importId] = {
					leaseId = currentRequestLeaseId(), response = response, completedAt = os.clock(),
					expiresAt = os.clock() + COMPLETED_BINARY_IMPORT_TTL_SECONDS,
				}
			end
			return response
		end
		beginSessionOperation(session)
		beginSessionOperation(transaction)
		local operation = beginTrackedOperation("binaryImport")
		local roots = {}
		local detachedRoots = {}
		local okFinish, responseOrError = xpcall(function()
			local function assertImportActive()
				assertSessionOwnership(operationGeneration)
				if session.cancelRequested then
					error("Native import was cancelled")
				end
			end
			local started = os.clock()
			setTrackedOperationPhase(operation, "scanOutgoing")
			local previousCamera = Workspace.CurrentCamera
			local outgoingByGroup = {}
			local generationsByService = {}
			for groupIndex, group in ipairs(session.groups) do
				if
					(group.additive or #group.retainedRoots > 0 or #group.packageRoots > 0)
					and ctx.studioChangeGeneration(group.serviceName) ~= group.changeGeneration
				then
					error(`Studio changed {group.serviceName} after package preflight; retry the sync`)
				end
				local outgoing = {}
				local managedClasses = if group.target == group.service then ENGINE_MANAGED_CONTAINERS[group.serviceName] else nil
				if group.additive then
					for _, descriptor in ipairs(group.rootPaths) do
						if descriptor.pathOrdinals[#descriptor.pathOrdinals] == 1
							and group.target:FindFirstChild(descriptor.pathSegments[#descriptor.pathSegments]) ~= nil
						then
							error(`New native root {table.concat(descriptor.pathSegments, ".")} already exists`)
						end
					end
				end
				for _, instance in ipairs(if group.additive then {} else group.target:GetChildren()) do
					local lockedContainer = managedClasses ~= nil and table.find(managedClasses, instance.ClassName) ~= nil
					if
						not instance:IsA("Terrain")
						and not lockedContainer
						and includeManagedInstance(ctx, group.serviceName, instance)
					then
						outgoing[#outgoing + 1] = instance
					end
				end
				outgoingByGroup[groupIndex] = outgoing
				group.packageScanRoots = outgoing
				ReferenceOverlay.assertPackageRoots(group)
				if generationsByService[group.serviceName] == nil then
					generationsByService[group.serviceName] = ctx.studioChangeGeneration(group.serviceName)
				end
			end
			transaction.nativeGuard = ReferenceOverlay.beginNativeGuard(session.groups)
			setTrackedOperationPhase(operation, "deserialize")
			roots = SerializationService:DeserializeInstancesAsync(session.payload)
			setTrackedOperationPhase(operation, "validatePayload")
			assertImportActive()
			ReferenceOverlay.assertNativeGuard(transaction.nativeGuard)
			for serviceName, generation in pairs(generationsByService) do
				if ctx.studioChangeGeneration(serviceName) ~= generation then
					error(`Studio changed {serviceName} while native import was preparing; retry the sync`)
				end
			end
			if #roots ~= #session.groups then
				error("Native import returned an unexpected root count")
			end
			local wrappedRootsByName = {}
			for _, root in ipairs(roots) do
				if root.Parent ~= nil or not root:IsA("Folder") or wrappedRootsByName[root.Name] ~= nil then
					error("Native import returned an invalid payload root")
				end
				wrappedRootsByName[root.Name] = root
			end
			local prepared = {}
			local payloadVerifiedServices = {}
			setTrackedOperationPhase(operation, "prepareGroups")
			for groupIndex, group in ipairs(session.groups) do
				local groupPayloadRoot = wrappedRootsByName[group.payloadRootName]
				if groupPayloadRoot == nil then
					error("Native import payload group was not found")
				end
				if group.expectedStructure ~= nil
					and not group.additive and #group.targetPath == 1
					and group.viewportCamera == nil
					and #group.retainedRoots == 0 and #group.packageRoots == 0
					and BridgeReferenceOverlay.matchesPayloadStructure(groupPayloadRoot, group.expectedStructure)
				then
					payloadVerifiedServices[#payloadVerifiedServices + 1] = group.serviceName
				end
				local groupRoots = groupPayloadRoot:GetChildren()
				if #groupRoots < group.count then
					local missing = {}
					for index, descriptor in group.rootPaths do
						if groupPayloadRoot:FindFirstChild(`__ReniumImportRoot_{index}`) == nil then
							missing[#missing + 1] = table.concat(descriptor.pathSegments, ".")
						end
					end
					error(`Studio cannot create {table.concat(missing, ", ", 1, math.min(#missing, 3))}{if #missing > 3 then ` and {#missing - 3} more` else ""}: it does not know the class`)
				end
				if #groupRoots ~= group.count then
					error("Native import payload group has the wrong root count")
				end
				local incoming = table.create(group.count)
				local incomingByPayloadIndex = table.create(group.count)
				for _, instance in ipairs(groupRoots) do
					local prefix = "__ReniumImportRoot_"
					local payloadIndex = if string.sub(instance.Name, 1, #prefix) == prefix
						then tonumber(string.sub(instance.Name, #prefix + 1))
						else nil
					if
						not payloadIndex
						or payloadIndex < 1
						or payloadIndex > group.count
						or payloadIndex % 1 ~= 0
						or incomingByPayloadIndex[payloadIndex] ~= nil
					then
						error("Native import returned an invalid payload index")
					end
					incomingByPayloadIndex[payloadIndex] = instance
				end
				for index = 1, group.count do
					local instance = incomingByPayloadIndex[index]
					if instance == nil or instance.Parent ~= groupPayloadRoot or instance:IsA("Terrain") then
						error("Native import returned an invalid root")
					end
					local descriptor = group.rootPaths[index]
					local pathSegments = descriptor and descriptor.pathSegments
					local originalName = if type(pathSegments) == "table" then pathSegments[#pathSegments] else nil
					if type(originalName) ~= "string" then
						error("Native import root path is invalid")
					end
					instance.Name = originalName
					setParentForSync(instance, nil, ctx)
					incoming[#incoming + 1] = instance
					detachedRoots[#detachedRoots + 1] = instance
				end
				groupPayloadRoot:Destroy()
				prepared[#prepared + 1] = {
					serviceName = group.serviceName,
					additive = group.additive,
					service = group.service,
					target = group.target,
					targetPath = group.targetPath,
					targetOrdinals = group.targetOrdinals,
					rootPaths = group.rootPaths,
					rootSettingsIds = group.rootSettingsIds,
					instanceIdentities = group.instanceIdentities,
					viewportCamera = group.viewportCamera,
					incoming = incoming,
					incomingByPayloadIndex = incomingByPayloadIndex,
					outgoing = outgoingByGroup[groupIndex],
					retainedRoots = group.retainedRoots,
					packageRoots = group.packageRoots,
				}
			end
			setTrackedOperationPhase(operation, "prepareRetention")
			local budget = BridgeParallel.newRequestBudget()
			for _, group in ipairs(prepared) do
				prepareImportedIdentities(group, budget)
			end
			assertImportActive()
			ReferenceOverlay.assertNativeGuard(transaction.nativeGuard)
			local retention = BridgeEditorSync._undoHistory.withSuppressed(
				transaction.nativeHistorySuppress == true,
				ReferenceOverlay.prepareRetained,
				prepared, ctx, session.externalReferencesPostApplied, session.viewportReferencesPostApplied
			)
			transaction.nativeUndo = {
				prepared = prepared,
				replacements = retention.replacements,
				currentCamera = previousCamera,
				currentCameraParent = if previousCamera then previousCamera.Parent else nil,
				viewport = retention.viewport,
				resolveStagedPath = retention.resolveStagedPath,
				referenceUpdates = retention.referenceUpdates,
				needsReferenceRetarget = not session.externalReferencesPostApplied and retention.needsReferenceRetarget,
				retainedDuplicates = retention.retainedDuplicates,
				packageAliases = retention.packageAliases,
				packageMerges = retention.packageMerges,
				packageStatePairs = retention.packageStatePairs,
				generationsByService = generationsByService,
				guard = transaction.nativeGuard,
			}
			transaction.nativeGuard = nil
			transaction.resolveStagedPath = retention.resolveStagedPath
			assertImportActive()
			setTrackedOperationPhase(operation, "applyOverlay")
			BridgeEditorSync._undoHistory.withSuppressed(
				transaction.nativeHistorySuppress == true,
				ReferenceOverlay.apply,
				retention.referenceOverlay, retention.replacements, nil
			)
			assertImportActive()
			local elapsed = (os.clock() - started) * 1000
			local createdInstanceCount = math.max(
				0,
				session.instanceCount - retention.retainedDuplicateInstanceCount
			)
			transaction.nativeStats = {
				requests = 1,
				lastMs = elapsed,
				instanceCreated = createdInstanceCount,
			}
			local response = {
				ok = true,
				requests = 1,
				instanceCreated = createdInstanceCount,
				rootDeleted = retention.removedRootCount,
				propertyUpdated = retention.referenceUpdates,
				binaryBytes = session.totalBytes,
				binaryMs = elapsed,
				payloadVerifiedServices = payloadVerifiedServices,
			}
			transaction.state = "prepared"
			binaryImports[importId] = nil
			completedBinaryImports[importId] = {
				leaseId = session.leaseId,
				response = response,
				completedAt = os.clock(),
				expiresAt = os.clock() + COMPLETED_BINARY_IMPORT_TTL_SECONDS,
			}
			pruneCompletedBinaryImports()
			return response
		end, function(message)
			return debug.traceback(tostring(message), 2)
		end)
		endSessionOperation(binaryImports, importId, session)
		endSessionOperation(editorTransactions, transactionId, transaction)
		finishTrackedOperation(operation)
		if not okFinish then
			local rollbackError = nil
			if transaction.nativeUndo ~= nil then
				local undo = transaction.nativeUndo
				local rolledBack, result = pcall(BridgeEditorSync._undoHistory.withSuppressed, transaction.nativeHistorySuppress == true, ReferenceOverlay.rollbackNative, undo, ctx)
				if rolledBack then
					transaction.nativeUndo = nil
				else
					rollbackError = tostring(result)
				end
			end
			ReferenceOverlay.finishNativeGuard(transaction.nativeGuard)
			transaction.nativeGuard = nil
			if rollbackError == nil then
				BridgeEditorSync._undoHistory.withSuppressed(transaction.nativeHistorySuppress == true, function()
					for _, root in ipairs(roots) do
						if root.Parent == nil then
							root:Destroy()
						end
					end
					for _, root in ipairs(detachedRoots) do
						if root.Parent == nil then
							root:Destroy()
						end
					end
				end)
			else
				error(`{responseOrError}\nNative import rollback failed: {rollbackError}`, 0)
			end
			error(responseOrError, 0)
		end
		return responseOrError
	end

	function api.cancelBinaryImport(params: { [string]: any }): { [string]: any }
		local importId = tostring(params.importId or "")
		local session = binaryImports[importId]
		local found = session ~= nil
		local released = false
		if type(session) == "table" then
			session.cancelRequested = true
			session.expireRequested = true
			released = expireSession(binaryImports, importId, session)
		end
		return { ok = true, found = found, released = released }
	end

	function api.getFilterCandidates(params: { [string]: any }): { [string]: any }
		if type(params.service) ~= "string" or not ctx.allowedServices[params.service] then
			error("Invalid editor filter service")
		end
		local startIndex = tonumber(params.startIndex) or 1
		local maxCount = tonumber(params.maxCount) or 500
		if startIndex < 1 or startIndex % 1 ~= 0 or maxCount < 1 or maxCount > 500 or maxCount % 1 ~= 0 then
			error("Invalid editor filter page")
		end
		pruneFilterCandidateSnapshots()
		local snapshot = if type(params.snapshotId) == "string"
			then filterCandidateSnapshots[params.snapshotId]
			else nil
		if startIndex == 1 then
			local settingsIdsByInstance = {}
			if params.includeSettingsIds == true then
				for settingsId, instance in pairs(settingsIdLookupForService(params.service, ctx)) do
					local existing = settingsIdsByInstance[instance]
					if existing == nil or (strongSettingsId(settingsId) and not strongSettingsId(existing)) then
						settingsIdsByInstance[instance] = settingsId
					end
				end
			end
			local service = game:GetService(params.service)
			local snapshotItems = {}
			local pathSnapshot = BridgeIdentity.newPathSnapshot()
			local yieldForBudget = BridgeParallel.newWorkBudget()
			for index, instance in ipairs(service:GetDescendants()) do
				if index % 512 == 0 then
					yieldForBudget()
				end
				if includeManagedInstance(ctx, params.service, instance) then
					local pathSegments, pathOrdinals = BridgeIdentity.getRefPathParts(instance, pathSnapshot)
					if pathSegments ~= nil then
						local attributes = {}
						for name in pairs(instance:GetAttributes()) do
							attributes[#attributes + 1] = name
						end
						snapshotItems[#snapshotItems + 1] = {
							pathSegments = pathSegments,
							pathOrdinals = pathOrdinals,
							name = instance.Name,
							className = instance.ClassName,
							settingsId = settingsIdsByInstance[instance],
							tags = CollectionService:GetTags(instance),
							attributes = attributes,
						}
					end
				end
			end
			filterCandidateSnapshotCounter += 1
			local now = os.clock()
			snapshot = {
				id = tostring(filterCandidateSnapshotCounter),
				service = params.service,
				items = snapshotItems,
				createdAt = now,
				expiresAt = now + filterCandidateSnapshotTtlSeconds,
			}
			filterCandidateSnapshots[snapshot.id] = snapshot
			pruneFilterCandidateSnapshots()
		elseif
			type(snapshot) ~= "table"
			or type(params.snapshotId) ~= "string"
			or params.snapshotId ~= snapshot.id
			or snapshot.service ~= params.service
		then
			error("Editor filter snapshot expired")
		end
		snapshot.expiresAt = os.clock() + filterCandidateSnapshotTtlSeconds
		local items = {}
		local lastIndex = math.min(#snapshot.items, startIndex + maxCount - 1)
		for index = startIndex, lastIndex do
			items[#items + 1] = snapshot.items[index]
		end
		local nextIndex = if lastIndex < #snapshot.items then lastIndex + 1 else nil
		if nextIndex == nil then
			filterCandidateSnapshots[snapshot.id] = nil
		end
		return {
			items = items,
			nextIndex = nextIndex,
			snapshotId = snapshot.id,
			keepUnknowns = keepUnknownsEnabled(ctx),
		}
	end

	function api.cancelReconcile(params: { [string]: any }): { [string]: any }
		if type(params.service) ~= "string" or not ctx.allowedServices[params.service] then
			error("Invalid editor reconcile service")
		end
		if type(params.reconcileSession) ~= "string" or params.reconcileSession == "" then
			error("Invalid editor reconcile session id")
		end
		local serviceName = params.service
		local sessionKey = reconcileSessionKey(serviceName, params.reconcileSession)
		local session = reconcileSessions[sessionKey]
		local found = session ~= nil
		if type(session) == "table" then
			session.cancelRequested = true
			session.updatedAt = os.clock()
		end
		return { ok = true, found = found }
	end

	function api.applyChanges(params: { [string]: any }): { [string]: any }
		local operationGeneration = captureOperationCancellation()
		assertSessionOwnership(operationGeneration)
		validateMutationRequest(params, ctx)
		local requestedTransactionId = tostring(params.transactionId or "")
		local verifyOnly = params.verifyOnly == true
		if verifyOnly and (#(params.instanceChanges or {}) > 0 or #(params.sourceChanges or {}) > 0) then
			error("Verification only compares property changes")
		end
		pruneExpiredSessions(editorTransactions)
		local outerTransaction = editorTransactions[requestedTransactionId]
		if type(outerTransaction) ~= "table" then
			error("Editor transaction was not found")
		end
		assertTransactionLease(outerTransaction)
		if not verifyOnly and outerTransaction.nativeUndo ~= nil then
			-- Mixed imports can also edit retained live objects (for example,
			-- children of the viewport). Check the staging fence before those
			-- writes; the transaction journal then distinguishes our expected
			-- events from outside edits through commit and rollback.
			ReferenceOverlay.finishNativeStaging(outerTransaction.nativeUndo, ctx)
		end
		armSessionExpiry(editorTransactions, requestedTransactionId, outerTransaction)
		local chunkChange = nil
		for _, change in ipairs(params.instanceChanges or {}) do
			local mode = change.mode
			if
				mode == "beginReconcileService"
				or mode == "reconcileServiceChunk"
				or mode == "finishReconcileService"
			then
				if
					chunkChange ~= nil
					or #(params.instanceChanges or {}) ~= 1
					or #(params.sourceChanges or {}) > 0
					or #(params.propertyChanges or {}) > 0
				then
					error("A chunked reconcile request must contain exactly one instance change")
				end
				chunkChange = change
			end
		end
		local chunkSessionKey = nil
		if chunkChange ~= nil then
			chunkSessionKey = reconcileSessionKey(chunkChange.service, chunkChange.reconcileSession)
			if chunkChange.mode == "beginReconcileService" then
				if reconcileSessions[chunkSessionKey] ~= nil then
					error("Editor reconcile session already exists")
				end
				for _, activeSession in pairs(reconcileSessions) do
					if type(activeSession) == "table" and activeSession.serviceName == chunkChange.service then
						error("Another editor reconcile is already active for this service")
					end
				end
			else
				local session = reconcileSessions[chunkSessionKey]
				if type(session) ~= "table" or session.transactionId ~= requestedTransactionId then
					error("Editor reconcile session was not found")
				end
				if session.leaseId ~= nil and session.leaseId ~= currentRequestLeaseId() then
					error("Editor reconcile belongs to another request lease")
				end
				assertRequestLeaseActive(session.leaseId)
			end
		end
		local function assertReconcileActive()
			if chunkSessionKey == nil then
				return
			end
			local session = reconcileSessions[chunkSessionKey]
			if type(session) == "table" and session.cancelRequested then
				error("Editor reconcile was cancelled")
			end
		end
		local started = os.clock()
		local previousResolveCache = ctx.resolveCache
		local previousSettingsIdLookupByService = ctx.settingsIdLookupByService
		local previousMatchCandidateBuckets = ctx.matchCandidateBuckets
		local previousCapturedIdentityLookups = ctx.capturedIdentityLookups
		local previousSelectionReplacements = ctx.selectionReplacements
		local previousUnreadablePropertyNames = ctx.unreadablePropertyNames
		local previousFollowers = ctx.followers
		local previousResolveStagedPath = ctx.resolveStagedPath
		local previousEditorTransaction = ctx.editorTransaction
		local previousAssertEditorMutationActive = ctx.assertEditorMutationActive
		local previousYieldForBudget = ctx.yieldForBudget
		local explorerSelection = Selection:Get()
		local selectionReplacements = {}
		ctx.resolveCache = {}
		ctx.settingsIdLookupByService = {}
		ctx.matchCandidateBuckets = {}
		ctx.capturedIdentityLookups = {}
		ctx.selectionReplacements = selectionReplacements
		ctx.resolveStagedPath = outerTransaction.resolveStagedPath
		ctx.editorTransaction = outerTransaction
		ctx.assertEditorMutationActive = function()
			assertSessionOwnership(operationGeneration)
			assertReconcileActive()
			assertTransactionLease(outerTransaction)
			if editorTransactions[requestedTransactionId] ~= outerTransaction or outerTransaction.cancelRequested
				or outerTransaction.state ~= "open" and outerTransaction.state ~= "prepared" then
				error("Editor transaction is no longer active")
			end
		end
		local yieldForBudget = BridgeParallel.newWorkBudget(nil, nil, BridgeEditorSync._undoHistory.withUnpaused)
		ctx.yieldForBudget = function()
			local yielded = yieldForBudget()
			if yielded then
				ctx.assertEditorMutationActive()
			end
			return yielded
		end
		ctx.unreadablePropertyNames = outerTransaction.snapshot.unreadablePropertyNames
		ctx.followers = outerTransaction.snapshot.followers
		local stats = {
			ok = true,
			requests = 1,
			sourceCreated = 0,
			sourceUpdated = 0,
			sourceDeleted = 0,
			sourcesHeld = 0,
			instanceCreated = 0,
			instanceReplaced = 0,
			instanceDeleted = 0,
			propertyUpdated = 0,
			attributeUpdated = 0,
			noops = 0,
			errors = 0,
			protectedWrites = {},
			verifyOnly = verifyOnly,
			verifyMismatches = if verifyOnly then {} else nil,
			unverifiedProperties = if verifyOnly then {} else nil,
			verified = 0,
		}
		local touchedServices = {}
		local aborted = false
		local function runStep(step, ...): boolean
			local ok, err = pcall(
				BridgeEditorSync._undoHistory.withSuppressed,
				outerTransaction.nativeHistorySuppress and not verifyOnly,
				runWithSessionOwnership,
				operationGeneration,
				assertReconcileActive,
				step,
				...
			)
			if not ok then
				stats.ok = false
				stats.errors += 1
				stats.error = tostring(err)
				aborted = true
			end
			return ok
		end

		local instanceChanges = params.instanceChanges
		if type(instanceChanges) == "table" then
			for _, change in ipairs(instanceChanges) do
				if not runStep(applyInstanceChange, change, ctx, stats, touchedServices) then
					if type(change) == "table" then
						local mode = tostring(change.mode or "")
						if
							mode == "beginReconcileService"
							or mode == "reconcileServiceChunk"
							or mode == "finishReconcileService"
						then
							local sessionKey =
								reconcileSessionKey(tostring(change.service or ""), change.reconcileSession)
							if mode == "finishReconcileService" then
								reconcileSessions[sessionKey] = nil
							elseif type(reconcileSessions[sessionKey]) == "table" then
								reconcileSessions[sessionKey].failed = true
							end
						end
					end
					break
				end
			end
		end

		local sourceChanges = params.sourceChanges
		if not aborted and type(sourceChanges) == "table" then
			for _, change in ipairs(sourceChanges) do
				if not runStep(applySourceChange, change, ctx, stats, touchedServices) then
					break
				end
			end
		end
		if not aborted then
			runStep(retargetReplacementReferences, selectionReplacements, ctx, stats)
		end
		for original, replacement in pairs(selectionReplacements) do
			outerTransaction.instanceReplacements[original] = replacement
		end

		local propertyChanges = params.propertyChanges
		if not aborted and type(propertyChanges) == "table" then
			runStep(TransactionState.eachResolving, propertyChanges, ctx, function(change, index)
				stats.verificationRow = if verifyOnly then index else nil
				runWithSessionOwnership(operationGeneration, assertReconcileActive, applyPropertyChange, change, ctx, stats, touchedServices)
			end, function(change)
				return not verifyOnly and change.properties ~= nil and change.properties.Name ~= nil
			end)
			if not aborted and not verifyOnly then
				runStep(BridgeFollowers.fasten, ctx.followers, BridgeEditorSync._partWriter(ctx))
			end
		end
		stats.verificationRow = nil

		if not aborted and chunkChange ~= nil and chunkChange.mode == "beginReconcileService" then
			local okSession = pcall(function()
				assertSessionOwnership(operationGeneration)
				assertReconcileActive()
				local session = reconcileSessions[chunkSessionKey]
				if type(session) ~= "table" then
					error("Editor reconcile session was not found")
				end
				session.transactionId = requestedTransactionId
				session.leaseId = currentRequestLeaseId()
				assertReconcileActive()
				assertSessionOwnership(operationGeneration)
			end)
			if not okSession then
				stats.ok = false
				stats.errors += 1
				aborted = true
			end
		end

		restoreExplorerSelection(explorerSelection, selectionReplacements)
		stats.lastMs = (os.clock() - started) * 1000
		local keepStructure = stats.errors == 0 and #(params.instanceChanges or {}) == 0
		for serviceName in pairs(touchedServices) do
			invalidateEditorService(serviceName, keepStructure)
		end
		ctx.resolveCache = previousResolveCache
		ctx.settingsIdLookupByService = previousSettingsIdLookupByService
		ctx.matchCandidateBuckets = previousMatchCandidateBuckets
		ctx.capturedIdentityLookups = previousCapturedIdentityLookups
		ctx.selectionReplacements = previousSelectionReplacements
		ctx.unreadablePropertyNames = previousUnreadablePropertyNames
		ctx.followers = previousFollowers
		ctx.resolveStagedPath = previousResolveStagedPath
		ctx.editorTransaction = previousEditorTransaction
		ctx.assertEditorMutationActive = previousAssertEditorMutationActive
		ctx.yieldForBudget = previousYieldForBudget
		ctx.stats.requests += 1
		ctx.stats.lastMs = stats.lastMs
		ctx.stats.lastAtUnix = os.time()
		ctx.stats.lastOk = stats.ok
		ctx.stats.sourceCreated += stats.sourceCreated
		ctx.stats.sourceUpdated += stats.sourceUpdated
		ctx.stats.sourceDeleted += stats.sourceDeleted
		ctx.stats.instanceCreated += stats.instanceCreated
		ctx.stats.instanceReplaced += stats.instanceReplaced
		ctx.stats.instanceDeleted += stats.instanceDeleted
		ctx.stats.propertyUpdated += stats.propertyUpdated
		ctx.stats.attributeUpdated += stats.attributeUpdated
		ctx.stats.noops += stats.noops
		ctx.stats.errors += stats.errors
		if not aborted and outerTransaction.mutated then
			outerTransaction.state = "prepared"
		end
		stats.followers = TransactionState.followerCount(outerTransaction)
		ctx.updateStatus()
		return stats
	end

	local function buildBulkChildLookup(parent: Instance, allowPackageLinks: boolean): ({ [string]: any }, boolean)
		local children = parent:GetChildren()
		local byName: { [string]: any } = {}
		local sawPackageLink = false
		for _, child in ipairs(children) do
			if child.ClassName == "PackageLink" then
				if not allowPackageLinks then
					error(`Bulk property patch encountered PackageLink under {parent:GetFullName()}`)
				end
				sawPackageLink = true
				continue
			end
			local name = child.Name
			local existing = byName[name]
			if existing == nil then
				byName[name] = child
			elseif typeof(existing) == "Instance" then
				byName[name] = { existing, child }
			else
				existing[#existing + 1] = child
			end
		end
		return byName, sawPackageLink
	end

	local persistentBulkTreeCache: {
		[string]: {
			structureGen: number,
			cacheKey: string,
			totalNodes: number,
			expiresAt: number?,
			resolved: { [number]: Instance },
			childrenByParent: { [Instance]: { [string]: any } }?,
			terrainNodeId: number?,
			sawPackageLink: boolean?,
		},
	} = {}

	local bulkTreePruneScheduled = false
	local function pruneExpiredBulkTreeCache()
		bulkTreePruneScheduled = false
		local now = os.clock()
		local nextExpiry: number? = nil
		for svc, entry in pairs(persistentBulkTreeCache) do
			local curGen: number? = if type(ctx.structureGeneration) == "function"
				then ctx.structureGeneration(svc)
				else nil
			if
				(entry.expiresAt ~= nil and now >= entry.expiresAt)
				or (curGen ~= nil and entry.structureGen ~= curGen)
			then
				persistentBulkTreeCache[svc] = nil
			elseif entry.expiresAt ~= nil and (nextExpiry == nil or entry.expiresAt < nextExpiry) then
				nextExpiry = entry.expiresAt
			end
		end
		if nextExpiry ~= nil then
			bulkTreePruneScheduled = true
			task.delay(math.max(1, nextExpiry - now + 0.5), pruneExpiredBulkTreeCache)
		end
	end

	local function resolveBulkTreeChunk(
		serviceName: string,
		service: Instance,
		tree: { [string]: any },
		cache: { [string]: any },
		yieldForBudget: () -> (),
		assertActive: () -> (),
		noYieldUntil: number?,
		allowPackageLinks: boolean?
	): ({ [number]: Instance }, boolean)
		local nodeOffset = tonumber(tree.nodeOffset) or 0
		local nodeCount = tonumber(tree.nodeCount) or 0
		local totalNodes = tonumber(tree.totalNodes) or nodeCount
		if nodeOffset < 0 or nodeOffset % 1 ~= 0 or nodeCount < 0 or nodeCount % 1 ~= 0 or totalNodes < nodeOffset + nodeCount then
			error("Invalid bulk property tree counts")
		end
		local cacheKey = if type(tree.cacheKey) == "string" and #tree.cacheKey > 0 then tree.cacheKey else nil
		local curGen: number? = if type(ctx.structureGeneration) == "function"
			then ctx.structureGeneration(serviceName)
			else nil
		local allowPkgs = allowPackageLinks == true
		local state = cache[serviceName]
		if nodeOffset == 0 then
			local reusedChildrenByParent: { [Instance]: { [string]: any } }? = nil
			if curGen ~= nil then
				local cached = persistentBulkTreeCache[serviceName]
				if cached ~= nil and (cached.structureGen ~= curGen or (cached.expiresAt ~= nil and os.clock() > cached.expiresAt)) then
					persistentBulkTreeCache[serviceName] = nil
					cached = nil
				end
				if cached ~= nil and cached.structureGen == curGen and (allowPkgs or cached.sawPackageLink ~= true) then
					if
						cacheKey ~= nil
						and cached.cacheKey == cacheKey
						and cached.totalNodes == totalNodes
						and (totalNodes == 0 or (cached.resolved[1] ~= nil and cached.resolved[1]:IsDescendantOf(service)))
					then
						cache[serviceName] = {
							strings = {},
							resolved = cached.resolved,
							childrenByParent = cached.childrenByParent or {},
							reusedChildren = false,
							terrainNodeId = cached.terrainNodeId,
							sawPackageLink = cached.sawPackageLink == true,
							cachedHit = true,
						}
						return cached.resolved, true
					end
					if cached.childrenByParent ~= nil then
						reusedChildrenByParent = cached.childrenByParent
					end
				end
			end
			local stringText = ""
			if type(tree.strings) == "string" and #tree.strings > 0 then
				stringText = buffer.tostring(EncodingService:Base64Decode(buffer.fromstring(tree.strings)))
			end
			local strings = if #stringText > 0 then string.split(stringText, "\0") else {}
			state = {
				strings = strings,
				resolved = table.create(totalNodes),
				childrenByParent = reusedChildrenByParent or {},
				reusedChildren = reusedChildrenByParent ~= nil,
				terrainNodeId = nil,
				sawPackageLink = false,
				cacheKey = cacheKey,
				structureGen = curGen,
				cachedHit = false,
			}
			cache[serviceName] = state
		elseif state == nil then
			error("Bulk property tree chunk arrived before tree header")
		elseif state.cachedHit == true then
			return state.resolved, true
		end
		if nodeCount == 0 then
			return state.resolved, false
		end
		if type(tree.nodes) ~= "string" then
			error("Bulk property tree nodes must be base64")
		end
		local nodesBuf = EncodingService:Base64Decode(buffer.fromstring(tree.nodes))
		if buffer.len(nodesBuf) ~= nodeCount * 16 then
			error(`Bulk property tree buffer size mismatch: got {buffer.len(nodesBuf)}, expected {nodeCount * 16}`)
		end
		local terrainInst = if serviceName == "Workspace" then service:FindFirstChildOfClass("Terrain") else nil
		local strings = state.strings
		local resolved = state.resolved
		local childrenByParent = state.childrenByParent
		local reusedChildren = state.reusedChildren == true
		local prevParentIdx = -1
		local prevParentInst: Instance? = nil
		local prevLookup: any = nil
		for index = 1, nodeCount do
			if index % 2048 == 0 then
				if noYieldUntil == nil or os.clock() >= noYieldUntil then
					if yieldForBudget() then
						assertActive()
					end
				end
			end
			local offset = (index - 1) * 16
			local parentIdx = buffer.readu32(nodesBuf, offset)
			local ordinal = buffer.readu32(nodesBuf, offset + 4)
			local nameIdx = buffer.readu32(nodesBuf, offset + 8)
			local classIdx = buffer.readu32(nodesBuf, offset + 12)
			local name = strings[nameIdx + 1]
			local className = strings[classIdx + 1]
			if type(name) ~= "string" or type(className) ~= "string" then
				error(`Bulk property tree node {nodeOffset + index} references an invalid string`)
			end
			local parentInst: Instance?
			local lookup: any
			if parentIdx == prevParentIdx then
				parentInst = prevParentInst
				lookup = prevLookup
			else
				parentInst = if parentIdx == 0 then service else resolved[parentIdx]
				if parentInst == nil then
					error(`Bulk property tree node {nodeOffset + index} references an unresolved parent {parentIdx}`)
				end
				lookup = childrenByParent[parentInst]
				if lookup == nil then
					local sawPkg: boolean
					lookup, sawPkg = buildBulkChildLookup(parentInst, allowPkgs)
					if sawPkg then
						state.sawPackageLink = true
					end
					childrenByParent[parentInst] = lookup
				end
				prevParentIdx = parentIdx
				prevParentInst = parentInst
				prevLookup = lookup
			end
			local entry = lookup[name]
			local target: Instance? = nil
			if typeof(entry) == "Instance" then
				if ordinal == 1 then
					target = entry
				end
			elseif type(entry) == "table" then
				target = entry[ordinal]
			end
			if reusedChildren and (target == nil or target.Parent ~= parentInst or target.Name ~= name) then
				local sawPkg: boolean
				lookup, sawPkg = buildBulkChildLookup(parentInst :: Instance, allowPkgs)
				if sawPkg then
					state.sawPackageLink = true
				end
				childrenByParent[parentInst :: Instance] = lookup
				prevLookup = lookup
				entry = lookup[name]
				target = nil
				if typeof(entry) == "Instance" then
					if ordinal == 1 then
						target = entry
					end
				elseif type(entry) == "table" then
					target = entry[ordinal]
				end
			end
			if target == nil then
				error(`Bulk property target not found: {(parentInst :: Instance):GetFullName()}.{name}[{ordinal}]`)
			end
			local targetClass = target.ClassName
			if targetClass ~= className then
				error(`Bulk property target class mismatch at {target:GetFullName()}: expected {className}, got {targetClass}`)
			end
			if (targetClass == "Camera" and isProtectedWorkspaceCameraInstance(target)) or targetClass == "PackageLink" then
				error(`Bulk property target is protected: {target:GetFullName()}`)
			end
			local nodeId = nodeOffset + index
			resolved[nodeId] = target
			if terrainInst ~= nil and target == terrainInst then
				state.terrainNodeId = nodeId
			end
		end
		if
			nodeOffset + nodeCount == totalNodes
			and state.cacheKey ~= nil
			and state.structureGen ~= nil
			and type(ctx.structureGeneration) == "function"
			and ctx.structureGeneration(serviceName) == state.structureGen
		then
			persistentBulkTreeCache[serviceName] = {
				structureGen = state.structureGen,
				cacheKey = state.cacheKey,
				totalNodes = totalNodes,
				expiresAt = os.clock() + 60,
				resolved = resolved,
				childrenByParent = childrenByParent,
				terrainNodeId = state.terrainNodeId,
				sawPackageLink = state.sawPackageLink == true,
			}
			if not bulkTreePruneScheduled then
				bulkTreePruneScheduled = true
				task.delay(61, pruneExpiredBulkTreeCache)
			end
		end
		return resolved, false
	end

	function api.applyBulkProperties(params: { [string]: any }): { [string]: any }
		local started = os.clock()
		local operationCancellation = captureOperationCancellation()
		assertSessionOwnership(operationCancellation)
		local transactionId = tostring(params.transactionId or "")
		if transactionId == "" then
			error("Bulk property patch requires an active editor transaction")
		end
		local session = editorTransactions[transactionId]
		if type(session) ~= "table" then
			error("Unknown or expired editor transaction: " .. transactionId)
		end
		if retireInvalidatedTransaction(session) then
			error("Editor transaction was invalidated by a Studio session change")
		end
		assertTransactionLease(session, false)
		local serviceName = tostring(params.service or "")
		if not ctx.allowedServices[serviceName] or not table.find(session.serviceNames or {}, serviceName) then
			error("Bulk property patch targets an unauthorized service: " .. serviceName)
		end
		local service = game:GetService(serviceName)
		local stats = {
			ok = true,
			propertyUpdated = 0,
			attributeUpdated = 0,
			noops = 0,
			verified = 0,
			expectedFields = 0,
			errors = 0,
			exactRetained = if ctx.isItemChangedActive then ctx.isItemChangedActive() else false,
			sideEffectObserved = false,
			protectedWrites = {},
			lastMs = 0,
		}
		local function assertActive()
			assertSessionOwnership(operationCancellation)
			assertTransactionLease(session, false)
			if editorTransactions[transactionId] ~= session or session.state == "rolledBack" or session.state == "committed" then
				error("Editor transaction is no longer active")
			end
		end
		local yieldForBudget = BridgeParallel.newRequestBudget(BridgeEditorSync._undoHistory.withUnpaused)
		beginSessionOperation(session)
		local okApply, applyErr = xpcall(function()
			return BridgeEditorSync._undoHistory.withSuppressed(session.nativeHistorySuppress == true, function()
			local expectedTerrainDigest = if type(params.expectedTerrainDigest) == "string"
					and params.expectedTerrainDigest ~= ""
				then params.expectedTerrainDigest
				else nil
			local initialNoYieldUntil: number? = if params.commit ~= nil or expectedTerrainDigest ~= nil
				then os.clock() + 0.50
				else nil
			session.bulkTrees = session.bulkTrees or {}
			local resolved: { [number]: Instance }? = nil
			local stepStarted = os.clock()
			if type(params.tree) == "table" then
				local treeCacheHit: boolean
				resolved, treeCacheHit = resolveBulkTreeChunk(
					serviceName,
					service,
					params.tree,
					session.bulkTrees,
					yieldForBudget,
					assertActive,
					initialNoYieldUntil,
					params.hasPackageTargets == true
				)
				if treeCacheHit then
					stats.treeCacheHit = true
				end
				BridgeConnection.profileStep("bulk: resolve tree", stepStarted)
			elseif session.bulkTrees[serviceName] ~= nil then
				resolved = session.bulkTrees[serviceName].resolved
			end
			local columns = params.columns
			if type(columns) ~= "table" or #columns == 0 then
				return
			end
			if resolved == nil then
				error("Bulk property patch has columns without a resolved tree")
			end
			session.snapshot.bulkProperties = session.snapshot.bulkProperties or {}
			if session.bulkExpectedProperties == nil then
				session.bulkExpectedProperties = {}
				session.activeBulkWrite = { nil, nil, nil, nil }
				if ctx.setBulkExpectedProperties then
					ctx.setBulkExpectedProperties(session.bulkExpectedProperties, session.activeBulkWrite)
				end
			elseif session.activeBulkWrite == nil then
				session.activeBulkWrite = { nil, nil, nil, nil }
				if ctx.setBulkExpectedProperties then
					ctx.setBulkExpectedProperties(session.bulkExpectedProperties, session.activeBulkWrite)
				end
			end
			local bulkExpected = session.bulkExpectedProperties
			local activeBulkWrite = session.activeBulkWrite
			local ATTR_NIL = {}
			local returnOldValues = params.returnOldValues == true
			stepStarted = os.clock()
			local decodedColumns = {}
			for _, column in ipairs(columns) do
				local colKind = if type(column.kind) == "string" and column.kind ~= "" then column.kind else "property"
				local propName = tostring(column.propertyName or "")
				local encoding = tostring(column.encoding or "")
				local count = tonumber(column.count) or 0
				if propName == "" or count < 0 or count % 1 ~= 0 then
					error("Invalid bulk property column descriptor")
				end
				if count == 0 then
					continue
				end
				local isAssertColumn = colKind == "assert_model_scale" or colKind == "assert_model_pivot"
				if not isAssertColumn then
					stats.expectedFields += count
				end
				local function sized(field: string, bytes: number): buffer
					local decoded = EncodingService:Base64Decode(buffer.fromstring(column[field]))
					if buffer.len(decoded) ~= bytes then
						error(`Bulk property {field} buffer size mismatch for {propName}`)
					end
					return decoded
				end
				local rowsBuf = sized("rows", count * 4)
				local desired: { any }
				local isEnumPalette = false
				if encoding == "f32_const" or encoding == "f64_const" or encoding == "bool_const" then
					desired = table.create(count, column.value)
					encoding = string.sub(encoding, 1, -7)
				elseif encoding == "f32" then
					local values = sized("values", count * 4)
					desired = table.create(count)
					for idx = 1, count do
						desired[idx] = buffer.readf32(values, (idx - 1) * 4)
					end
				elseif encoding == "i32" then
					local values = sized("values", count * 4)
					desired = table.create(count)
					for idx = 1, count do
						desired[idx] = buffer.readi32(values, (idx - 1) * 4)
					end
				elseif encoding == "f64" then
					local values = sized("values", count * 8)
					desired = table.create(count)
					for idx = 1, count do
						desired[idx] = buffer.readf64(values, (idx - 1) * 8)
					end
				elseif encoding == "bool" then
					local values = sized("values", count)
					desired = table.create(count)
					for idx = 1, count do
						desired[idx] = buffer.readu8(values, idx - 1) ~= 0
					end
				elseif encoding == "vector3" or encoding == "color3" then
					local values = sized("values", count * 12)
					local new: (number, number, number) -> any = if encoding == "vector3" then Vector3.new else Color3.new
					desired = table.create(count)
					for idx = 1, count do
						local at = (idx - 1) * 12
						desired[idx] =
							new(buffer.readf32(values, at), buffer.readf32(values, at + 4), buffer.readf32(values, at + 8))
					end
				elseif encoding == "cframe" then
					local values = sized("values", count * 48)
					desired = table.create(count)
					for idx = 1, count do
						local at = (idx - 1) * 48
						desired[idx] = CFrame.new(
							buffer.readf32(values, at),
							buffer.readf32(values, at + 4),
							buffer.readf32(values, at + 8),
							buffer.readf32(values, at + 12),
							buffer.readf32(values, at + 16),
							buffer.readf32(values, at + 20),
							buffer.readf32(values, at + 24),
							buffer.readf32(values, at + 28),
							buffer.readf32(values, at + 32),
							buffer.readf32(values, at + 36),
							buffer.readf32(values, at + 40),
							buffer.readf32(values, at + 44)
						)
					end
				elseif encoding == "indexed" then
					local rawPalette = column.palette
					if type(rawPalette) ~= "table" then
						error(`Bulk property indexed column missing palette for {propName}`)
					end
					local indices = sized("indices", count * 4)
					local function decoded(raw: any, name: string): any
						local okDecode, value = decodeValue(raw, name)
						if not okDecode then
							error(`Failed to decode bulk {colKind} value for {name}: {value}`)
						end
						return value
					end
					local palette = table.create(#rawPalette)
					isEnumPalette = colKind == "property" and #rawPalette > 0
					for slot = 1, #rawPalette do
						local raw = rawPalette[slot]
						if colKind == "attributes_replace" then
							local map: { [string]: any } = {}
							for attrKey, rawAttrVal in pairs(if type(raw) == "table" then raw else {}) do
								map[tostring(attrKey)] = decoded(rawAttrVal, tostring(attrKey))
							end
							palette[slot] = map
						elseif colKind == "attribute" and (raw == nil or (type(raw) == "table" and raw._type == "AttributeDelete")) then
							palette[slot] = nil
						else
							palette[slot] = decoded(raw, propName)
							isEnumPalette = isEnumPalette and typeof(palette[slot]) == "EnumItem"
						end
					end
					desired = table.create(count)
					for idx = 1, count do
						desired[idx] = palette[buffer.readu32(indices, (idx - 1) * 4) + 1]
					end
				else
					error(`Unsupported bulk property encoding {encoding}`)
				end
				decodedColumns[#decodedColumns + 1] = {
					kind = colKind,
					propName = propName,
					encoding = encoding,
					count = count,
					rowsBuf = rowsBuf,
					desired = desired,
					isEnumPalette = isEnumPalette,
					skipIdx = nil :: number?,
					rollbackInstances = table.create(count),
					rollbackOldValues = table.create(count),
					rollbackNodeIds = if returnOldValues then table.create(count) else {},
					rollbackCount = 0,
				}
			end
			BridgeConnection.profileStep("bulk: decode columns", stepStarted)

			local abs = math.abs
			local FLOAT32_EPSILON = 2 ^ -23

			local function f32NumbersEqual(a: number, b: number): boolean
				if a == b then
					return true
				end
				if a ~= a and b ~= b then
					return true
				end
				return abs(a) < math.huge
					and abs(b) < math.huge
					and abs(a - b) <= 4 * FLOAT32_EPSILON * math.max(1, abs(a), abs(b))
			end

			local function cframesClose(a: any, b: CFrame): boolean
				if a == b then
					return true
				end
				if typeof(a) ~= "CFrame" then
					return false
				end
				local ax, ay, az = a.X, a.Y, a.Z
				local bx, by, bz = b.X, b.Y, b.Z
				if
					(abs(ax - bx) > 2e-4 and not f32NumbersEqual(ax, bx))
					or (abs(ay - by) > 2e-4 and not f32NumbersEqual(ay, by))
					or (abs(az - bz) > 2e-4 and not f32NumbersEqual(az, bz))
				then
					return false
				end
				return BridgeValueEquality.valuesEqual(a, b)
			end

			local function attrValuesEqual(a: any, b: any): boolean
				if a == b then
					return true
				end
				if a == nil or b == nil then
					return false
				end
				return exactValuesEqual(a, b)
			end

			local function attrMapsEqual(cur: { [string]: any }, desired: { [string]: any }): boolean
				for k, v in pairs(cur) do
					if not isEngineManagedAttribute(k) then
						local dv = desired[k]
						if dv == nil or not attrValuesEqual(v, dv) then
							return false
						end
					end
				end
				for k in pairs(desired) do
					if not isEngineManagedAttribute(k) and cur[k] == nil then
						return false
					end
				end
				return true
			end

			local function ensureColumnSnapshotEntry(col: any)
				local entry = col.snapshotEntry
				if entry == nil then
					entry = {
						kind = col.kind,
						propertyName = col.propName,
						instances = col.rollbackInstances,
						oldValues = col.rollbackOldValues,
						nilSentinel = ATTR_NIL,
						count = 0,
					}
					col.snapshotEntry = entry
					local bulkSnapshots = session.snapshot.bulkProperties
					bulkSnapshots[#bulkSnapshots + 1] = entry
				end
				return entry
			end

			local function nodeInstance(col: any, idx: number): (any, number)
				local nodeId = buffer.readu32(col.rowsBuf, (idx - 1) * 4)
				local instance = if nodeId == 0 then service else resolved[nodeId]
				if instance == nil then
					error(`Bulk {col.kind} column {col.propName} references missing tree node {nodeId}`)
				end
				return instance, nodeId
			end

			for _, col in ipairs(decodedColumns) do
				if col.kind ~= "assert_model_scale" and col.kind ~= "assert_model_pivot" then
					continue
				end
				for idx = 1, col.count do
					local instance = nodeInstance(col, idx)
					local expected = col.desired[idx]
					if col.kind == "assert_model_scale" then
						local okScale, actualScale = pcall(instance.GetScale, instance)
						if not okScale or type(actualScale) ~= "number" or not f32NumbersEqual(actualScale, expected) then
							stats.fallbackFullCapture = true
							stats.fallbackReason = "model_scale"
							return
						end
					elseif col.propName == "WorldPivotUnset" then
						session.unsetPivotChecks = session.unsetPivotChecks or {}
						table.insert(session.unsetPivotChecks, { model = instance, prePivot = instance.WorldPivot })
					elseif not cframesClose(instance.WorldPivot, expected) then
						stats.fallbackFullCapture = true
						stats.fallbackReason = "model_pivot"
						return
					end
				end
			end

			local preTerrainDigest: string? = nil
			local noYieldUntil = 0
			local function maybeYield()
				if noYieldUntil > 0 then
					if os.clock() < noYieldUntil then
						return
					end
					preTerrainDigest = nil
					noYieldUntil = 0
				end
				if yieldForBudget() then
					assertActive()
				end
			end

			local sameByEncoding: { [string]: (any, any) -> boolean } = {
				f32 = function(a: any, b: number): boolean
					return type(a) == "number" and f32NumbersEqual(a, b)
				end,
				vector3 = function(a: any, b: Vector3): boolean
					return f32NumbersEqual(a.X, b.X) and f32NumbersEqual(a.Y, b.Y) and f32NumbersEqual(a.Z, b.Z)
				end,
				color3 = function(a: any, b: Color3): boolean
					return f32NumbersEqual(a.R, b.R) and f32NumbersEqual(a.G, b.G) and f32NumbersEqual(a.B, b.B)
				end,
				cframe = cframesClose,
			}

			local function writeAttribute(instance: Instance, key: string, value: any)
				local expectedAttrs = bulkExpected["@attributes"]
				if expectedAttrs == nil then
					expectedAttrs = {}
					bulkExpected["@attributes"] = expectedAttrs
				end
				local perInst = expectedAttrs[instance]
				if perInst == nil then
					perInst = { keys = {}, relayPending = 0, relaySnapshot = nil, nilSentinel = ATTR_NIL }
					expectedAttrs[instance] = perInst
				end
				local snapshot = perInst.relaySnapshot
				if snapshot == nil then
					snapshot = instance:GetAttributes()
					perInst.relaySnapshot = snapshot
				end
				perInst.keys[key] = if value == nil then ATTR_NIL else value
				activeBulkWrite[1] = instance
				activeBulkWrite[2] = "@attribute"
				activeBulkWrite[3] = key
				activeBulkWrite[4] = value
				activeBulkWrite[5] = false
				instance:SetAttribute(key, value)
				if activeBulkWrite[5] ~= true then
					perInst.relayPending += 1
				end
				activeBulkWrite[1] = nil
				snapshot[key] = value
				stats.attributeUpdated += 1
			end

			local function noteNotKept(col: any, instance: Instance, desired: any)
				local message = `Studio did not retain {col.kind} {col.propName} on {instance:GetFullName()}`
				if col.kind ~= "property" and col.kind ~= "attribute" then
					error(message)
				end
				local pathSegments, pathOrdinals = BridgeIdentity.getRefPathParts(instance)
				local change = {
					service = serviceName, pathSegments = pathSegments, pathOrdinals = pathOrdinals,
					className = instance.ClassName,
				}
				recordRefusedWrite(stats, change, col.kind, col.propName, ctx.serializeValue(desired), message, message,
					instance, ctx)
			end

			local followers = session.snapshot.followers
			local function writePart(joint: Instance, name: string, part: Instance?)
				BridgeFollowers.beforeWrite(followers, joint, name, part, readProperty, ctx.getPropertySchema, ctx.noteWriting)
				BridgeEditorSync._partWriter(ctx)(joint, name, part)
			end
			local placesParts = followers.rowsPlace == true
			for _, col in ipairs(decodedColumns) do
				placesParts = placesParts or col.kind == "property" and col.propName == "CFrame"
			end
			for _, col in ipairs(if placesParts then decodedColumns else {}) do
				if col.kind == "property" and (col.propName == "C0" or col.propName == "C1" or col.propName == "Enabled") then
					for idx = 1, col.count do
						local instance = nodeInstance(col, idx)
						BridgeFollowers.expectWrite(followers, instance, col.propName, false)
					end
				end
			end

			local function applyColumn(col: any, first: number, last: number)
				local colKind, propName, encoding = col.kind, col.propName, col.encoding
				local rowsBuf, desiredValues, skipIdx = col.rowsBuf, col.desired, col.skipIdx
				local isProperty, isAttribute, isTag = colKind == "property", colKind == "attribute", colKind == "tag"
				local same: ((any, any, any) -> boolean)? = nil
				local expectedFor: { [any]: any } = nil :: any
				if isTag then
					bulkExpected["@tags"] = bulkExpected["@tags"] or {}
					expectedFor = bulkExpected["@tags"][propName] or {}
					bulkExpected["@tags"][propName] = expectedFor
				elseif isAttribute then
					same = attrValuesEqual
				elseif isProperty then
					expectedFor = bulkExpected[propName] or {}
					bulkExpected[propName] = expectedFor
					same = sameByEncoding[encoding]
					if encoding == "indexed" and not col.isEnumPalette then
						same = function(current, desired, instance)
							return propertyValuesEqual(instance, propName, current, desired)
						end
					end
				else
					same = attrMapsEqual
				end
				if ctx.noteBulkExportChange then
					-- A held proof names no more of a service than this.
					local written = nil
					if last - first < 256 then
						written = {}
						for idx = first, last do
							written[#written + 1] = nodeInstance(col, idx)
						end
					end
					ctx.noteBulkExportChange(
						serviceName,
						if colKind == "tag" then "Tags" elseif colKind == "property" then propName else "Attributes",
						written
					)
				end
				local isCFrame = isProperty and encoding == "cframe"
				local mayLead = isProperty and BridgeFollowers.mayLead(propName)
				local describes = false
				for _, className in { "HumanoidDescription", "BodyPartDescription", "AccessoryDescription" } do
					describes = describes or isProperty and RbxDomModule.findCanonicalPropertyDescriptor(className, propName) ~= nil
				end
				local function assign(instance: any, desired: any)
					if
						mayLead
						and next(followers.joints) ~= nil
						and (followers.rowsPlace or propName == "CFrame" and instance:IsA("BasePart"))
					then
						BridgeFollowers.loosen(followers, writePart)
					end
					expectedFor[instance] = desired
					if describes and string.find(instance.ClassName, "Description", 1, true) then
						ctx.expectPropertyEvent(instance, propName, desired)
					end
					local alone = mayLead
						and BridgeFollowers.beforeWrite(followers, instance, propName, desired, readProperty, ctx.getPropertySchema, ctx.noteWriting)
					activeBulkWrite[1] = instance
					activeBulkWrite[2] = propName
					activeBulkWrite[3] = desired
					if alone then
						BridgeFollowers.place(instance, desired, ctx.noteWriting)
					else
						setColumnValue(instance, propName, desired, followers, ctx)
					end
					activeBulkWrite[1] = nil
					if propName == "CollisionGroup" then
						BridgeCollisionGroups.noteWrite(stats, desired)
					end
				end
				local yields = last > first
				local rollbackInstances = col.rollbackInstances
				local rollbackOldValues = col.rollbackOldValues
				local rollbackNodeIds = col.rollbackNodeIds
				local rollbackCount = col.rollbackCount
				local snapEntry = col.snapshotEntry
				local updated, noops, verified = 0, 0, 0
				if isCFrame then
					for idx = first, last do
						local nodeId = buffer.readu32(rowsBuf, (idx - 1) * 4)
						local instance = if nodeId == 0 then service else resolved[nodeId]
						if instance ~= nil then
							expectedFor[instance] = desiredValues[idx]
						end
					end
				end
				for idx = first, last do
					if idx == skipIdx then
						continue
					end
					if yields and idx % 2048 == 0 then
						maybeYield()
					end
					local nodeId = buffer.readu32(rowsBuf, (idx - 1) * 4)
					local instance: any = if nodeId == 0 then service else resolved[nodeId]
					if instance == nil then
						error(`Bulk {colKind} column {propName} references missing tree node {nodeId}`)
					end
					local desired = desiredValues[idx]
					local current
					if isProperty then
						current = instance[propName]
					elseif isAttribute then
						current = instance:GetAttribute(propName)
					elseif isTag then
						current = CollectionService:HasTag(instance, propName)
					else
						current = instance:GetAttributes()
					end
					if current == desired or (same ~= nil and same(current, desired, instance)) then
						noops += 1
						verified += 1
						continue
					end
					if snapEntry == nil then
						snapEntry = ensureColumnSnapshotEntry(col)
					end
					rollbackCount += 1
					rollbackInstances[rollbackCount] = instance
					rollbackOldValues[rollbackCount] = if current == nil and not isProperty then ATTR_NIL else current
					col.rollbackCount = rollbackCount
					snapEntry.count = rollbackCount
					if returnOldValues then
						rollbackNodeIds[rollbackCount] = nodeId
					end
					session.mutated = true
					updated += 1
					local after
					if isProperty then
						assign(instance, desired)
						if isCFrame then
							continue
						end
						after = instance[propName]
					elseif isAttribute then
						writeAttribute(instance, propName, desired)
						after = instance:GetAttribute(propName)
					elseif isTag then
						expectedFor[instance] = desired
						activeBulkWrite[1] = instance
						activeBulkWrite[2] = "Tags"
						activeBulkWrite[3] = nil
						if desired then
							CollectionService:AddTag(instance, propName)
						else
							CollectionService:RemoveTag(instance, propName)
						end
						activeBulkWrite[1] = nil
						after = CollectionService:HasTag(instance, propName)
					else
						for k in pairs(current) do
							if not isEngineManagedAttribute(k) and desired[k] == nil then
								writeAttribute(instance, k, nil)
							end
						end
						for k, v in pairs(desired) do
							if not isEngineManagedAttribute(k) and not attrValuesEqual(current[k], v) then
								writeAttribute(instance, k, v)
							end
						end
						after = instance:GetAttributes()
					end
					if after == desired or (same ~= nil and same(after, desired, instance)) then
						verified += 1
					elseif isProperty and propertyValuesEqual(instance, propName, after, desired) then
						stats.exactRetained = false
						verified += 1
					else
						noteNotKept(col, instance, desired)
					end
				end
				if isCFrame and updated > 0 then
					verified = 0
					local retried = {}
					for idx = first, last do
						if idx == skipIdx then
							continue
						end
						if yields and idx % 2048 == 0 then
							maybeYield()
						end
						local nodeId = buffer.readu32(rowsBuf, (idx - 1) * 4)
						local instance: any = if nodeId == 0 then service else resolved[nodeId]
						local desired = desiredValues[idx]
						if cframesClose(instance[propName], desired) then
							verified += 1
						else
							assign(instance, desired)
							retried[#retried + 1] = idx
						end
					end
					for _, idx in ipairs(retried) do
						local instance = nodeInstance(col, idx)
						if cframesClose(instance[propName], desiredValues[idx]) then
							verified += 1
						else
							noteNotKept(col, instance, desiredValues[idx])
						end
					end
				end
				col.rollbackCount = rollbackCount
				if isProperty or isTag then
					stats.propertyUpdated += updated
				end
				stats.noops += noops
				stats.verified += verified
			end

			if (params.commit ~= nil or expectedTerrainDigest ~= nil) and type(ctx.captureTerrainProof) == "function" then
				local treeState = session.bulkTrees[serviceName]
				local terrainNodeId = if treeState ~= nil then treeState.terrainNodeId else nil
				local prevMutated = session.mutated
				local preTerrainSnapshotStart = #session.snapshot.bulkProperties
				local terrainColumns = {}
				for _, col in ipairs(decodedColumns) do
					if terrainNodeId == nil or col.kind ~= "property" then
						continue
					end
					local lo, hi = 1, col.count
					while lo <= hi do
						local mid = bit32.rshift(lo + hi, 1)
						local nodeId = buffer.readu32(col.rowsBuf, (mid - 1) * 4)
						if nodeId == terrainNodeId then
							applyColumn(col, mid, mid)
							col.skipIdx = mid
							terrainColumns[#terrainColumns + 1] = col
							break
						elseif nodeId < terrainNodeId then
							lo = mid + 1
						else
							hi = mid - 1
						end
					end
				end
				local okT, digest = pcall(BridgeEditorSync._undoHistory.withUnpaused, ctx.captureTerrainProof)
				if expectedTerrainDigest ~= nil and (not okT or digest ~= expectedTerrainDigest) then
					for index = #terrainColumns, 1, -1 do
						local col = terrainColumns[index]
						if col.rollbackCount > 0 then
							local instance, oldValue = col.rollbackInstances[1], col.rollbackOldValues[1]
							bulkExpected[col.propName][instance] = oldValue
							instance[col.propName] = oldValue
							col.rollbackCount = 0
							col.snapshotEntry = nil
							table.clear(col.rollbackInstances)
							table.clear(col.rollbackOldValues)
							table.clear(col.rollbackNodeIds)
						end
					end
					local bulkSnapshots = session.snapshot.bulkProperties
					for snapIdx = #bulkSnapshots, preTerrainSnapshotStart + 1, -1 do
						bulkSnapshots[snapIdx] = nil
					end
					session.mutated = prevMutated
					stats.propertyUpdated = 0
					stats.noops = 0
					stats.verified = 0
					stats.fallbackFullCapture = true
					stats.fallbackReason = "terrain_digest"
					return
				end
				if okT and type(digest) == "string" then
					assertActive()
					preTerrainDigest = digest
					noYieldUntil = os.clock() + 0.50
				end
			end

			stepStarted = os.clock()
			if noYieldUntil == 0 and initialNoYieldUntil ~= nil and os.clock() < initialNoYieldUntil then
				noYieldUntil = initialNoYieldUntil
			end
			for _, col in ipairs(decodedColumns) do
				if col.kind == "assert_model_scale" or col.kind == "assert_model_pivot" then
					continue
				end
				if col.kind == "attribute" and isEngineManagedAttribute(col.propName) then
					stats.noops += col.count
					stats.verified += col.count
				else
					applyColumn(col, 1, col.count)
				end
			end
			BridgeFollowers.fasten(followers, writePart)
			if stats.propertyUpdated > 0 and type(session.unsetPivotChecks) == "table" then
				for _, entry in ipairs(session.unsetPivotChecks) do
					local model = entry.model
					if model ~= nil and model.Parent ~= nil and (model :: any).PrimaryPart == nil then
						local postPivot = (model :: any).WorldPivot
						if cframesClose(postPivot, entry.prePivot) then
							local okBB, bb = pcall((model :: any).GetBoundingBox, model)
							if okBB and typeof(bb) == "CFrame" and not cframesClose(postPivot, bb) then
								stats.fallbackFullCapture = true
								stats.fallbackReason = "model_pivot"
								return
							end
						end
					end
				end
			end
			BridgeConnection.profileStep("bulk: apply loop", stepStarted)
			if returnOldValues then
				local NAN_SENTINEL = {}
				local NIL_SENTINEL = {}
				local function canonicalSerializedKey(val: any): string
					local t = type(val)
					if val == nil then
						return "n"
					elseif t == "boolean" then
						return if val then "b1" else "b0"
					elseif t == "number" then
						if val ~= val then
							return "fnan"
						end
						return "f" .. string.format("%.17g", val)
					elseif t == "string" then
						return "s" .. tostring(#val) .. ":" .. val
					elseif t == "table" then
						local keyList = {}
						for k in pairs(val) do
							keyList[#keyList + 1] = tostring(k)
						end
						table.sort(keyList)
						local parts = table.create(#keyList)
						for idx = 1, #keyList do
							local ks = keyList[idx]
							local rawV = val[ks]
							if rawV == nil then
								local numK = tonumber(ks)
								if numK ~= nil then
									rawV = val[numK]
								end
							end
							parts[idx] = "k" .. tostring(#ks) .. ":" .. ks .. "=" .. canonicalSerializedKey(rawV)
						end
						return "t{" .. table.concat(parts, ";") .. "}"
					end
					local text = tostring(val)
					return "o" .. typeof(val) .. ":" .. tostring(#text) .. ":" .. text
				end
				local function serializedAttributes(oldMap: { [string]: any }): ({ [string]: any }, string)
					local serializedMap: { [string]: any } = {}
					local keys = {}
					for k in pairs(oldMap) do
						if not isEngineManagedAttribute(k) then
							keys[#keys + 1] = k
						end
					end
					table.sort(keys)
					local keyParts = table.create(#keys)
					for kIdx, k in ipairs(keys) do
						local sv = ctx.serializeValue(oldMap[k])
						serializedMap[k] = sv
						keyParts[kIdx] = "k" .. tostring(#k) .. ":" .. k .. "=" .. canonicalSerializedKey(sv)
					end
					return serializedMap, table.concat(keyParts, ";")
				end
				local function encoded(target: buffer): string
					return buffer.tostring(EncodingService:Base64Encode(target))
				end
				stepStarted = os.clock()
				local oldValueColumns = {}
				for _, col in ipairs(decodedColumns) do
					local rc = col.rollbackCount
					if rc == 0 then
						continue
					end
					maybeYield()
					local colKind = col.kind
					local encoding = if colKind == "tag" then "bool" elseif colKind == "property" then col.encoding else "indexed"
					local oldVals = col.rollbackOldValues
					local outRows = buffer.create(rc * 4)
					for i = 1, rc do
						buffer.writeu32(outRows, (i - 1) * 4, col.rollbackNodeIds[i])
					end
					local out: { [string]: any } = {
						kind = if colKind == "property" then nil else colKind,
						propertyName = if colKind == "attributes_replace" then "@attributes" else col.propName,
						encoding = encoding,
						count = rc,
						rows = encoded(outRows),
					}
					if encoding == "indexed" then
						local palette = {}
						local slots: { [any]: number } = {}
						local outIndices = buffer.create(rc * 4)
						for i = 1, rc do
							if i % 2048 == 0 then
								maybeYield()
							end
							local v = oldVals[i]
							local serialized, key: any = nil, nil
							if colKind == "attributes_replace" then
								serialized, key = serializedAttributes(v)
							else
								key = if v == nil then NIL_SENTINEL elseif v ~= v then NAN_SENTINEL else v
							end
							local slot = slots[key]
							if slot == nil then
								slot = #palette
								palette[slot + 1] = if colKind == "attributes_replace"
									then serialized
									elseif v == ATTR_NIL then { _type = "AttributeDelete" }
									else ctx.serializeValue(v)
								slots[key] = slot
							end
							buffer.writeu32(outIndices, (i - 1) * 4, slot)
						end
						out.palette = palette
						out.indices = encoded(outIndices)
					else
						local width = if encoding == "bool"
							then 1
							elseif encoding == "f64" then 8
							elseif encoding == "cframe" then 48
							elseif encoding == "vector3" or encoding == "color3" then 12
							else 4
						local outVals = buffer.create(rc * width)
						for i = 1, rc do
							if i % 2048 == 0 then
								maybeYield()
							end
							local v, at = oldVals[i], (i - 1) * width
							if encoding == "f32" then
								buffer.writef32(outVals, at, v)
							elseif encoding == "f64" then
								buffer.writef64(outVals, at, v)
							elseif encoding == "i32" then
								buffer.writei32(outVals, at, v)
							elseif encoding == "bool" then
								buffer.writeu8(outVals, at, if v then 1 else 0)
							elseif encoding == "vector3" then
								buffer.writef32(outVals, at, v.X)
								buffer.writef32(outVals, at + 4, v.Y)
								buffer.writef32(outVals, at + 8, v.Z)
							elseif encoding == "color3" then
								buffer.writef32(outVals, at, v.R)
								buffer.writef32(outVals, at + 4, v.G)
								buffer.writef32(outVals, at + 8, v.B)
							else
								local x, y, z, r00, r01, r02, r10, r11, r12, r20, r21, r22 = v:GetComponents()
								buffer.writef32(outVals, at, x)
								buffer.writef32(outVals, at + 4, y)
								buffer.writef32(outVals, at + 8, z)
								buffer.writef32(outVals, at + 12, r00)
								buffer.writef32(outVals, at + 16, r01)
								buffer.writef32(outVals, at + 20, r02)
								buffer.writef32(outVals, at + 24, r10)
								buffer.writef32(outVals, at + 28, r11)
								buffer.writef32(outVals, at + 32, r12)
								buffer.writef32(outVals, at + 36, r20)
								buffer.writef32(outVals, at + 40, r21)
								buffer.writef32(outVals, at + 44, r22)
							end
						end
						out.values = encoded(outVals)
					end
					oldValueColumns[#oldValueColumns + 1] = out
				end
				stats.oldValueColumns = oldValueColumns
				BridgeConnection.profileStep("bulk: encode old values", stepStarted)
			end
			if preTerrainDigest ~= nil then
				stats._preTerrainDigest = preTerrainDigest
			end
			end)
		end, debug.traceback)
		if session.activeBulkWrite ~= nil then
			session.activeBulkWrite[1] = nil
		end
		endSessionOperation(editorTransactions, transactionId, session)
		if not okApply then
			error(applyErr, 0)
		end
		if ctx.hasBulkSideEffectObserved and ctx.hasBulkSideEffectObserved() then
			stats.sideEffectObserved = true
			stats.exactRetained = false
		elseif ctx.isItemChangedActive and not ctx.isItemChangedActive() then
			stats.exactRetained = false
		end
		stats.lastMs = math.floor((os.clock() - started) * 1000 + 0.5)
		ctx.stats.requests += 1
		ctx.stats.lastMs = stats.lastMs
		ctx.stats.lastAtUnix = os.time()
		ctx.stats.lastOk = true
		ctx.stats.propertyUpdated += stats.propertyUpdated
		ctx.stats.attributeUpdated += stats.attributeUpdated
		ctx.stats.noops += stats.noops
		if session.mutated then
			session.state = "prepared"
		end
		stats.followers = TransactionState.followerCount(session)
		ctx.updateStatus()
		return stats
	end

	-- The bytes of a copy of each instance `places` name, without what stands
	-- below it and named by its number.
	function api.serializedCopies(places: { any }): string
		local copies = {}
		for index, instance in ipairs(NativeSerialization.chosenRoots(places)) do
			local copy = Instance.fromExisting(instance)
			copy.Name, copy.Archivable = tostring(index), true
			copies[index] = copy
		end
		local payload = SerializationService:SerializeInstancesAsync(copies)
		for _, copy in copies do
			copy:Destroy()
		end
		return buffer.tostring(EncodingService:Base64Encode(payload))
	end

	function api.requestCancellation()
		cancellationGeneration += 1
	end

	function api.cleanup()
		table.clear(persistentBulkTreeCache)
		local activeTransactions = {}
		for transactionId, session in pairs(editorTransactions) do
			if type(session) == "table" and session.snapshot ~= nil then
				activeTransactions[#activeTransactions + 1] = {
					transactionId = transactionId,
					session = session,
				}
			end
		end
		for _, entry in ipairs(activeTransactions) do
			local session = entry.session
			session.expireRequested = true
			if not expireSession(editorTransactions, entry.transactionId, session) then
				armSessionExpiry(editorTransactions, entry.transactionId, session)
			end
		end
		table.clear(reconcileSessions)
		for importId, session in pairs(binaryImports) do
			session.expireRequested = true
			if not expireSession(binaryImports, importId, session) then
				recordCleanupFailure("import cleanup", "Native import remains pending or retained: " .. importId)
			end
		end
		table.clear(completedBinaryImports)
		for exportId, session in pairs(binaryExports) do
			if type(session) == "table" then
				session.cancelled = true
				session.payloadReadyEvent:Fire()
				while session.activeSerializations > 0 do
					session.payloadReadyEvent.Event:Wait()
				end
				expireSession(binaryExports, exportId, session)
			else
				binaryExports[exportId] = nil
			end
		end
		if type(ctx.matchedSettingsInstancesByService) == "table" then
			table.clear(ctx.matchedSettingsInstancesByService)
		end
		if type(ctx.matchedSettingsIdByInstance) == "table" then
			table.clear(ctx.matchedSettingsIdByInstance)
			ctx.matchedSettingsIdVersion = (tonumber(ctx.matchedSettingsIdVersion) or 0) + 1
		end
	end

	return api
end

return BridgeEditorSync
