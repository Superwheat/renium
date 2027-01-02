local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local ROOT = "tools/plugin_ws_bridge/"
local ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
local WS = { "Workspace" }
local LAZY_RELAY = { "nativeAttributeRelay", "deferNativeTracking", "lazyTracking", "syncbackProperties" }
local SUPER = { Part = { "BasePart" }, UnionOperation = { "PartOperation", "TriangleMeshPart", "BasePart" }, Accessory = { "Accoutrement" }, Weld = { "JointInstance" }, Motor6D = { "JointInstance" } }

local function noop() end

local function empty()
	return {}
end

local function always()
	return true
end

local function near(a: number, b: number): boolean
	return math.abs(a - b) < 1e-5
end

local function base64Encode(bytes: buffer): string
	local size, out = buffer.len(bytes), {}
	for at = 0, size - 1, 3 do
		local have, triple = math.min(3, size - at), 0
		for i = 0, 2 do
			triple = triple * 256 + (if i < have then buffer.readu8(bytes, at + i) else 0)
		end
		for i = 0, 3 do
			local digit = bit32.extract(triple, 18 - 6 * i, 6) + 1
			table.insert(out, if i <= have then string.sub(ALPHABET, digit, digit) else "=")
		end
	end
	return table.concat(out)
end

local function base64Decode(text: buffer): buffer
	local digits = string.gsub(buffer.tostring(text), "=", "")
	local out = buffer.create(#digits * 3 // 4)
	local bits, held, at = 0, 0, 0
	for i = 1, #digits do
		local digit = string.find(ALPHABET, string.sub(digits, i, i), 1, true) :: number
		bits = bit32.band(bits * 64 + digit - 1, 0xFFFFFF)
		held += 6
		if held >= 8 then
			held -= 8
			buffer.writeu8(out, at, bit32.extract(bits, held, 8))
			at += 1
		end
	end
	return out
end

local function pack(width: number, write: (buffer, number, any) -> (), values: { any }): string
	local bytes = buffer.create(#values * width)
	for i, value in values do
		write(bytes, (i - 1) * width, value)
	end
	return base64Encode(bytes)
end

local function u32s(values: { number }): string
	return pack(4, buffer.writeu32, values)
end

local function f32s(values: { number }): string
	return pack(4, buffer.writef32, values)
end

local function flat(rows: { { number } }): { number }
	local out = {}
	for _, row in rows do
		table.move(row, 1, #row, #out + 1, out)
	end
	return out
end

local function tree(strings: { string }, nodes: { { number } }, cacheKey: string?)
	return {
		strings = base64Encode(buffer.fromstring(table.concat(strings, "\0"))),
		stringCount = #strings,
		nodeOffset = 0,
		nodeCount = #nodes,
		totalNodes = #nodes,
		cacheKey = cacheKey,
		nodes = u32s(flat(nodes)),
	}
end

local function column(propertyName: string, encoding: string, rows: { number }, data: any, kind: string?)
	local out: any = { kind = kind, propertyName = propertyName, encoding = encoding, count = #rows, rows = u32s(rows) }
	if encoding == "indexed" then
		out.palette, out.indices = { data }, u32s({ 0 })
	elseif string.find(encoding, "_const", 1, true) then
		out.value = data
	elseif encoding == "bool" then
		out.values = pack(1, function(bytes, at, value)
			buffer.writeu8(bytes, at, if value then 1 else 0)
		end, data)
	else
		out.values = f32s(if type(data[1]) == "table" then flat(data) else data)
	end
	return out
end

local function change(name: string, className: string, properties: { [string]: any })
	return {
		service = "Workspace",
		pathSegments = { "Workspace", name },
		pathOrdinals = { 1, 1 },
		className = className,
		properties = properties,
	}
end

local function transaction(api: any, id: string, services: { string }?, plain: boolean?, propertyChanges: { any }?)
	local function call(method: string, payload: { [string]: any }?)
		local request = payload or {}
		request.transactionId = id
		return api.withRequestLease("lease-" .. id, false, api[method], request)
	end
	return call, call("beginTransaction", {
		services = services or { "Workspace" }, hasBulkPropertyPatches = not plain or nil, propertyChanges = propertyChanges,
	})
end

local function bulk(call: any, shape: any, columns: { any }, extra: { [string]: any }?)
	local request = extra or {}
	request.service = request.service or "Workspace"
	request.tree, request.columns = shape, columns
	return call("applyBulkProperties", request)
end

local function make(className: string, parent: any, props: { [string]: any }): any
	local instance: any = roblox.Instance.new(className)
	for key, value in props do
		instance[key] = value
	end
	instance.Parent = parent
	return instance
end

local quiet = {
	Connect = function()
		return { Disconnect = noop }
	end,
}

local function signal()
	local listeners = {}
	return {
		listeners = listeners,
		Connect = function(_, listener)
			table.insert(listeners, listener)
			return {
				Disconnect = function()
					local at = table.find(listeners, listener)
					if at then
						table.remove(listeners, at)
					end
				end,
			}
		end,
		fire = function(...)
			for _, listener in table.clone(listeners) do
				listener(...)
			end
		end,
	}
end

local function fake(props: { [string]: any }, methods: { [string]: any }?, onSet: (({ [string]: any }, string, any) -> ())?): any
	local base = {
		GetChildren = empty,
		GetDescendants = empty,
		GetJoints = empty,
		GetConnectedParts = function(part)
			return { part }
		end,
		GetFullName = function()
			return (if props.Parent then props.Parent.Name .. "." else "") .. props.Name
		end,
		IsA = function(_, kind)
			return kind == props.ClassName or table.find(SUPER[props.ClassName] or {}, kind) ~= nil
		end,
		IsDescendantOf = function(_, ancestor)
			local at = props.Parent
			while at ~= nil do
				if at == ancestor then
					return true
				end
				at = at.Parent
			end
			return false
		end,
	}
	local self: any
	self = setmetatable({}, {
		__index = function(_, key)
			if key == 1 then
				return self
			end
			local value = props[key]
			if value == nil and methods then
				value = methods[key]
			end
			if value == nil then
				value = base[key]
			end
			return value
		end,
		__newindex = function(_, key, value)
			if onSet then
				onSet(props, key, value)
			else
				props[key] = value
			end
		end,
	})
	return self
end

local function tracked(id: string, attrs: { [string]: any }?, set: ((string, any) -> ())?)
	local held = attrs or {}
	return {
		GetDebugId = function()
			return id
		end,
		GetTags = empty,
		GetAttributes = function()
			return table.clone(held)
		end,
		GetAttribute = function(_, key)
			return held[key]
		end,
		SetAttribute = set and function(_, key, value)
			set(key, value)
		end,
		AttributeChanged = signal(),
		Changed = quiet,
	}
end

local function part(name: string, parent: any, id: string, attrs: { [string]: any }?)
	return fake({ Name = name, ClassName = "Part", Parent = parent, Archivable = true, Transparency = 0 }, tracked(id, attrs))
end

local function byteColor(props: { [string]: any }, key: string, value: any)
	local function snap(channel: number)
		return math.floor(channel * 255 + 1e-4) / 255
	end
	props[key] = if key == "Color" and props.ClassName == "Part"
		then roblox.Color3.new(snap(value.R), snap(value.G), snap(value.B))
		else value
end

local function root(children: { any }, name: string?): any
	local label = name or "Workspace"
	return {
		Name = label,
		ClassName = label,
		children = children,
		GetChildren = function()
			return children
		end,
		GetFullName = function()
			return label
		end,
		FindFirstChildOfClass = noop,
		FindFirstChild = function(_, wanted)
			for _, child in children do
				if child.Name == wanted then
					return child
				end
			end
			return nil
		end,
	}
end

local function service(name: string, game: any, children: { any }?): any
	local self = root(children or {}, name)
	self.Parent, self.Archivable = game, true
	self.GetDescendants = function()
		return table.clone(self.children)
	end
	self.GetDebugId = function()
		return "dbg-" .. name
	end
	self.GetAttributes, self.GetTags = empty, empty
	self.IsA = function(_, kind)
		return kind == name
	end
	self.IsDescendantOf = function(_, ancestor)
		return ancestor == game
	end
	self.DescendantAdded, self.DescendantRemoving = signal(), signal()
	self.AttributeChanged, self.Changed = quiet, quiet
	return self
end

local function world(options: { [string]: any }?): any
	local opts = options or {}
	local self: any = {
		real = roblox.Instance.new("DataModel"),
		roots = opts.roots or {},
		itemChanged = signal(),
		relayChanged = signal(),
	}
	local known = {
		EncodingService = {
			Base64Encode = function(_, bytes)
				return buffer.fromstring(base64Encode(bytes))
			end,
			Base64Decode = function(_, text)
				return base64Decode(text)
			end,
		},
		HttpService = {
			GenerateGUID = opts.guid or function()
				return "00000000-0000-0000-0000-000000000000"
			end,
			JSONEncode = function(_, value)
				return tostring(value)
			end,
		},
		ScriptEditorService = {
			FindScriptDocument = noop,
			GetScriptDocuments = empty,
		},
		RunService = { Heartbeat = { Wait = noop, Connect = quiet.Connect } },
		CollectionService = {
			GetTags = empty,
			GetAllTags = empty,
			GetTagged = empty,
			HasTag = function()
				return false
			end,
			AddTag = noop,
			RemoveTag = noop,
			TagAdded = quiet,
			TagRemoved = quiet,
			GetInstanceAddedSignal = function()
				return quiet
			end,
			GetInstanceRemovedSignal = function()
				return quiet
			end,
		},
		ChangeHistoryService = {
			TryBeginRecording = function(_, name)
				return if opts.recording then name else nil
			end,
			FinishRecording = noop,
		},
		SerializationService = {},
		Selection = { Get = empty, Set = noop },
	}
	self.game = {
		ItemChanged = self.itemChanged,
		GetService = function(_, name)
			local found = self.roots[name] or known[name]
			if found == nil then
				found = if opts.stub or opts.fakes
					then { GetChildren = empty, GetDescendants = empty }
					else self.real:GetService(name)
			end
			return found
		end,
	}
	self.game.FindService = self.game.GetService
	if opts.fakes then
		for _, name in opts.fakes do
			self.roots[name] = service(name, self.game)
		end
		self.roots.CoreGui = { Name = "CoreGui", ClassName = "CoreGui", GetChildren = empty }
	end
	local isInstance = opts.isInstance or (opts.fakes and function(value)
		return type(value) == "table" and value.ClassName ~= nil
	end)
	self.env = {
		game = self.game,
		typeof = isInstance and function(value)
			return if isInstance(value) then "Instance" else typeof(value)
		end,
		Enum = roblox.Enum,
		Instance = {
			new = function(className)
				if className == "BindableEvent" then
					return { Event = quiet, Fire = noop, Destroy = noop }
				end
				if className == "ObjectValue" and opts.fakes then
					self.relay = { Name = "ObjectValue", Archivable = true, Changed = self.relayChanged, SetAttribute = noop, Destroy = noop }
					return self.relay
				end
				return roblox.Instance.new(className)
			end,
		},
		script = { Parent = setmetatable({}, {
			__index = function(_, name)
				return name
			end,
		}) },
		-- By the real clock a busy computer would use up a work budget, whose pause
		-- needs a scheduler.
		os = { clock = opts.clock or function() return 100 end, time = os.time },
		task = {
			wait = noop,
			delay = noop,
			defer = function(fn)
				fn()
			end,
		},
	}
	for name in string.gmatch("Vector3 Vector2 CFrame Color3 UDim UDim2 BrickColor NumberRange NumberSequence NumberSequenceKeypoint ColorSequence ColorSequenceKeypoint Rect PhysicalProperties Font", "%w+") do
		self.env[name] = (roblox :: any)[name]
	end
	local loaded: { [string]: any } = {
		RbxDom = {
			findCanonicalPropertyDescriptor = function(_, name)
				return if opts.dataType then { name = name, scriptability = "ReadWrite", dataType = opts.dataType } else nil
			end,
			getContentPropertyAliases = empty,
			getPropertyNames = opts.names and function()
				return opts.names
			end,
			getReferencePropertyNames = empty,
		},
	}
	function self.require(name: string)
		if loaded[name] == nil then
			local source = string.gsub(fs.readFile(ROOT .. name .. ".module.luau"), "\r\n", "\n")
			loaded[name] = luau.load(source, { environment = self.env, debugName = name })()
		end
		return loaded[name]
	end
	self.env.require = self.require
	return self
end

local EDITING = {
	bridgeRole = "edit",
	shouldIgnoreInstance = function()
		return false
	end,
	invalidateRuntimeExportCache = noop,
}
local EXPORTING = {
	exportInclusionUnder = function()
		return always
	end,
}

local function track(w: any, services: { [string]: boolean }, ...: { [string]: any })
	local config: { [string]: any } = {
		LUA_SOURCE_CLASS = { Script = true, LocalScript = true, ModuleScript = true },
		bridgeRuntimeId = "bulk-test-tracker",
		loadPendingStudioChanges = noop,
		savePendingStudioChanges = noop,
		terrainProof = { colors = function() return "" end },
		quietValues = { create = function()
			return { came = noop, wrote = noop, look = noop, glance = function() return 1 end }
		end },
	}
	for _, extra in { ... } do
		for key, value in extra do
			config[key] = value
		end
	end
	return w.require("BridgeStudioChanges").create(config, services)
end

local function start(tracker: any, guard: string, services: { string }, flags: { string })
	local request: { [string]: any } = { start = true, trackingGuardId = guard, services = services }
	for _, flag in flags do
		request[flag] = true
	end
	return tracker.getState(request)
end

local function relayed(w: any, tracker: any, guard: string, services: { string }, first: { string }, second: { string })
	start(tracker, guard, services, first)
	assert(w.relay ~= nil, "the attribute relay must be created")
	w.relayChanged.fire(w.relay)
	start(tracker, guard, services, second)
end

local function editorSync(w: any, overrides: { [string]: any }): any
	local ctx: { [string]: any } = {
		stats = { lastOk = true },
		allowedServices = { Workspace = true },
		maxChangesPerRequest = 5000,
		runtimeId = "bulk-test-session",
		captureSessionOwnership = function()
			return 1
		end,
		currentSessionOwnership = function()
			return 1
		end,
		withSessionOwnership = function(_, fn)
			return fn()
		end,
		studioChangeGeneration = function()
			return 0
		end,
		nativeExportGeneration = function()
			return 0
		end,
		attributeObservation = function()
			return { active = true, generation = 0 }
		end,
	}
	for name in string.gmatch("requests lastMs lastAtUnix propertyUpdated attributeUpdated noops errors sourceCreated sourceUpdated sourceDeleted instanceCreated instanceReplaced instanceDeleted", "%a+") do
		ctx.stats[name] = 0
	end
	for name in string.gmatch("assertSessionOwnership beginStudioChangeJournal retireStudioChangeJournal expireStudioChangeJournal finishEditorTransactionExpectation invalidateService beginStudioChangeSuppression endStudioChangeSuppression expectParentChange expectPropertyEvent expectAttributeEvent cancelExpectedEvent samplePropertyChange noteWriting beginNativeImportObservations updateStatus noteBulkExportChange", "%a+") do
		ctx[name] = noop
	end
	for name in string.gmatch("drainStudioChangeJournal finishStudioChangeJournal finishNativeImportObservations", "%a+") do
		ctx[name] = empty
	end
	for name, value in overrides do
		ctx[name] = value
	end
	ctx.leases = w.require("BridgeConnection").createRequestLeases()
	local api = w.require("BridgeEditorSync").create(ctx)
	api.withRequestLease = ctx.leases.with
	return api
end

local function sync(review: { [string]: any }?): any
	local w = world({
		roots = { Workspace = review and review.workspace }, recording = true,
		isInstance = review and review.isInstance,
	})
	local self: any = { world = w, notices = {}, writings = 0, generation = { Workspace = 0, ServerStorage = 0 } }
	local extra: { [string]: any } = {
		setBulkExpectedProperties = function(expected)
			self.expected = expected
		end,
		noteBulkExportChange = function(_, propertyName, instances)
			table.insert(self.notices, { name = propertyName, instances = instances })
		end,
		noteWriting = function()
			self.writings += 1
		end,
	}
	if review then
		extra.allowedServices = { Workspace = true, ServerStorage = true }
		extra.serializeValue = function(value)
			return value
		end
		extra.isInIncomingCharacter = review.isInIncomingCharacter
		extra.structureGeneration = function(serviceName)
			return self.generation[serviceName] or 0
		end
		extra.captureTerrainProof = review.terrain and function()
			return review.terrain
		end
		extra.afterBridgeExclusiveIdle = function(fn)
			fn()
		end
	end
	self.workspace = w.game:GetService("Workspace")
	self.storage = w.game:GetService("ServerStorage")
	self.api = editorSync(w, extra)
	return self
end

do
	local h = sync()
	local folder = make("Folder", h.workspace, { Name = "Props" })
	local parts = {}
	for i = 1, 5 do
		parts[i] = make("Part", folder, {
			Name = "Twin",
			Transparency = if i == 5 then 0.5 else 0,
			CanCollide = true,
			Color = roblox.Color3.new(1, 0, 0),
			Size = roblox.Vector3.new(4, 1, 2),
		})
	end
	local call, begun = transaction(h.api, "tx-bulk-1")
	assert(begun.ok == true, "bulk transaction begin failed")
	local nodes = { { 0, 1, 0, 1 }, { 1, 1, 2, 3 }, { 1, 2, 2, 3 }, { 1, 3, 2, 3 }, { 1, 4, 2, 3 }, { 1, 5, 2, 3 } }
	local result = bulk(call, tree({ "Props", "Folder", "Twin", "Part" }, nodes), {
		column("Transparency", "f32_const", { 2, 3, 4, 5, 6 }, 0.5),
		column("CanCollide", "bool", { 2, 3, 4 }, { false, true, false }),
		column("Size", "vector3", { 2, 6 }, { { 2, 3, 4 }, { 8, 9, 10 } }),
		column("Color", "color3", { 3 }, { { 0, 0.5, 1 } }),
	})
	assert(result.ok == true, "bulk apply failed")
	assert(result.expectedFields == 11, "expectedFields mismatch: " .. tostring(result.expectedFields))
	assert(result.verified == 11, "verified mismatch: " .. tostring(result.verified))
	assert(result.noops == 2, "expected 2 noops (Twin[5].Transparency and Twin[2].CanCollide), got " .. tostring(result.noops))
	assert(result.propertyUpdated == 9, "expected 9 updates, got " .. tostring(result.propertyUpdated))
	assert(h.writings == 9, "what a setter signals beside its value must be known as this push's own")
	assert(h.expected ~= nil, "bulk expectations stay armed until commit drain")
	assert(#h.notices == 4, "export invalidated once per column")
	local sized = h.notices[3]
	assert(sized.name == "Size" and #sized.instances == 2 and sized.instances[1] == parts[1] and sized.instances[2] == parts[5],
		"a column of few values names what it writes")
	for i = 1, 5 do
		assert(near(parts[i].Transparency, 0.5), "Transparency mismatch on part " .. i)
	end
	assert(parts[1].CanCollide == false and parts[2].CanCollide == true and parts[3].CanCollide == false)
	assert(parts[1].Size == roblox.Vector3.new(2, 3, 4) and parts[5].Size == roblox.Vector3.new(8, 9, 10))

	local second = bulk(call, nil, { column("Reflectance", "f32", { 2, 3 }, { 0.25, 0.75 }) })
	assert(second.ok == true and second.verified == 2 and second.propertyUpdated == 2)
	assert(near(parts[1].Reflectance, 0.25) and near(parts[2].Reflectance, 0.75))
	local commit = call("commitTransaction")
	assert(commit.ok == true and commit.state == "committed", "bulk commit failed")
	assert(h.expected == nil, "bulk expectations cleared on commit")
end

do
	local h = sync()
	local box = make("Part", h.workspace, { Name = "Box", Transparency = 0.25, CanCollide = true })
	local call = transaction(h.api, "tx-bulk-rb")
	bulk(call, tree({ "Box", "Part" }, { { 0, 1, 0, 1 } }), {
		column("Transparency", "f32_const", { 1 }, 0.75),
		column("CanCollide", "bool_const", { 1 }, false),
	})
	assert(near(box.Transparency, 0.75) and box.CanCollide == false)
	local rolled = call("rollbackTransaction")
	assert(rolled.ok == true and rolled.state == "rolledBack", "bulk rollback failed")
	assert(near(box.Transparency, 0.25), "Transparency not restored on rollback")
	assert(box.CanCollide == true, "CanCollide not restored on rollback")
	assert(h.expected == nil, "bulk expectations cleared on rollback")
end

for _, allowed in { false, true } do
	local h = sync()
	local model = make("Model", h.workspace, { Name = "PkgModel" })
	make("PackageLink", model, { Name = "PackageLink" })
	local inside = make("Part", model, { Name = "Inside", Transparency = 0 })
	local call = transaction(h.api, "tx-bulk-pkg")
	local ok, result = pcall(
		bulk,
		call,
		tree({ "PkgModel", "Model", "Inside", "Part" }, { { 0, 1, 0, 1 }, { 1, 1, 2, 3 } }),
		{ column("Transparency", "f32_const", { 2 }, 0.5) },
		{ hasPackageTargets = allowed or nil }
	)
	if allowed then
		assert(ok and result.ok == true and result.propertyUpdated == 1 and result.verified == 1, "bulk patch with hasPackageTargets must edit package descendant")
		assert(near(inside.Transparency, 0.5), "package descendant property not updated")
		local commit = call("commitTransaction")
		assert(commit.ok == true and commit.state == "committed", "package bulk commit failed")
	else
		assert(not ok and string.find(tostring(result), "PackageLink", 1, true), "PackageLink must be rejected")
		call("rollbackTransaction")
	end
end

do
	local w = world({ names = { "Transparency", "Reflectance" } })
	local observed = make("Part", w.real:GetService("Workspace"), { Name = "BulkObserved", Transparency = 0 })
	w.roots.Workspace = service("Workspace", nil, { observed })
	local tracker = track(w, { Workspace = true })
	local seen = {}
	tracker.observeExports(always, function(instance, property)
		table.insert(seen, instance.Name .. "." .. tostring(property))
	end)

	local expected = { Transparency = { [observed] = 0.5 } }
	tracker.setBulkExpectedProperties(expected)
	observed.Transparency = 0.5
	w.itemChanged.fire(observed, "Transparency")
	assert(#seen == 0, "expected bulk write must be suppressed in ItemChanged fast path")
	assert(expected.Transparency[observed] == nil, "matched bulk expectation must be consumed")

	observed.Reflectance = 0.25
	w.itemChanged.fire(observed, "Reflectance")
	assert(#seen == 1 and seen[1] == "BulkObserved.Reflectance", "outside property edit must not be suppressed")

	expected.Transparency[observed] = 0.25
	observed.Transparency = 0.9
	w.itemChanged.fire(observed, "Transparency")
	assert(#seen == 2 and seen[2] == "BulkObserved.Transparency", "outside value mismatch must not be suppressed")

	local later = {}
	w.env.task.defer = function(fn)
		table.insert(later, fn)
	end
	expected.Transparency[observed] = 0.75
	observed.Transparency = 0.75
	tracker.setBulkExpectedProperties(nil)
	w.itemChanged.fire(observed, "Transparency")
	assert(#seen == 2, "a write whose signal comes after the commit is not Studio's change")
	for _, fn in later do
		fn()
	end
	w.itemChanged.fire(observed, "Transparency")
	assert(#seen == 3, "an edit after the commit is Studio's change")
	tracker.stop()
end

for _, lazy in { false, true } do
	local w = world({ fakes = WS, names = { "Name", "Gravity" }, dataType = "Float32" })
	local ws = w.roots.Workspace
	ws.Changed, ws.Gravity = signal(), 196
	local tracker = track(w, { Workspace = true }, EDITING, EXPORTING)
	if lazy then
		relayed(w, tracker, "root-guard", WS, LAZY_RELAY, { "lazyTracking" })
	else
		start(tracker, "root-guard", WS, { "syncbackProperties" })
	end
	tracker.beginChangeJournal("tx-root", WS)
	-- Studio reports a change of a service twice, in either order.
	local function changes(value: number, own: boolean, first: any, second: any): boolean
		local before = tracker.editGeneration("Workspace")
		if own then
			tracker.setBulkExpectedProperties({ Gravity = { [ws] = value } })
		end
		ws.Gravity = value
		for _, reported in { first, second } do
			if reported == ws.Changed then
				ws.Changed.fire("Gravity")
			else
				w.itemChanged.fire(ws, "Gravity")
			end
		end
		tracker.setBulkExpectedProperties(nil)
		return tracker.editGeneration("Workspace") > before
	end
	for number, order in { { ws.Changed, w.itemChanged }, { w.itemChanged, ws.Changed } } do
		assert(not changes(number, true, order[1], order[2]), `a push's own write to a service is no edit (lazy={lazy}, order {number})`)
		assert(changes(196, false, order[1], order[2]), `an edit of a service after a push is one (lazy={lazy}, order {number})`)
	end
	assert(#tracker.finishChangeJournal("tx-root") > 0)
	tracker.stop()
end

do
	local h = sync({})
	local folder = make("Folder", h.workspace, { Name = "Sibs" })
	local p1 = make("Part", folder, { Name = "Part", Transparency = 0 })
	local p2 = make("Part", folder, { Name = "Part", Transparency = 0 })
	local p3 = make("Part", folder, { Name = "Part", Transparency = 0 })

	local stubs = {
		DescendantAdded = quiet,
		DescendantRemoving = quiet,
		AttributeChanged = quiet,
		Changed = quiet,
		GetAttributes = empty,
		GetChildren = empty,
		GetDescendants = empty,
		IsDescendantOf = always,
		GetDebugId = function()
			return "dbg-n5-ws"
		end,
	}
	local proxy: any = setmetatable({}, {
		__index = function(_, key)
			local stub = stubs[key]
			if stub ~= nil then
				return stub
			end
			return h.workspace[key]
		end,
	})
	local w = world({
		roots = { Workspace = proxy },
		stub = true,
		names = { "Name", "Parent", "Transparency" },
		dataType = "String",
		isInstance = function(value)
			return value == proxy
		end,
	})
	local tracker = track(w, { Workspace = true }, EDITING)
	local source = string.gsub(fs.readFile(ROOT .. "BridgePluginRuntime.module.luau"), "\r\n", "\n")
	local first = assert(string.find(source, "local nativeStructureGenerationByService:", 1, true))
	local last = assert(string.find(source, "function Config.updateStatusText()", first, true))
	local generation = luau.load(
		string.sub(source, first, last - 1) .. "\nreturn function(svc) return nativeStructureGenerationByService[svc] end",
		{
			debugName = "BridgePluginRuntime-N5",
			environment = {
				Config = {
					studioChanges = setmetatable({
						trackedServiceRoot = function(instance: any)
							if instance == h.workspace or (typeof(instance) == "Instance" and instance:IsDescendantOf(h.workspace)) then
								return h.workspace
							end
							return tracker.trackedServiceRoot(instance)
						end,
					}, { __index = tracker }),
				},
				PropertySchemaModule = {
					makeExportPropertyFilter = function()
						return function(_, name: string)
							return name == "Name" or name == "Parent" or name == "Archivable"
						end
					end,
				},
				ALLOWED_SERVICES = { Workspace = true },
				game = {
					GetService = function(_, name: string)
						return if name == "Workspace" then h.workspace else w.game:GetService(name)
					end,
				},
				typeof = w.env.typeof,
				includeExportInstance = always,
			},
		}
	)()
	start(tracker, "n5-guard", WS, { "syncbackProperties" })
	h.generation.Workspace = generation("Workspace")

	local function push(id: string, value: number)
		local call = transaction(h.api, id)
		local result = bulk(
			call,
			tree({ "Sibs", "Folder", "Part" }, { { 0, 1, 0, 1 }, { 1, 2, 2, 2 } }, "sibs-only-p2"),
			{ column("Transparency", "f32_const", { 2 }, value) }
		)
		call("commitTransaction")
		return result
	end
	assert(push("tx-rename-1", 0.25).treeCacheHit ~= true, "first push must populate cache")
	assert(near(p2.Transparency, 0.25), "Part[2] before rename must target p2")
	assert(push("tx-rename-hit", 0.4).treeCacheHit == true, "unchanged second push with same cacheKey must hit persistentBulkTreeCache")
	assert(near(p2.Transparency, 0.4), "same-key cache hit must resolve p2")

	local before = generation("Workspace")
	p1.Name = "Renamed"
	w.itemChanged.fire(p1, "Name")
	h.generation.Workspace = generation("Workspace")
	assert(h.generation.Workspace > before, "N5: ItemChanged(Name) through real BridgePluginRuntime must bump nativeStructureGenerationByService")
	assert(push("tx-rename-2", 0.75).treeCacheHit ~= true, "N5: rename must invalidate persistentBulkTreeCache even for same cacheKey and same totalNodes")
	assert(near(p3.Transparency, 0.75), "N5: Part[2] after rename must target p3")
	assert(near(p2.Transparency, 0.4), "N5: p2 (now Part[1]) must stay untouched at 0.4")
	tracker.stop()
end

do
	local ws = root({})
	for i, rejects in { false, true } do
		ws.children[i] = fake({ Name = "P" .. i, ClassName = "Part", Parent = ws, Transparency = i / 10 }, nil, function(props, key, value)
			if not (rejects and key == "Transparency") then
				props[key] = value
			end
		end)
	end
	local good = ws.children[1]
	local call = transaction(sync({ workspace = ws }).api, "tx-mid")
	local result = bulk(
		call,
		tree({ "P1", "Part", "P2" }, { { 0, 1, 0, 1 }, { 0, 1, 2, 1 } }),
		{ column("Transparency", "f32_const", { 1, 2 }, 0.8) }
	)
	local refused = result.protectedWrites
	assert(#refused == 1 and refused[1].name == "Transparency", "the value P2 does not keep is named")
	assert(string.find(refused[1].notKept, "Studio did not retain property Transparency on ", 1, true), "and why")
	assert(near(refused[1].holds, 0.2), "and what it holds instead")
	assert(result.verified == 1 and near(good.Transparency, 0.8), "P1 is written all the same")
	local rolled = call("rollbackTransaction")
	assert(rolled.ok == true and rolled.state == "rolledBack")
	assert(near(good.Transparency, 0.1), "P1 must be restored by rollback")
end

do
	local ws = root({})
	ws.children[1] = fake({
		Name = "BytePart",
		ClassName = "Part",
		Parent = ws,
		Color = roblox.Color3.new(0, 0, 0),
		Size = roblox.Vector3.new(4, 1, 2),
		CFrame = roblox.CFrame.new(0, 0, 0),
	}, nil, byteColor)
	ws.children[2] = make("PointLight", nil, { Name = "FloatLight", Color = roblox.Color3.new(0.5, 0.5, 0.5) })
	-- A half turn reads back as the opposite one.
	ws.children[3] = fake({ Name = "Handle", ClassName = "DragDetector", Parent = ws, Orientation = roblox.Vector3.new(0, 0, 0) }, nil, function(props, key, value)
		props[key] = roblox.Vector3.new(value.X, value.Y - 360, value.Z)
	end)
	local call = transaction(sync({ workspace = ws }).api, "tx-eq")
	local c, s = math.cos(5e-5), math.sin(5e-5)
	local names = { "BytePart", "Part", "FloatLight", "PointLight", "Handle", "DragDetector" }
	local result = bulk(call, tree(names, { { 0, 1, 0, 1 }, { 0, 1, 2, 3 }, { 0, 1, 4, 5 } }), {
		column("Orientation", "vector3", { 3 }, { { 0, 180, 90 } }),
		column("Color", "color3", { 1, 2 }, { { 0.5, 0.5, 0.5 }, { 0.50005, 0.5, 0.5 } }),
		column("Size", "vector3", { 1 }, { { 4.00005, 1, 2 } }),
		column("CFrame", "cframe", { 1 }, { 0, 0, 0, c, -s, 0, s, c, 0, 0, 0, 1 }),
	})
	assert(result.ok == true and result.verified == 5 and result.propertyUpdated == 5, "all 5 edits (half turn, byte color, sub-1e-4 float color, sub-1e-4 size, sub-1e-4 rotation) must be written & verified")
	assert(result.exactRetained == false, "byte-truncated BasePart.Color=0.5 must mark exactRetained=false")
	assert(math.round(ws.children[1].Color.R * 255) == 128, "Studio would cut 0.5 down to 127; the files and a saved place mean 128")
	call("commitTransaction")
end

do
	local h = sync({})
	local big = make("Part", h.workspace, { Name = "BigAttrPart" })
	big:SetAttribute("BigId", 4023948573)
	local call = transaction(h.api, "tx-attr5")
	local result = bulk(call, tree({ "BigAttrPart", "Part" }, { { 0, 1, 0, 1 } }), {
		column("BigId", "indexed", { 1 }, 4023948571, "attribute"),
	})
	assert(result.ok == true and result.attributeUpdated == 1 and result.noops == 0, "4023948573 vs 4023948571 must not match as noop")
	assert(big:GetAttribute("BigId") == 4023948571, "exact attribute integer must be written")
	call("commitTransaction")
end

do
	local leaf = make("Part", nil, { Name = "Leaf", Size = roblox.Vector3.new(8, 2, 4) })
	local model: any = {
		Name = "ScaledModel",
		ClassName = "Model",
		WorldPivot = roblox.CFrame.new(10, 0, 0),
		GetScale = function()
			return 2
		end,
		GetChildren = function()
			return { leaf }
		end,
		GetFullName = function()
			return "Workspace.ScaledModel"
		end,
	}
	model[1] = model
	local call = transaction(sync({ workspace = root({ model }) }).api, "tx-scale")
	local result = bulk(call, tree({ "ScaledModel", "Model", "Leaf", "Part" }, { { 0, 1, 0, 1 }, { 1, 1, 2, 3 } }), {
		column("Scale", "f32_const", { 1 }, 1.0, "assert_model_scale"),
		column("Size", "vector3", { 2 }, { { 4, 1, 2 } }),
	})
	assert(result.fallbackFullCapture == true and result.fallbackReason == "model_scale", "Model scale mismatch must fall back")
	assert(leaf.Size == roblox.Vector3.new(8, 2, 4), "assert_model_scale fallback must happen before mutating parts")
	call("rollbackTransaction")
end

do
	local attrs: { [string]: any } = { RBX_Engine = 1, User = "old", NanMetric = 0 / 0 }
	local ws = root({})
	ws.children[1] = fake({ Name = "AttrPart", ClassName = "Part", Parent = ws }, tracked("dbg-attr", attrs, function(key, value)
		assert(string.sub(tostring(key), 1, 4) ~= "RBX_", "cannot write RBX_ attribute: " .. tostring(key))
		attrs[key] = value
	end))
	local call = transaction(sync({ workspace = ws }).api, "tx-rbx")
	local result = bulk(call, tree({ "AttrPart", "Part" }, { { 0, 1, 0, 1 } }), {
		column("RBX_Engine", "indexed", { 1 }, 2, "attribute"),
		column("NanMetric", "indexed", { 1 }, 42, "attribute"),
		column("@attributes", "indexed", { 1 }, { User = "new", NanMetric = 42, RBX_Other = 9 }, "attributes_replace"),
	}, { returnOldValues = true })
	assert(result.ok == true and attrs.RBX_Engine == 1 and attrs.RBX_Other == nil and attrs.User == "new" and attrs.NanMetric == 42)
	local rolled = call("rollbackTransaction")
	assert(rolled.ok == true and attrs.RBX_Engine == 1 and attrs.User == "old" and attrs.NanMetric ~= attrs.NanMetric, "rollback must skip RBX_ and restore NaN/User")
end

do
	local h = sync({ terrain = "actual-digest" })
	local stored = make("Part", h.storage, { Name = "SSPart", Transparency = 0.2 })
	make("Part", h.workspace, { Name = "WSPart", Transparency = 0.3 })
	local call = transaction(h.api, "tx-terr8", { "ServerStorage", "Workspace" })
	bulk(call, tree({ "SSPart", "Part" }, { { 0, 1, 0, 1 } }), { column("Transparency", "f32_const", { 1 }, 0.9) }, { service = "ServerStorage" })
	assert(near(stored.Transparency, 0.9))
	local result = bulk(
		call,
		tree({ "WSPart", "Part" }, { { 0, 1, 0, 1 } }),
		{ column("Transparency", "f32_const", { 1 }, 0.8) },
		{ expectedTerrainDigest = "different-digest" }
	)
	assert(result.fallbackFullCapture == true and result.fallbackReason == "terrain_digest")
	local rolled = call("rollbackTransaction")
	assert(rolled.ok == true and rolled.state == "rolledBack")
	assert(near(stored.Transparency, 0.2), "ServerStorage mutation must still roll back after Workspace terrain fallback")
end

do
	local ws = root({})
	local grey = roblox.Color3.fromRGB(100, 100, 100)
	local step = { 101 / 255, 100 / 255, 100 / 255 }
	local target = { _type = "Color3", r = step[1], g = step[2], b = step[3] }
	local kinds = { { "StepPart", "Part", "Color" }, { "StepDecal", "Decal", "Color3" }, { "StepLight", "PointLight", "Color" }, { "StepLabel", "TextLabel", "TextColor3" } }
	local changes = {}
	local function red(i: number): number
		return math.round(ws.children[i][kinds[i][3]].R * 255)
	end
	for i, kind in kinds do
		ws.children[i] = fake({ Name = kind[1], ClassName = kind[2], Parent = ws, [kind[3]] = grey }, { IsDescendantOf = always }, byteColor)
		changes[i] = change(kind[1], kind[2], { [kind[3]] = target })
	end
	local h = sync({ workspace = ws })
	local api, parallel, slices = h.api, h.world.require("BridgeParallel"), 0
	local newWorkBudget = parallel.newWorkBudget

	local call = transaction(api, "tx-p2-inst", nil, true)
	parallel.newWorkBudget = function()
		return function()
			slices += 1
			return true
		end
	end
	local single = call("applyChanges", { services = { "Workspace" }, propertyChanges = changes })
	parallel.newWorkBudget = newWorkBudget
	assert(slices >= #changes, `P2: {slices} turns for Studio in {#changes} rows`)
	assert(single.propertyUpdated == 4 and single.noops == 0, `P2: per-instance 100/255->101/255 must update all 4 (got updated={single.propertyUpdated}, noops={single.noops}, errors={tostring(single.errors)})`)
	for i, kind in kinds do
		assert(red(i) == 101, `P2: per-instance write must move {kind[2]}.{kind[3]} to 101/255`)
		ws.children[i][kind[3]] = grey
	end
	call("commitTransaction")

	call = transaction(api, "tx-p2-bulk")
	local strings = { "StepPart", "Part", "StepDecal", "Decal", "StepLight", "PointLight", "StepLabel", "TextLabel" }
	local mass = bulk(call, tree(strings, { { 0, 1, 0, 1 }, { 0, 1, 2, 3 }, { 0, 1, 4, 5 }, { 0, 1, 6, 7 } }), {
		column("Color", "color3", { 1, 3 }, { step, step }),
		column("Color3", "color3", { 2 }, { step }),
		column("TextColor3", "color3", { 4 }, { step }),
	})
	assert(mass.propertyUpdated == 4, "P2: bulk 100/255->101/255 must update all 4")
	local rolled = call("rollbackTransaction")
	assert(rolled.ok == true and rolled.state == "rolledBack")
	for i, kind in kinds do
		assert(red(i) == 100, `P2: bulk rollback must restore {kind[2]}.{kind[3]} to 100/255`)
	end
end

do
	local ws = root({})
	local union = fake({
		Name = "Solid",
		ClassName = "UnionOperation",
		Parent = ws,
		CollisionFidelity = roblox.Enum.CollisionFidelity.Default,
	}, { IsDescendantOf = always })
	ws.children[1] = union
	local incoming = false
	local api = sync({
		workspace = ws,
		isInIncomingCharacter = function()
			return incoming
		end,
	}).api
	local call = transaction(api, "tx-solid-cf", nil, true)
	local box = { CollisionFidelity = { _type = "EnumItem", enumType = "Enum.CollisionFidelity", name = "Box" } }
	local function apply(verifyOnly: boolean?, properties: any?)
		return call("applyChanges", {
			services = { "Workspace" },
			verifyOnly = verifyOnly,
			propertyChanges = { change("Solid", "UnionOperation", properties or box) },
		})
	end
	assert(#apply(true).verifyMismatches == 0, "P4: a union reports Box until its mesh is loaded, which is no verify mismatch")
	for _, case in { { false, 1 }, { true, 0 } } do
		incoming = case[1]
		local read = apply(true, { Name = "Other" })
		assert(
			#read.verifyMismatches == case[2] and read.verified == 0,
			`P4: a value Studio changed (in a character this push brings: {incoming}) gives {#read.verifyMismatches} mismatches and {read.verified} proofs`
		)
	end
	local applied = apply()
	assert(applied.propertyUpdated == 1 and applied.noops == 0, `P4: Default -> Box on UnionOperation must be written, not treated as a no-op (updated={tostring(applied.propertyUpdated)} noops={tostring(applied.noops)} errors={tostring(applied.errors)})`)
	assert(union.CollisionFidelity == roblox.Enum.CollisionFidelity.Box, "P4: UnionOperation.CollisionFidelity must become Box")
	call("commitTransaction")
end

do
	local w = world({ fakes = WS, names = { "Transparency", "Reflectance", "MaxHealth", "Health", "TimeOfDay", "ClockTime" }, dataType = "Float32" })
	local ws = w.roots.Workspace
	local coupled: any
	local rider: any
	local light: any
	local lit = tracked("dbg-light")
	lit.Changed = nil
	light = fake({ Name = "Light", ClassName = "Lighting", Parent = ws, TimeOfDay = "14:00:00", ClockTime = 14, Archivable = true }, lit, function(props, key, value)
		if key == "TimeOfDay" then
			props.TimeOfDay, props.ClockTime = value, tonumber(string.sub(value, 1, 2))
		else
			props.TimeOfDay, props.ClockTime = string.format("%02d:00:00", value), value
		end
		w.itemChanged.fire(light, "ClockTime")
		w.itemChanged.fire(light, "TimeOfDay")
	end)
	local riding = tracked("dbg-rider")
	riding.Changed = nil
	rider = fake({ Name = "Rider", ClassName = "Humanoid", Parent = ws, MaxHealth = 100, Health = 100, Archivable = true }, riding, function(props, key, value)
		props[key] = value
		w.itemChanged.fire(rider, key)
		if props.Health > props.MaxHealth then
			props.Health = props.MaxHealth
			w.itemChanged.fire(rider, "Health")
		end
	end)
	local unsignalled = tracked("dbg-coupled")
	unsignalled.Changed = nil
	coupled = fake({
		Name = "CoupledPart",
		ClassName = "Part",
		Parent = ws,
		Transparency = 0,
		Reflectance = 0,
		Archivable = true,
	}, unsignalled, function(props, key, value)
		assert(key ~= "Parent", "P3: a rollback must leave an instance the transaction did not create")
		props[key] = value
		w.itemChanged.fire(coupled, key)
		if key == "Transparency" then
			props.Reflectance = 0.77
			w.itemChanged.fire(coupled, "Reflectance")
		end
	end)
	local attrs: { [string]: any } = { A = 1, B = 1, C = 1 }
	local attributed = fake({ Name = "AttrPart", ClassName = "Part", Parent = ws, Archivable = true }, tracked("dbg-attr", attrs, function(key, value)
		attrs[key] = value
		if key == "A" then
			attrs.B = 99
		end
	end))
	local solid = fake({ Name = "Solid", ClassName = "UnionOperation", Parent = ws, Archivable = true, CollisionFidelity = roblox.Enum.CollisionFidelity.Box }, tracked("dbg-solid"))
	ws.children[1], ws.children[2], ws.children[3], ws.children[4], ws.children[5] = coupled, attributed, solid, rider, light

	local tracker = track(w, { Workspace = true }, EDITING)
	relayed(w, tracker, "p3p5-guard", WS, LAZY_RELAY, { "lazyTracking" })
	local api = editorSync(w, {
		studioChangeGeneration = tracker.editGeneration,
		beginStudioChangeJournal = tracker.beginChangeJournal,
		drainStudioChangeJournal = tracker.drainChangeJournal,
		retireStudioChangeJournal = tracker.retireChangeJournal,
		expireStudioChangeJournal = tracker.expireChangeJournal,
		finishStudioChangeJournal = tracker.finishChangeJournal,
		expectAttributeEvent = tracker.expectAttributeEvent,
		cancelExpectedEvent = tracker.cancelExpectedEvent,
		setBulkExpectedProperties = tracker.setBulkExpectedProperties,
		setBulkPropertySignalPaused = tracker.setBulkPropertySignalPaused,
		hasBulkSideEffectObserved = tracker.hasBulkSideEffectObserved,
		isItemChangedActive = tracker.isItemChangedActive,
		noteBulkExportChange = tracker.noteBulkExportChange,
		noteWriting = tracker.noteWriting,
		captureTerrainProof = function()
			return "terrain-ok"
		end,
		structureGeneration = function()
			return 1
		end,
	})
	local function push(id: string, columns: { any }, extra: { [string]: any }?)
		local call = transaction(api, id)
		return call, bulk(call, tree({ "CoupledPart", "Part", "AttrPart" }, { { 0, 1, 0, 1 }, { 0, 1, 2, 1 } }), columns, extra)
	end

	local before = tracker.serviceGeneration("Workspace")
	local call, result = push("tx-p3-real", { column("Transparency", "f32_const", { 1 }, 0.5) })
	assert(result.ok == true and result.propertyUpdated == 1, "P3: real bulk Transparency write must succeed")
	assert(tracker.serviceGeneration("Workspace") > before, "P3: coupled serialized Reflectance fired inside real applyBulkProperties must NOT be suppressed")
	local ok, err = pcall(call, "commitTransaction")
	assert(not ok and string.find(tostring(err), "Reflectance", 1, true), `P3: commitTransaction must reject coupled Reflectance conflict (got ok={ok}, err={tostring(err)})`)
	call("rollbackTransaction")

	coupled.Transparency = 0
	coupled.Reflectance = 0
	call, result = push("tx-p3-inline", { column("Transparency", "f32_const", { 1 }, 0.5) }, { commit = {}, expectedTerrainDigest = "terrain-ok" })
	assert(
		result.ok == true and result.sideEffectObserved == true and result.exactRetained == false,
		`P3b: commit=true bulk write must flag sideEffectObserved and exactRetained=false (got sideEffect={tostring(result.sideEffectObserved)}, exact={tostring(result.exactRetained)})`
	)
	ok, err = pcall(call, "commitTransaction")
	assert(not ok and string.find(tostring(err), "Reflectance", 1, true), `P3b: commitTransaction after commit=true bulk write must reject coupled Reflectance conflict (got ok={ok}, err={tostring(err)})`)
	call("rollbackTransaction")

	-- A value that the push names as changed beside its own is no side effect.
	call = transaction(api, "tx-p3-beside")
	local later, defer = {}, w.env.task.defer
	w.env.task.defer = function(fn)
		table.insert(later, fn)
	end
	result = bulk(call, tree({ "Rider", "Humanoid" }, { { 0, 1, 0, 1 } }), { column("MaxHealth", "f32_const", { 1 }, 50) })
	w.env.task.defer = defer
	for _, fn in later do
		fn()
	end
	assert(rider.Health == 50 and result.verified == 1 and result.followers == 1, `P3c: Health {rider.Health}, {result.verified} proven, {result.followers} beside`)
	assert(
		result.sideEffectObserved ~= true and result.exactRetained == true,
		`P3c: Health named beside MaxHealth is no side effect ({result.sideEffectObserved}, {result.exactRetained})`
	)
	call("commitTransaction")

	-- Lighting's two names of the time of day are one value.
	light.ClockTime = 13 -- what Studio signalled once is known from then on
	before = tracker.serviceGeneration("Workspace")
	call = transaction(api, "tx-time-of-day")
	later = {}
	w.env.task.defer = function(fn)
		table.insert(later, fn)
	end
	result = bulk(call, tree({ "Light", "Lighting" }, { { 0, 1, 0, 1 } }), { column("TimeOfDay", "indexed", { 1 }, "03:00:00") })
	w.env.task.defer = defer
	for _, fn in later do
		fn()
	end
	assert(light.ClockTime == 3 and result.verified == 1, `P3d: {light.TimeOfDay}, {light.ClockTime}, {result.verified} proven`)
	assert(tracker.serviceGeneration("Workspace") == before, "P3d: the other name of the time a push writes is no edit in Studio")
	call("commitTransaction")
	before = tracker.serviceGeneration("Workspace")
	light.ClockTime = 5
	assert(tracker.serviceGeneration("Workspace") > before, "P3d: an edit of the time after the push still counts")

	for _, case in { { "Default", true }, { "Hull", false } } do
		before = tracker.serviceGeneration("Workspace")
		call = transaction(api, "tx-solid-" .. case[1])
		solid.CollisionFidelity = roblox.Enum.CollisionFidelity[case[1]]
		w.itemChanged.fire(solid, "CollisionFidelity")
		assert(tracker.serviceGeneration("Workspace") > before, "the union's change must be counted")
		ok, err = pcall(call, "commitTransaction")
		assert(ok == case[2], `a union that changes to {case[1]} while staged: committed={ok} err={tostring(err)}`)
		if not ok then
			call("rollbackTransaction")
		end
	end

	before = tracker.serviceGeneration("Workspace")
	call, result = push("tx-p5-real", {
		column("A", "indexed", { 2 }, 2, "attribute"),
		column("C", "indexed", { 2 }, 3, "attribute"),
	})
	assert(result.ok == true and result.attributeUpdated == 2 and result.propertyUpdated == 0, "P5: real bulk attribute columns A and C must both update")
	w.relayChanged.fire(attributed)
	assert(tracker.serviceGeneration("Workspace") > before, "P5: real applyBulkProperties must not absorb user edit B=99 made between bulk attribute writes A and C")
	assert(not pcall(call, "commitTransaction"), "P5: commitTransaction must reject concurrent user attribute edit B=99")
	call("rollbackTransaction")
	tracker.stop()

	-- A review compares a renamed instance's values with those it has.
	local renamed = { service = "Workspace", settingsId = "s", className = "UnionOperation", pathSegments = { "Workspace", "New" }, previousPathSegments = { "Workspace", "Solid" }, previousPathOrdinals = { 1, 1 } }
	assert(api.resolveReviewInstance(renamed) == solid, "the renamed union was not found")
	solid.TopSurface = roblox.Enum.SurfaceType.Studs
	local decoded, surface = api.decodeReviewValue({ _type = "EnumItem", name = "Studs" }, "TopSurface", "Workspace", nil, solid)
	assert(decoded and surface == solid.TopSurface, `TopSurface was read as {surface}`)
end

do
	-- The time of day of the service itself, which has a watcher of its own.
	local lighting = { "Lighting" }
	local w = world({ fakes = lighting, names = { "TimeOfDay", "ClockTime" }, dataType = "Float32" })
	local held, changed = w.roots.Lighting, signal()
	held.Changed, held.TimeOfDay, held.ClockTime = changed, "14:00:00", 14
	w.roots.Lighting = setmetatable({}, {
		__index = held,
		__newindex = function(_, key, value)
			held.ClockTime = if key == "TimeOfDay" then tonumber(string.sub(value, 1, 2)) else value
			held.TimeOfDay = string.format("%02d:00:00", held.ClockTime)
			changed.fire("ClockTime")
			changed.fire("TimeOfDay")
		end,
	})
	local tracker = track(w, { Lighting = true }, EDITING)
	relayed(w, tracker, "service-time", lighting, LAZY_RELAY, { "lazyTracking" })
	local api = editorSync(w, {
		allowedServices = { Lighting = true },
		setBulkExpectedProperties = tracker.setBulkExpectedProperties,
		setBulkPropertySignalPaused = tracker.setBulkPropertySignalPaused,
		hasBulkSideEffectObserved = tracker.hasBulkSideEffectObserved,
		isItemChangedActive = tracker.isItemChangedActive,
		noteWriting = tracker.noteWriting,
	})
	local before = tracker.serviceGeneration("Lighting")
	local call = transaction(api, "tx-service-time", lighting)
	local later, defer = {}, w.env.task.defer
	w.env.task.defer = function(fn)
		table.insert(later, fn)
	end
	local result = bulk(call, tree({}, {}), { column("TimeOfDay", "indexed", { 0 }, "03:00:00") }, { service = "Lighting" })
	w.env.task.defer = defer
	for _, fn in later do
		fn()
	end
	assert(result.ok and held.ClockTime == 3, `{result.ok}, {held.ClockTime}`)
	assert(result.sideEffectObserved ~= true, "the other name of the time on Lighting is no side effect")
	assert(tracker.serviceGeneration("Lighting") == before, "the other name of the time a push writes on Lighting is no edit in Studio")
	call("commitTransaction")
	before = tracker.serviceGeneration("Lighting")
	w.roots.Lighting.ClockTime = 5
	assert(tracker.serviceGeneration("Lighting") > before, "an edit of Lighting's time after the push still counts")
	tracker.stop()
end

do
	local both = { "Workspace", "ReplicatedStorage" }
	local function harness()
		local clock = 100
		local w = world({
			fakes = both,
			names = { "Name", "Transparency" },
			dataType = "Float32",
			clock = function()
				clock += 0.02
				return clock
			end,
			guid = function()
				return "n-guid-" .. tostring(math.floor(clock * 1000))
			end,
		})
		return w, track(w, { Workspace = true, ReplicatedStorage = true }, EDITING, EXPORTING, {
			exportProofGeneration = function()
				return 1, nil
			end,
			captureTerrainProof = function()
				return "terrain-digest"
			end,
		})
	end
	local function import(tracker: any, id: string)
		tracker.beginChangeJournal(id, WS)
		tracker.beginNativeImportObservations(id, nil, {})
		return function()
			tracker.finishNativeImportObservations(id, {})
			tracker.finishChangeJournal(id)
			tracker.stop()
		end
	end

	local w, tracker = harness()
	relayed(w, tracker, "add-guard", WS, LAZY_RELAY, { "lazyTracking" })
	local finish = import(tracker, "tx-add")
	assert(#w.roots.Workspace.DescendantAdded.listeners > 0, "SC:2118: additive import must keep DescendantAdded connected regardless of existing count")
	finish()

	w, tracker = harness()
	local scored = part("LazyAttr", w.roots.Workspace, "dbg-n4", { Score = 1 })
	w.roots.Workspace.children[1] = scored
	relayed(w, tracker, "n4-guard", WS, LAZY_RELAY, { "lazyTracking" })
	tracker.cancelExpectedEvent(tracker.expectAttributeEvent(scored, "Score", 2))
	import(tracker, "tx-n4")()
	local listeners = #scored.AttributeChanged.listeners
	assert(listeners == 0, `N4: stopping tracking after lazy promote + native import must leave 0 attribute listeners (got {listeners})`)

	-- "Syncback properties" holds attributes back while Studio tells of them.
	w, tracker = harness()
	scored = part("HeldAttr", w.roots.Workspace, "dbg-held", { Score = 1 })
	w.roots.Workspace.children[1] = scored
	relayed(w, tracker, "held-guard", WS, LAZY_RELAY, { "lazyTracking" })
	local function dirtyServices(): number
		return #tracker.getState({ start = false }).dirtyServices
	end
	tracker.setOptions({ syncbackProperties = false })
	w.relayChanged.fire(scored)
	assert(dirtyServices() == 0, "an attribute was told with syncbackProperties off")
	local generation = tracker.serviceGeneration("Workspace")
	tracker.setOptions({ syncbackProperties = true })
	assert(dirtyServices() == 1, "what the switch held back was not told once it was on")
	assert(tracker.serviceGeneration("Workspace") > generation, "a proof from before the switch still holds")
	w.relayChanged.fire(scored)
	assert(dirtyServices() == 1)

	-- A tag is an edit too on what lazy tracking has not connected yet.
	w, tracker = harness()
	local lava = part("Lava", w.roots.Workspace, "dbg-tag", {})
	w.roots.Workspace.children[1] = lava
	local collection, tags, tagAdded = w.game:GetService("CollectionService"), {}, nil
	collection.TagAdded = { Connect = function(_, call)
		tagAdded = call
		return { Disconnect = function() end }
	end }
	collection.GetTags = function(_, instance) return if instance == lava then table.clone(tags) else {} end
	collection.GetTagged = function(_, tag) return if table.find(tags, tag) then { lava } else {} end
	relayed(w, tracker, "tag-guard", WS, LAZY_RELAY, { "lazyTracking" })
	assert(dirtyServices() == 0)
	table.insert(tags, "Burns")
	tagAdded("Burns")
	assert(dirtyServices() == 1, "a tag on it is an edit")
	tracker.stop()

	w, tracker = harness()
	local flags = { Flag = false }
	local stored = part("RepAttr", w.roots.ReplicatedStorage, "dbg-n6-rep", flags)
	w.roots.ReplicatedStorage.children[1] = stored
	relayed(w, tracker, "n6-guard-1", both, LAZY_RELAY, { "lazyTracking", "syncbackProperties" })
	local proof = tracker.getState({ start = false, capturePushProof = true }).verifiedPushProof
	assert(proof ~= nil, "N6: capturePushProof must succeed in test harness")
	start(tracker, "n6-guard-2", both, { "lazyTracking" })
	local retained = tracker.getState({
		start = false,
		releaseTrackingGuardId = "n6-guard-1",
		retainPushProof = proof,
		retainSeconds = 60,
	})
	assert(retained.retainedPushProof == proof, "N6: retainPushProof must cache relay")
	start(tracker, "n6-guard-3", WS, { "nativeAttributeRelay", "lazyTracking" })
	local before = tracker.serviceGeneration("ReplicatedStorage")
	flags.Flag = true
	stored.AttributeChanged.fire("Flag")
	assert(tracker.serviceGeneration("ReplicatedStorage") > before, "N6: lazy ReplicatedStorage outside new request must still observe attribute edits after cached relay destruction")
	tracker.stop()
end

do
	local w = world({ fakes = WS, names = { "Name", "Color" }, dataType = "Float32" })
	local ws = w.roots.Workspace
	local kids: { [any]: { any } } = {}
	local function node(name: string, className: string, parent: any, id: string, attached: boolean?)
		local children = {}
		local methods = tracked(id)
		methods.GetChildren = function()
			return children
		end
		methods.GetDescendants = methods.GetChildren
		methods.FindFirstChildOfClass = function(_, kind)
			for _, child in children do
				if child.ClassName == kind then
					return child
				end
			end
			return nil
		end
		local self = fake({ Name = name, ClassName = className, Parent = parent, Archivable = true }, methods)
		kids[self] = children
		if attached then
			table.insert(kids[parent] or ws.children, self)
		end
		return self
	end
	local function observe(tracker: any, id: string)
		tracker.beginChangeJournal(id, WS)
		tracker.beginNativeImportObservations(id, nil, { Workspace = true })
		return tracker.serviceGeneration("Workspace")
	end

	local tracker = track(w, { Workspace = true }, EDITING, EXPORTING)
	start(tracker, "rig-g", WS, { "syncbackProperties" })
	tracker.beginChangeJournal("tx-rig", WS)
	tracker.beginNativeImportObservations("tx-rig", nil, { Workspace = true })
	local model = node("Rig", "Model", ws, "dbg-rig-model", true)
	local humanoid = node("Humanoid", "Humanoid", model, "dbg-rig-hum", true)
	local accessory = node("Hat", "Accessory", model, "dbg-rig-acc", true)
	local handle = node("Handle", "Part", accessory, "dbg-rig-handle", true)
	local engineWeld = node("AccessoryWeld", "Weld", handle, "dbg-engine-weld-unowned", true)
	for _, descendant in { humanoid, accessory, handle, engineWeld } do
		table.insert(ws.children, descendant)
	end
	for _, arrival in { model, humanoid, accessory, handle, engineWeld } do
		ws.DescendantAdded.fire(arrival)
	end
	local before = tracker.serviceGeneration("Workspace")
	local additions = tracker.finishNativeImportObservations(
		"tx-rig",
		{ ["dbg-rig-model"] = "Model", ["dbg-rig-hum"] = "Humanoid", ["dbg-rig-acc"] = "Accessory", ["dbg-rig-handle"] = "Part" },
		nil,
		{ ["dbg-engine-weld-unowned"] = true, ["dbg-engine-weld-deferred"] = true }
	)
	assert(tracker.serviceGeneration("Workspace") == before, "Rig Part 1: lock-time engine-created instance inside imported tree must not dirty Workspace")
	assert(additions.Workspace[engineWeld] == nil, "Rig Part 1: lock-time engine-created instance must not be misclassified as a receipted payload node")
	ws.DescendantAdded.fire(node("AnyEngineJoint", "Motor6D", handle, "dbg-engine-weld-deferred"))
	assert(tracker.serviceGeneration("Workspace") == before, "Rig Part 1: deferred-frame signal for lock-time engine-created instance must not dirty Workspace")
	-- Studio joins the character again some frames later: every change counts
	-- for the next pull, and only those elsewhere are edits.
	local function counted(what: string, edit: boolean, happens: () -> ())
		local edits, all = tracker.editGeneration("Workspace"), tracker.serviceGeneration("Workspace")
		happens()
		assert(tracker.serviceGeneration("Workspace") > all, `Rig Part 1: {what} must be counted`)
		assert((tracker.editGeneration("Workspace") > edits) == edit, `Rig Part 1: {what}: an edit={not edit}`)
	end
	local function added(name: string, className: string, parent: any, joined: any?): any
		local new = node(name, className, parent, `dbg-late-{name}-{className}-{parent.Name}`)
		new.Part1 = joined
		ws.DescendantAdded.fire(new)
		return new
	end
	local crate = node("Crate", "Model", ws, "dbg-crate", true)
	local guard = node("Guard", "Model", ws, "dbg-guard", true)
	node("Humanoid", "Humanoid", guard, "dbg-guard-humanoid", true)
	local head = node("Head", "Part", guard, "dbg-guard-head", true)
	for _, case in {
		{ "AccessoryWeld", "Weld", handle, false },
		{ "Animator", "Animator", humanoid, false },
		{ "HeadWeld", "Weld", crate, true },
		{ "HeadWeld", "Weld", head, false, handle },
		{ "Neck", "Weld", head, true, crate },
		{ "Rig2", "Model", ws, true },
	} do
		counted(`a new {case[1]} in {case[3].Name}`, case[4], function()
			added(case[1], case[2], case[3], case[5])
		end)
	end
	for _, case in { { handle, false }, { crate, true } } do
		counted(`a painted {case[1].Name}`, case[2], function()
			case[1].Color = roblox.Color3.new(1, 0.8, 0.6)
			w.itemChanged.fire(case[1], "Color")
		end)
	end
	counted("a removed character", true, function()
		ws.DescendantRemoving.fire(model)
	end)
	local held = tracker.serviceGeneration("Workspace")
	local passing = node("HeadWeld", "Weld", nil, "dbg-passing-weld")
	ws.DescendantAdded.fire(passing)
	ws.DescendantRemoving.fire(passing)
	assert(tracker.serviceGeneration("Workspace") == held, "Rig Part 1: a joint that came and went before it was reported is no change")
	tracker.finishChangeJournal("tx-rig")
	tracker.stop()

	tracker = track(w, { Workspace = true }, EDITING, EXPORTING)
	start(tracker, "rig-g2", WS, { "syncbackProperties" })
	local saved = node("HeadWeld", "Weld", handle, "dbg-saved-headweld")
	before = observe(tracker, "tx-rig-rem-ok")
	ws.DescendantRemoving.fire(saved)
	saved.Parent = nil
	tracker.finishNativeImportObservations(
		"tx-rig-rem-ok",
		{ ["dbg-rig-model"] = "Model", ["dbg-rig-acc"] = "Accessory", ["dbg-rig-handle"] = "Part", ["dbg-saved-headweld"] = "Weld" },
		{ ["dbg-saved-headweld"] = true },
		nil
	)
	assert(tracker.serviceGeneration("Workspace") == before, "Rig Part 1b: lock-time engine removal of saved HeadWeld must not dirty Workspace")
	tracker.finishChangeJournal("tx-rig-rem-ok")

	before = observe(tracker, "tx-rig-rem-bad")
	ws.DescendantRemoving.fire(node("AccessoryWeld", "Weld", handle, "dbg-unowned-weld"))
	tracker.finishNativeImportObservations("tx-rig-rem-bad", {}, nil, nil)
	assert(tracker.serviceGeneration("Workspace") > before, "Rig Part 1b: removal not in lock-time engineRemovedById must fail closed and dirty Workspace")
	tracker.finishChangeJournal("tx-rig-rem-bad")
	tracker.stop()

	local recovery = require("./transaction-recovery-harness")
	local h = recovery.harness(nil, false)
	h.workspace = recovery.outsideNode(h, "Workspace", h.realGame, "Workspace")
	local live = h.workspace
	local function rollback(id: string, names: { string }, debugId: string, journal: { [string]: any }, marks: { [string]: any })
		local nodes, parent = {}, live
		for i, name in names do
			nodes[i] = recovery.outsideNode(h, name, parent)
			parent = nodes[i]
		end
		nodes[3].GetDebugId = function()
			return debugId
		end
		local session = h.begin(id)
		session.mutated = true
		session.snapshot.rootCount, session.snapshot.instanceCount = 0, 0
		session.nativeUndo = {
			prepared = { { serviceName = "Workspace", target = live, incoming = { nodes[1] }, outgoing = {}, retainedLiveRoots = {} } },
			replacements = {},
			explicitRollback = true,
		}
		for key, value in marks do
			session[key] = value
		end
		local target = nodes[journal.at or 3]
		journal.service, journal.instance, journal.currentInstance, journal.parent = "Workspace", target, target, target.Parent
		journal.parentPathSegments, journal.attributes = { "Workspace", names[1], names[2] }, {}
		session.changeJournal = { journal }
		local ok, outcome = pcall(h.api.withRequestLease, "owner", false, h.api.rollbackTransaction, { transactionId = id })
		return session, nodes, ok, outcome
	end

	local session, nodes, ok, outcome = rollback(
		"tx-rig-rollback",
		{ "ImportedRig", "Handle", "AccessoryWeld" },
		"dbg-inc-weld",
		{ structural = true, properties = {} },
		{ nativeEngineCreatedById = { ["dbg-inc-weld"] = true } }
	)
	assert(ok and outcome.state == "rolledBack", "Rig Part 2: rollback with proven engine-created child under incoming parent must succeed")
	assert(session.rollbackFailed == nil, "Rig Part 2: rollbackFailed must remain nil")
	assert(h.r.sessions["tx-rig-rollback"] == nil, "Rig Part 2: rolled-back transaction must be retired")
	assert(nodes[1].Parent == nil and nodes[3].Parent == nil and nodes[3].destroyed == true, "Rig Part 2: incoming model and its proven engine-created child must both be removed on rollback")

	-- A value the engine set on what the push brought in leaves with it, on the
	-- root (whose parent stays) as on a child.
	for at, name in { "ImportedRigProp", "DeputyHat", "Handle" } do
		session, nodes, ok, outcome = rollback(
			"tx-rig-prop-rollback-" .. at,
			{ "ImportedRigProp", "DeputyHat", "Handle" },
			"dbg-inc-handle",
			{ properties = { CollisionFidelity = { captured = true, value = "Default" } }, at = at },
			{}
		)
		assert(ok and outcome.state == "rolledBack" and session.rollbackFailed == nil, `Rig Part 2c: a value set on imported {name} must not hold the rollback: {outcome}`)
		assert(nodes[1].Parent == nil and nodes[1].destroyed == true, "Rig Part 2c: the imported model must be removed on rollback")
	end

	session, nodes, ok, outcome = rollback(
		"tx-rig-user-child",
		{ "ImportedRig2", "Handle2", "UserScript" },
		"dbg-user-child",
		{ structural = true, properties = {} },
		{}
	)
	assert(ok and outcome.state == "rolledBack", `D1: a user-created child under an incoming parent must not hold the rollback: {outcome}`)
	assert(nodes[1].destroyed and nodes[3].destroyed ~= true and nodes[3].Parent == live, "D1: it must stay, above the imported model")
end

do
	local w = world({
		fakes = WS,
		names = { "Name", "Transparency" },
		dataType = "Float32",
		clock = function()
			return 100
		end,
	})
	local tracker = track(w, { Workspace = true }, EDITING, EXPORTING)
	tracker.configurePropertyCandidates({
		Part = { "Name", "Transparency", "Attachment0" },
		Workspace = { "Name", "Gravity" },
	})
	relayed(w, tracker, "d2-g", WS, { "nativeAttributeRelay", "deferNativeTracking", "syncbackProperties" }, { "syncbackProperties" })
	local function detached(id: string, name: string, debugId: string, removed: { [string]: boolean }?): number
		tracker.beginChangeJournal(id, WS)
		tracker.beginNativeImportObservations(id, nil, {})
		local before = tracker.serviceGeneration("Workspace")
		w.roots.Workspace.DescendantAdded.fire(part(name, nil, debugId))
		tracker.finishNativeImportObservations(id, {}, removed, nil)
		local moved = tracker.serviceGeneration("Workspace") - before
		tracker.finishChangeJournal(id)
		return moved
	end
	assert(
		detached("tx-det-ok", "DetEngine", "dbg-det-eng-rem", { ["dbg-det-eng-rem"] = true }) == 0,
		"Detached DescendantAdded with engine-removed debugId must stay clean"
	)
	assert(
		detached("tx-det-bad", "DetUser", "dbg-det-user-unowned", nil) > 0,
		"Detached DescendantAdded not in created/engine sets must mark Workspace dirty"
	)
	tracker.stop()
end

-- The rows of an edit are found by their values where siblings of one name
-- stand in another order here than in the store, what stands below them in a
-- later request too, and all of them by their identities from then on. One
-- without a value of its own is what the others leave, and nothing is known of
-- those that several could be. Only their place tells those that are the same,
-- so none does where Studio may have them at another one.
for _, case in {
	{ count = 3, bare = { 1 }, missing = "4", unsure = "" },
	{ count = 40, bare = { 1 }, missing = "41", unsure = "" },
	{ count = 3, bare = { 1, 2 }, missing = "", unsure = "1 2 4" },
	{ count = 3, bare = { 1, 2 }, alike = true, missing = "4", unsure = "" },
	{ count = 3, bare = { 1, 2 }, alike = true, unplaced = true, missing = "", unsure = "1 2 4" },
	{ count = 3, bare = {}, unplaced = true, missing = "4", unsure = "" },
	{ count = 3, bare = {}, unplaced = true, moved = 1, missing = "", unsure = "1 4" },
	{ count = 3, bare = {}, unasked = true, missing = "", unsure = "1 2 3 4" },
} do
	local ws, twins, faces = root({}), {}, {}
	local count = case.count
	ws.IsDescendantOf = always
	for i = count, 1, -1 do
		twins[i] = fake({ Name = "Twin", ClassName = "Part", Parent = ws, CFrame = roblox.CFrame.new(if case.alike and i < 3 then 1 elseif case.moved == i then 9 else i, 0, 0), Transparency = 0 }, {
			IsDescendantOf = always,
			GetAttributes = function() return { Level = i, RBX_Own = 1 } end,
			GetAttribute = function(_, name) return if name == "Level" then i else nil end,
			GetChildren = function() return { faces[i] } end,
			FindFirstChild = function() return faces[i] end,
			FindFirstChildWhichIsA = noop,
		})
		faces[i] = fake({ Name = "Face", ClassName = "Decal", Parent = twins[i] }, { IsDescendantOf = always, FindFirstChildWhichIsA = noop })
		table.insert(ws.children, twins[i])
	end
	local w = world({ roots = { Workspace = ws }, isInstance = function(value)
		return type(value) == "table" and value.ClassName ~= nil
	end })
	local api = editorSync(w, { serializeValue = function(value) return value end })
	local function row(id: number, depth: number, extra: { [string]: any })
		local target: { [string]: any } = {
			service = "Workspace", lookUp = true, anchorOnly = true, settingsId = `{depth}-{id}`,
			pathSegments = { "Workspace", "Twin", if depth == 3 then "Face" else nil },
			pathOrdinals = { 1, id, if depth == 3 then 1 else nil },
			className = if depth == 3 then "Decal" else "Part",
		}
		for key, value in extra do
			target[key] = value
		end
		return target
	end
	local asked = {}
	for i = 1, count + 1 do
		local place = { CFrame = { _type = "CFrame", components = { i, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1 } } }
		local bare = table.find(case.bare, i) ~= nil
		asked[i] = row(i, 2, {
			ambiguousSiblings = true,
			edited = if bare then { "CFrame" } else nil,
			matchProperties = if case.unasked then nil elseif bare then {} else place,
			unplaced = case.unplaced,
			includeSelf = false, held = { "Transparency", "@Level", "@Other" },
		})
	end
	local answer = api.getMutationPackages({ targets = asked })
	assert(table.concat(answer.missing, " ") == case.missing, table.concat(answer.missing, " "))
	assert(table.concat(answer.unsure, " ") == case.unsure, table.concat(answer.unsure, " "))
	assert(#answer.held == count + 1 - #answer.missing - #answer.unsure)
	for _, held in answer.held do
		assert(held.values.Transparency == 0 and table.concat(held.none, " ") == "@Other")
		assert(case.alike or held.values["@Level"] == held.number)
	end
	if case.unsure ~= "" or case.alike then
		for i in twins do
			local stored = api.storedInstance("Workspace", `2-{i}`)
			assert((stored == nil) == (table.find(string.split(case.unsure, " "), tostring(i)) ~= nil), `Twin {i}`)
			assert(stored == nil or case.alike or stored == twins[i], `Twin {i} is another one`)
		end
		continue
	end
	assert(#api.getMutationPackages({ targets = { row(1, 3, { parentSettingsId = "2-1", includeSelf = true }) } }).missing == 0)
	for i, twin in twins do
		assert(api.storedInstance("Workspace", `2-{i}`) == twin, `Twin {i} is another one`)
	end
	assert(api.storedInstance("Workspace", "3-1") == faces[1])
	local all = api.getMutationPackages({ targets = { row(2, 2, { includeSelf = false, held = { "@" } }) } }).held[1]
	assert(all.values["@Level"] == 2 and all.values["@RBX_Own"] == nil and #all.none == 0)
	local renamed = row(1, 2, { includeSelf = false, held = { "Transparency" } })
	renamed.lookUp, renamed.pathSegments = nil, { "Workspace", "Own" }
	assert(#api.getMutationPackages({ targets = { renamed } }).missing == 1, "Studio has it by another name")
	assert(api.storedInstance("Workspace", "own", twins[2]) == twins[2])
	local call = transaction(api, "tx-look-up", nil, true)
	local edit = change("Twin", "Part", { Transparency = 0.5 })
	edit.settingsId = "2-1"
	assert(call("applyChanges", { services = { "Workspace" }, propertyChanges = { edit } }).ok)
	assert(near(twins[1].Transparency, 0.5) and twins[count].Transparency == 0)
	assert(call("commitTransaction").ok)
end

-- Parts joined to a pushed part move along in Studio without an event. The push
-- says which, a part with a place of its own takes that alone, and a rollback
-- puts all of them back.
for _, route in { "rows", "columns" } do
	for _, case in {
		{ push = { Seat = 10 }, ends = { Seat = 10, Back = 10, Rest = 10, Lamp = 0 }, along = 3 },
		{ push = { Seat = 10, Back = 20 }, ends = { Seat = 10, Back = 20, Rest = 10, Lamp = 0 }, along = 3 },
		{ push = { Lamp = 5 }, ends = { Seat = 0, Back = 0, Rest = 0, Lamp = 5 } },
	} do
		local names = { "Seat", "Back", "Rest", "Lamp" }
		local ws, parts = root({}), {}
		ws.IsDescendantOf = always
		local function start(name: string)
			return roblox.CFrame.new(0, 0, table.find(names, name) :: number) * roblox.CFrame.Angles(1, 0, 0)
		end
		for i, name in names do
			parts[name] = fake({ Name = name, ClassName = "Part", Parent = ws, CFrame = start(name) }, {
				IsDescendantOf = always,
				GetAttributes = empty,
				GetConnectedParts = function(part)
					return if name == "Lamp" then { part } else { parts.Seat, parts.Back, parts.Rest }
				end,
			}, function(props, key, value)
				if key == "CFrame" then
					local shift = value * props.CFrame:Inverse()
					for _, part in parts[name]:GetConnectedParts() do
						if part ~= parts[name] then
							part.moved = shift * part.CFrame
						end
					end
					props.CFrame = value
				elseif key == "moved" then
					props.CFrame = value
				elseif key == "Position" then
					props.CFrame = props.CFrame.Rotation + value
				else
					error(`{key} written although only the place differs`)
				end
			end)
			ws.children[i] = parts[name]
		end
		local rows, values, changes = {}, {}, {}
		for i, name in names do
			if case.push[name] then
				local target = start(name) + roblox.Vector3.new(case.push[name], 0, 0)
				table.insert(rows, i)
				table.insert(values, { target:GetComponents() })
				table.insert(changes, change(name, "Part", { CFrame = target }))
			end
		end
		local byRows = route == "rows"
		local api = sync({ workspace = ws }).api
		local asked = {}
		for i, target in { { "Seat", "Part" }, { "Gone", "Part" }, { "Rest", "Part" }, { "Rest", "Folder" } } do
			asked[i] = { service = "Workspace", pathSegments = { "Workspace", target[1] }, pathOrdinals = { 1, 1 }, className = target[2] }
		end
		assert(table.concat(api.getMutationPackages({ targets = asked }).missing, " ") == "2 4")
		local call = transaction(api, `tx-follow-{route}`, nil, byRows, if byRows then changes else nil)
		local result = if byRows
			then call("applyChanges", { services = WS, propertyChanges = changes })
			else bulk(call, tree({ "Seat", "Part", "Back", "Rest", "Lamp" }, { { 0, 1, 0, 1 }, { 0, 1, 2, 1 }, { 0, 1, 3, 1 }, { 0, 1, 4, 1 } }), {
				column("CFrame", "cframe", rows, values),
			})
		assert(result.ok, result.error)
		assert(result.followers == case.along, `{route}: watched {result.followers}`)
		for name, x in case.ends do
			local moved = parts[name].CFrame.Position - start(name).Position
			assert((moved - roblox.Vector3.new(x, 0, 0)).Magnitude < 1e-4, `{route}: {name} moved by {moved}`)
		end
		if case.along then
			local state = call("getTransactionState", { followers = 1 })
			assert(#state.followers == 3 and state.nextFollower == nil)
			for _, row in state.followers do
				local name = row.pathSegments[2]
				assert(row.className == "Part" and row.after.CFrame == parts[name].CFrame and row.before.CFrame == start(name))
			end
		end
		assert(call("rollbackTransaction").state == "rolledBack")
		for name in case.ends do
			local off = parts[name].CFrame.Position - start(name).Position
			assert(off.Magnitude < 1e-4, `{route}: {name} stays {off} off after the rollback`)
		end
	end
end

-- Studio moves all that a joint holds when one of its parts is placed, and when
-- the joint gets a new offset, be the root anchored or not, and fits the joints
-- of one placed by its Position. Which side of a joint comes over as it gets its
-- part again is up to their masses. What a joint let go of is a rounding off.
-- Whatever a push changes of a rig, its parts and joints end as the push gives
-- them and the others stay; a rollback puts all of them back.
do
	local place = roblox.CFrame.new
	local turned = roblox.CFrame.Angles(0, 1, 0)
	local STARTS = { Root = place(0, 9, 0), Torso = place(0, 9, 5), Arm = place(0, 9, 8), Free = place(7, 9, 0), Hand = place(1, 9, 9) }
	local NAMES = { "Root", "Torso", "Arm", "Free", "Waist", "Shoulder", "Hand", "Grip" }
	local HOLDS = { Waist = { "Root", "Torso" }, Shoulder = { "Torso", "Arm" }, Grip = { "Arm", "Hand" } }
	local TREE = { "Root", "Part", "Torso", "Arm", "Free", "Waist", "Motor6D", "Shoulder", "Hand", "Weld", "Grip" }
	local NODES = {
		{ 0, 1, 0, 1 }, { 0, 1, 2, 1 }, { 0, 1, 3, 1 }, { 0, 1, 4, 1 }, { 0, 1, 5, 6 }, { 0, 1, 7, 6 }, { 0, 1, 8, 1 }, { 0, 1, 10, 9 },
	}
	local function between(one: any, other: any)
		return one:Inverse() * other
	end
	local function rig(route: string, id: string, begins: { any }?, hasRows: boolean)
		local parts, joints, fastened = {}, {}, 0
		local function joined(from: any, without: any): { any }
			local found, at = { from }, 1
			while found[at] do
				for _, joint in joints do
					local one, other = joint.Part0, joint.Part1
					if joint ~= without and joint.Enabled and one and other and (one == found[at] or other == found[at]) then
						local next = if one == found[at] then other else one
						if not table.find(found, next) then
							table.insert(found, next)
						end
					end
				end
				at += 1
			end
			return found
		end
		local ws = root({})
		ws.IsDescendantOf = always
		local methods = { IsDescendantOf = always, GetAttributes = empty, GetTags = empty }
		for name, start in STARTS do
			local own = table.clone(methods)
			own.GetConnectedParts = function(part) return joined(part) end
			own.GetJoints = function(part)
				local held = {}
				for _, joint in joints do
					if joint.Part0 == part or joint.Part1 == part then table.insert(held, joint) end
				end
				return held
			end
			parts[name] = fake({ Name = name, ClassName = "Part", Parent = ws, Anchored = name == "Root", CFrame = start }, own, function(props, key, value)
				if key == "CFrame" then
					local shift = value * props.CFrame:Inverse()
					for _, part in joined(parts[name]) do part.moved = shift * part.CFrame end
				elseif key == "moved" then
					props.CFrame = value
				elseif key == "Position" then
					props.CFrame = props.CFrame.Rotation + value
					for _, joint in parts[name]:GetJoints() do
						local one, other = joint.Part0, joint.Part1
						if one == parts[name] and other then
							joint.fitted = { "C0", between(props.CFrame, other.CFrame * joint.C1) }
						elseif one and other then
							joint.fitted = { "C1", between(props.CFrame, one.CFrame * joint.C0) }
						end
					end
				else
					error(`{key} of a part is written`)
				end
			end)
		end
		for name, held in HOLDS do
			joints[name] = fake({
				Name = name, ClassName = if name == "Grip" then "Weld" else "Motor6D", Parent = ws, Enabled = true, C0 = between(STARTS[held[1]], STARTS[held[2]]),
				C1 = place(), Part0 = parts[held[1]], Part1 = parts[held[2]],
			}, methods, function(props, key, value)
				if key == "fitted" then
					props[value[1]] = value[2]
					return
				end
				local one, other = props.Part0, props.Part1
				props[key] = value
				if key == "Part1" and value == nil and other ~= nil then
					for _, part in joined(other) do part.moved = part.CFrame + roblox.Vector3.new(0, 4e-6, 0) end
				end
				one, other = props.Part0, props.Part1
				if not props.Enabled or one == nil or other == nil then return end
				local from, to = other, one.CFrame * props.C0 * props.C1:Inverse()
				local loose = joined(other, joints[name])
				fastened += if key == "Part1" then 1 else 0
				if table.find(loose, parts.Root) or key == "Part1" and fastened % 2 == 1 then
					from, to = one, other.CFrame * props.C1 * props.C0:Inverse()
					loose = joined(one, joints[name])
				end
				local shift = to * from.CFrame:Inverse()
				for _, part in loose do part.moved = shift * part.CFrame end
				if key == "C0" then
					for _, part in joined(one) do part.moved = part.CFrame + roblox.Vector3.new(1, 0, 0) end
				end
			end)
		end
		for i, name in NAMES do ws.children[i] = parts[name] or joints[name] end
		local api = sync({ workspace = ws, isInstance = function(value)
			return type(value) == "table" and value.ClassName ~= nil
		end }).api
		local call = transaction(api, `tx-rig-{route}-{id}`, nil, not hasRows or route == "rows", begins)
		return parts, joints, call
	end
	local function holds(part: string)
		return { _type = "Ref", pathSegments = { "Workspace", part }, pathOrdinals = { 1, 1 } }
	end
	local away, back = place(3, 2, 9), place(-4, 9, 1) * turned
	local folded = STARTS.Root * turned * place(0, 0, 5)
	local cases = {
		{ name = "two turned motors", ends = { Torso = folded, Arm = folded * turned * place(0, 0, 3) },
			joints = { Waist = { C0 = turned * place(0, 0, 5) }, Shoulder = { C0 = turned * place(0, 0, 3) } } },
		{ name = "a turned motor", ends = { Torso = STARTS.Root * turned * place(0, 0, 5), Arm = STARTS.Root * turned * place(0, 0, 8) },
			joints = { Waist = { C0 = turned * place(0, 0, 5) } } },
		{ name = "a moved root and a turned motor", ends = { Root = away, Torso = STARTS.Torso }, leaves = { "Torso" },
			joints = { Waist = { C0 = between(away, STARTS.Torso) } } },
		{ name = "a motor that holds another part", ends = { Arm = back },
			joints = { Shoulder = { Part1 = "Free", C0 = between(STARTS.Torso, STARTS.Free) } } },
		{ name = "a motor turned off", ends = { Torso = back, Arm = back * place(0, 0, 3) }, joints = { Waist = { Enabled = false } } },
	}
	for _, route in { "rows", "columns", "columns, then rows", "rows, then columns", "columns in two requests" } do
		for index = 1, 2 * #cases do
			local case, isCommitted = cases[math.ceil(index / 2)], index % 2 == 0
			local where = `{route}, {case.name}`
			local placed, jointRows, columns, told = {}, {}, {}, {}
			local byColumns = route == "columns" or route == "columns in two requests"
			case.ends.Hand = if case.ends.Arm then case.ends.Arm * between(STARTS.Arm, STARTS.Hand) else nil
			for i, name in NAMES do
				if case.ends[name] and not table.find(case.leaves or {}, name) then
					table.insert(placed, { i, name })
				end
			end
			local rows, values = {}, {}
			for _, one in placed do
				table.insert(rows, one[1])
				table.insert(values, { case.ends[one[2]]:GetComponents() })
			end
			if byColumns then
				table.insert(columns, column("CFrame", "cframe", rows, values))
			end
			for name, held in case.joints do
				local properties = {}
				for property, value in held do properties[property] = if property == "Part1" then holds(value) else value end
				if route == "rows" or held.Part1 then
					table.insert(jointRows, change(name, "Motor6D", properties))
				else
					if held.C0 then
						table.insert(columns, column("C0", "cframe", { table.find(NAMES, name) :: number }, { { held.C0:GetComponents() } }))
					else
						table.insert(columns, column("Enabled", "bool", { table.find(NAMES, name) :: number }, { held.Enabled }))
					end
					-- The push tells of these where something else places the parts.
					if route ~= "columns" then
						local joint: any = change(name, "Motor6D", {})
						joint.resetProperties = { "Part1" }
						table.insert(told, joint)
					end
				end
			end
			local changes = {}
			if not byColumns then
				for _, one in placed do table.insert(changes, change(one[2], "Part", { CFrame = case.ends[one[2]] })) end
			end
			table.move(jointRows, 1, #jointRows, #changes + 1, changes)
			table.move(changes, 1, #changes, #told + 1, told)
			local parts, joints, call = rig(route, `{case.name}-{index}`, told, true)
			local function off(): string
				for name, start in STARTS do
					local wanted = case.ends[name] or start
					if (parts[name].CFrame.Position - wanted.Position).Magnitude > 1e-4
						or (parts[name].CFrame.LookVector - wanted.LookVector).Magnitude > 1e-4 then
						return `{name} stands at {parts[name].CFrame}, not {wanted}`
					end
				end
				for name, held in HOLDS do
					local given = if case.joints[name] then case.joints[name].C0 else between(STARTS[held[1]], STARTS[held[2]])
					local joint = joints[name]
					if given and (joint.C0.Position - given.Position).Magnitude + (joint.C0.LookVector - given.LookVector).Magnitude > 1e-4
						or joint.C1.Position.Magnitude + (joint.C1.LookVector - place().LookVector).Magnitude > 1e-4 then
						return `{name} has the offsets {joint.C0} and {joint.C1}`
					end
				end
				return ""
			end
			local function send(isRows: boolean)
				if isRows and #changes > 0 then
					local result = call("applyChanges", { services = WS, propertyChanges = changes })
					assert(result.ok, `{where}: {result.error}`)
				end
				local requests = if isRows or #columns == 0 then {} else { columns }
				if route == "columns in two requests" and #requests > 0 then
					requests = { { table.remove(columns, 1) }, columns }
				end
				for _, request in requests do
					local result = if #request > 0 then bulk(call, tree(TREE, NODES), request) else { ok = true }
					assert(result.ok, `{where}: {result.error}`)
				end
			end
			send(route == "rows, then columns")
			send(route ~= "rows, then columns")
			assert(off() == "", `{where}: {off()}`)
			if isCommitted then
				assert(call("commitTransaction").ok, where)
				assert(off() == "", `{where}, committed: {off()}`)
				for name, held in case.joints do
					assert(joints[name].Part1 == parts[held.Part1 or if name == "Waist" then "Torso" else "Arm"], `{where}: {name} holds {joints[name].Part1}`)
				end
				continue
			end
			assert(call("rollbackTransaction").state == "rolledBack")
			case = { ends = {}, joints = {} }
			assert(off() == "", `{where}, rolled back: {off()}`)
			assert(joints.Waist.Part1 == parts.Torso and joints.Shoulder.Part1 == parts.Arm and joints.Waist.Enabled, where)
		end
	end
	-- One that the push takes out after the columns holds nothing while they
	-- place its parts, and one whose row never came is fastened at the commit.
	local gone = change("Waist", "Motor6D", {})
	gone.resetProperties = { "Part1" }
	local parts, joints, call = rig("columns", "gone", { gone }, true)
	assert(bulk(call, tree(TREE, NODES), { column("CFrame", "cframe", { 2 }, { { back:GetComponents() } }) }).ok)
	assert(parts.Root.CFrame == STARTS.Root and joints.Waist.Part1 == nil and joints.Shoulder.Part1 == parts.Arm)
	assert((parts.Arm.CFrame.Position - (back * place(0, 0, 3)).Position).Magnitude < 1e-4, "what the part itself holds goes along")
	assert(call("commitTransaction").ok)
	assert(joints.Waist.Part1 == parts.Torso)
end

-- A part joined to others is turned and then moved, and Studio tells of it after
-- each, as it does of the Seat, the root of the two, when the Back takes it
-- along. None is an edit of somebody else: the push goes through, and
-- its rollback leaves the parts where they were.
for _, case in {
	{ ending = "commitTransaction", push = { "Seat", "Back" } }, { ending = "rollbackTransaction", push = { "Seat" } },
	{ ending = "commitTransaction", push = { "Back", "Seat" } }, { ending = "rollbackTransaction", push = { "Back" }, staysJoined = true },
} do
	local w = world({ fakes = WS, names = { "CFrame" }, dataType = "CFrame" })
	local ws = w.roots.Workspace
	local starts, ends, parts, isPushed = {}, {}, {}, true
	for i, name in { "Seat", "Back" } do
		starts[name] = roblox.CFrame.new(0, 0, i)
		ends[name] = roblox.CFrame.new(3, 0, i) * roblox.CFrame.Angles(0, 1, 0)
		local methods: any = tracked(`dbg-{name}`)
		methods.Changed = nil
		methods.GetConnectedParts = function() return { parts.Seat, parts.Back } end
		parts[name] = fake({ Name = name, ClassName = "Part", Parent = ws, Archivable = true, CFrame = starts[name], AssemblyRootPart = parts.Seat }, methods, function(props, key, value)
			if key == "moved" then
				props.CFrame = value
				if name == "Seat" then
					w.itemChanged.fire(parts.Seat, "CFrame")
				end
				return
			elseif key == "Position" then
				value = props.CFrame.Rotation + value
			elseif key == "Orientation" then
				value = roblox.CFrame.Angles(0, math.rad(value.Y), 0) + props.CFrame.Position
			elseif isPushed then
				local other = parts[if name == "Seat" then "Back" else "Seat"]
				other.moved = value * props.CFrame:Inverse() * other.CFrame
			end
			props.CFrame = value
			w.itemChanged.fire(parts[name], "CFrame")
		end)
		ws.children[i] = parts[name]
	end
	local tracker = track(w, { Workspace = true }, EDITING)
	relayed(w, tracker, "placed-guard", WS, LAZY_RELAY, { "lazyTracking" })
	local overrides: { [string]: any } = { studioChangeGeneration = tracker.editGeneration }
	for name, of in {
		beginStudioChangeJournal = "beginChangeJournal", drainStudioChangeJournal = "drainChangeJournal", finishStudioChangeJournal = "finishChangeJournal",
		expectPropertyEvent = "expectPropertyEvent", cancelExpectedEvent = "cancelExpectedEvent", noteWriting = "noteWriting",
		beginStudioChangeSuppression = "beginSuppress", endStudioChangeSuppression = "endSuppress",
	} do
		overrides[name] = tracker[of]
	end
	local later = {}
	w.env.task.defer = function(fn) table.insert(later, fn) end
	local changes = {}
	for _, name in case.push do table.insert(changes, change(name, "Part", { CFrame = ends[name] })) end
	local call = transaction(editorSync(w, overrides), `tx-placed-{case.ending}`, nil, true, changes)
	local function send(method: string, payload: any?)
		tracker.beginSuppress()
		local result = call(method, payload)
		tracker.endSuppress()
		assert(result.ok or result.state == "rolledBack", result.error)
	end
	send("applyChanges", { services = WS, propertyChanges = changes })
	isPushed = case.staysJoined
	send(case.ending)
	for name, part in parts do
		local wanted = if case.ending == "commitTransaction" then ends[name] else starts[name]
		assert((part.CFrame.Position - wanted.Position).Magnitude < 1e-4 and (part.CFrame.LookVector - wanted.LookVector).Magnitude < 1e-4,
			`{case.ending} of {table.concat(case.push, " ")}: {name} stands at {part.CFrame}, not {wanted}`)
	end
end

-- Studio changes the MeshType with a MeshId. The push says so unless it gives
-- both, and a rollback puts both back.
for _, case in {
	{ push = { MeshId = "leg" }, ends = "FileMesh", beside = "MeshType" },
	{ push = { MeshId = "leg", MeshType = "Brick" }, ends = "Brick", beside = "MeshType" },
	{ push = { MeshId = "leg", MeshType = "Head" }, ends = "Head" },
} do
	local ws = root({})
	ws.IsDescendantOf = always
	local mesh = fake({ Name = "Mesh", ClassName = "SpecialMesh", Parent = ws, MeshId = "", MeshType = "Head" }, {
		IsDescendantOf = always,
		GetAttributes = empty,
	}, function(props, key, value)
		props[key] = value
		if key == "MeshId" then
			props.MeshType = "FileMesh"
		end
	end)
	ws.children[1] = mesh
	local changes = { change("Mesh", "SpecialMesh", case.push) }
	local call = transaction(sync({ workspace = ws }).api, "tx-beside", nil, true, changes)
	local result = call("applyChanges", { services = WS, propertyChanges = changes })
	assert(result.ok, result.error)
	assert(mesh.MeshId == "leg" and mesh.MeshType == case.ends, `MeshType is {mesh.MeshType}`)
	local row = call("getTransactionState", { followers = 1 }).followers[1]
	assert((if row then table.concat(row.beside) else nil) == case.beside)
	assert(row == nil or row.before.MeshType == "Head" and row.after.MeshType == case.ends)
	assert(call("rollbackTransaction").state == "rolledBack")
	assert(mesh.MeshId == "" and mesh.MeshType == "Head", `the rollback leaves {mesh.MeshId} {mesh.MeshType}`)
end

-- Studio takes a LineDirection only next to the RelativeTo of the world, no
-- Health above the MaxHealth and no Value below the MinValue. A push and its
-- rollback give all of them all the same.
for _, route in { "rows", "columns" } do
	local ws = root({})
	ws.IsDescendantOf = always
	local relative = roblox.Enum.ActuatorRelativeTo
	local methods = { IsDescendantOf = always, GetAttributes = empty }
	local line = fake({ Name = "Line", ClassName = "LinearVelocity", Parent = ws, LineDirection = "x", RelativeTo = relative.Attachment0 }, methods,
		function(props, key, value)
			props[key] = if key ~= "LineDirection" or props.RelativeTo == relative.World then value else props[key]
		end)
	local humanoid = fake({ Name = "Humanoid", ClassName = "Humanoid", Parent = ws, Health = 100, MaxHealth = 100 }, methods,
		function(props, key, value)
			props[key] = if key == "Health" then math.min(value, props.MaxHealth) else value
			props.Health = math.min(props.Health, props.MaxHealth)
		end)
	local bound = fake({ Name = "Bound", ClassName = "IntConstrainedValue", Parent = ws, MinValue = 0, Value = 0 }, methods,
		function(props, key, value)
			props[key] = if key == "Value" then math.max(value, props.MinValue) else value
		end)
	ws.children[1], ws.children[2], ws.children[3] = line, humanoid, bound
	local api = sync({ workspace = ws }).api
	for _, case in { { push = { Health = 500, MaxHealth = 500 }, ends = 500 }, { push = { MaxHealth = 50 }, ends = 50, beside = "Health" } } do
		local where = `{route}, {case.ends}`
		local changes = { change("Line", "LinearVelocity", { LineDirection = "y" }), change("Humanoid", "Humanoid", case.push),
			change("Bound", "IntConstrainedValue", { MinValue = 1, Value = 2 }) }
		local byRows = route == "rows"
		local call = transaction(api, `tx-bounds-{where}`, nil, byRows, if byRows then changes else nil)
		local columns = { column("MaxHealth", "f32_const", { 2 }, case.push.MaxHealth), column("LineDirection", "indexed", { 1 }, "y"),
			column("MinValue", "f32_const", { 3 }, 1), column("Value", "f32_const", { 3 }, 2) }
		if case.push.Health then
			table.insert(columns, 2, column("Health", "f32_const", { 2 }, case.push.Health))
		end
		local result = if byRows
			then call("applyChanges", { services = WS, propertyChanges = changes })
			else bulk(call, tree({ "Line", "LinearVelocity", "Humanoid", "Bound", "IntConstrainedValue" },
				{ { 0, 1, 0, 1 }, { 0, 1, 2, 2 }, { 0, 1, 3, 4 } }), columns)
		assert(result.ok, result.error)
		assert(line.LineDirection == "y" and line.RelativeTo == relative.Attachment0, where)
		assert(humanoid.Health == case.ends and humanoid.MaxHealth == case.ends, where)
		assert(bound.MinValue == 1 and bound.Value == 2, where)
		local row = call("getTransactionState", { followers = 1 }).followers[1]
		assert((if row then table.concat(row.beside) else nil) == case.beside, where)
		assert(row == nil or row.before.Health == 100 and row.after.Health == 50, where)
		assert(call("rollbackTransaction").state == "rolledBack")
		assert(line.LineDirection == "x" and line.RelativeTo == relative.Attachment0, where)
		assert(humanoid.Health == 100 and humanoid.MaxHealth == 100, where)
		assert(bound.MinValue == 0 and bound.Value == 0, `{where}: the rollback leaves {bound.MinValue} {bound.Value}`)
	end
end

print("Bulk plain-property workloads: tree ordinals, binary columns, cache reuse, rollback, ItemChanged fast path, PackageLink guard and review regressions passed")
