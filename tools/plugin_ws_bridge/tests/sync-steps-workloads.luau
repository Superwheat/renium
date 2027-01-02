-- The single steps of a push, each by itself: what it finds, in which order it
-- goes, what it puts back and what it says where Studio does not go along.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local source = fs.readFile("tools/plugin_ws_bridge/BridgeEditorSync.module.luau")
local function step(first: string, after: string, returned: string, environment)
	local start = assert(source:find(first, 1, true), first)
	local code = source:sub(start, assert(source:find(after, start, true), after) - 1)
	return luau.load(`{code}\nreturn {returned}`, { environment = environment })()
end
local function equal(actual, expected, label)
	assert(actual == expected, `{label}: {actual}, expected {expected}`)
end
local function refuses(text, label, call, ...)
	local ok, err = pcall(call, ...)
	assert(not ok, `{label} is refused`)
	assert(tostring(err):find(text, 1, true), `{label}: {err}`)
end
local function kindOf(value) return if type(value) == "table" and value.GetFullName then "Instance" else typeof(value) end
local game = { Name = "Game" }
local function thing(name, parent, className)
	local made = { Name = name, Parent = parent, ClassName = className or "Folder" }
	function made.GetFullName() return if made.Parent and made.Parent.GetFullName then `{made.Parent.GetFullName()}.{name}` else name end
	function made.IsA(_, class) return class == made.ClassName end
	function made.IsDescendantOf(_, above)
		local at = made.Parent
		while at ~= nil and at ~= above do at = at.Parent end
		return at ~= nil
	end
	return made
end

-- The selection gets back what the push took out of it, with what replaced a
-- part of it. What is gone for good is left out.
do
	local now, set = {}, nil
	local restore = step("local function restoreExplorerSelection(", "local function cancelExpectedEvent(", "restoreExplorerSelection", {
		typeof = kindOf, game = game, Selection = { Get = function() return now end, Set = function(_, chosen) set = chosen end },
	})
	local function names() return if set then table.concat((function()
		local told = {}
		for _, one in set do table.insert(told, one.Name) end
		return told
	end)(), " ") else nil end
	local kept, old, new, gone = thing("Kept", game), thing("Old", nil), thing("New", game), thing("Gone", nil)
	now = { kept }
	restore({ kept, old, gone }, { [old] = new })
	equal(names(), "Kept New", "the selection")
	set, now = nil, { kept, thing("Else", game) }
	restore({ kept, old }, { [old] = new })
	equal(names(), nil, "what somebody selected meanwhile stays")
	now = { kept }
	restore({ kept, gone })
	equal(names(), nil, "a selection that lost nothing")
end

-- A parent that Studio does not take is told by its name, and nobody waits for
-- its event any longer.
do
	local cancelled, mutated = {}, 0
	local move = step("local function setParentForSync(", "local function setNameForSync(", "setParentForSync", {
		Workspace = {}, game = game, rememberPlacement = function() end,
		cancelExpectedEvent = function(_, token) table.insert(cancelled, token) end,
		markTransactionMutation = function() mutated += 1 end,
	})
	local token = {}
	local ctx = { expectParentChange = function() return token end }
	local shelf = thing("Shelf", game)
	local function stubborn(parent)
		local held = thing("Lamp", parent)
		return setmetatable({}, { __index = held, __newindex = function() end })
	end
	refuses("Roblox rejected parenting Lamp to Shelf", "a parent that Studio does not take", move, stubborn(nil), shelf, ctx)
	refuses("Roblox rejected parenting Shelf.Lamp to nil", "one that stays where it is", move, stubborn(shelf), nil, ctx)
	equal(#cancelled, 2, "events that nobody waits for any longer")
	equal(cancelled[2], token, "the event of that move")
	local lamp = thing("Lamp", nil)
	move(lamp, shelf, ctx)
	equal(lamp.Parent, shelf, "a move")
	equal(#cancelled, 2, "its event is still expected")
end

-- What a change names: a service by itself, without a search, and only if it is
-- of that class. One without a path is found by its identity.
do
	local service, known, searched = thing("Workspace", game, "Workspace"), {}, 0
	local child = thing("Wall", service)
	known.wall, known.service = child, service
	local services = { GetService = function(_, name) return assert(name == "Workspace" and service) end }
	local resolve = step("local function instanceMatchesExpectedClass(", "local function assertInstanceInService(", "resolveInstance", {
		game = services,
		matchedSettingsInstance = function(_, id) return known[id] end,
		resolveInstanceBySettingsId = function() return nil end,
		resolvePathSegments = function(path)
			searched += 1
			return if #path == 2 and path[2] == "Wall" then child elseif #path == 1 then service else nil
		end,
	})
	local function find(path, className, id, any) return resolve({ service = "Workspace", pathSegments = path, className = className, settingsId = id }, {}, any) end
	equal(find({ "Workspace" }), service, "a service")
	equal(find({ "Workspace" }, "Workspace"), service, "a service of its class")
	equal(searched, 0, "how often it was looked for")
	equal(find({ "Workspace" }, "Folder"), nil, "a service of another class")
	equal(find({ "Workspace", "Wall" }), child, "what stands below it")
	equal(find(nil, nil, "wall"), child, "one that only its identity names")
	equal(find(nil, nil, "nobody"), nil, "one that nothing names")
end

-- Two plain numbers are a range where Studio holds a range, and only there.
do
	local decode = step("local function decodePropertyValue(", "local valuesEqual = BridgeValueEquality", "decodePropertyValue", {
		typeof = function(value) return if value == "a range" then "NumberRange" else typeof(value) end,
		RbxDomModule = { findCanonicalPropertyDescriptor = function() return nil end },
		enumHintForProperty = function() return nil end,
		decodeValue = function(value) return true, value._type or "plain" end,
		BridgeEditorSync = { _quietValues = { isPacked = function() return false end } },
	})
	local dust = setmetatable({ ClassName = "ParticleEmitter", Lifetime = "a range", Shape = "no range" }, { __index = function(_, name) error(`{name} is not a valid member`) end })
	local sent = { 1, 2 }
	for name, kind in { Lifetime = "NumberRange", Shape = "plain", Secret = "plain" } do
		equal(select(2, decode(dust, name, sent, {}, "Workspace")), kind, name)
	end
	equal(sent._type, nil, "what was sent stays as it was")
end

-- One that moved is found at its old place without a look at the new one, and
-- among several of a name by the values its class has.
do
	local asked, choose = 0, nil
	local shelf, old = thing("Shelf", game), thing("Old", game)
	local resolve = step("local function resolveEntryInstance(", "local function writeProperty(", "resolveEntryInstance", {
		matchedSettingsInstance = function() return nil end, matchedEntryInstance = function() return nil end,
		resolveEntryParent = function() return shelf end,
		resolveOrdinalChild = function()
			asked += 1
			return nil
		end,
		resolvePathSegments = function(path) return if path[2] == "Old" then old else nil end,
		pathCacheKey = function(path) return table.concat(path, "/") end,
		capturedIdentityInstance = function(_, id) return assert(if id == "known" then shelf else nil, "no identity to look for") end,
		candidateBucketsForParent = function() return { Row = { Folder = { unclaimed = 1, old } } } end,
		BridgeCandidateMatch = { MOST_CANDIDATES = 32, choose = function(candidates, _, _, compare, _, exact)
			choose = { compare = compare, exact = exact }
			return candidates[1]
		end },
		classHasProperty = function(instance, name) return name ~= "Child" end,
		readProperty = function(_, name) return name ~= "Locked", 5 end,
		decodePropertyValue = function(_, _, value) return value ~= "unreadable", value end,
		propertyValuesEqual = function(_, _, a, b) return a == b end, exactValuesEqual = function(a, b) return a == b end,
	})
	local function entry(more)
		local made = { className = "Folder", pathSegments = { "Game", "New" }, pathOrdinals = { 1, 1 }, previousPathSegments = { "Game", "Old" }, previousPathOrdinals = { 1, 1 }, key = "k" }
		for name, value in more or {} do made[name] = value end
		return made
	end
	equal(resolve(entry(), "Game", {}, {}, {}), old, "one that moved")
	equal(asked, 0, "looks at the place it goes to")
	equal(resolve(entry({ previousSettingsId = "known" }), "Game", {}, {}, {}), shelf, "one that its identity names")
	old.Parent = shelf
	resolve(entry({ pathSegments = { "Game", "Row" }, previousPathSegments = {}, ambiguousSiblings = true }), "Game", {}, {}, {})
	for _, compare in { choose.compare, choose.exact } do
		equal(compare(old, "Value", 5), true, "a value that is the same")
		equal(compare(old, "Value", 6), false, "another value")
		equal(compare(old, "Child", 5), false, "a value the class does not have")
		equal(compare(old, "Locked", 5), false, "a value that cannot be read")
		equal(compare(old, "Value", "unreadable"), false, "a value nobody knows")
	end
end

-- A source that cannot be read after it was written is no success.
do
	local readable, held = true, "print(1)\r\n"
	local verify = step("local function verifySourceWrite(", "local function writeSourceIfChanged(", "verifySourceWrite", {
		readScriptSource = function() return readable, if readable then held else "the editor is closing" end,
		readPropertySource = function() return true, held end,
		normalizedSource = function(text) return (string.gsub(text, "\r\n", "\n")) end,
		BridgeScriptDocuments = { readPropertySource = function() return true, held end },
		RunService = { Heartbeat = { Wait = function() end } }, os = os,
	})
	local main = thing("Main", game)
	equal(verify(main, "print(1)\n"), true, "a source that is there")
	readable = false
	refuses("Failed to verify Source for Main: the editor is closing", "one that cannot be read", verify, main, "print(1)\n")
end

-- The order of a batch: parents first, then by name, then by number, then by
-- key, so that it is the same each time.
do
	local before = step("local function entryApplyOrder(", "function BridgeEditorSync._instanceEntry(", "entryApplyOrder", {})
	local function at(path, ordinals, key) return { pathSegments = string.split(path, "/"), pathOrdinals = ordinals, key = key or path } end
	local order = {
		at("S/Z", { 1, 1 }), at("S/A/B", { 1, 1, 2 }), at("S/A/C", { 1, 1, 1 }), at("S/A/C", { 1, 1, 9 }), at("S/A/C", { 1, 1, 10 }, "a"), at("S/A/C", { 1, 1, 10 }, "b"), at("S/B/A", { 1, 1, 1 }),
	}
	for first, a in order do
		for second, b in order do equal(before(a, b), first < second, `{first} before {second}`) end
	end
end

-- Studio leaves out what is not archivable, so a copy makes it archivable while
-- it is written, and only then, whatever goes wrong.
do
	local calls, refused, serialized = {}, {}, nil
	local copy = step("local function serializeSnapshotRoots(", "-- A value to look instances up by", "serializeSnapshotRoots", {
		debug = { traceback = function(text) return text end },
		SerializationService = { SerializeInstancesAsync = function(_, roots)
			table.insert(calls, "copied")
			return serialized(roots)
		end },
		writePropertyForSync = function(instance, name, value)
			table.insert(calls, `{instance.Name}.{name}={value}`)
			local why = refused[`{instance.Name}={value}`]
			if why == nil then instance[name] = value end
			return why == nil, why
		end,
	})
	local ctx = { savedArchivable = {},
		beginStudioChangeSuppression = function() table.insert(calls, "quiet") end,
		endStudioChangeSuppression = function() table.insert(calls, "loud") end }
	local function part(name, archivable, parent)
		local made = thing(name, parent)
		made.Archivable = archivable
		return made
	end
	local function run(parts)
		table.clear(calls)
		local ok, result = pcall(copy, { "root" }, parts, ctx)
		return `{ok} {result} | {table.concat(calls, " ")}`
	end
	serialized = function(roots) return `bytes of {roots[1]}` end
	equal(run({}), "true bytes of root | copied", "where all is archivable")
	local a, b = part("A", false, game), part("B", false, game)
	local yes, gone = part("Yes", true, game), part("Gone", false, nil)
	equal(run({ a, yes, gone, b }), "true bytes of root | quiet A.Archivable=true B.Archivable=true copied B.Archivable=false A.Archivable=false loud", "what is not archivable")
	equal(`{a.Archivable} {yes.Archivable} {gone.Archivable} {ctx.savedArchivable[a]} {ctx.savedArchivable[yes]}`, "false true false restored nil", "what is left of it")
	serialized = function() error("Studio is out of memory", 0) end
	equal(run({ a }), "false Studio is out of memory | quiet A.Archivable=true copied A.Archivable=false loud", "a copy that fails")
	serialized = function() return "bytes" end
	refused["A=true"] = "A is locked"
	equal(run({ b, a }), "false A is locked | quiet B.Archivable=true A.Archivable=true B.Archivable=false loud", "one that cannot be made so")
	refused = { ["A=false"] = "A stays", ["B=false"] = "B stays" }
	equal(run({ a, b }), "false B stays | quiet A.Archivable=true B.Archivable=true copied B.Archivable=false A.Archivable=false loud", "ones that cannot be put back")
end

-- Only services of the push itself are imported as a whole.
do
	local included = step("local function includedNativeImportServices(", "local function changesWithoutNativeImport(", "includedNativeImportServices", {})
	local services = included({ "Workspace", "Lighting" }, { Workspace = true })
	equal(`{services.Workspace} {services.Lighting}`, "true nil", "the services")
end
print("Push steps: selection, parents, lookups, order, copies and what Studio refuses")
