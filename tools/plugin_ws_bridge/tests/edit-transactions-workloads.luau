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
	none, err = find("none", { Value = 8, Archivable = true }, { Team = "green" })
	assert(none == nil and not err:find("Archivable", 1, true), `a value that all have tells nothing: {err}`)
	assert(err:find("#3 ", 1, true) and err:find("and more", 1, true) and not err:find("#4 ", 1, true), `three of them are told: {err}`)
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

	-- What Studio keeps of a number is not all that was sent.
	put(made, "Glass", "Part", storage, { Transparency = 0.7 })
	local pane = put(made, "Glass", "Part", storage, { Transparency = string.unpack("f", string.pack("f", 0.3)) })
	stats = made.api.applyChanges({ transactionId = "t", instanceChanges = {
		{ service = "ReplicatedStorage", pathSegments = { "ReplicatedStorage" }, mode = "upsertInstances", instances = {
			row("ReplicatedStorage/Glass", "Part", { settingsId = "pane", ambiguousSiblings = true, matchProperties = { Transparency = 0.3 }, pathOrdinals = { 1, 9 } }),
		} },
	} })
	equal(made.api.storedInstance("ReplicatedStorage", "pane"), pane, `the one whose value is nearly that: {stats.error}`)
	local exactly = put(made, "Exact", "NumberValue", storage, { Value = 1 })
	made.api.applyChanges({ transactionId = "t", propertyChanges = { row("ReplicatedStorage/Exact", "NumberValue", { properties = { Value = 1.00000001 } }) } })
	equal(exactly.Value, 1.00000001, "a number that Studio keeps whole is written for its last digit")

	refuses("preserve entries must be a bounded array", "what stays, given by name", function()
		error(made.api.applyChanges({ transactionId = "t", instanceChanges = { { service = "ReplicatedStorage", pathSegments = { "ReplicatedStorage" }, mode = "upsertInstances",
			instances = {}, preserveInstances = { Kit = row("ReplicatedStorage/Kit", "Folder") } } } }).error)
	end)

	-- One that goes into something Studio does not have stays where it is.
	stats = made.api.applyChanges({ transactionId = "t", instanceChanges = { { service = "ReplicatedStorage", pathSegments = { "ReplicatedStorage" }, mode = "upsertInstances",
		instances = { row("ReplicatedStorage/Nowhere/Coin", "IntValue", { previousPathSegments = { "ReplicatedStorage", "Coin" }, previousPathOrdinals = { 1, 1 } }) } } } })
	assert(stats.ok == false and stats.error:find("Cannot place instance; parent path was not found", 1, true), stats.error)
	equal(coins[1].Parent, storage, "where it stands")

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

	-- A push names the packages of what it really changes.
	workspace.A.Inner:SetAttribute("Team", "red")
	workspace.C.Inner:SetAttribute("Team", "blue")
	for name, changes in { A = false, C = true } do
		local began = made.api.beginTransaction({ transactionId = name, services = { "Workspace" }, nativePropertiesAvailable = false,
			propertyChanges = { row(`Workspace/{name}/Inner`, "Part", { attributes = { Team = "red" } }) },
			mutationPackageTargets = { row(`Workspace/{name}/Inner`, "Part", { kind = "property" }) } })
		equal(`{began.ok} {began.packageMutation}`, `true {changes}`, `a push that gives {name} the value red`)
		made.api.rollbackTransaction({ transactionId = name })
	end

	-- Nobody can say whose a group's package is where Roblox does not tell the
	-- groups, and a group without a number is none.
	for index, groups in { false, { {}, { Id = 8 } } } do
		services.GroupService.GetGroupsAsync = function() return groups or nil end
		made = editor({ "Workspace" }, services)
		local root = put(made, "B", "Model", made.place.game.Workspace)
		put(made, "Inner", "Part", root)
		put(made, "PackageLink", "PackageLink", root, { PackageId = "rbxassetid://8", VersionNumber = 3 })
		local package = made.api.getMutationPackages({ targets = { row("Workspace/B/Inner", "Part") } }).packages[1]
		equal(`{package.creator.type} {package.owned}`, if index == 1 then "Group nil" else "Group true", "a group's package")
	end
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
-- What an import says of itself is looked at before a byte of it comes.
do
	local made = editor({ "ReplicatedStorage" })
	put(made, "Kit", "Model", made.place.game.ReplicatedStorage)
	begin(made, "ReplicatedStorage", { nativeImport = true })
	local function group(name, payload, more)
		local one = { service = "ReplicatedStorage", targetPath = { "ReplicatedStorage" }, count = 1, payloadRootName = payload,
			rootPaths = { { pathSegments = { "ReplicatedStorage", name }, pathOrdinals = { 1, 1 } } } }
		for key, value in more or {} do one[key] = value end
		return one
	end
	local function import(...)
		return made.api.beginBinaryImport({ transactionId = "t", importId = "i", totalBytes = 10, totalChunks = 1, instanceCount = 2, externalReferencesPostApplied = false, groups = { ... } })
	end
	equal(import(group("One", "a"), group("Two", "b")).ok, true, "two roots")
	refuses("Duplicate native import payload root", "two roots under one name", import, group("One", "a"), group("Two", "a"))
	refuses("Invalid native import retained roots", "more that stays than comes", import, group("Kit", "a", { retainedRoots = { {}, {} } }))
	refuses("require a Studio change generation", "a package that stays, without what it was made from", import,
		group("Kit", "a", { retainedRoots = { { pathSegments = { "ReplicatedStorage", "Kit" }, pathOrdinals = { 1, 1 }, className = "Model", payloadIndex = 1, instanceCount = 1 } } }))
end

-- What Studio is asked to write for a pull: services in the order of their
-- names, one pull at a time, and none that nobody read for long.
do
	local names = { "Workspace", "Teams", "StarterPack", "ServerStorage", "ReplicatedStorage", "Lighting", "Chat" }
	local made = editor(names)
	made.ctx.attributeObservation = function() return nil end
	made.ctx.prepareNativeState = function() return { instances = {}, classNames = {}, nonArchivableInstances = {} } end
	made.ctx.readRootProperties = function() return nil end
	local function export(id, more)
		local params = { exportId = id, partitioned = true, nativeCapture = true }
		for name, value in more or {} do params[name] = value end
		return made.api.beginBinaryExport(params)
	end
	local told = {}
	for _, group in export("first").groups do table.insert(told, group.service) end
	table.sort(names)
	equal(table.concat(told, " "), table.concat(names, " "), "the services")
	assert(made.api.getBinaryExportState("first", "Teams"))
	export("second")
	refuses("session was not found", "the pull before", made.api.getBinaryExportState, "first", "Teams")
	made.place.clock += 121
	refuses("requires a partitioned export", "one that cannot be", export, "third", { partitioned = false })
	refuses("session was not found", "one that nobody read for long", made.api.getBinaryExportState, "second", "Teams")
end

-- The bytes of an import, as they come: each piece once, all of them, and none
-- of an import that is not there.
do
	local made = editor({ "Workspace" })
	begin(made, "Workspace", { nativeImport = true, nativeImportServices = { "Workspace" } })
	local PIECE = 2097152
	local function import(id, more)
		local params = { importId = id, transactionId = "t", totalBytes = PIECE + 3, totalChunks = 2, instanceCount = 0, externalReferencesPostApplied = true,
			groups = { { service = "Workspace", targetPath = { "Workspace" }, payloadRootName = "Workspace", rootPaths = {}, count = 0 } } }
		for name, value in more or {} do params[name] = value end
		return made.api.beginBinaryImport(params)
	end
	for _, size in { 0, 1.5, "many" } do refuses("Invalid native import size", `{size} bytes`, import, "a", { totalBytes = size }) end
	refuses("Invalid native import size", "one without a name", import, "")
	for _, count in { 0, 1, 3, "some" } do refuses("Invalid native import chunk count", `{count} pieces`, import, "a", { totalChunks = count }) end
	local function piece(index, text, id) return made.api.appendBinaryImport({ importId = id or "a", index = index, data = text }) end
	local function finish(id) return made.api.finishBinaryImport({ importId = id or "a" }) end
	refuses("session was not found", "a piece of nothing", piece, 1, "abc")
	refuses("session was not found", "the end of nothing", finish)
	equal(import("a").importId, "a", "an import")
	for _, index in { 0, 3, 1.5, "first" } do refuses("Invalid native import chunk index", `piece {index}`, piece, index, "abc") end
	refuses("wrong decoded size", "a piece that is too short", piece, 1, "abc")
	equal(piece(2, "abc").receivedBytes, 3, "the second piece")
	equal(piece(2, "abc").duplicate, true, "the same piece once more")
	refuses("is incomplete", "its end before the first piece", finish)
	equal(piece(1, string.rep("a", PIECE)).receivedBytes, PIECE, "the first piece")
	made.place.environment.game:GetService("SerializationService").DeserializeInstancesAsync = function(_, bytes)
		error(`{buffer.len(bytes)} bytes that end with {buffer.readstring(bytes, PIECE, 3)}`, 0)
	end
	refuses(`{PIECE + 3} bytes that end with abc`, "what Studio gets", finish)
	import("late")
	made.place.clock += 121
	refuses("session was not found", "one that nobody went on with", finish, "late")
end

-- An index of Studio's identities is made for one request and gone with it.
do
	local made = editor({ "ReplicatedStorage" })
	local storage = made.place.game.ReplicatedStorage
	local first, second = put(made, "Coin", "Folder", storage), put(made, "Coin", "Folder", storage)
	begin(made, "ReplicatedStorage", { hasInstanceChanges = true })
	local id = `debug:{second:GetDebugId(32)}`
	local stale = { ReplicatedStorage = { [id] = first } }
	for _, before in { stale, false } do
		made.ctx.capturedIdentityLookups = before or nil
		local name = if before then "Gold" else "Silver"
		local stats = made.api.applyChanges({ transactionId = "t", instanceChanges = { { service = "ReplicatedStorage", pathSegments = { "ReplicatedStorage" }, mode = "upsertInstances", instances = {
			row(`ReplicatedStorage/{name}`, "Folder", { previousPathSegments = { "ReplicatedStorage", "Coin" }, previousPathOrdinals = { 1, 1 }, previousSettingsId = id }),
		} } } })
		equal(stats.error, nil, "what went wrong")
		equal(`{first.Name} {second.Name}`, if before then "Coin Gold" else "Coin Silver", "the one of that identity")
		equal(made.ctx.capturedIdentityLookups, before or nil, "what is left of the index")
	end
end

-- A connection that ends takes a push in pieces with it.
do
	local made = editor({ "ReplicatedStorage" })
	local function first(id)
		begin(made, "ReplicatedStorage", { transactionId = id, hasInstanceChanges = true })
		return made.api.applyChanges({ transactionId = id, instanceChanges = { { service = "ReplicatedStorage", pathSegments = { "ReplicatedStorage" },
			mode = "beginReconcileService", reconcileSession = "s", instances = {}, preserveInstances = {} } } })
	end
	equal(first("one").ok, true, "the first piece")
	made.api.cleanup()
	equal(first("two").ok, true, "the first piece of the next connection")
end
