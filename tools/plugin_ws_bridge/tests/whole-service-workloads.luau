-- Editor changes as Renium sends them, through the module that applies them:
-- whole services in one request and in pieces, and what ends them early.
local editor = require("./place").editor

local function equal(actual, expected, label)
	assert(actual == expected, `{label}: {actual}, expected {expected}`)
end
local function refuses(text, label, call, ...)
	local ok, err = pcall(call, ...)
	assert(not ok, `{label} is refused`)
	assert(tostring(err):find(text, 1, true), `{label}: {err}`)
end

local function entry(path, className, more)
	local segments = path:split("/")
	local row = { pathSegments = segments, pathOrdinals = table.create(#segments, 1), className = className }
	for name, value in more or {} do row[name] = value end
	return row
end

-- The files: Shared with two values, a class that changed and one that is new.
local WANTED = {
	entry("ReplicatedStorage/Shared", "Folder"),
	entry("ReplicatedStorage/Shared/Speed", "IntValue"),
	entry("ReplicatedStorage/Shared/Turned", "Configuration", { previousClassName = "Folder" }),
	entry("ReplicatedStorage/Shared/Fresh", "StringValue"),
}
-- Studio: the same with what only it has, and some of that is kept.
local function filled(made)
	local new, storage = made.place.new, made.place.game.ReplicatedStorage
	local function put(name, className, parent)
		local instance = new(className, parent)
		instance.Name = name
		return instance
	end
	local shared = put("Shared", "Folder", storage)
	put("Inside", "IntValue", put("Turned", "Folder", shared))
	put("Speed", "IntValue", shared)
	put("Below", "IntValue", put("Stray", "Folder", storage))
	local holder = put("Holder", "Folder", storage)
	put("Gone", "IntValue", holder)
	put("Inner", "IntValue", put("Guarded", "Folder", holder))
	return shared
end
local KEPT = { entry("ReplicatedStorage/Holder/Guarded"), entry("ReplicatedStorage/Holder/Guarded/Inner") }
local AFTER = "Shared:Folder\n Speed:IntValue\n Turned:Configuration\n Fresh:StringValue\nHolder:Folder\n Guarded:Folder\n  Inner:IntValue"
local function sorted(tree)
	-- Siblings in any order.
	local lines, path = {}, {}
	for _, line in tree:split("\n") do
		local depth = #string.match(line, "^ *")
		path[depth + 1] = string.match(line, "[^ :]+")
		table.insert(lines, `{table.concat(path, "/", 1, depth + 1)}{string.match(line, ":.*")}`)
	end
	table.sort(lines)
	return table.concat(lines, " ")
end
local function begin(made, more)
	local params = { transactionId = "t", services = { "ReplicatedStorage" }, hasInstanceChanges = true, nativePropertiesAvailable = false, nativeHistorySuppress = true }
	for name, value in more or {} do params[name] = value end
	equal(made.api.beginTransaction(params).ok, true, "the transaction begins")
	made.place.record()
end
local function change(mode, instances, more)
	local row = { service = "ReplicatedStorage", pathSegments = { "ReplicatedStorage" }, mode = mode, allowDeletes = true, instances = instances, preserveInstances = {} }
	for name, value in more or {} do row[name] = value end
	return row
end
local function apply(made, row) return made.api.applyChanges({ transactionId = "t", instanceChanges = { row } }) end

-- In one request.
do
	local made = editor({ "Workspace", "ReplicatedStorage", "ServerStorage" })
	local shared = filled(made)
	local storage, speed = made.place.game.ReplicatedStorage, shared.Speed
	local before = sorted(made.place.tree(storage))
	begin(made)
	local stats = apply(made, change("reconcileService", WANTED, { preserveInstances = KEPT }))
	equal(stats.error, nil, "what went wrong")
	equal(sorted(made.place.tree(storage)), sorted(AFTER), "what the service holds")
	equal(storage.Shared, shared, "what both have is the same instance")
	equal(storage.Shared.Speed, speed, "and below it")
	equal(`{stats.instanceCreated} {stats.instanceReplaced} {stats.instanceDeleted}`, "1 1 4", "what was made, replaced and removed")
	equal(#table.clone(made.failures()), 0, "what was left undone")
	-- Nothing of it stays when the push is taken back, and whoever asks
	-- meanwhile hears that it is at work.
	local work
	made.place.onWrite = function(_, _, value)
		work = work or made.api.operationState()
		return value
	end
	equal(made.api.operationState(), nil, "what is at work before")
	equal(made.api.rollbackTransaction({ transactionId = "t" }).state, "rolledBack", "the end")
	made.place.onWrite = nil
	assert(work and work.kind == "editorRollback" and type(work.phase) == "string" and work.elapsedMs >= work.phaseMs, "what is at work meanwhile")
	equal(made.api.operationState(), nil, "what is at work after")
	equal(sorted(made.place.tree(storage)), before, "what the service holds after a rollback")
	equal(storage.Shared.Speed, speed, "the same instance after a rollback")
	begin(made, { transactionId = "u" })
	stats = made.api.applyChanges({ transactionId = "u", instanceChanges = { change("reconcileService", WANTED, { allowDeletes = false }) } })
	equal(stats.instanceDeleted, 0, "what is removed without leave")
	stats = made.api.applyChanges({ transactionId = "u", instanceChanges = { change("reconcileService", WANTED, { allowDeletes = false }) } })
	equal(`{stats.instanceCreated} {stats.instanceReplaced} {stats.noops > 0}`, "0 0 true", "the same once more")
	made.keepUnknowns = true
	stats = made.api.applyChanges({ transactionId = "u", instanceChanges = { change("reconcileService", WANTED) } })
	equal(stats.instanceDeleted, 0, "what is removed in a Studio that keeps what it alone has")
end

-- In pieces, each in a request of its own.
do
	local made = editor({ "Workspace", "ReplicatedStorage", "ServerStorage" })
	filled(made)
	local storage = made.place.game.ReplicatedStorage
	begin(made)
	local function piece(mode, instances, more)
		return change(mode, instances, { reconcileSession = "s", preserveInstances = more })
	end
	equal(apply(made, piece("beginReconcileService", { WANTED[1] }, { KEPT[1] })).ok, true, "the first piece")
	refuses("already exists", "a second beginning", apply, made, piece("beginReconcileService", {}))
	refuses("Another editor reconcile is already active", "another one of the service", apply, made,
		change("beginReconcileService", {}, { reconcileSession = "other" }))
	equal(apply(made, piece("reconcileServiceChunk", { WANTED[2], WANTED[3] }, { KEPT[2] })).ok, true, "the next piece")
	assert(storage:FindFirstChild("Stray"), "nothing is removed before the last piece")
	refuses("exactly one instance change", "a piece beside other changes", made.api.applyChanges,
		{ transactionId = "t", instanceChanges = { piece("finishReconcileService", {}), piece("finishReconcileService", {}) } })
	equal(apply(made, piece("finishReconcileService", { WANTED[4] })).ok, true, "the last piece")
	equal(sorted(made.place.tree(storage)), sorted(AFTER), "what the service holds")
	refuses("session was not found", "a piece after the last", apply, made, piece("finishReconcileService", {}))
	-- One that fails or is cancelled takes no more and removes nothing.
	made.place.new("Folder", storage).Name = "Stray"
	equal(apply(made, piece("beginReconcileService", { WANTED[1] })).ok, true, "another beginning")
	made.place.onWrite = function(_, name, value)
		if name == "Parent" and value == storage.Shared then error("no room") end
		return value
	end
	local failed = apply(made, piece("reconcileServiceChunk", { entry("ReplicatedStorage/Shared/More", "Folder") }))
	assert(failed.ok == false and failed.error:find("no room", 1, true), failed.error)
	made.place.onWrite = nil
	failed = apply(made, piece("finishReconcileService", {}))
	assert(failed.ok == false and failed.error:find("after an earlier chunk failed", 1, true), failed.error)
	assert(storage:FindFirstChild("Stray"), "a push that failed removes nothing")
	equal(apply(made, piece("beginReconcileService", { WANTED[1] })).ok, true, "one more")
	equal(made.api.cancelReconcile({ service = "ReplicatedStorage", reconcileSession = "none" }).found, false, "one that is not there")
	equal(made.api.cancelReconcile({ service = "ReplicatedStorage", reconcileSession = "s" }).found, true, "the cancelled one")
	failed = apply(made, piece("finishReconcileService", {}))
	assert(failed.ok == false and failed.error:find("was cancelled", 1, true), failed.error)
	assert(storage:FindFirstChild("Stray"), "a push that was cancelled removes nothing")
	refuses("Invalid editor reconcile service", "a service Renium leaves alone", made.api.cancelReconcile, { service = "Players", reconcileSession = "s" })
end

-- One that is called off while it writes goes no further.
do
	local made = editor({ "Workspace", "ReplicatedStorage", "ServerStorage" })
	filled(made)
	local storage = made.place.game.ReplicatedStorage
	begin(made)
	local writes = 0
	made.place.onWrite = function(_, _, value)
		writes += 1
		if writes == 1 then made.api.requestCancellation() end
		return value
	end
	local ok, ended = pcall(apply, made, change("reconcileService", WANTED, { preserveInstances = KEPT }))
	local why = tostring(if ok then ended.error else ended)
	assert(why:find("Renium operation was cancelled", 1, true), why)
	assert(storage:FindFirstChild("Stray"), "nothing is removed after it was called off")
end

-- The review shows what Studio has and what a new one would have.
do
	local made = editor({ "Workspace", "ReplicatedStorage", "ServerStorage" })
	local speed = filled(made).Speed
	speed.Value = 7
	local read, value = made.api.readReviewProperty(speed, "Value")
	equal(`{read} {value}`, "true 7", "the value in Studio")
	read, value = made.api.readReviewProperty(speed, "Value", true)
	equal(`{read} {value}`, "true 0", "the value of a new one")
end

-- A script whose folders Studio lacks brings them along.
do
	local made = editor({ "Workspace", "ReplicatedStorage", "ServerStorage" })
	local storage = made.place.game.ReplicatedStorage
	made.place.new("Folder", storage).Name = "Kit"
	begin(made, { hasInstanceChanges = false })
	local function script(path, source, more)
		local row = entry(path, "ModuleScript", more)
		row.service, row.source = "ReplicatedStorage", source
		return made.api.applyChanges({ transactionId = "t", sourceChanges = { row } })
	end
	local stats = script("ReplicatedStorage/Kit/Deep/Main", "return 1", { pathOrdinals = { 1, 2, 1, 1 } })
	equal(stats.error, nil, "what went wrong")
	equal(made.place.tree(storage), "Kit:Folder\nKit:Folder\n Deep:Folder\n  Main:ModuleScript", "the second of its name and what is below")
	local main = storage:GetChildren()[2].Deep.Main
	equal(`{main.Source} {stats.instanceCreated} {stats.sourceCreated}`, "return 1 2 1", "the script")
	stats = script("ReplicatedStorage/Kit/Deep/Main", "return 2", { pathOrdinals = { 1, 2, 1, 1 } })
	equal(`{main.Source} {stats.sourceUpdated}`, "return 2 1", "its next text")
	equal(script("ReplicatedStorage/Kit/Deep/Main", "return 2", { pathOrdinals = { 1, 2, 1, 1 } }).noops, 1, "the same once more")
	local row = entry("ReplicatedStorage/Kit/Deep/Main", "ModuleScript", { service = "ReplicatedStorage", deleted = true, pathOrdinals = { 1, 2, 1, 1 } })
	equal(made.api.applyChanges({ transactionId = "t", sourceChanges = { row } }).sourceDeleted, 1, "its text taken away")
	equal(main.Source, "", "what is left of it")
	equal(made.api.commitTransaction({ transactionId = "t" }).state, "committed", "the end")
end
