-- Who changed what in Studio: a push beside somebody who works there. What the
-- push writes is no edit of theirs, and what they do meanwhile stays theirs.
local editor = require("./place").editor

local function equal(actual, expected, label)
	assert(actual == expected, `{label}: {actual}, expected {expected}`)
end
local function row(path, className, more)
	local segments = path:split("/")
	local made = { service = segments[1], pathSegments = segments, pathOrdinals = table.create(#segments, 1), className = className }
	for name, value in more or {} do made[name] = value end
	return made
end
local function put(made, name, className, parent, values)
	local instance = made.place.new(className)
	instance.Name = name
	for key, value in values or {} do instance[key] = value end
	instance.Parent = parent
	return instance
end
-- What Renium is told of Studio's changes.
local function told(made, params)
	local state = made.tracker.getState(params or {})
	local lines = {}
	for _, change in state.changes do
		table.insert(lines, `{change.path or change.service} {change.property or change.attribute or change.action}`)
	end
	table.sort(lines)
	return table.concat(lines, ", "), state
end
local function studio(services)
	local made = editor(services or { "ReplicatedStorage", "ServerStorage" }, nil, true)
	local storage = made.place.game.ReplicatedStorage
	made.speed = put(made, "Speed", "IntValue", storage, { Value = 1 })
	made.part = put(made, "Wall", "Part", storage)
	made.main = put(made, "Main", "ModuleScript", storage, { Source = "return 1" })
	made.storage = storage
	return made
end

-- A new scale moves and resizes what stands below the model. That is the push too.
do
	local made = studio({ "Workspace", "ReplicatedStorage" })
	local roblox = require("@lune/roblox")
	local model = put(made, "Tower", "Model", made.place.game.Workspace)
	local parts = {}
	for index = 1, 3 do
		parts[index] = put(made, `P{index}`, "Part", model, { Size = roblox.Vector3.one, CFrame = roblox.CFrame.new(0, index, 0) })
	end
	made.tracker.getState({ services = { "Workspace" } })
	local files = { row("Workspace/Tower", "Model", { properties = { Scale = 2 } }) }
	for index = 1, 3 do
		files[index + 1] = row(`Workspace/Tower/P{index}`, "Part", { properties = {
			Size = { _type = "Vector3", x = 2, y = 2, z = 2 },
			CFrame = { _type = "CFrame", components = { 0, 2 * index, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1 } },
		} })
	end
	made.begin({ services = { "Workspace" }, hasInstanceChanges = true, propertyChanges = files })
	local task, ended = made.place.environment.task, nil
	local defer = task.defer
	function task.defer(call, ...) return made.place.after(0, call, ...) end
	made.place.start(function()
		local stats = made.api.applyChanges({ transactionId = "t", propertyChanges = files })
		equal(stats.error, nil, "what went wrong")
		equal(`{model:GetScale()} {parts[2].Size.X} {parts[2].CFrame.Position.Y}`, "2 2 4", "the scale")
		ended = made.api.commitTransaction({ transactionId = "t" }).state
	end)
	made.place.pass(0)
	task.defer = defer
	equal(ended, "committed", "the end")
	equal(told(made), "", "what the scale changed is no edit")
	parts[1].Size *= 2
	equal(told(made), "Workspace.Tower.P1 Size", "what somebody does after it")
end

-- Of a push beside nobody nothing is an edit, and the next edit is one.
do
	local made = studio()
	made.tracker.getState({ services = { "ReplicatedStorage" } })
	equal(told(made), "", "what has changed at the start")
	made.begin({ services = { "ReplicatedStorage" }, hasInstanceChanges = true })
	local stats = made.api.applyChanges({ transactionId = "t", instanceChanges = { { service = "ReplicatedStorage", pathSegments = { "ReplicatedStorage" }, mode = "upsertInstances",
		instances = { row("ReplicatedStorage/Fresh", "Folder"), row("ReplicatedStorage/Wall", "Model", { previousClassName = "Part" }) } } },
		sourceChanges = { row("ReplicatedStorage/Main", "ModuleScript", { source = "return 2" }) },
		propertyChanges = { row("ReplicatedStorage/Speed", "IntValue", { properties = { Value = 5, Name = "Pace", Tags = { "Lava" } }, attributes = { Team = "red" } }) } })
	equal(stats.error, nil, "what went wrong")
	equal(made.api.commitTransaction({ transactionId = "t" }).state, "committed", "the end")
	equal(`{made.speed.Name} {made.speed.Value} {made.speed:GetAttribute("Team")} {made.main.Source}`, "Pace 5 red return 2", "what the push wrote")
	equal(told(made), "", "what the push wrote is no edit")
	made.speed.Value = 9
	made.speed:SetAttribute("Team", "blue")
	made.main.Source = "return 3"
	made.storage.Fresh.Name = "Kit"
	put(made, "Theirs", "Folder", made.storage)
	local lines, state = told(made)
	equal(lines, "ReplicatedStorage.Kit Name, ReplicatedStorage.Main Source, ReplicatedStorage.Pace Team, ReplicatedStorage.Pace Value, ReplicatedStorage.Theirs added", "edits after it")
	equal(table.concat(state.dirtyServices, " "), "ReplicatedStorage", "where")
	made.tracker.getState({ ackSeq = state.seq, runtimeId = "runtime" })
	equal(told(made), "", "what Renium has taken is told once")
end

-- Once a push has settled, the value it wrote is an edit like any other when
-- somebody sets it again.
do
	local made = studio()
	made.tracker.getState({ services = { "ReplicatedStorage" } })
	local changes = { row("ReplicatedStorage/Speed", "IntValue", { properties = { Value = 5 }, attributes = { Team = "red" } }) }
	made.begin({ services = { "ReplicatedStorage" }, propertyChanges = changes })
	equal(made.api.applyChanges({ transactionId = "t", propertyChanges = changes }).error, nil, "what went wrong")
	equal(made.api.commitTransaction({ transactionId = "t" }).state, "committed", "the end")
	made.place.pass(1)
	equal(told(made), "", "what the push wrote is no edit")
	for _, value in { 9, 5 } do
		made.speed.Value = value
		made.speed:SetAttribute("Team", if value == 5 then "red" else "blue")
		local lines, state = told(made)
		equal(lines, "ReplicatedStorage.Speed Team, ReplicatedStorage.Speed Value", `set to {value}`)
		made.tracker.getState({ ackSeq = state.seq, runtimeId = "runtime" })
	end
end

-- An edit while a push is under way ends that push, and stays when it is taken
-- back.
do
	local made = studio()
	made.tracker.getState({ services = { "ReplicatedStorage" } })
	local changes = { row("ReplicatedStorage/Speed", "IntValue", { properties = { Value = 5 } }) }
	made.begin({ services = { "ReplicatedStorage" }, propertyChanges = changes })
	equal(made.api.applyChanges({ transactionId = "t", propertyChanges = changes }).error, nil, "what went wrong")
	made.part.Transparency = 0.5
	made.part:SetAttribute("Team", "blue")
	made.main.Name = "Theirs"
	equal(made.tracker.describeJournalChange("ReplicatedStorage"), "ReplicatedStorage.Wall (Transparency, attribute Team; live)", "how an edit is named")
	equal(made.tracker.describeJournalChange("ServerStorage"), "no retained event", "a service nobody touched")
	equal(made.tracker.getState({}).referencePathsMayChange, true, "a name that references go by")
	local ok, err = pcall(made.api.commitTransaction, { transactionId = "t" })
	assert(not ok and tostring(err):find("Studio changed ReplicatedStorage while", 1, true), `the push goes on: {err}`)
	assert(tostring(err):find("ReplicatedStorage.Wall (property Transparency, attribute Team)", 1, true), err)
	equal(made.api.rollbackTransaction({ transactionId = "t" }).state, "rolledBack", "the rollback")
	equal(`{made.speed.Value} {made.part.Transparency} {made.part:GetAttribute("Team")} {made.main.Name}`, "1 0.5 blue Theirs", "the push is gone and the edits are there")
	equal(told(made), "ReplicatedStorage.Theirs Name, ReplicatedStorage.Wall Team, ReplicatedStorage.Wall Transparency", "the edits are still to come to the files")
	equal(made.tracker.describeJournalChange("ReplicatedStorage"):match("^[^:]+"), "ReplicatedStorage.Theirs", "the last one, once no push is under way")
end

-- A push over an edit: Renium takes what it knew before the push as settled,
-- and what came after that stays to be told.
do
	local made = studio()
	made.tracker.getState({ services = { "ReplicatedStorage" } })
	made.speed.Value = 3
	made.part.Transparency = 0.25
	local lines, state = told(made)
	equal(lines, "ReplicatedStorage.Speed Value, ReplicatedStorage.Wall Transparency", "two edits")
	equal(state.referencePathsMayChange, false, "what refers to something still finds it")
	made.part:SetAttribute("Team", "blue")
	local changes = { row("ReplicatedStorage/Speed", "IntValue", { properties = { Value = 5 } }) }
	made.begin({ services = { "ReplicatedStorage" }, propertyChanges = changes })
	equal(made.api.applyChanges({ transactionId = "t", propertyChanges = changes }).error, nil, "what went wrong")
	equal(made.api.commitTransaction({ transactionId = "t" }).state, "committed", "the end")
	made.tracker.getState({ ackSeq = state.seq, runtimeId = "runtime" })
	equal(told(made), "ReplicatedStorage.Wall Team", "what is left to tell")
end

-- What a place holds already is told of as it changes: the start goes through no
-- references of it.
do
	local made = studio()
	local points = put(made, "Points", "ObjectValue", made.storage, { Value = made.part })
	local dom, asked = made.place.modules.RbxDom, 0
	local names = dom.getReferencePropertyNames
	function dom.getReferencePropertyNames(className)
		asked += 1
		return names(className)
	end
	made.tracker.getState({ services = { "ReplicatedStorage" } })
	equal(asked, 0, "references looked up at the start")
	points.Value = made.speed
	equal(told(made), "ReplicatedStorage.Points Value", "one that changes")
end

-- Somebody removes a part while a push is under way, and Studio tells of what
-- the push made once more though it stays as it was made.
do
	local made = studio()
	made.tracker.configurePropertyCandidates({ Part = { "Name", "Parent", "Anchored", "Transparency" } })
	made.tracker.getState({ services = { "ReplicatedStorage" } })
	made.begin({ services = { "ReplicatedStorage" }, hasInstanceChanges = true })
	local stats = made.api.applyChanges({ transactionId = "t", instanceChanges = { { service = "ReplicatedStorage", pathSegments = { "ReplicatedStorage" }, mode = "upsertInstances",
		instances = { row("ReplicatedStorage/Fresh", "Part", { properties = { Anchored = true } }) } } } })
	equal(stats.error, nil, "what went wrong")
	for _, name in { "Anchored", "Transparency", "Parent" } do made.place.tell(made.storage.Fresh, name) end
	equal(made.tracker.describeJournalChange("ReplicatedStorage"), "no retained event", "what the push made")
	made.part.Parent = nil
	equal(made.tracker.describeJournalChange("ReplicatedStorage"), "ReplicatedStorage.Wall (Parent=nil, hierarchy; detached original)", "what somebody removed")
end

-- Another set of services: the one that left is watched no longer.
do
	local made = studio()
	local inside = put(made, "Count", "IntValue", made.place.game.ServerStorage)
	made.tracker.getState({ services = { "ReplicatedStorage", "ServerStorage" } })
	made.speed.Value = 3
	inside.Value = 3
	equal(told(made), "ReplicatedStorage.Speed Value, ServerStorage.Count Value", "edits in both")
	made.tracker.getState({ services = { "ServerStorage" }, replaceServices = true })
	equal(told(made, { services = { "ServerStorage" }, includeAllState = true }), "ServerStorage.Count Value", "what is left of them")
	made.speed.Value = 4
	inside.Value = 4
	equal(told(made, { services = { "ServerStorage" }, includeAllState = true }), "ServerStorage.Count Value", "edits after it")
	made.tracker.getState({ services = { "ReplicatedStorage", "ServerStorage" } })
	made.speed.Value = 5
	equal(told(made, { includeAllState = true }), "ReplicatedStorage.Speed Value, ServerStorage.Count Value", "once it is back")
end

-- Whoever waits for an edit hears of it at once, and of what else there is.
do
	local made = studio()
	made.tracker.getState({ services = { "ReplicatedStorage" } })
	local answer
	local function wait()
		answer = nil
		made.place.start(function() answer = made.tracker.getState({ services = { "ReplicatedStorage" }, waitSeconds = 20 }) end)
		equal(answer, nil, "an answer before anything happened")
	end
	wait()
	made.place.pass(5)
	equal(answer, nil, "an answer though nothing happened")
	made.speed.Value = 7
	equal(answer and #answer.changes, 1, "the edit")
	made.tracker.getState({ ackSeq = answer.seq, runtimeId = "runtime" })
	wait()
	made.place.pass(21)
	equal(answer and #answer.changes, 0, "no edit in all that time")
	wait()
	made.tracker.cancelWait()
	equal(answer and answer.waitCancelled, true, "a wait that Renium ends")
	local heard = 0
	made.tracker.onChanged(function() heard += 1 end)
	made.tracker.signalChange()
	equal(heard, 1, "news that are no edit")
	equal(made.tracker.setConflictResolution("studio"), "studio", "which side wins")
	equal(made.tracker.getState({}).conflictResolution, "studio", "what Renium hears of it")
	local ok, err = pcall(made.tracker.setConflictResolution, "both")
	assert(not ok and err:find("prompt, filesystem, or studio", 1, true), err)
end

-- Of Terrain only a value in CoreGui tells, which Renium sets from outside.
do
	local made = studio({ "ReplicatedStorage", "Workspace" })
	local terrain = put(made, "Terrain", "Terrain", made.place.game.Workspace)
	made.place.game.Workspace.state.Terrain = terrain
	local path = made.tracker.getState({ services = { "Workspace" }, nativeTerrainRelay = true }).nativeTerrainRelay
	local notify = made.place.game.CoreGui:FindFirstChild(path[2])
	notify.Value = true
	equal(told(made), "Workspace.Terrain SmoothGrid", "an edit of Terrain")
	equal(notify.Value, false, "ready for the next one")
	made.tracker.getState({ reset = true })
	made.tracker.beginOwnTerrainClear()
	notify.Value = true
	made.tracker.endOwnTerrainClear()
	equal(told(made), "", "what Renium clears by itself")
	local answer
	made.place.start(function() answer = made.tracker.getState({ services = { "Workspace" }, waitSeconds = 20 }) end)
	notify.Parent = nil
	equal(answer and answer.waitCancelled, true, "a wait whose value somebody took away")
	path = made.tracker.getState({ nativeTerrainRelay = true }).nativeTerrainRelay
	assert(made.place.game.CoreGui:FindFirstChild(path[2]), "another one takes its place")
end
