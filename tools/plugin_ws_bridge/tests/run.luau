local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

game = roblox.Instance.new("DataModel")
task = {
	delay = function() end,
}

local CandidateMatch = require("../BridgeCandidateMatch.module")
local Chunking = require("../BridgeChunking.module")
local Connection = require("../BridgeConnection.module")
require("../BridgeCreatorApi.module")
local Identity = require("../BridgeIdentity.module")
local InstanceSwap = require("../BridgeInstanceSwap.module")
local ReferenceOverlay = require("../BridgeReferenceOverlay.module")
local ReferenceRetarget = require("../BridgeReferenceRetarget.module")
local Settings = require("../BridgeSettings.module")
local TransactionUpload = require("../BridgeTransactionUpload.module")
local Update = require("../BridgeUpdate.module")
local ValueEquality = require("../BridgeValueEquality.module")
require("./value-rewrite-workloads")
require("./identity-workloads")
require("./work-budget-workloads")
require("./watchdog-workloads")
require("./overlay-workloads")
require("./performance-workloads")
require("./held-anchored-workloads")
require("./script-documents-workloads")
require("./open-externally-workloads")
require("./camera-policy-workloads")
require("./visit-workloads")
require("./transaction-source-workloads")
require("./transaction-recovery-workloads")
require("./transaction-recovery-lifecycle")
require("./transaction-recovery-retirement")
require("./transaction-recovery-replay")
require("./transaction-recovery-cost")
require("./transaction-recovery-cook")
require("./transaction-recovery-ownership")
require("./service-scope-workloads")
require("./renamed-service-export-workloads")
require("./font-transport-workloads")
require("./mesh-content-workloads")
require("./viewport-native-workloads")
require("./connection-workloads")
require("./corner-change-workloads")
require("./terrain-proof-workloads")
require("./expectation-lifetime-workloads")
require("./material-color-workloads")
require("./audio-attenuation-workloads")
require("./model-pivot-workloads")
require("./language-workloads")
require("./native-order-workloads")
require("./payload-receipt-workloads")
require("./collision-group-workloads")
require("./quiet-values-workloads")
require("./session-lock-workloads")
require("./coregui-dismiss-workloads")
require("./play-session-workloads")
require("./long-run-workloads")
require("./play-edits-workloads")
require("./play-names-workloads")
require("./servers-workloads")
require("./wait-reason-workloads")
require("./device-simulator-workloads")
require("./drag-workloads")
require("./walk-workloads")
require("./gaze-workloads")
require("./player-workloads")
require("./looks-ui-workloads")
require("./looks-workloads")
require("./sounds-workloads")
require("./machines-workloads")
require("./motion-workloads")
require("./pace-workloads")
require("./received-workloads")
require("./packaged-workloads")
require("./package-roots-workloads")
require("./uploads-workloads")
require("./notices-workloads")
require("./user-selection-workloads")
require("./value-writes-workloads")
require("./export-reads-workloads")
require("./whole-service-workloads")
require("./edit-transactions-workloads")
require("./tracked-push-workloads")
require("./sibling-order-workloads")
require("./sibling-burst-workloads")
require("./startup-workloads")
require("./creator-workloads")
require("./panel-layout-workloads")
require("./panel-workloads")
require("./review-tree-workloads")
require("./settings-id-scan-workloads")
require("./path-snapshot-workloads")
require("./reference-resolution-workloads")
require("./pushed-identity-workloads")
require("./imported-subtree-identity-workloads")
require("./push-read-back-workloads")
require("./separate-saves-workloads")
require("./plugins-workloads")
require("./runtime-answers-workloads")
require("./settings-rollback-workloads")

local function equal(actual, expected, label)
	if actual ~= expected then
		error(string.format("%s: expected %s, got %s", label, tostring(expected), tostring(actual)))
	end
end

local Runtime = require("../BridgePluginRuntime.module")
equal(type(Runtime.start), "function", "runtime module compilation")
do
	local deferred = {}
	task.defer = function(callback)
		deferred[#deferred + 1] = callback
	end
	local depth = 0
	local scope = {}
	local changes = {
		beginSuppress = function(_, receivedScope)
			equal(receivedScope, scope, "suppression scope forwarded")
			depth += 1
		end,
		endSuppress = function()
			depth -= 1
		end,
	}
	for _, shouldFail in { false, true } do
		local ok, result = pcall(Runtime.withSuppression, changes, function(params)
			equal(params, scope, "suppression params forwarded")
			if shouldFail then
				error("expected apply failure", 0)
			end
			return "applied"
		end, scope, scope)
		equal(ok, not shouldFail, "suppression preserves outcome")
		equal(result, if shouldFail then "expected apply failure" else "applied", "suppression result")
		equal(depth, 1, "suppression survives until deferred cleanup")
		table.remove(deferred, 1)()
		equal(depth, 0, "suppression cleans up after success and failure")
	end
	for _, case in {
		{ lease = false, asks = 1 },
		{ lease = true, outcome = { renamed = 1, missing = {} }, asks = 2 },
		{ outcome = { destroyed = 1 }, asks = 1 },
		{ lease = true, outcome = { missing = { "Workspace.Gone" } }, asks = 1 },
		{ lease = true, outcome = { refused = "no parent" }, asks = 1 },
		{ lease = true, outcome = { lost = { { "Workspace", "id" } } }, asks = 1 },
	} do
		local asked, ran = {}, 0
		local tracker = {
			beginSuppress = function() end,
			endSuppress = function() end,
			getState = function(params)
				asked[#asked + 1] = params
				return { ok = true, pushProofMatches = if params == "lease" then case.lease else nil }
			end,
		}
		local answer = Runtime.runEdit(tracker, function()
			ran += 1
			return { ok = true, results = { case.outcome } }
		end, { tracking = { lease = if case.lease ~= nil then "lease" else nil, release = "release" } })
		equal(ran, if case.lease == false then 0 else 1, "an edit runs only under its lease")
		equal(#asked, case.asks, "an edit that Studio took gives its lease back")
		equal(answer.lease ~= nil, case.lease ~= nil, "the lease is told")
		equal(answer.releaseResult ~= nil, asked[#asked] == "release", "the end of the lease is told")
	end
	task.defer = nil
end
local editorSyncSource = fs.readFile("tools/plugin_ws_bridge/BridgeEditorSync.module.luau")
do
	local first = assert(editorSyncSource:find("local function validateChangeList(", 1, true))
	local last = assert(editorSyncSource:find("local function addSnapshotMetadataTarget(", first, true))
	local checks = 0
	local validate = luau.load(editorSyncSource:sub(first, last - 1) .. "\nreturn validateMutationRequest", { environment = {
		denseArrayLength = function(values) return true, #values end,
		validateMutationPath = function() end,
		validatePropertyChange = function() checks += 1 end,
	} })()
	local ctx = { maxChangesPerRequest = 5000, allowedServices = { Workspace = true } }
	local changes = table.create(1000001, { service = "Workspace" })
	equal(pcall(validate, { propertyChanges = changes }, ctx), false, "direct mutation still enforces batch limit")
	equal(validate({ propertyChanges = changes }, ctx, false)[1], "Workspace", "transaction accepts aggregate metadata")
	equal(checks, 1000001, "aggregate metadata validates every row")
	changes[5001] = { service = "OutsideScope" }
	equal(pcall(validate, { propertyChanges = changes }, ctx, false), false, "aggregate metadata preserves service boundary")
end
do
	local first = assert(editorSyncSource:find("local function writePropertyForSync(", 1, true))
	local last = assert(editorSyncSource:find("local function setAttributeForSync(", first, true))
	local source = editorSyncSource:sub(first, last - 1) .. "\nreturn writePropertyForSync"
	for _, case in {
		{ property = "CollisionFidelity", class = "MeshPart", delay = 0, ok = true },
		{ property = "CollisionFidelity", class = "MeshPart", delay = 3, ok = true },
		{ property = "CollisionFidelity", class = "MeshPart", delay = 100, ok = false },
		{ property = "Transparency", class = "MeshPart", delay = 3, ok = false },
		{ property = "CollisionFidelity", class = "Part", delay = 3, ok = false },
	} do
		local waits, elapsed, cancelled, sampled = 0, 0, 0, 0
		local current, expected = "Box", {}
		local instance = { IsA = function(_, class)
			return class == case.class or class == "TriangleMeshPart" and case.class == "MeshPart"
		end }
		local write = luau.load(source, { environment = {
			writeProperty = function()
				equal(expected.writing, true, "an event inside the setter is of the write")
				if case.delay == 0 then current = "Hull" end
				return true, nil
			end,
			readProperty = function() return true, current end,
			valuesEqual = function(a, b) return a == b end,
			propertyValuesEqual = function(_, _, a, b) return a == b end,
			markLiveMutation = function() end,
			cancelExpectedEvent = function(_, token) equal(token, expected, "write token"); cancelled += 1 end,
			BridgeFollowers = { beside = function() end },
			os = { clock = function() return elapsed end },
			RunService = { Heartbeat = { Wait = function()
				waits += 1
				elapsed += 1
				if waits >= case.delay then current = "Hull" end
			end } },
		} })()
		local ok = write(instance, case.property, "Hull", {
			expectPropertyEvent = function() return expected end,
			noteWriting = function() end,
			samplePropertyChange = function(target, property)
				equal(target, instance, "sample verified instance")
				equal(property, "CollisionFidelity", "sample asynchronous geometry only")
				equal(current, "Hull", "sample after cooking completes")
				sampled += 1
			end,
			assertSessionOwnership = function() end,
		})
		equal(ok, case.ok, "asynchronous collision write outcome")
		equal(cancelled, if case.ok then 0 else 1, "expected event retained until confirmed")
		equal(sampled, if case.ok then 1 else 0, "only completed writes update tracking")
		equal(waits, if case.property == "CollisionFidelity" and case.class == "MeshPart" then math.min(case.delay, 10) else 0, "only asynchronous geometry waits, bounded")
	end
end
do
	local first = assert(editorSyncSource:find("function TransactionState.captureMeshGeometry(", 1, true))
	local last = assert(editorSyncSource:find("function TransactionState.captureProperties(", first, true))
	local captures, destroyed, applied = 0, 0, {}
	local mesh = { IsA = function(_, class) return class == "MeshPart" end }
	local other = table.clone(mesh)
	local state = {}
	luau.load(editorSyncSource:sub(first, last - 1), { environment = {
		TransactionState = state,
		isMeshGeometryProperty = function(name) return name == "UnscaledCofm" or name == "UnscaledVolume" end,
		readProperty = function() return false, nil end,
		BridgeParallel = { newWorkBudget = function() return function() end end },
		Instance = { new = function()
			return {
				ApplyMesh = function(_, original) table.insert(applied, original) end,
				Destroy = function() destroyed += 1 end,
			}
		end },
		SerializationService = { SerializeInstancesAsync = function(_, roots)
			equal(#roots, 2, "snapshot geometry only")
			captures += 1
			return "serialized geometry"
		end },
	} })()
	local seen, properties, unreadable, meshes = {}, {}, {}, {}
	state.captureProperty(mesh, "Transparency", seen, properties, unreadable, meshes)
	equal(#meshes, 0, "ordinary mesh property needs no geometry snapshot")
	state.captureProperty(mesh, "UnscaledCofm", seen, properties, unreadable, meshes)
	state.captureProperty(mesh, "UnscaledVolume", seen, properties, unreadable, meshes)
	state.captureProperty(mesh, "CollisionFidelity", seen, properties, unreadable, meshes)
	state.captureProperty(other, "CollisionFidelity", {}, properties, unreadable, meshes)
	equal(#properties, 0, "unreadable fields retain geometry rollback")
	equal(state.captureMeshGeometry(meshes), "serialized geometry", "rollback retains serialized values")
	equal(captures, 1, "one geometry snapshot for all meshes")
	equal(#applied == 2 and applied[1] == mesh and applied[2] == other, true, "snapshot original geometry")
	equal(destroyed, 2, "temporary meshes released")
end
local editorSyncCompiled, editorSyncCompileError = pcall(luau.compile, editorSyncSource)
if not editorSyncCompiled then
	error("editor sync module compilation failed: " .. tostring(editorSyncCompileError))
end

do
	-- Run the shipped export negotiation/lifecycle with serializer boundaries
	-- mocked. Native capture must not also create jobs or identity carriers.
	local first = assert(editorSyncSource:find("function api.beginBinaryExport(", 1, true))
	local last = assert(editorSyncSource:find("function api.getBinaryExportState(", first, true))
	for _, nativeRequested in { false, true } do
		for _, nonArchivable in { false, true } do
			local api, exports = {}, {}
			local starts, carriers, jobs, finished, destroyed = 0, 0, 0, 0, 0
			local ignore
			local attributesWatched = false
			local child = {}
			local service = { GetChildren = function() return {child} end }
			local state = {
				instances = {service, child}, classNames = {"Workspace", "Part"},
				nativeStructureGeneration = 7,
				nonArchivableInstances = if nonArchivable then {child} else {},
				nativeNonArchivableIndices = if nonArchivable then {2} else {},
			}
			local ctx = {
				allowedServices = {Workspace = true},
				includeExportInstance = function() return true end,
				prepareNativeState = function() return state end,
				readRootProperties = function() return {Gravity = 196.2} end,
				getPropertySchema = function() return {} end,
			}
			local native = {
				snapshotMarker = function() return {} end,
				startWorkers = function() starts += 1 end,
				prepareRoots = function(_, group)
					carriers += 1
					group.identityCarrierCount = 1
				end,
				nonArchivableInstances = function() return state.nonArchivableInstances end,
				appendJob = function()
					equal(attributesWatched, true, "attributes guarded before serialization")
					jobs += 1
				end,
				finishSchedule = function(session, _, _, startIndex)
					if startIndex == 1 then jobs += 1 end
					session.serializationScheduleReady = true
				end,
			}
			native.appendServiceJobs = function(session, service, roots)
				native.appendJob(session, service, { service }, roots, native.nonArchivableInstances(session, { service }))
			end
			local push = { mutated = true, leaseId = "lease" }
			luau.load(editorSyncSource:sub(first, last - 1), { environment = {
				api = api, ctx = ctx, binaryExports = exports, NativeSerialization = native,
				BridgeConnection = Connection,
				BridgeParallel = { newWorkBudget = function() return function() return false end end },
				editorTransactions = { push }, settleTransactions = function() end,
				pruneExpiredSessions = function() end, armSessionExpiry = function() end,
				captureOperationCancellation = function() return {} end,
				assertSessionOwnership = function() end, currentRequestLeaseId = function() return "lease" end,
				ReferenceOverlay = {
					beginNativeGuard = function(_, allProperties, ignored)
						equal(allProperties, true, "capture guards properties")
						ignore = ignored
						return {}
					end,
					assertNativeGuard = function() end,
					watchNativeDescendantAttributes = function(_, serviceName, instances)
						equal(serviceName, "Workspace", "guard service")
						equal(instances, state.instances, "guard reuses prepared instances")
						attributesWatched = true
					end,
					finishNativeGuard = function() finished += 1 end,
				},
				game = {GetService = function() return service end},
				Instance = {new = function() return {Fire = function() end, Destroy = function() destroyed += 1 end} end},
			} })()
			local request = {exportId = "test", partitioned = true, nativeCapture = nativeRequested}
			equal(pcall(api.beginBinaryExport, request), false, "a push that still writes is not read")
			push.commitPrepared = true
			local result = api.beginBinaryExport(request)
			local selected = nativeRequested
			equal(result.nativeCapture, selected, "native mode negotiation")
			equal(starts, if selected then 0 else 1, "one serializer backend")
			equal(carriers, if selected then 0 else 1, "native identities need no carriers")
			equal(jobs, if selected then 0 else 1, "native capture creates no plugin job")
			equal(ignore.archivable, not selected, "native capture observes outside Archivable changes")
			equal(exports.test.leaseId, "lease", "capture lease retained")
			equal(result.groups[1].nonArchivableIndices[1], if nonArchivable then 2 else nil, "Archivable metadata retained")
			exports.test.onExpire()
			exports.test.onExpire()
			equal(finished, 1, "guard closed once")
			equal(destroyed, 1, "export signal closed once")
		end
	end
end

do
	-- Exercise the production cache proof functions without a Studio serializer.
	local first = assert(editorSyncSource:find("local NativeSerialization = {}", 1, true))
	local last = assert(editorSyncSource:find("function NativeSerialization.appendIdentityCarriers", first, true))
	local proofs = {}
	local native = luau.load(editorSyncSource:sub(first, last - 1) .. "\nreturn NativeSerialization", {
		environment = { nativePayloadProofs = proofs },
	})()
	local revision = 10
	local tracking = true
	local session = {
		ctx = {
			isStudioChangeTracking = function() return tracking end,
			studioChangeGeneration = function() return 1 end,
			nativeExportGeneration = function() return revision end,
		},
		originalNonArchivableInstances = {}, cachedPayloadProofs = {},
		payloadHashes = {}, payloadSizes = {}, serializationJobs = {}, pendingPayloads = 0,
		payloadKeys = {}, partsByService = {},
		payloadReadyEvent = { Fire = function() end },
	}
	for _ = 1, 100 do
		local proof = { generations = native.captureGenerations(session, { "StarterGui" }), payloadHash = "hash", totalBytes = 42 }
		proofs.StarterGui = proof
		native.appendJob(session, "StarterGui", { "StarterGui" }, {}, {}, 1)
		equal(session.cachedPayloadProofs.StarterGui.proof, proof, "unchanged export reuses bytes")
		session.cachedPayloadProofs.StarterGui = nil
		revision += 1 -- Camera structure/content changes, without a Live Sync edit.
		equal(native.proofMatches(session, proof), false, "ignored live edit still invalidates export")
		local jobs = #session.serializationJobs
		native.appendJob(session, "StarterGui", { "StarterGui" }, {}, {}, 1)
		equal(#session.serializationJobs, jobs + 1, "changed export serializes fresh bytes")
		equal(session.cachedPayloadProofs.StarterGui, nil, "stale bytes are not offered")
	end
	tracking = false
	assert(native.captureGenerations(session, { "StarterGui" }) == nil)
	assert(not native.proofMatches(session, proofs.StarterGui))
	tracking = true
	local jobs = #session.serializationJobs
	assert(native.captureGenerations(session, { "Workspace" }) == nil)
	session.chosen = true
	assert(native.captureGenerations(session, { "ServerStorage" }) == nil)
	session.chosen = nil
	assert(native.captureGenerations(session, { "ServerStorage", "Workspace" }) == nil)
	native.appendJob(session, "Workspace", { "Workspace" }, {}, {}, 1)
	equal(#session.serializationJobs, jobs + 1, "Terrain voxels require fresh export without property events")
	assert(session.cachedPayloadProofs.Workspace == nil)

	local groupsFirst = assert(editorSyncSource:find("function NativeSerialization.appendServiceJobs(", 1, true))
	local groupsLast = assert(editorSyncSource:find("function NativeSerialization.finishSchedule(", groupsFirst, true))
	luau.load(editorSyncSource:sub(groupsFirst, groupsLast - 1), { environment = { NativeSerialization = native } })()
	session.nonArchivableByService = {}
	local function batchOf(first: string, second: string): string
		session.serializationBatches = {}
		table.clear(session.cachedPayloadProofs)
		native.appendGroups(session, { { service = first, instanceCount = 1 }, { service = second, instanceCount = 1 } }, { [first] = {}, [second] = {} })
		return session.serializationBatches[1].id
	end
	proofs[batchOf("Teams", "TestService")] =
		{ generations = native.captureGenerations(session, { "Teams", "TestService" }), payloadHash = "hash", totalBytes = 42 }
	assert(session.cachedPayloadProofs[batchOf("Teams", "TestService")], "the same batch reuses its bytes")
	equal(session.cachedPayloadProofs[batchOf("TestService", "Teams")], nil, "another order needs other bytes")
end

do
	local first = assert(editorSyncSource:find("function NativeSerialization.appendIdentityCarriers(", 1, true))
	local last = assert(editorSyncSource:find("function NativeSerialization.snapshotMarker(", first, true))
	local native, pools = { PART_LIMIT = 4 }, { Workspace = { carriers = {} } }
	local refused, copies = nil, {}
	local reads, writes = 0, 0
	local values = {}
	local slots = { "HeadBase", "Root" }
	luau.load(editorSyncSource:sub(first, last - 1), { environment = {
		NativeSerialization = native, nativeSnapshotPools = pools,
		NATIVE_IDENTITY_CARRIER_CLASS = "HumanoidRigDescription", NATIVE_IDENTITY_CARRIER_SLOTS = slots,
		Instance = { new = function()
			local stored = {}
			local carrier = setmetatable({}, {
				__index = function(_, property) reads += 1; return stored[property] end,
				__newindex = function(_, property, value)
					if property ~= "Name" then writes += 1 end
					stored[property] = value
				end,
			})
			values[carrier] = stored
			return carrier
		end, fromExisting = function(instance)
			if instance == refused then
				error("cannot be copied")
			end
			local copy = roblox.Instance.new(instance.ClassName)
			copies[copy] = instance
			return copy
		end },
	} })()
	local root = roblox.Instance.new("Folder")
	local a, b, c, d = roblox.Instance.new("Part"), roblox.Instance.new("Part"), roblox.Instance.new("Part"), roblox.Instance.new("Part")
	local function append(instances, generation)
		local group, roots = { service = "Workspace" }, {}
		native.appendIdentityCarriers(group, pools.Workspace, roots, instances, generation)
		equal(#roots, math.ceil((#instances - 1) / #slots), "only active identity carriers exported")
		for carrierIndex, carrier in roots do
			for slotIndex, property in slots do
				equal(values[carrier][property], instances[(carrierIndex - 1) * #slots + slotIndex + 1], "identity reference retained")
			end
		end
	end
	append({ root, a, b, c }, 1)
	equal(reads, 0, "new carriers need no property reads")
	equal(writes, 4, "new carriers initialized")
	append({ root, a, b, c }, 1)
	equal(writes, 4, "matching generation does not rewrite identities")
	append({ root, a, b, c, d }, 2)
	append({ root, a }, 3)
	append({ root, d, b, a }, 4)
	append({ root }, 5)
	append({ root, c }, 6)
	local weld = roblox.Instance.new("Weld")
	local hinge = roblox.Instance.new("HingeConstraint")
	local constraint = roblox.Instance.new("WeldConstraint")
	weld.Part0, weld.Part1 = a, b
	weld.Parent, hinge.Parent, constraint.Parent = root, root, root
	local group, roots = { service = "Workspace" }, {}
	native.appendIdentityCarriers(group, pools.Workspace, roots, {root, weld, hinge, constraint}, 7)
	equal(#roots, group.identityCarrierCount + 3, "joints explicitly selected for model serialization")
	for index, joint in {weld, hinge, constraint} do
		equal(roots[group.identityCarrierCount + index], joint, "joint selection retains exact identity")
		equal(joint.Parent, root, "joint selection keeps the original parent")
	end
	equal(weld.Part1, b, "external joint endpoint unchanged")

	-- A service too large for one payload: every instance goes once, in order,
	-- and the roots of each payload name the parent they belong below.
	local service = roblox.Instance.new("Folder")
	local instances = { service }
	local function child(parent)
		local instance = roblox.Instance.new("Folder")
		instance.Parent = parent
		instances[#instances + 1] = instance
		return instance
	end
	child(service)
	local large = child(service)
	local held = child(large)
	child(held)
	child(held)
	child(large)
	local hidden = child(large)
	hidden.Archivable = false
	child(service)
	local function cut(partitioned)
		local session, group = { partitioned = partitioned, partsByService = {} }, { service = "Workspace" }
		local markerRoot = roblox.Instance.new("Folder")
		native.prepareRoots(session, group, { markerRoot }, {
			instances = instances, nativeNonArchivableIndices = { table.find(instances, hidden) },
		}, function() return false end)
		local parts = session.partsByService.Workspace
		if parts == nil then
			equal(group.parts, nil, "one payload names no parts")
			return nil
		end
		local at, sizes = 1, {}
		for index, part in parts do
			local described = group.parts[index]
			equal(described.instanceCount, #part.instances, "part size")
			equal(described.identityCarrierCount, math.ceil((#part.instances - 1) / #slots), "part identities")
			equal(part.roots[1], markerRoot, "each part starts with the service")
			equal(part.instances[1], service, "each part counts the service")
			for position = 2, #part.instances do
				at += 1
				equal(copies[part.instances[position]] or part.instances[position], instances[at], "order kept")
			end
			local rootIndex = 1
			for _, run in described.parents do
				for _ = 1, run[2] do
					rootIndex += 1
					local rootInstance = part.roots[rootIndex]
					equal((copies[rootInstance] or rootInstance).Parent, instances[run[1]], "root names its parent")
				end
			end
			equal(rootIndex - 1, described.count, "every root has a parent")
			for _, instance in part.nonArchivableInstances do
				equal(instance, hidden, "only what cannot be archived")
				sizes.hidden = index
			end
			sizes[index] = #part.instances - 1
		end
		equal(at, #instances, "every instance goes once")
		return sizes
	end
	local sizes = cut(true)
	equal(table.concat(sizes, " "), "2 3 3", "each part keeps within the limit")
	assert(sizes.hidden, "the part with it knows what cannot be archived")
	assert(next(copies), "a container larger than a part goes as a copy")
	refused = large
	equal(table.concat(cut(true), " "), "1 6 1", "a container that cannot be copied stays whole")
	equal(cut(false), nil, "a snapshot stays one payload")
	instances[2], instances[3] = instances[3], instances[2]
	instances[4], instances[9] = instances[9], instances[4]
	equal(cut(true), nil, "without parents first nothing is cut")
end

do
	local Status = require("../BridgeStatus.module")
	local editor = { lastAtUnix = 0 }
	local state = { channels = { { open = true, ready = true } }, editorSyncStats = editor,
		connectionStatus = "Connected", connectRequested = true, pendingEditCount = 8 }
	equal(Status.view(state).title, "Connected", "older daemon status still works")
	editor.liveSync = { running = true, error = "native snapshot count mismatch" }
	local failed = Status.view(state)
	equal(failed.title, "Sync failed", "transport connection does not hide sync failure")
	equal(failed.syncFailed, true, "sync failure uses error indicator")
	assert(not failed.subtitle:find("native snapshot", 1, true), "raw diagnostic stays out of routine status")
	editor.liveSync = { running = true }
	equal(Status.view(state).title, "Connected", "successful retry clears failure")
	equal(Status.view(state).syncFailed, false, "successful retry clears error indicator")
	editor.liveSync = { running = false }
	equal(Status.view(state).subtitle, "Live Sync is off.", "stopped watcher is explicit")
	editor.liveSync = { running = true, paused = true }
	equal(Status.view(state).subtitle, "Live Sync is paused. Changes will wait.", "paused watcher is explicit")
end

do
	-- Of several instances of one name the one with the most of the values, unless two have as many.
	local function has(one, name, value) return one[name] == value end
	local most, less = { A = 1, B = 2 }, { A = 1 }
	local function choose(candidates) return CandidateMatch.choose(candidates, { A = 1, B = 2, C = 3 }, {}, has, has, has) end
	equal(choose({ most, less }), most, "the closest, though another fits in part")
	equal(choose({ less, most }), most, "the closest, though it comes later")
	equal(choose({ less, { A = 1 } }), nil, "two that fit as well")
end

local uploadedTransactions = {}
local uploads = TransactionUpload.create(function(transaction)
	uploadedTransactions[#uploadedTransactions + 1] = transaction
	return { ok = true }
end, function() end, ValueEquality.exactValuesEqual)
uploads.begin({ transactionId = "large-upload", totalChunks = 1, rowCount = 1000001 }, "lease-a")
uploads.cancel({ transactionId = "large-upload" }, "lease-a")
uploads.begin({ transactionId = "lease-upload", totalChunks = 1, rowCount = 1 }, "lease-a")
local wrongLeaseOk = pcall(uploads.append, {
	transactionId = "lease-upload",
	index = 1,
	rows = { { kind = "source", change = {} } },
}, "lease-b")
equal(wrongLeaseOk, false, "transaction upload rejects another lease")
uploads.append({
	transactionId = "lease-upload",
	index = 1,
	rows = { { kind = "source", change = {} } },
}, "lease-a")
equal(uploads.cancelLease("lease-b"), 0, "unrelated lease leaves upload")
equal(uploads.cancelLease("lease-a"), 1, "owning lease cancels upload")
local cancelledFinishOk = pcall(uploads.finish, { transactionId = "lease-upload" }, "lease-a")
equal(cancelledFinishOk, false, "cancelled transaction upload cannot finish")

uploads.begin({ transactionId = "integrity-upload", totalChunks = 1, rowCount = 1 }, "lease-a")
uploads.append({
	transactionId = "integrity-upload",
	index = 1,
	rows = { { kind = "source", change = { source = "original" } } },
}, "lease-a")
uploads.append({
	transactionId = "integrity-upload",
	index = 1,
	rows = { { kind = "source", change = { source = "original" } } },
}, "lease-a")
local conflictingRetryOk = pcall(uploads.append, {
	transactionId = "integrity-upload",
	index = 1,
	rows = { { kind = "source", change = { source = "different" } } },
}, "lease-a")
equal(conflictingRetryOk, false, "transaction upload rejects conflicting chunk retries")
uploads.finish({ transactionId = "integrity-upload" }, "lease-a")
equal(#uploadedTransactions, 1, "matching transaction chunk retry stays idempotent")
equal(uploadedTransactions[1].sourceChanges[1].source, "original", "conflicting retry keeps original chunk")

uploads.begin({
	transactionId = "target-upload", totalChunks = 2, rowCount = 4,
	expectedRuntimeId = "edit-runtime", expectedStudioGenerations = { Workspace = 42 }, nativeHistorySuppress = true,
}, "lease-a")
local invalidKindOk = pcall(uploads.append, {
	transactionId = "target-upload", index = 1,
	rows = { { kind = "expectedRuntimeId", change = {} } },
}, "lease-a")
equal(invalidKindOk, false, "uploaded rows cannot replace transaction guards")
uploads.append({ transactionId = "target-upload", index = 2, rows = {
	{ kind = "mutationPackageTarget", change = { pathSegments = { "Workspace", "Package" }, includeSelf = true } },
	{ kind = "postCommitProperty", change = { properties = { WorldPivot = "pivot" } } },
} }, "lease-a")
local incompleteOk = pcall(uploads.finish, { transactionId = "target-upload" }, "lease-a")
equal(incompleteOk, false, "package target upload cannot commit incomplete chunks")
uploads.append({ transactionId = "target-upload", index = 1, rows = {
	{ kind = "source", change = { source = "return 1" } },
	{ kind = "property", change = { properties = { Transparency = 0.5 } } },
} }, "lease-a")
uploads.finish({ transactionId = "target-upload" }, "lease-a")
local targetTransaction = uploadedTransactions[2]
equal(targetTransaction.expectedRuntimeId, "edit-runtime", "upload preserves runtime guard")
equal(targetTransaction.expectedStudioGenerations.Workspace, 42, "upload preserves generation guard")
equal(targetTransaction.nativeHistorySuppress, true, "an uploaded transaction stays out of undo like any other")
equal(targetTransaction.sourceChanges[1].source, "return 1", "upload retains source rows")
equal(targetTransaction.propertyChanges[1].properties.Transparency, 0.5, "upload retains property rows")
equal(targetTransaction.mutationPackageTargets[1].includeSelf, true, "upload retains package check scope")
equal(targetTransaction.postCommitPropertyChanges[1].properties.WorldPivot, "pivot", "upload retains post-commit rows")

local queuedRequests = {
	{ id = 1, leaseId = "lease-a" },
	{ id = 2, leaseId = "lease-b" },
	{ id = 3, leaseId = "lease-a" },
}
local removedRequests = Connection.removeQueuedRequestsByLease(queuedRequests, "lease-a")
equal(#removedRequests, 2, "lease queue cancellation count")
equal(removedRequests[1].id, 1, "lease queue first cancelled request")
equal(removedRequests[2].id, 3, "lease queue second cancelled request")
equal(#queuedRequests, 1, "lease queue retained count")
equal(queuedRequests[1].id, 2, "lease queue retained order")

local outcomeNow = 10
local outcomeStore = Connection.createTransactionOutcomeStore(5, 2, function()
	return outcomeNow
end)
local committedOutcome = outcomeStore.record("tx-1", "committed", { undoRecorded = true })
equal(committedOutcome.state, "committed", "committed transaction state")
equal(committedOutcome.committed, true, "committed transaction outcome")
equal(committedOutcome.rolledBack, false, "committed transaction rollback flag")
local repeatedCommit = outcomeStore.get("tx-1")
equal(repeatedCommit.state, "committed", "lost commit response recovery")
repeatedCommit.state = "changed"
equal(outcomeStore.get("tx-1").state, "committed", "transaction outcome response isolation")
outcomeNow = 11
local rolledBackOutcome = outcomeStore.record("tx-2", "rolledBack", { replacements = 4 })
equal(rolledBackOutcome.rolledBack, true, "rolled back transaction outcome")
outcomeNow = 12
outcomeStore.record("tx-3", "committed", {})
equal(outcomeStore.get("tx-1"), nil, "transaction outcome capacity pruning")
outcomeNow = 18
equal(outcomeStore.get("tx-2"), nil, "transaction outcome expiry")
equal(outcomeStore.get("tx-3"), nil, "latest transaction outcome expiry")

local chunk = Chunking.chunkEncodedString("abcdefgh", 3, 3, -2)
equal(chunk.start, 3, "chunk start")
equal(chunk.nextStart, 6, "chunk next start")
equal(chunk.total, 8, "chunk total")
equal(chunk.chunk, "cde", "chunk body")
equal(chunk.pluginEncodeMs, 0, "chunk timing")

local exhausted = Chunking.chunkEncodedString("abc", 9, 4, 1)
equal(exhausted.chunk, "", "exhausted body")
equal(exhausted.nextStart, 9, "exhausted next start")

equal(Settings.normalizeLoopbackHost(" localhost "), "127.0.0.1", "localhost normalization")
equal(Settings.normalizeLoopbackHost("[::1]"), "::1", "IPv6 normalization")
equal(Settings.normalizeLoopbackHost("0.0.0.0"), nil, "remote host rejection")
equal(Settings.formatWebSocketUrl("::1", 8781), "ws://[::1]:8781", "IPv6 URL")

local ports = Settings.parsePortsCsv("8781, 8782,8781")
equal(#ports, 2, "port deduplication")
equal(ports[1], 8781, "first port")
equal(ports[2], 8782, "second port")
equal(Settings.parsePortsCsv("0,8781"), nil, "invalid port rejection")
equal(Settings.normalizeRuntimeSetting("changesThreshold", -3), 0, "number minimum")
equal(Settings.normalizeRuntimeSetting("diffLinesLimit", 2000000), 1000000, "number maximum")
equal(Settings.normalizeRuntimeSetting("initialSyncPriority", " RECONCILE "), "reconcile", "enum normalization")
equal(Settings.normalizeRuntimeSetting("initialSyncPriority", "bad"), "reconcile", "enum fallback")
equal(Update.isNewer("v0.1.4", "0.1.3"), true, "newer release")
equal(Update.isNewer("0.1.3", "0.1.3"), false, "same release")
equal(Update.isNewer("invalid", "0.1.3"), false, "invalid release")

local workspace = game:GetService("Workspace")
local folder = roblox.Instance.new("Folder")
folder.Name = "Parent"
folder.Parent = workspace
local child = roblox.Instance.new("Folder")
child.Name = "Child"
child.Parent = folder

local segments = Identity.getRefPathParts(child)
equal(#segments, 3, "reference path length")
equal(segments[1], "Workspace", "reference service")
equal(segments[2], "Parent", "reference parent")
equal(segments[3], "Child", "reference child")

local state = {
	instanceIdByInstance = { [child] = 42 },
	pathSegmentsByInstance = {},
	debugIdByInstance = {},
}
local reference = Identity.serializeRefValue(state, child)
equal(reference._type, "Ref", "reference type")
equal(reference.instanceId, "2a", "reference id")

local notANumber = 0 / 0
equal(ValueEquality.exactValuesEqual(notANumber, notANumber), true, "no number is the same as no number")
equal(ValueEquality.exactValuesEqual(1, 1.0000001), false, "exact numbers")
equal(ValueEquality.exactValuesEqual(roblox.CFrame.new(notANumber, 0, 0), roblox.CFrame.new(notANumber, 0, 0)), true, "a place that is no number")
equal(ValueEquality.exactValuesEqual(roblox.CFrame.new(1, 0, 0), roblox.CFrame.new(1.0000002, 0, 0)), false, "exact places")
equal(ValueEquality.valuesEqual(1, 1.00005), false, "small numeric edits remain changes")
equal(ValueEquality.valuesEqual(1, 1.0000001), true, "f32 readback rounding")
equal(ValueEquality.valuesEqual(1, 1.001), false, "number difference")
equal(ValueEquality.valuesEqual(0 / 0, 0 / 0), true, "NaN equality")
equal(
	ValueEquality.valuesEqual(roblox.Vector3.new(1, 2, 3), roblox.Vector3.new(1.00005, 2, 3)),
	false,
	"Vector3 epsilon"
)
equal(ValueEquality.valuesEqual(roblox.CFrame.new(1, 2, 3), roblox.CFrame.new(1.0005, 2, 3)), false, "CFrame position changes")
equal(
	ValueEquality.valuesEqual(roblox.CFrame.new(1, 2, 3), roblox.CFrame.new(1.00005, 2, 3)),
	true,
	"CFrame position within the engine's readback noise"
)
equal(
	ValueEquality.valuesEqual(
		roblox.CFrame.new(1, 2, 3, 0, 0.9999992847442627, -0.001204185071401298, 1, 0, 0, 0, -0.001204185071401298, -0.9999992847442627),
		roblox.CFrame.new(1, 2, 3, 5.5e-9, 0.9999992847442627, -0.0012041761, 1, -5.6e-9, -4.5e-8, -4.5e-8, -0.0012041761, -0.9999992847442627)
	),
	true,
	"CFrame rotation within the engine's readback noise"
)
equal(
	ValueEquality.valuesEqual(
		roblox.CFrame.new(1, 2, 3, 0, 1, 0, 1, 0, 0, 0, 0, -1),
		roblox.CFrame.new(1, 2, 3, 0, 0.99998, 0, 1, 0, 0, 0, 0, -1)
	),
	false,
	"CFrame rotation changes"
)
equal(
	ValueEquality.valuesEqual(roblox.Color3.new(0.5, 0.25, 0.75), roblox.Color3.new(0.50001, 0.25, 0.75)),
	false,
	"Color3 preserves sub-byte edits"
)
equal(
	ValueEquality.valuesEqual(roblox.UDim2.new(0.5, 2, 0.25, 4), roblox.UDim2.new(0.50005, 2, 0.25, 4)),
	false,
	"UDim2 epsilon"
)
equal(
	ValueEquality.valuesEqual(roblox.NumberRange.new(1, 2), roblox.NumberRange.new(1.00005, 2)),
	false,
	"NumberRange epsilon"
)
equal(
	ValueEquality.valuesEqual(
		roblox.PhysicalProperties.new(0.7, 0.3, 0.5, 1, 1),
		roblox.PhysicalProperties.new(0.70005, 0.3, 0.5, 1, 1)
	),
	false,
	"PhysicalProperties small changes"
)
equal(
	ValueEquality.valuesEqual(
		roblox.NumberSequence.new({
			roblox.NumberSequenceKeypoint.new(0, 0, 0),
			roblox.NumberSequenceKeypoint.new(1, 1, 0),
		}),
		roblox.NumberSequence.new({
			roblox.NumberSequenceKeypoint.new(0, 0.00005, 0),
			roblox.NumberSequenceKeypoint.new(1, 1, 0),
		})
	),
	false,
	"NumberSequence small changes"
)
equal(ValueEquality.valuesEqual({ value = 1 }, { value = 1.00005 }), false, "table small changes")

local matchCandidates = {
	{ Value = "first", Marker = "one" },
	{ Value = "second", Marker = "two" },
}
local matchedCandidate = CandidateMatch.choose(
	matchCandidates,
	{ Value = "second" },
	{ Marker = "two" },
	function(candidate, name, value)
		return candidate[name] == value
	end,
	function(candidate, name, value)
		return candidate[name] == value
	end
)
equal(matchedCandidate, matchCandidates[2], "candidate property scoring")

local tiedCandidate = CandidateMatch.choose(
	matchCandidates,
	{ Target = { _type = "Ref", settingsId = "second" } },
	{},
	function(candidate, name, value)
		return candidate[name] == value
	end,
	function(candidate, name, value)
		return candidate[name] == value
	end
)
equal(tiedCandidate, nil, "candidate reference tie")

local identicalCandidates = {
	{ Value = "same", Marker = "same" },
	{ Value = "same", Marker = "same" },
}
local interchangeableCandidate = CandidateMatch.choose(
	identicalCandidates,
	{ Value = "same" },
	{ Marker = "same" },
	function(candidate, name, value)
		return candidate[name] == value
	end,
	function(candidate, name, value)
		return candidate[name] == value
	end
)
equal(interchangeableCandidate, identicalCandidates[1], "identical candidates are interchangeable")
local partialTie = CandidateMatch.choose(
	identicalCandidates,
	{ Value = "same", Other = "missing" },
	{},
	function(candidate, name, value)
		return candidate[name] == value
	end,
	function(candidate, name, value)
		return candidate[name] == value
	end
)
equal(partialTie, nil, "partial ties stay ambiguous")

local nearCandidates = {
	{ Value = 1.00005, Marker = "a" },
	{ Value = 1.00001, Marker = "b" },
	{ Value = 1.00001, Marker = "a" },
}
local function tolerantNumber(candidate, name, value)
	return math.abs(candidate[name] - value) < 1e-3
end
local function exactValue(candidate, name, value)
	return candidate[name] == value
end
local nearest = CandidateMatch.choose(nearCandidates, { Value = 1.00001 }, { Marker = "a" }, tolerantNumber, exactValue, exactValue)
equal(nearest, nearCandidates[3], "a within-noise tie is broken by the exact match among complete matches")
local noExact = CandidateMatch.choose(nearCandidates, { Value = 1.00003 }, { Marker = "a" }, tolerantNumber, exactValue, exactValue)
equal(noExact, nearCandidates[1], "identical-within-noise candidates keep the first")

local oversizedCandidates = {}
for index = 1, 33 do
	oversizedCandidates[index] = { Value = index }
end
local cappedCandidate = CandidateMatch.choose(oversizedCandidates, { Value = 33 }, {}, function(candidate, name, value)
	return candidate[name] == value
end, function(candidate, name, value)
	return candidate[name] == value
end)
equal(cappedCandidate, nil, "candidate scoring cap")

local FakeInstance = {}
local FakeInstanceMetatable = {}
function FakeInstanceMetatable.__index(instance, key)
	if key == "Parent" then
		return rawget(instance, "_parent")
	end
	return FakeInstance[key] or rawget(instance, key)
end
function FakeInstanceMetatable.__newindex(instance, key, value)
	if key ~= "Parent" then
		rawset(instance, key, value)
		return
	end
	local parent = rawget(instance, "_parent")
	rawset(instance, "_parentWrites", rawget(instance, "_parentWrites") + 1)
	if parent ~= nil then
		table.remove(parent._children, table.find(parent._children, instance))
	end
	rawset(instance, "_parent", value)
	if value ~= nil then
		value._children[#value._children + 1] = instance
	end
end
function FakeInstance.new(className)
	return setmetatable({
		ClassName = className,
		Name = className,
		_attributes = {},
		_children = {},
		_parentWrites = 0,
	}, FakeInstanceMetatable)
end
function FakeInstance:GetChildren()
	return table.clone(self._children)
end
function FakeInstance:IsA(className)
	return self.ClassName == className
end
function FakeInstance:FindFirstChildWhichIsA(className, recursive)
	for _, childInstance in ipairs(self:GetChildren()) do
		if childInstance:IsA(className) then
			return childInstance
		end
		if recursive then
			local found = childInstance:FindFirstChildWhichIsA(className, true)
			if found ~= nil then
				return found
			end
		end
	end
	return nil
end
function FakeInstance:GetDescendants()
	local descendants = {}
	local function visit(instance)
		for _, childInstance in ipairs(instance:GetChildren()) do
			descendants[#descendants + 1] = childInstance
			visit(childInstance)
		end
	end
	visit(self)
	return descendants
end
function FakeInstance:GetAttributes()
	return table.clone(self._attributes)
end
function FakeInstance:SetAttribute(name, value)
	self._attributes[name] = value
end
function FakeInstance:GetAttribute(name)
	return self._attributes[name]
end
function FakeInstance:GetFullName()
	return self.Name
end
function FakeInstance:Destroy()
	self.Parent = nil
end

local tagsByInstance = {}
local tagService = {}
function tagService:GetTags(instance)
	return table.clone(tagsByInstance[instance] or {})
end
function tagService:AddTag(instance, tag)
	local tags = tagsByInstance[instance] or {}
	tagsByInstance[instance] = tags
	if not table.find(tags, tag) then
		tags[#tags + 1] = tag
	end
end
function tagService:RemoveTag(instance, tag)
	local tags = tagsByInstance[instance] or {}
	local index = table.find(tags, tag)
	if index then
		table.remove(tags, index)
	end
end
function tagService:HasTag(instance, tag)
	return table.find(tagsByInstance[instance] or {}, tag) ~= nil
end

local swapParent = FakeInstance.new("Folder")
local before = FakeInstance.new("Folder")
before.Name = "Value"
before.Parent = swapParent
local replaced = FakeInstance.new("Folder")
replaced.Name = "Value"
replaced:SetAttribute("Marker", "middle")
replaced.Parent = swapParent
tagsByInstance[replaced] = { "Synced" }
local nested = FakeInstance.new("Folder")
nested.Name = "Nested"
nested.Parent = replaced
local nestedTail = FakeInstance.new("Folder")
nestedTail.Name = "NestedTail"
nestedTail.Parent = replaced
local after = FakeInstance.new("Folder")
after.Name = "Value"
after.Parent = swapParent
local beforeParentWrites = before._parentWrites
local afterParentWrites = after._parentWrites

local replacement = InstanceSwap.replace(replaced, "StringValue", tagService, function(instance)
	instance.Parent = nil
end, FakeInstance.new)
equal(before.Parent, swapParent, "replacement first sibling parent")
equal(after.Parent, swapParent, "replacement trailing sibling parent")
equal(before._parentWrites, beforeParentWrites, "replacement first sibling untouched")
equal(after._parentWrites, afterParentWrites, "replacement trailing sibling untouched")
equal(replacement.Parent, swapParent, "replacement parent")
equal(nested.Parent, replacement, "replacement child parent")
equal(nestedTail.Parent, replacement, "replacement trailing child parent")
equal(replacement:GetAttribute("Marker"), "middle", "replacement attribute")
equal(tagsByInstance[replacement][1], "Synced", "replacement tag")

local nestedReplacement = InstanceSwap.replace(nested, "StringValue", tagService, function(instance)
	instance.Parent = nil
end, FakeInstance.new)
equal(nestedReplacement.Parent, replacement, "nested replacement parent")
equal(nestedTail.Parent, replacement, "nested replacement trailing sibling parent")

local referenceHolder = FakeInstance.new("ObjectValue")
referenceHolder.Reference = replaced
referenceHolder.Parent = swapParent
local referenceUpdated, referenceFailed = ReferenceRetarget.apply(
	{ swapParent },
	{ [replaced] = replacement },
	function(className)
		return if className == "ObjectValue" then { "Reference" } else {}
	end,
	function(instance, propertyName)
		return true, instance[propertyName]
	end,
	function(instance, propertyName, value)
		instance[propertyName] = value
		return true
	end
)
equal(referenceUpdated, 1, "replacement reference update")
equal(referenceFailed, 0, "replacement reference failure count")
equal(referenceHolder.Reference, replacement, "replacement reference target")

local lockedParent = FakeInstance.new("Folder")
local lockedTarget = FakeInstance.new("Folder")
lockedTarget.Parent = lockedParent
local lockedSibling = FakeInstance.new("Terrain")
lockedSibling.RobloxLocked = true
lockedSibling.Parent = lockedParent
local lockedSiblingParentWrites = lockedSibling._parentWrites
local lockedReplacementOk, lockedReplacement = pcall(InstanceSwap.replace, lockedTarget, "StringValue", tagService, function(instance)
	instance.Parent = nil
end, FakeInstance.new)
equal(lockedReplacementOk, true, "locked sibling replacement allowed")
equal(lockedTarget.Parent, nil, "locked sibling target removed")
equal(lockedReplacement.Parent, lockedParent, "locked sibling replacement parent")
equal(lockedSibling.Parent, lockedParent, "locked sibling retained")
equal(lockedSibling._parentWrites, lockedSiblingParentWrites, "locked sibling untouched")

local failedSwapParent = FakeInstance.new("Folder")
local failedSwapTarget = FakeInstance.new("Folder")
failedSwapTarget.Parent = failedSwapParent
local failedSwapChild = FakeInstance.new("Folder")
failedSwapChild.Parent = failedSwapTarget
local failedSwapOk, failedSwapError = pcall(
	InstanceSwap.replace,
	failedSwapTarget,
	"StringValue",
	tagService,
	function()
		error("remove failed")
	end,
	FakeInstance.new,
	function(instance, parent)
		if instance == failedSwapChild and parent == failedSwapTarget then
			error("restore failed")
		end
		instance.Parent = parent
	end
)
equal(failedSwapOk, false, "class swap rollback failure surfaced")
equal(string.find(failedSwapError, "rollback also failed", 1, true) ~= nil, true, "class swap rollback detail")

local nativeGroups = {}
do
	local function signal()
		local event = {}
		function event:Connect(callback)
			self.callback = callback
			return { Disconnect = function() self.callback = nil end }
		end
		return event
	end
	local changed = signal()
	local service = { ClassName = "StarterGui", DescendantAdded = signal(), DescendantRemoving = signal(), AttributeChanged = signal() }
	function service:GetFullName() return "StarterGui" end
	local gui = { ClassName = "ScreenGui", AttributeChanged = signal() }
	function gui:GetFullName() return "StarterGui.ReniumFinalGui" end
	function gui:IsDescendantOf(parent) return parent == service end
	local database = require("@lune/serde").decode("json", fs.readFile("tools/vendor/rbx-dom/rbx_dom_lua/src/database.json"))
	local descriptorSource = fs.readFile("tools/plugin_ws_bridge/rbx_dom_lua/PropertyDescriptor.module.luau")
	local descriptorStart = assert(descriptorSource:find("function PropertyDescriptor.fromRaw(", 1, true))
	local descriptorEnd = assert(descriptorSource:find("function PropertyDescriptor:read(", descriptorStart, true))
	local descriptor = luau.load("local PropertyDescriptor = {}\nlocal customProperties = {}\n" .. descriptorSource:sub(descriptorStart, descriptorEnd - 1)
		.. "\nreturn PropertyDescriptor.fromRaw")()
	local overlay = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeReferenceOverlay.module.luau"), {
		environment = {
			game = { ItemChanged = changed },
			typeof = function(value) return if value == gui or value == service then "Instance" else typeof(value) end,
		},
	})().create({ RbxDomModule = { findCanonicalPropertyDescriptor = function(className, name)
		if className == "AudioPlayer" and name == "IsReady" then
			return descriptor(database.Classes.AudioPlayer.Properties.IsReady, className, name)
		elseif name == "SavedReadOnly" then
			return { scriptability = "Read", serialization = "Serializes" }
		elseif name == "WritableAlias" then
			return { scriptability = "ReadWrite", serialization = "DoesNotSerialize" }
		end
		return nil
	end } })
	local groups = { { serviceName = "StarterGui", service = service } }
	for _, instance in { service, gui } do
		local attributeGuard = overlay.beginNativeGuard(groups, true)
		overlay.watchNativeDescendantAttributes(attributeGuard, "StarterGui", {service, gui})
		overlay.assertNativeGuard(attributeGuard)
		instance.AttributeChanged.callback("ReniumGuardProbe")
		local ok, detail = pcall(overlay.assertNativeGuard, attributeGuard)
		equal(ok, false, "attribute-only event invalidates native export")
		equal(string.find(detail, instance:GetFullName() .. " (attribute ReniumGuardProbe)", 1, true) ~= nil, true, "attribute diagnostic identifies target")
		overlay.finishNativeGuard(attributeGuard)
		overlay.finishNativeGuard(attributeGuard)
		equal(service.AttributeChanged.callback, nil, "root attribute listener cleaned once")
		equal(gui.AttributeChanged.callback, nil, "descendant attribute listener cleaned once")
	end
	local guard = overlay.beginNativeGuard(groups, true, { archivable = true })
	for _, property in { "AbsoluteSize", "AbsolutePosition", "AbsoluteRotation", "AbsoluteCanvasSize", "AbsoluteWindowSize", "AbsoluteContentSize", "ContentText", "TextBounds", "TextFits", "OpenTypeFeaturesError", "ViewportSize", "Archivable" } do
		changed.callback(gui, property)
	end
	overlay.assertNativeGuard(guard)
	gui.ClassName = "AudioPlayer"
	changed.callback(gui, "IsReady")
	changed.callback(gui, "IsReady")
	overlay.assertNativeGuard(guard)
	gui.ClassName = "ScreenGui"
	for _, property in { "Size", "Name", "Parent", "AttributesSerialize", "Source", "OpenTypeFeatures", "CollisionFidelity", "FutureSerializedProperty", "SavedReadOnly", "WritableAlias", "IsReady" } do
		changed.callback(gui, property)
		local ok, detail = pcall(overlay.assertNativeGuard, guard)
		equal(ok, false, `native guard retains {property}`)
		equal(string.find(detail, `StarterGui.ReniumFinalGui (property {property})`, 1, true) ~= nil, true, "first change diagnostic")
		overlay.finishNativeGuard(guard)
		guard = overlay.beginNativeGuard(groups, true)
	end
	for kind, event in { added = service.DescendantAdded, removed = service.DescendantRemoving } do
		event.callback(gui)
		local ok, detail = pcall(overlay.assertNativeGuard, guard)
		equal(ok, false, `native guard retains what was {kind}`)
		equal(string.find(detail, `StarterGui.ReniumFinalGui ({kind})`, 1, true) ~= nil, true, `what was {kind} is named`)
		overlay.finishNativeGuard(guard)
		guard = overlay.beginNativeGuard(groups, true)
	end
	overlay.finishNativeGuard(guard)
	local own, native = { [gui] = "own" }, { [gui] = "native" }
	overlay.chainReplacements(own, native)
	native[service] = "made meanwhile"
	equal(`{own[gui]}, {own[service]}`, "own, made meanwhile", "what a native commit replaces is found while it runs")
	equal(changed.callback, nil, "native guard disconnects")
	for _, mode in { "unchanged", "attribute", "disconnect", "uncovered" } do
		local observation = { active = true, generation = 7, connections = if mode == "uncovered" then {} else { [gui] = "StarterGui" } }
		local shared = overlay.beginNativeGuard(groups, true, nil, function(serviceName)
			equal(serviceName, "StarterGui", "attribute observation is service scoped")
			return observation
		end)
		overlay.watchNativeDescendantAttributes(shared, "StarterGui", {service, gui})
		equal(gui.AttributeChanged.callback ~= nil, mode == "uncovered", "only unobserved instances need another listener")
		if mode == "attribute" then
			observation.generation += 1
			observation.instance, observation.attribute = gui, "GuardAttribute"
		elseif mode == "disconnect" then
			observation.active = false
		elseif mode == "uncovered" then
			gui.AttributeChanged.callback("GuardAttribute")
		end
		equal(pcall(overlay.assertNativeGuard, shared), mode == "unchanged", "shared attribute guard keeps every failure")
		overlay.finishNativeGuard(shared)
		overlay.finishNativeGuard(shared)
		equal(next(shared.attributeCheckpoints), nil, "shared observation released with export")
	end
	local observation = { active = true, generation = 0, connections = { [gui] = "StarterGui" } }
	local finalGuard = overlay.beginNativeGuard(groups, true, nil, function() return observation end)
	overlay.watchNativeDescendantAttributes(finalGuard, "StarterGui", {service, gui})
	overlay.assertNativeGuard(finalGuard)
	observation.generation, observation.instance, observation.attribute = 1, gui, "LateAttribute"
	local exports = { test = { nativeGuard = finalGuard, payloadReadyEvent = { Fire = function() end } } }
	local api, invalidated = {}, nil
	local first = assert(editorSyncSource:find("function api.finishBinaryExport(", 1, true))
	local last = assert(editorSyncSource:find("\n\tlocal function validatedBinaryImportSize(", first, true))
	luau.load(editorSyncSource:sub(first, last - 1), { environment = {
		api = api, binaryExports = exports, ReferenceOverlay = overlay,
		expireSession = function(_, id, session)
			overlay.finishNativeGuard(session.nativeGuard)
			exports[id] = nil
		end,
		NativeSerialization = { invalidateProofs = function(name) invalidated = name end },
	} })()
	equal(pcall(api.finishBinaryExport, { exportId = "test" }), false, "late raw attribute event rejects final publication")
	equal(exports.test, nil, "failed finalization still releases session")
	equal(invalidated, "StarterGui", "failed finalization invalidates payload proof")
	local nativeGuard = overlay.beginNativeGuard(groups, true, nil, nil, true)
	overlay.watchNativeDescendantAttributes(nativeGuard, "StarterGui", {service, gui})
	equal(gui.AttributeChanged.callback, nil, "armed native guard replaces temporary Lua attribute subscriptions")
	exports.native = { groups = { { service = "StarterGui" } }, nativeGuard = nativeGuard, payloadReadyEvent = { Fire = function() end } }
	invalidated = nil
	api.finishBinaryExport({ exportId = "native", nativeAttributeGuardFailed = true })
	equal(invalidated, "StarterGui", "native observation rejection invalidates cached serialization")
	equal(exports.native, nil, "native rejection releases export session")
end
for _, serviceName in ipairs({ "Workspace", "ReplicatedStorage" }) do
	local target = roblox.Instance.new("Folder")
	local outgoing = roblox.Instance.new("Folder")
	outgoing.Parent = target
	nativeGroups[#nativeGroups + 1] = {
		incoming = { roblox.Instance.new("Folder") },
		outgoing = { outgoing },
		packageRoots = {},
		packageScanRoots = {},
		retainedLiveRoots = {},
		serviceName = serviceName,
		target = target,
	}
end
local allIncomingAttachedBeforeRemoval = true
local nativeOverlay = ReferenceOverlay.create({
	isProtectedWorkspaceCameraInstance = function() return false end,
	BridgeIdentity = {},
	BridgeReferenceRetarget = ReferenceRetarget,
	RbxDomModule = {},
	captureExplorerSelection = function()
		return {}
	end,
	containsPackageLink = function(instance)
		return instance:IsA("PackageLink") or instance:FindFirstChildWhichIsA("PackageLink", true) ~= nil
	end,
	pathCacheKey = Identity.pathCacheKey,
	removeInstanceForUndo = function(instance)
		for _, group in ipairs(nativeGroups) do
			allIncomingAttachedBeforeRemoval = allIncomingAttachedBeforeRemoval
				and group.incoming[1].Parent == group.target
		end
		instance.Parent = nil
	end,
	restoreExplorerSelection = function() end,
	setParentForSync = function(instance, parent)
		instance.Parent = parent
	end,
})
nativeOverlay.commitNative({
	generationsByService = {},
	guard = { connections = {}, attributeCheckpoints = {} },
	prepared = nativeGroups,
	referenceUpdates = 0,
	replacements = {},
	retainedLiveRoots = {},
	outgoingScanRoots = {},
}, {
	allowedServices = {},
	invalidateService = function() end,
	studioChangeGeneration = function()
		return 0
	end,
}, function() end)
equal(allIncomingAttachedBeforeRemoval, true, "all native replacements attached before removal")
for _, group in ipairs(nativeGroups) do
	equal(group.incoming[1].Parent, group.target, "native replacement retained")
	equal(group.outgoing[1].Parent, nil, "native original detached")
end

local packageRoot = roblox.Instance.new("Folder")
packageRoot.Name = "Package"
local packageTarget = roblox.Instance.new("Folder")
packageRoot.Parent = packageTarget
local packageLink = roblox.Instance.new("PackageLink")
packageLink.Parent = packageRoot
local duplicateRoot = roblox.Instance.new("Folder")
duplicateRoot.Name = "Package"
local packageMerges = {}
nativeOverlay.preparePackageMerge(packageRoot, duplicateRoot, { "Package" }, { 1 }, {}, packageMerges, {})
equal(#packageMerges, 1, "package merge prepared")
equal(#packageMerges[1].outgoing, 0, "package link excluded from outgoing content")
equal(packageLink.Parent, packageRoot, "missing package link preserved")

local packageStateOverlay = ReferenceOverlay.create({
	isProtectedWorkspaceCameraInstance = function() return false end,
	BridgeIdentity = {},
	BridgeReferenceRetarget = ReferenceRetarget,
	CollectionService = tagService,
	RbxDomModule = {
		getObjectContentPropertyNames = function()
			return {}
		end,
		getReferencePropertyNames = function()
			return {}
		end,
		getWritablePropertyNames = function()
			return { "Label" }
		end,
	},
	readProperty = function(instance, propertyName)
		return true, instance[propertyName]
	end,
	setAttributeForSync = function(instance, name, value)
		instance:SetAttribute(name, value)
		return true
	end,
	setTagForSync = function(instance, tag, added)
		if added then
			tagService:AddTag(instance, tag)
		else
			tagService:RemoveTag(instance, tag)
		end
	end,
	valuesEqual = function(left, right)
		return left == right
	end,
	exactValuesEqual = ValueEquality.exactValuesEqual,
	writePropertyForSync = function(instance, propertyName, value)
		instance[propertyName] = value
		return true
	end,
})
local livePackageState = FakeInstance.new("Folder")
livePackageState.Label = "before"
livePackageState:SetAttribute("Changed", "before")
tagsByInstance[livePackageState] = { "Before" }
local desiredPackageState = FakeInstance.new("Folder")
desiredPackageState.Label = "after"
desiredPackageState:SetAttribute("Changed", "after")
desiredPackageState:SetAttribute("Added", true)
tagsByInstance[desiredPackageState] = { "After" }
local statePair = { live = livePackageState, duplicate = desiredPackageState }
packageStateOverlay.copyPackageRootState(statePair, {}, {}, false)
equal(livePackageState.Label, "after", "package state applied")
equal(livePackageState:GetAttribute("Added"), true, "package attribute applied")
equal(tagService:HasTag(livePackageState, "After"), true, "package tag applied")
packageStateOverlay.restorePackageRootState(statePair, {})
equal(livePackageState.Label, "before", "package state rolled back")
equal(livePackageState:GetAttribute("Changed"), "before", "package attribute rolled back")
equal(livePackageState:GetAttribute("Added"), nil, "package added attribute rolled back")
equal(tagService:HasTag(livePackageState, "Before"), true, "package original tag rolled back")
equal(tagService:HasTag(livePackageState, "After"), false, "package added tag rolled back")

do
	-- Studio's model of a Decal, of which only a part with the address matters.
	local block = "\248\5rbxruntime://RBX0123\4\0\80\0\0\0\0!"
	local model = string.rep(" ", 32) .. "META" .. string.pack("<I4I4I4", 0, 3, 0) .. "abc"
		.. "PROP" .. string.pack("<I4I4I4", #block, 37, 0) .. block
	local Content = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeContent.module.luau"), { environment = {
		Instance = { new = function() return {} end },
		game = { GetService = function() return { SerializeInstancesAsync = function() return buffer.fromstring(model) end } end },
	} })()
	local function serialize(kind, uri)
		return Content.serialize({ SourceType = { Name = kind }, Uri = uri })
	end
	equal(serialize("None"), "", "empty content")
	equal(serialize("Uri", "rbxassetid://123"), "rbxassetid://123", "URI content")
	equal(serialize("Opaque"), "rbxruntime://RBX0123012301230123", "content of the session")
	local objectOk, objectError = pcall(serialize, "Object")
	equal(objectOk, false, "object content rejection")
	equal(string.find(objectError, "without losing data", 1, true) ~= nil, true, "object content error")
end

do
	local schema = require("../BridgePropertySchema.module")
	local database = require("@lune/serde").decode("json", fs.readFile("tools/vendor/rbx-dom/rbx_dom_lua/src/database.json"))
	local candidates = schema.buildCandidatesFromSchemas(schema.buildSchemasFromRbxDom(database, { Vector3 = 1, String = 2, ContentId = 3 }, {}))
	assert(table.find(candidates.LocalizationTable, "Contents"), "a table's translations are synced")
	for className, name in { Sound = "AudioContent", SurfaceAppearance = "ColorMapContent", MeshPart = "MeshContent" } do
		assert(table.find(candidates[className], name), "content that Studio hides or scripts cannot set is synced: " .. name)
	end
	local relevant = schema.makeExportPropertyFilter(database, candidates)
	for _ = 1, 2 do
		for _, entry in { { "Sound", "TimeLength" }, { "Sound", "IsLoaded" },
			{ "TextLabel", "AbsoluteSize" }, { "TextLabel", "TextBounds" } } do
			assert(not relevant(entry[1], entry[2]), "computed readback invalidated export: " .. entry[2])
		end
		for _, entry in { { "Sound", "SoundId" }, { "Part", "Position" }, { "Part", "CFrame" },
			{ "MeshPart", "MeshSize" }, { "Terrain", "SmoothGrid" }, { "Camera", "FieldOfView" },
			{ "Part", "Archivable" }, { "Part", "AttributesSerialize" }, { "Part", "Tags" },
			{ "NewEngineClass", "UnknownProperty" }, { "Part", "UnknownProperty" } } do
			assert(relevant(entry[1], entry[2]), "authored or unknown field escaped export guard: " .. entry[2])
		end
	end
end
require("./native-root-workloads")
require("./bulk-property-workloads")
require("./publish-workloads")
print("Renium plugin behavior tests passed")
