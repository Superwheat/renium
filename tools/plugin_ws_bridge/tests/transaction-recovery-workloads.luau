local base = require("./transaction-recovery-harness")
local harness, outsideNode = base.harness, base.outsideNode
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")
-- Direct failures report failure immediately, but do not consume the two idle
-- attempts. Status reads do not renew a failed transaction in any starting path.
for _, mode in { "idle", "commit", "rollback", "lease", "cleanup" } do
	local h = harness()
	local s = h.begin("timing")
	local attempts = 0
	h.r.state.rollbackSession = function() attempts += 1; error("original parent missing", 0) end
	if mode == "commit" then
		s.cancelRequested = true -- real commit rejects before history; rollback still fails
		local ok, problem = pcall(h.api.withRequestLease, "owner", false, h.api.commitTransaction, {transactionId = "timing"})
		assert(not ok and string.find(problem, "Editor rollback also failed: original parent missing", 1, true), problem)
	elseif mode == "rollback" then
		assert(not pcall(h.api.withRequestLease, "owner", false, h.api.rollbackTransaction, {transactionId = "timing"}))
	elseif mode == "lease" then
		h.api.cancelRequestLease("owner")
		h.api.finishRequestLeaseCancellation("owner")
	elseif mode == "cleanup" then
		h.api.cleanup()
	end
	assert(h.api.getTransactionState({transactionId = "timing"}).state == (if mode == "idle" then "open" else "rollbackFailed"), mode)
	if mode ~= "idle" then
		h.advance(60)
		assert(h.api.getTransactionState({transactionId = "timing"}).state == "rollbackFailed")
	end
	h.advance(120)
	assert(h.api.getTransactionState({transactionId = "timing"}).idleRollbackFailures == 1, mode)
	h.advance(180)
	assert(h.api.getTransactionState({transactionId = "timing"}).state == "rollbackFailed")
	h.advance(240)
	local result = h.api.getTransactionState({transactionId = "timing"})
	assert(result.state == "abandoned" and result.found and not result.committed and not result.rolledBack, mode)
	assert(attempts == (if mode == "idle" then 2 else 3), mode .. " attempts=" .. attempts)
	assert(h.r.recoveries.timing.session == s and h.r.sessions.timing == nil)
	assert(#h.expectations == 1)
	h.advance(600) -- recovery ownership is not the 300-second outcome cache
	assert(h.api.getTransactionState({transactionId = "timing"}).recovery ~= nil)
	h.begin("next")
end

-- Real native prepare, delayed receipt and completion, including failures of
-- receipt validation and observation teardown. None is an idle rollback failure.
for _, completionFailure in { "none", "receipt", "observations", "native" } do
	local h = harness()
	local s = h.begin("native")
	local native = { outgoing = {}, containers = {}, boundPaths = {}, containerSettings = {}, untaggedClasses = {}, referenceOverlay = {}, receivedCreated = 0, expectedCreated = 0 }
	local import = { transaction = s, transactionId = "native", leaseId = "owner", nativeHeld = native, groups = {}, updatedAt = 0 }
	h.r.imports.import = import
	local ready = h.api.withRequestLease("owner", false, h.api.finishBinaryImport, {importId = "import", nativePhase = "prepare", nativeHandoff = 1})
	assert(ready.nativeReaderReady and s.activeOperations == 1 and import.activeOperations == 1)
	h.api.withRequestLease("owner", false, h.api.finishBinaryImport, {importId = "import", nativePhase = "invoke"})
	h.advance(1000)
	assert(h.api.getTransactionState({transactionId = "native"}).state == "nativeOutcomeUnknown")
	assert(not s.rollbackFailed and not s.idleRollbackFailures)
	assert(not pcall(h.api.withRequestLease, "owner", false, h.api.rollbackTransaction, {transactionId = "native"}))
	assert(not s.rollbackFailed)
	local params = {importId = "import", nativePhase = "complete", nativeStatus = 4, nativeState = 14, nativeCreated = 0}
	if completionFailure == "receipt" then
		params.nativeState = 0
		assert(not pcall(h.api.withRequestLease, "owner", false, h.api.finishBinaryImport, params))
		params.nativeState = 14
	elseif completionFailure == "observations" then
		h.ctx.finishNativeImportObservations = function() error("observation still pending") end
		assert(not pcall(h.api.withRequestLease, "owner", false, h.api.finishBinaryImport, params))
		h.ctx.finishNativeImportObservations = function() return {} end
	elseif completionFailure == "native" then
		params.nativeStatus = 3
	end
	if completionFailure == "receipt" or completionFailure == "observations" then
		assert(s.activeOperations == 1 and import.activeOperations == 1 and not native.readerFinished)
	end
	local ok = pcall(h.api.withRequestLease, "owner", false, h.api.finishBinaryImport, params)
	assert(ok == (completionFailure ~= "native"))
	assert(native.readerFinished and s.activeOperations == 0 and import.activeOperations == 0)
end

-- Both pending markers protect expiry even without their ordinary counters.
for _, marker in { "pendingNativeRootWrites", "nativeServiceImport" } do
	local h = harness(); local s = h.begin(marker)
	s[marker] = { readerFinished = false }
	h.advance(600)
	assert(h.r.sessions[marker] == s and not s.rollbackFailed and not s.idleRollbackFailures)
	assert(#h.delayed == 0, "pending native work must not continually re-arm idle timers")
end

-- An expiry that yields owns the operation gate and its session. Prune and
-- same-session calls cannot abandon it or start a second rollback.
do
	local h = harness(); local s = h.begin("overlap")
	local attempts = 0
	h.r.state.rollbackSession = function()
		attempts += 1
		if attempts == 2 then coroutine.yield(); return {} end
		error("failed", 0)
	end
	h.advance(120)
	h.now = 241
	local timer = table.remove(h.delayed, 1)
	timer.run() -- queue exclusive work
	local running = coroutine.create(table.remove(h.delayed, 1).run)
	assert(coroutine.resume(running))
	assert(coroutine.status(running) == "suspended" and s.activeOperations == 1 and h.gate.busy())
	assert(not h.r.expire(h.r.sessions, "overlap", s))
	assert(attempts == 2 and h.r.sessions.overlap == s)
	h.gate.resume(h.gate.threads[#h.gate.threads])
	assert(h.api.getTransactionState({transactionId = "overlap"}).state == "rolledBack")
	h.begin("next")
end

-- A rollback puts back the very instances a push moved, renamed, removed or
-- gave another class, with the numbers of same-named siblings, and takes away
-- what the push made. What came under that meanwhile is kept.
do
	local h = harness(); local s = h.begin("placements")
	local function make(className, name, parent) return outsideNode(h, name, parent, className) end
	h.newInstance = function(className) return make(className, className) end
	h.workspace = make("Workspace", "Workspace", h.realGame)
	local map = make("Model", "Map", h.workspace)
	local first, second, third = make("Folder", "Row", map), make("Folder", "Row", map), make("Folder", "Row", map)
	local deep = make("Part", "Deep", first)
	local shelf = make("Folder", "Shelf", map)
	local lamp = make("Folder", "Lamp", shelf)
	local target = make("ObjectValue", "Target", map)
	target.Value = shelf
	function deep:IsA(class) return class == "Part" or class == "BasePart" end
	map.PrimaryPart = deep
	h.ctx.expectPropertyEvent = function() end
	h.ctx.getSyncOptions = function() return {} end
	h.ctx.getState = function() return nil end
	h.ctx.updateStatus = function() end
	h.ctx.includeExportInstance = function() return true end
	h.ctx.luaSourceClass = {}
	h.ctx.stats = setmetatable({}, { __index = function() return 0 end })
	h.modules.RbxDom.getReferencePropertyNames = function(className) return if className == "ObjectValue" then { "Value" } else {} end
	h.modules.RbxDom.readProperty = function(instance, name) return true, instance[name] end
	h.modules.RbxDom.writeProperty = function(instance, name, value) instance[name] = value; return true end
	local function apply(mode, instances)
		local result = h.api.withRequestLease("owner", false, h.api.applyChanges, { transactionId = "placements",
			instanceChanges = { { service = "Workspace", mode = mode, instances = instances } } })
		assert(result.ok, result.error)
	end
	local function row(className, path, ordinals, more)
		local entry = { className = className, pathSegments = path, pathOrdinals = ordinals }
		for name, value in more or {} do entry[name] = value end
		return entry
	end
	apply("deleteInstances", { row("Folder", { "Workspace", "Map", "Row" }, { 1, 1, 1 }) })
	-- An import of new instances below one that gets another class.
	local import = { target = shelf, packageScanRoots = {}, packageRoots = {} }
	s.nativeUndo = { prepared = { import }, generationsByService = {} }
	apply("upsertInstances", {
		row("Folder", { "Workspace", "Map", "New" }, { 1, 1, 1 }),
		row("Folder", { "Workspace", "Map", "New", "Line" }, { 1, 1, 1, 1 },
			{ previousPathSegments = { "Workspace", "Map", "Row" }, previousPathOrdinals = { 1, 1, 2 } }),
		row("Model", { "Workspace", "Map", "Shelf" }, { 1, 1, 1 }, { previousClassName = "Folder" }),
	})
	local new = map:FindFirstChild("New")
	assert(first.Parent == nil and second.Parent == new and second.Name == "Line")
	assert(shelf.Parent == nil and lamp.Parent == target.Value and target.Value.ClassName == "Model")
	assert(import.target == target.Value, "what is imported below an instance goes to the one in its place")
	s.nativeUndo = nil
	local kept = make("Folder", "Kept", new)
	s.changeJournal = { { instance = kept, currentInstance = kept, parent = new, service = "Workspace",
		properties = {}, attributes = {}, structural = true } }
	-- It does not end the push, unlike an edit of what stood there before.
	local moved = { instance = second, currentInstance = second, properties = { Name = {} }, attributes = {} }
	assert(h.r.state.firstEdit({ s.changeJournal[1], moved }, s) == moved and s.editedCreated)
	assert(h.r.state.firstEdit(s.changeJournal, s) == nil)
	-- Nor does a model that lets go of the primary part the push took out.
	map.PrimaryPart, map.Parent = nil, nil
	local released = { instance = map, service = "Workspace", properties = { PrimaryPart = { captured = true } }, attributes = {} }
	h.r.state.appendJournalRecords(s, { released })
	map.Parent = h.workspace
	assert(h.r.state.firstEdit(s.changeJournal, s) == nil)
	h.r.state.prepareJournalRollback(s, s.changeJournal, h.ctx)
	assert(kept.Parent == nil and s.preservedJournalRoots[kept])
	h.r.state.rollback(s, h.ctx)
	local rows = {}
	for _, child in map:GetChildren() do if child.Name == "Row" then table.insert(rows, child) end end
	assert(#rows == 3 and rows[1] == first and rows[2] == second and rows[3] == third)
	assert(deep.Parent == first and shelf.Parent == map and lamp.Parent == shelf and target.Value == shelf)
	assert(new.Parent == nil and #map:GetChildren() == 5)
	h.r.state.replayJournal(s.changeJournal, s.rollbackReplacements, h.ctx)
	assert(kept.Parent == map, "what somebody put into something the push made stays above it")
	assert(map.PrimaryPart == deep, "the model has its primary part again")
end

-- Structural failure after the REAL prepareJournalRollback detaches an outside
-- root. A same-path impostor cannot become its parent; the original may return.
do
	local h = harness(); local s = h.begin("outside")
	local target = outsideNode(h, "OriginalParent", h.realGame:GetService("Workspace"))
	local root = outsideNode(h, "ManualAddition", target)
	target.children = { root }
	s.mutated = true
	s.placements.before[root] = { name = "ManualAddition" }
	local record = {instance = root, currentInstance = root, parent = target, service = "Workspace", properties = {}, attributes = {}, structural = true}
	s.changeJournal = { record }
	h.r.state.rollback = function()
		target.Parent = nil
		error("original parent is missing during rollback", 0)
	end
	h.advance(240)
	assert(h.api.getTransactionState({transactionId = "outside"}).state == "abandoned")
	assert(root.Parent == nil and s.preservedJournalRoots[root] and s.changeJournal[1] == record)
	assert(h.r.recoveries.outside.session.snapshot == s.snapshot)
	h.advance(360)
	assert(root.Parent == nil and #s.changeJournal == 1)
	target.Parent = h.realGame:GetService("Workspace")
	h.begin("newer")
	h.advance(480)
	assert(root.Parent == nil, "recovery must wait while a newer transaction owns the place")
	h.api.withRequestLease("owner", false, h.api.rollbackTransaction, {transactionId = "newer"})
	h.advance(600)
	assert(root.Parent == target and #s.changeJournal == 0 and not s.preservedJournalRoots[root])
end

-- Native originals remain owned in the holding folder. Only an empty folder
-- can be destroyed; failed destruction retains its handle and diagnostic.
do
	local h = harness(); local s = h.begin("holding")
	local core = h.realGame:GetService("CoreGui")
	local holding = outsideNode(h, "Renium Transaction", core)
	local target = outsideNode(h, "OriginalParent", nil)
	local root = outsideNode(h, "Original", holding)
	holding.children = { root }
	s.nativeUndo = {retainedParent = holding, replacements = {}, prepared = {{outgoing = {root}, target = target}}}
	h.r.state.rollbackSession = function() error("restoration rejected", 0) end
	h.advance(240)
	local result = h.api.getTransactionState({transactionId = "holding"})
	assert(result.recovery.retainedNativeRoots == 1 and root.Parent == holding and s.nativeUndo.retainedParent == holding)
	holding.failDestroy = true
	target.Parent = h.realGame:GetService("Workspace")
	h.advance(360)
	assert(root.Parent == target and s.nativeUndo.retainedParent == holding and not holding.destroyed)
	assert(s.cleanupErrors["recovery holding folder"] ~= nil)
	holding.failDestroy = false
	h.advance(480)
	assert(holding.destroyed and s.nativeUndo.retainedParent == nil)
end

for _, failure in { "failHistory", "failJournal", "failInvalidate", "failExpectation" } do
	local h = harness(); local s = h.begin(failure)
	h[failure] = true
	h.r.state.rollbackSession = function() error("rollback failed", 0) end
	h.advance(240)
	assert(h.api.getTransactionState({transactionId = failure}).state == "abandoned")
	assert(h.r.recoveries[failure].session == s and #h.r.failures >= 3)
	if failure == "failHistory" then assert(s.historyRecording ~= nil) end
	if failure == "failJournal" then assert(s.journalActive) end
	if failure == "failExpectation" then assert(s.expectationPending and #h.expectations == 0)
	else assert(#h.expectations == 1) end
	h[failure] = false
	h.advance(360)
	assert(s.historyRecording == nil and not s.journalActive and not s.expectationPending)
	assert(#h.expectations == 1)
end

-- Studio can take out again in the next frames what a rollback put back. It is
-- put back once more, until all of it stands for two frames, and where that does
-- not last the rollback says so.
for _, case in {
	{ frames = 2, label = "nothing moves" },
	{ out = { 1 }, frames = 3, label = "one frame late" },
	{ out = { 1, 2 }, frames = 4, label = "two frames late" },
	{ out = { 1, 3 }, problem = "roots remained detached", label = "again and again" },
	{ out = { 1, 2, 3, 4 }, locked = true, problem = "injected parent rejection", label = "for good" },
} do
	for _, kind in { "outgoing", "retainedLiveRoots" } do
		local h = harness(); local s = h.begin("frames")
		local target = outsideNode(h, "Target", h.realGame:GetService("Workspace"), "Folder")
		local root = outsideNode(h, "Root", target, "Folder")
		local group = { target = target, outgoing = {} }
		group[kind] = { root }
		s.mutated, s.nativeUndo = true, { prepared = { group }, replacements = {}, explicitRollback = true }
		h.r.state.rollback = function() return {} end
		local frames = 0
		h.onFrame = function()
			frames += 1
			if case.out and table.find(case.out, frames) then
				root.setFailure(false)
				root.Parent = nil
				root.setFailure(case.locked)
			end
		end
		local ok, problem = pcall(h.r.state.rollbackSession, s, h.ctx)
		if case.problem then
			assert(not ok and string.find(problem, "did not stabilize", 1, true) and string.find(problem, case.problem, 1, true), `{kind}, {case.label}: {problem}`)
		else
			assert(ok and root.Parent == target and frames == case.frames, `{kind}, {case.label}: {frames} frames, {problem}`)
		end
	end
end

-- A root that the import kept in place has to stand there after a rollback.
do
	local h = harness()
	local target = outsideNode(h, "Target", h.realGame:GetService("Workspace"), "Folder")
	local root = outsideNode(h, "Kept", target, "Folder")
	local function roll() return h.r.overlay.rollbackNative({ prepared = { { incoming = {}, outgoing = {}, target = target, retainedLiveRoots = { root } } }, replacements = {}, referenceOverlay = {} }, h.ctx) end
	assert(#roll() == 0)
	root.Parent = nil
	local ok, problem = pcall(roll)
	assert(not ok and string.find(problem, "Retained package root Kept was lost during rollback", 1, true), problem)
end

-- The next request settles a transaction that is due to expire or whose
-- rollback failed: it is tried once more, then kept for recovery.
for _, request in { "beginTransaction", "beginBinaryExport" } do
	for _, recovers in { false, true } do
		local h = harness(); h.begin("prune")
		local attempts = 0
		h.r.state.rollbackSession = function()
			attempts += 1
			if recovers and attempts == 2 then return {} end
			error("failed", 0)
		end
		local function nextRequest()
			return pcall(h.api.withRequestLease, "other", false, h.api[request],
				{ transactionId = "next", services = { "Workspace" }, exportId = "" })
		end
		h.now = 119; assert(not nextRequest() and not h.r.sessions.prune.rollbackFailed)
		if recovers then
			assert(not pcall(h.api.withRequestLease, "owner", false, h.api.rollbackTransaction, { transactionId = "prune" }))
		else
			h.now = 120
		end
		local ok, detail = nextRequest()
		assert(ok or tostring(detail):find("Invalid native export id", 1, true), detail)
		assert(attempts == 2 and h.api.getTransactionState({ transactionId = "prune" }).state
			== (if recovers then "rolledBack" else "abandoned"))
	end
end

-- Healthy refusal does not diagnose rollback failure. Post-fence failure stays
-- committed, while successful lease-free expiry publishes rolledBack.
do
	local h = harness(); h.begin("healthy")
	local ok, detail = pcall(h.begin, "next")
	assert(not ok and tostring(detail):find("current operation", 1, true))
	h.failInvalidate = true
	local committed = h.api.withRequestLease("owner", false, h.api.commitTransaction, {transactionId = "healthy"})
	assert(committed.state == "committed")
	h.advance(240)
	assert(h.api.getTransactionState({transactionId = "healthy"}).state == "committed")
	local h2 = harness(); h2.begin("lease-free")
	h2.advance(120)
	assert(h2.api.getTransactionState({transactionId = "lease-free"}).state == "rolledBack")
	h2.advance(420)
	assert(h2.api.getTransactionState({transactionId = "lease-free"}).state == "notFound")
end

-- Cancellation during an active operation attempts rollback at completion, but
-- that immediate attempt is not one of the two qualifying idle failures.
do
	local h = harness(); local s = h.begin("busy")
	h.r.state.rollbackSession = function() error("failed", 0) end
	h.r.beginOp(s); s.expireRequested = true
	h.advance(500)
	assert(not s.rollbackFailed)
	h.r.endOp(h.r.sessions, "busy", s)
	h.advance(500)
	assert(s.rollbackFailed and (s.idleRollbackFailures or 0) == 0)
	h.advance(620); assert(s.idleRollbackFailures == 1)
	h.advance(740); assert(h.api.getTransactionState({transactionId = "busy"}).state == "abandoned")
end

do
	local h = harness(); local s = h.begin("lease-owner")
	local attempts = 0
	h.r.state.rollbackSession = function() attempts += 1; return {} end
	assert(not pcall(h.api.withRequestLease, "other", false, h.api.commitTransaction, {transactionId = "lease-owner"}))
	assert(attempts == 0 and h.r.sessions["lease-owner"] == s and not s.rollbackFailed)
end

-- Scheduler lateness and rollback duration shift the next complete idle interval.
do
	local h = harness(); local s = h.begin("late")
	h.r.state.rollbackSession = function() h.now += 30; error("slow rollback failure", 0) end
	h.now = 200; table.remove(h.delayed, 1).run()
	table.remove(h.delayed, 1).run()
	assert(s.updatedAt == 230 and s.idleRollbackFailures == 1)
	h.advance(349); assert(h.r.sessions.late == s)
	h.advance(350); assert(h.api.getTransactionState({transactionId = "late"}).state == "abandoned")
end

-- Even an artificially revoked owner cannot overwrite a later terminal result
-- when its suspended rollback resumes.
do
	local h = harness(); h.begin("stale")
	h.r.state.rollbackSession = function() coroutine.yield(); return {} end
	h.now = 120; table.remove(h.delayed, 1).run()
	local suspended = coroutine.create(table.remove(h.delayed, 1).run)
	assert(coroutine.resume(suspended))
	h.r.sessions.stale = nil
	h.api.reviewRecordOutcome("stale", "abandoned", {rollbackError = "newer terminal owner"})
	h.gate.resume(h.gate.threads[#h.gate.threads])
	assert(h.api.getTransactionState({transactionId = "stale"}).rollbackError == "newer terminal owner")
end

-- Publication is visible even while expectation release yields.
do
	local h = harness(); h.begin("publication")
	h.ctx.finishEditorTransactionExpectation = function() coroutine.yield() end
	h.now = 120; table.remove(h.delayed, 1).run()
	local suspended = coroutine.create(table.remove(h.delayed, 1).run)
	assert(coroutine.resume(suspended))
	assert(h.gate.busy() and h.api.getTransactionState({transactionId = "publication"}).state == "rolledBack")
	h.gate.resume(h.gate.threads[#h.gate.threads])
end

-- A real rejected history Cancel remains owned; terminal Commit failure is
-- diagnosed independently and retried without claiming content restoration.
do
	local h = harness(); local s = h.begin("history")
	s.mutated = true
	s.placements.order = { outsideNode(h, "Target", nil) }
	h.failHistory = true
	h.advance(240)
	assert(h.api.getTransactionState({transactionId = "history"}).state == "abandoned")
	assert(s.historyRecording ~= nil and s.cleanupErrors["recovery history finish"])
	assert(h.history[#h.history - 1].operation == roblox.Enum.FinishRecordingOperation.Cancel)
	assert(h.history[#h.history].operation == roblox.Enum.FinishRecordingOperation.Commit)
end

-- Successful commit retains failed disposal handles, publishes anyway, and
-- retries each resource until both the root and its empty folder are released.
do
	local h = harness(); local s = h.begin("commit-cleanup")
	local holding = outsideNode(h, "Holding", h.realGame:GetService("CoreGui"))
	local root = outsideNode(h, "Staging", holding)
	holding.children = {root}; root.failDestroy = true
	s.nativeUndo = {retainedParent = holding, prepared = {{outgoing = {root}}}, replacements = {}}
	s.commitPrepared = true
	local outcome = h.api.withRequestLease("owner", false, h.api.commitTransaction, {transactionId = "commit-cleanup"})
	assert(outcome.state == "committed" and outcome.cleanupErrors and #h.expectations == 1)
	assert(h.r.recoveries["commit-cleanup"].session.nativeUndo.retainedParent == holding)
	root.failDestroy = false
	h.advance(240)
	assert(root.destroyed and holding.destroyed and s.nativeUndo.retainedParent == nil)
	assert(h.r.recoveries["commit-cleanup"] == nil)
end

-- Runtime dispatch serializes mutating state queries using the same gate.
do
	local source = fs.readFile("tools/plugin_ws_bridge/BridgePluginRuntime.module.luau")
	luau.compile(source)
	local first = assert(source:find("isExclusiveMethod = function(method, params)", 1, true))
	local last = assert(source:find("isSessionOwnedMethod = function", first, true))
	local config = {bridgeRole = "edit", bridgeExclusiveMethods = {executeLuau = true, startStopPlay = true, cameraCapture = true}}
	local dispatch = luau.load("return {" .. source:sub(first, last - 1) .. "}", {
		environment = {Config = config},
	})().isExclusiveMethod
	assert(not dispatch("getEditorTransactionState", {}))
	for _, parameter in {"nativeRootWrites", "nativeRootWrite", "loadMeshes", "nativeTerrainBaseline", "meshGeometry"} do
		assert(dispatch("getEditorTransactionState", {[parameter] = true}))
	end
	assert(dispatch("startStopPlay", {start = true}) and not dispatch("startStopPlay", {}))
	assert(dispatch("executeLuau", {}), "a chunk in Edit does not run into a push")
	assert(dispatch("cameraCapture", {action = "prepare"}) and not dispatch("cameraCapture", {action = "restore"}), "a Luau run holds up no end of a recording")
	config.bridgeRole = "play-server"
	assert(not dispatch("startStopPlay", {stop = true}), "a Luau run holds up no stop")
	assert(not dispatch("executeLuau", {}), "a chunk in Play holds up no other one")
end

-- Undo history suppression pauses around writes, unpauses around yields, and
-- restores depth on error without ever calling TryBeginRecording.
do
	local h = harness()
	local events = {}
	local history = h.game:GetService("ChangeHistoryService")
	local origFinish = history.FinishRecording
	history.FinishRecording = function(self, recording, operation)
		table.insert(events, recording)
		return origFinish(self, recording, operation)
	end
	local undo = h.modules.BridgeEditorSync._undoHistory
	undo.withSuppressed(true, function()
		table.insert(events, "write1")
		undo.withUnpaused(function()
			table.insert(events, "yield")
		end)
		table.insert(events, "write2")
	end)
	assert(#events == 7
		and events[1] == "__ReniumPause"
		and events[2] == "write1"
		and events[3] == "__ReniumResume"
		and events[4] == "yield"
		and events[5] == "__ReniumPause"
		and events[6] == "write2"
		and events[7] == "__ReniumResume"
		and undo.depth == 0)
	local okErr = pcall(undo.withSuppressed, true, function()
		error("boom", 0)
	end)
	assert(not okErr and undo.depth == 0 and events[#events] == "__ReniumResume")
end

print("Full-module transaction recovery workloads passed")
