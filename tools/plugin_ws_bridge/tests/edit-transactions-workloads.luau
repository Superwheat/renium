-- What surrounds the changes of a push: how it finds what it edits among
-- instances of one name, what its end still writes, what a rollback that fails
-- leaves, and what Renium asks of Studio beside it.
local editor = require("./place").editor
local roblox = require("@lune/roblox")
local CFrame = roblox.CFrame

local function equal(actual, expected, label)
	assert(actual == expected, `{label}: {actual}, expected {expected}`)
end
local function refuses(text, label, call, ...)
	local ok, err = pcall(call, ...)
	assert(not ok, `{label} is refused`)
	assert(tostring(err):find(text, 1, true), `{label}: {err}`)
end
local function row(path, className, more)
	local segments = path:split("/")
	local made = { service = segments[1], pathSegments = segments, pathOrdinals = table.create(#segments, 1), className = className }
	for name, value in more or {} do made[name] = value end
	return made
end
local function begin(made, service, more)
	local params = { transactionId = "t", services = { service }, nativePropertiesAvailable = false, nativeHistorySuppress = true }
	for name, value in more or {} do params[name] = value end
	equal(made.api.beginTransaction(params).ok, true, "the transaction begins")
	made.place.record()
end
local function put(made, name, className, parent, values)
	local instance = made.place.new(className)
	instance.Name = name
	for key, value in values or {} do instance[key] = value end
	instance.Parent = parent
	return instance
end

-- One of several of a name is found by its values, then by its attributes, and
-- where those tell nothing apart the push says what it saw.
do
	local made = editor({ "ReplicatedStorage" })
	local storage = made.place.game.ReplicatedStorage
	local coins = {}
	for index = 1, 4 do
		coins[index] = put(made, "Coin", "IntValue", storage, { Value = if index < 4 then index else 3 })
		coins[index]:SetAttribute("Team", if index == 4 then "blue" else "red")
	end
	begin(made, "ReplicatedStorage", { hasInstanceChanges = true })
	local function find(id, values, attributes)
		local coin = row("ReplicatedStorage/Coin", "IntValue", { settingsId = id, ambiguousSiblings = true, matchProperties = values, matchAttributes = attributes, pathOrdinals = { 1, 9 } })
		local stats = made.api.applyChanges({ transactionId = "t", instanceChanges = {
			{ service = "ReplicatedStorage", pathSegments = { "ReplicatedStorage" }, mode = "upsertInstances", instances = { coin } },
		} })
		return if stats.ok then made.api.storedInstance("ReplicatedStorage", id) else nil, stats.error
	end
	equal(find("second", { Value = 2 }, {}), coins[2], "the one of that value")
	equal(find("blue", { Value = 3 }, { Team = "blue" }), coins[4], "the one of that attribute")
	local none, err = find("none", { Value = 8 }, { Team = "green" })
	assert(none == nil and err:find("Could not uniquely identify ReplicatedStorage.Coin", 1, true), err)
	assert(err:find("Value=1 vs 8", 1, true) and err:find("@Team=red vs green", 1, true), err)
	local stats = made.api.applyChanges({ transactionId = "t", propertyChanges = { row("ReplicatedStorage/Coin", "IntValue", { settingsId = "second", properties = { Value = 20 } }) } })
	equal(stats.error, nil, "a value of it")
	equal(`{coins[1].Value} {coins[2].Value}`, "1 20", "the one that was found gets the value")

	-- Two that Studio keeps nearly alike are told apart by the last digit.
	put(made, "Drop", "Part", storage, { Size = roblox.Vector3.new(1, 1, 1) })
	local exact = put(made, "Drop", "Part", storage, { Size = roblox.Vector3.new(1, 1, 1.00000012) })
	put(made, "Drop", "Part", storage, { Size = roblox.Vector3.new(1, 1, 1.00000024) })
	local sent = row("ReplicatedStorage/Drop", "Part", { settingsId = "exact", ambiguousSiblings = true, matchProperties = { Size = { _type = "Vector3", x = 1, y = 1, z = exact.Size.Z } }, pathOrdinals = { 1, 9 } })
	stats = made.api.applyChanges({ transactionId = "t", instanceChanges = {
		{ service = "ReplicatedStorage", pathSegments = { "ReplicatedStorage" }, mode = "upsertInstances", instances = { sent } },
	} })
	equal(stats.error, nil, "the one in the middle")
	equal(made.api.storedInstance("ReplicatedStorage", "exact"), exact, "the one in the middle")

	-- A range that comes as two plain numbers is one because Studio has one there.
	local dust = put(made, "Dust", "ParticleEmitter", storage, { Lifetime = roblox.NumberRange.new(5) })
	stats = made.api.applyChanges({ transactionId = "t", propertyChanges = { row("ReplicatedStorage/Dust", "ParticleEmitter", { properties = { Lifetime = { 1, 2 } } }) } })
	equal(stats.error, nil, "a range")
	equal(`{dust.Lifetime.Min} {dust.Lifetime.Max}`, "1 2", "a range")
end

-- The end of a push sets the pivots of its models and lets go of the parts that
-- it held, and a rollback gives back the camera of the view.
do
	local made = editor({ "Workspace" })
	local workspace = made.place.game.Workspace
	local camera = put(made, "Camera", "Camera", workspace)
	workspace.CurrentCamera = camera
	local model = put(made, "Gate", "Model", workspace)
	local pivot = { _type = "CFrame", components = { 1, 2, 3, 1, 0, 0, 0, 1, 0, 0, 0, 1 } }
	local function push(more)
		begin(made, "Workspace", { hasInstanceChanges = true, postCommitPropertyChanges = { row("Workspace/Gate", "Model", { properties = { WorldPivot = pivot } }) } })
		local stats = made.api.applyChanges({ transactionId = "t", instanceChanges = { { service = "Workspace", pathSegments = { "Workspace" }, mode = "upsertInstances",
			instances = { row("Workspace/Gate/Loose", "Part") } } } })
		equal(stats.error, nil, "what went wrong")
		equal(model.Loose.Anchored, true, "a new part is held until the end")
	end
	-- Without a pivot too the end waits for what follows from letting go.
	begin(made, "Workspace", { transactionId = "leaf", hasInstanceChanges = true })
	made.api.applyChanges({ transactionId = "leaf", instanceChanges = { { service = "Workspace", pathSegments = { "Workspace" }, mode = "upsertInstances",
		instances = { row("Workspace/Gate/Leaf", "Part") } } } })
	local task, followed = made.place.environment.task, nil
	local defer = task.defer
	function task.defer(call, ...) return made.place.after(0, call, ...) end
	made.place.onWrite = function(instance, name, value)
		if instance.Name == "Leaf" and name == "Anchored" and not value then
			task.defer(function() followed = followed or "before the end" end)
		end
		return value
	end
	made.place.start(function()
		made.api.commitTransaction({ transactionId = "leaf" })
		followed = followed or "after the end"
	end)
	made.place.pass(0)
	made.place.onWrite, task.defer = nil, defer
	equal(model.Leaf.Anchored, false, "the part is let go")
	equal(followed, "before the end", "what Studio tells of it")
	model.Leaf:Destroy()
	push()
	workspace.CurrentCamera = put(made, "Other", "Camera", workspace)
	equal(made.api.rollbackTransaction({ transactionId = "t" }).state, "rolledBack", "the rollback")
	equal(workspace.CurrentCamera, camera, "the camera of the view")
	equal(model:FindFirstChild("Loose"), nil, "the part")
	made.api.cleanup()
	made = nil
end
do
	local made = editor({ "Workspace" })
	local workspace = made.place.game.Workspace
	local model = put(made, "Gate", "Model", workspace)
	local wrong = { _type = "CFrame", components = { 1, 2, 3, 1, 0, 0, 0, 1, 0, 0, 0, 1 } }
	local changes = { row("Workspace/Gate", "Model", { properties = { WorldPivot = wrong } }) }
	refuses("only support Model WorldPivot", "another value at the end", made.api.beginTransaction,
		{ transactionId = "x", services = { "Workspace" }, postCommitPropertyChanges = { row("Workspace/Gate", "Model", { properties = { Name = "x" } }) } })
	begin(made, "Workspace", { hasInstanceChanges = true, postCommitPropertyChanges = changes })
	made.api.applyChanges({ transactionId = "t", instanceChanges = { { service = "Workspace", pathSegments = { "Workspace" }, mode = "upsertInstances",
		instances = { row("Workspace/Gate/Loose", "Part") } } } })
	local prepared = made.api.commitTransaction({ transactionId = "t", prepareOnly = true })
	equal(`{prepared.state} {prepared.committed}`, "prepared false", "ready to be saved")
	equal(model.WorldPivot, CFrame.new(1, 2, 3), "the pivot")
	equal(model.Loose.Anchored, false, "the part is let go")
	model.WorldPivot = CFrame.new()
	equal(made.api.commitTransaction({ transactionId = "t" }).committed, true, "the end")
	equal(model.WorldPivot, CFrame.new(), "what came after it was ready stays")
	equal(made.api.commitTransaction({ transactionId = "t" }).state, "committed", "asked once more")
	-- Studio changed it meanwhile.
	begin(made, "Workspace", { transactionId = "late" })
	made.generations.Workspace = 1
	refuses("Studio changed Workspace while", "a change beside the push", made.api.commitTransaction, { transactionId = "late" })
end

-- A rollback that fails is tried again by the next push, and then no longer
-- stands in its way.
do
	local made = editor({ "ReplicatedStorage" })
	local storage = made.place.game.ReplicatedStorage
	local value = put(made, "Speed", "IntValue", storage)
	begin(made, "ReplicatedStorage", { propertyChanges = { row("ReplicatedStorage/Speed", "IntValue", { properties = { Value = 5 } }) } })
	equal(made.api.applyChanges({ transactionId = "t", propertyChanges = { row("ReplicatedStorage/Speed", "IntValue", { properties = { Value = 5 } }) } }).error, nil, "a value")
	equal(value.Value, 5, "the value")
	refuses("already active", "another push meanwhile", made.api.beginTransaction, { transactionId = "u", services = { "ReplicatedStorage" } })
	made.place.onWrite = function(_, name, new)
		if name == "Value" then error("Studio is busy") end
		return new
	end
	refuses("Studio is busy", "a rollback that cannot write", made.api.rollbackTransaction, { transactionId = "t" })
	made.place.onWrite = nil
	begin(made, "ReplicatedStorage", { transactionId = "next" })
	equal(value.Value, 0, "the value once the next push begins")
	equal(made.api.getTransactionState({ transactionId = "t" }).state, "rolledBack", "what is known of the first")
	equal(made.api.rollbackTransaction({ transactionId = "next" }).state, "rolledBack", "the next one")
	-- One that fails for good is kept aside.
	begin(made, "ReplicatedStorage", { transactionId = "stuck", propertyChanges = { row("ReplicatedStorage/Speed", "IntValue", { properties = { Value = 5 } }) } })
	made.api.applyChanges({ transactionId = "stuck", propertyChanges = { row("ReplicatedStorage/Speed", "IntValue", { properties = { Value = 5 } }) } })
	local broken = true
	made.place.onWrite = function(_, name, new)
		if name == "Value" and broken then error("Studio is busy") end
		return new
	end
	pcall(made.api.rollbackTransaction, { transactionId = "stuck" })
	begin(made, "ReplicatedStorage", { transactionId = "free" })
	equal(made.api.getTransactionState({ transactionId = "stuck" }).state, "abandoned", "what is known of it")
	equal(value.Value, 5, "its value")
	broken = false
	equal(made.api.rollbackTransaction({ transactionId = "free" }).state, "rolledBack", "the one after it")
	local function kept()
		local recovery = made.api.getTransactionState({ transactionId = "stuck" }).recovery
		return `{recovery.state} {recovery.snapshotRetained}`
	end
	made.place.pass(240)
	equal(kept(), "retained true", "what was there before is still known")
	made.place.pass(960)
	equal(kept(), "stopped true", "after eight tries")
	made.place.pass(900)
	equal(kept(), "expired false", "after half an hour")
	-- One that nobody ends is taken back after two minutes without a word.
	begin(made, "ReplicatedStorage", { transactionId = "left", propertyChanges = { row("ReplicatedStorage/Speed", "IntValue", { properties = { Value = 6 } }) } })
	made.api.applyChanges({ transactionId = "left", propertyChanges = { row("ReplicatedStorage/Speed", "IntValue", { properties = { Value = 6 } }) } })
	made.place.pass(119)
	equal(value.Value, 6, "taken back too early")
	made.place.pass(3)
	equal(value.Value, 5, "its value")
	equal(made.api.getTransactionState({ transactionId = "left" }).state, "rolledBack", "what is known of it")
	-- Values alone do not take Studio's undo, so the camera comes back by itself.
	local camera = put(made, "Camera", "Camera", made.place.game.Workspace)
	made.place.game.Workspace.CurrentCamera = camera
	begin(made, "ReplicatedStorage", { transactionId = "view", propertyChanges = { row("ReplicatedStorage/Speed", "IntValue", { properties = { Value = 7 } }) } })
	made.api.applyChanges({ transactionId = "view", propertyChanges = { row("ReplicatedStorage/Speed", "IntValue", { properties = { Value = 7 } }) } })
	made.place.game.Workspace.CurrentCamera = put(made, "Other", "Camera", made.place.game.Workspace)
	equal(made.api.rollbackTransaction({ transactionId = "view" }).state, "rolledBack", "the rollback")
	equal(made.place.game.Workspace.CurrentCamera, camera, "the camera of the view")
end

-- What Studio holds, in pages that stay as they were while Renium reads them.
do
	local made = editor({ "ReplicatedStorage", "Workspace" })
	local storage = made.place.game.ReplicatedStorage
	for index = 1, 5 do put(made, `N{index}`, "Folder", storage) end
	storage.N2:SetAttribute("Team", "red")
	storage.N2:AddTag("Lava")
	made.api.storedInstance("ReplicatedStorage", "id3", storage.N3)
	local function page(start, id, more)
		local params = { service = "ReplicatedStorage", startIndex = start, maxCount = 2, snapshotId = id, includeSettingsIds = true }
		for name, value in more or {} do params[name] = value end
		return made.api.getFilterCandidates(params)
	end
	local first = page(1)
	equal(`{first.items[1].name} {first.items[2].name} {first.nextIndex} {first.keepUnknowns}`, "N1 N2 3 false", "the first page")
	equal(`{first.items[2].attributes[1]} {first.items[2].tags[1]} {first.items[2].className}`, "Team Lava Folder", "what a filter asks about")
	storage.N4:Destroy()
	local second = page(3, first.snapshotId)
	equal(`{second.items[1].name} {second.items[1].settingsId} {second.items[2].name}`, "N3 id3 N4", "the next page")
	equal(page(5, first.snapshotId).nextIndex, nil, "the last page")
	refuses("snapshot expired", "a page after the last", page, 1 + 2, first.snapshotId)
	refuses("Invalid editor filter service", "a service Renium leaves alone", page, 1, nil, { service = "Players" })
	refuses("Invalid editor filter page", "a page of nothing", page, 1, nil, { maxCount = 0 })
	local held = {}
	for index = 1, 9 do
		made.place.clock += 0.1
		held[index] = page(1).snapshotId
	end
	refuses("snapshot expired", "the oldest of more than eight", page, 3, held[1])
	equal(#page(3, held[2]).items, 2, "the one after it")
	refuses("snapshot expired", "a page of another service", page, 3, held[3], { service = "Workspace" })
	made.place.clock += 16
	refuses("snapshot expired", "one that nobody read for a while", page, 3, held[4])
end

-- The packages around what a push edits, once each and in the order of their places.
do
	local asked = 0
	local services = {
		MarketplaceService = { GetProductInfo = function(_, id)
			asked += 1
			return { Name = `Package {id}`, Creator = { CreatorType = if id == 7 then "User" else "Group", CreatorTargetId = id, Name = "Somebody" } }
		end },
		StudioService = { GetUserId = function() return 7 end },
		GroupService = { GetGroupsAsync = function() return { { Id = 8 } } end },
	}
	local made = editor({ "Workspace" }, services)
	local workspace = made.place.game.Workspace
	for name, id in { B = 8, A = 7, C = 9, D = 0 } do
		local root = put(made, name, "Model", workspace)
		put(made, "Inner", "Part", root)
		put(made, "PackageLink", "PackageLink", root, { PackageId = `rbxassetid://{id}`, VersionNumber = if id == 0 then 0 else 3 })
	end
	local function look(...) return made.api.getMutationPackages({ targets = { ... } }) end
	local found = look(row("Workspace/C/Inner", "Part"), row("Workspace/B/Inner", "Part"), row("Workspace/A/Inner", "Part"), row("Workspace/A/Inner", "Part"), row("Workspace/D/Inner", "Part"))
	local told = {}
	for _, package in found.packages do table.insert(told, `{package.pathSegments[2]} {package.expectedVersion} {package.owned} {package.creator.type}`) end
	equal(table.concat(told, ", "), "A 3 true User, B 3 true Group, C 3 false Group", "the packages and whether they are this account's")
	look(row("Workspace/A/Inner", "Part"))
	equal(asked, 3, "a package is asked about once")
	equal(table.concat(look(row("Workspace/A/Inner", "Part"), row("Workspace/A/Gone", "Part"), row("Workspace/A/Inner", "Folder")).missing, " "), "2 3", "what Studio does not have")
	refuses("invalid service", "a service there is not", look, row("Nowhere/A", "Part"))
end

-- A chunk of Renium's own tells the change tracking of what it does, unless it
-- was told not to.
do
	local made = editor({ "ReplicatedStorage" })
	local storage = made.place.game.ReplicatedStorage
	local told = {}
	local function expects(kind) return function(instance, value)
		table.insert(told, `{kind} {instance.Name} {value}`)
		return {}
	end end
	made.ctx.expectPropertyEvent, made.ctx.expectParentChange = expects("value"), expects("parent")
	for _, expected in { true, false } do
		table.clear(told)
		local folder, value = put(made, "Kit", "Folder", storage), put(made, "Speed", "IntValue", storage)
		local own = made.api.ownEdit(expected)
		own.rename(value, "Pace")
		own.move(value, folder)
		equal(value:GetFullName(), "ReplicatedStorage.Kit.Pace", "renamed and moved")
		own.destroy(folder)
		equal(folder.Parent, nil, "removed")
		equal(#told > 2, expected, "whether the tracking knows")
	end
end

-- Copies that Renium takes of single instances: without what is below them,
-- numbered, and only of those that are still what they were.
do
	local copies = {}
	local made = editor({ "ReplicatedStorage" }, { SerializationService = { SerializeInstancesAsync = function(_, given)
		for _, copy in given do table.insert(copies, `{copy.Name} {copy.ClassName} {#copy:GetChildren()} {copy.Archivable}`) end
		return buffer.fromstring("bytes")
	end } })
	local storage = made.place.game.ReplicatedStorage
	local model = put(made, "Gate", "Model", storage, { Archivable = false })
	local part = put(made, "Door", "Part", model)
	local function place(path, instance)
		local at = row(path)
		at.debugId = instance:GetDebugId(32)
		return at
	end
	equal(made.api.serializedCopies({ place("ReplicatedStorage/Gate", model), place("ReplicatedStorage/Gate/Door", part) }), "bytes", "what comes back")
	equal(table.concat(copies, ", "), "1 Model 0 true, 2 Part 0 true", "the copies")
	equal(model.Archivable, false, "the instance itself")
	refuses("is gone or stands elsewhere", "another one at its place", made.api.serializedCopies, { place("ReplicatedStorage/Gate", part) })
end
