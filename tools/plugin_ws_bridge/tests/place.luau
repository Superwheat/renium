-- A place without a Studio, for tests that run whole modules of the plugin.
-- Lune gives an instance as another value each time, and the plugin looks them
-- up in tables by what they are, so these are instances of their own.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local CLASSES = {
	Folder = {}, Configuration = {}, WorldModel = {}, PackageLink = { values = { PackageId = "", VersionNumber = 0, AutoUpdate = false } }, Camera = { values = { FieldOfView = 70 } }, Terrain = { is = { "BasePart" } },
	IntValue = { is = { "ValueBase" }, values = { Value = 0 } },
	NumberValue = { is = { "ValueBase" }, values = { Value = 0 } },
	BoolValue = { is = { "ValueBase" }, values = { Value = false } },
	StringValue = { is = { "ValueBase" }, values = { Value = "" } },
	ObjectValue = { is = { "ValueBase" }, values = {}, references = { "Value" } },
	Part = { is = { "BasePart", "PVInstance" }, values = { Anchored = false, Transparency = 0, Size = roblox.Vector3.one, CFrame = roblox.CFrame.new() } },
	Model = { is = { "PVInstance" }, values = { WorldPivot = roblox.CFrame.new() }, references = { "PrimaryPart" } },
	Script = { is = { "BaseScript", "LuaSourceContainer" }, values = { Source = "", Disabled = false } },
	ModuleScript = { is = { "LuaSourceContainer" }, values = { Source = "" } },
	ParticleEmitter = { values = { Lifetime = roblox.NumberRange.new(5) } },
}

-- One thread of the place: what it starts runs at once, and what it waits for
-- comes as the time of the place goes by.
local own = setmetatable({}, { __mode = "k" })
local function start(call, ...)
	local thread = if type(call) == "thread" then call else coroutine.create(call)
	own[thread] = true
	local ok, err = coroutine.resume(thread, ...)
	if not ok then error(debug.traceback(thread, tostring(err)), 0) end
	return thread
end

local function signal()
	local calls = {}
	local made = {}
	function made.Connect(_, call)
		local connection = { Connected = true }
		function connection.Disconnect()
			connection.Connected = false
			local index = table.find(calls, connection)
			if index then table.remove(calls, index) end
		end
		connection.call = call
		table.insert(calls, connection)
		return connection
	end
	function made.Once(self, call)
		local connection
		connection = self:Connect(function(...)
			connection:Disconnect()
			call(...)
		end)
		return connection
	end
	function made.Wait(self)
		local thread = coroutine.running()
		self:Once(function(...) start(thread, ...) end)
		return coroutine.yield()
	end
	function made.Fire(_, ...)
		for _, connection in table.clone(calls) do
			if connection.Connected then start(connection.call, ...) end
		end
	end
	function made.Count() return #calls end
	return made
end

local SIGNALS = { Changed = true, AttributeChanged = true, AncestryChanged = true, DescendantAdded = true, DescendantRemoving = true, ChildAdded = true, ChildRemoved = true, Destroying = true, ItemChanged = true }

local module = { start = start, signal = signal }

function module.new(services: { string }, given: { [string]: any }?)
	local place = { clock = 0, modules = {}, count = 0, frames = 0, timers = {} }
	place.start = start
	function place.after(seconds: number, call, ...)
		local thread = if type(call) == "thread" then call else coroutine.create(call)
		place.order = (place.order or 0) + 1
		table.insert(place.timers, { at = place.clock + seconds, order = place.order, call = thread, given = table.pack(...), thread = thread })
		return thread
	end
	-- Lets that much time go by, with what was to happen in it.
	function place.pass(seconds: number)
		local till = place.clock + seconds
		while true do
			table.sort(place.timers, function(a, b) return if a.at == b.at then a.order < b.order else a.at < b.at end)
			local timer = place.timers[1]
			if timer == nil or timer.at > till then break end
			table.remove(place.timers, 1)
			place.clock = math.max(place.clock, timer.at)
			start(timer.call, table.unpack(timer.given, 1, timer.given.n))
		end
		place.clock = till
	end
	local methods = {}
	-- What Studio's own undo takes back since Renium began its recording.
	local done = nil
	function place.record() done = {} end
	local function note(undo) if done then table.insert(done, undo) end end
	local function new(className, parent)
		local class = CLASSES[className] or place.services and place.services[className] or error(`{className} cannot be created`)
		place.count += 1
		local state = { ClassName = className, Name = className, Archivable = true, children = {}, attributes = {}, tags = {}, signals = {}, id = place.count }
		for name, value in class.values or {} do state[name] = value end
		local nameless = { Parent = true }
		for _, name in class.references or {} do nameless[name] = true end
		local instance = setmetatable({}, {
			__index = function(self, name)
				if methods[name] then return methods[name] end
				if name == "state" then return state end
				if SIGNALS[name] then return methods.signal(self, name) end
				if state[name] ~= nil or nameless[name] then return state[name] end
				return self:FindFirstChild(name) or error(`{name} is not a valid member of {className} "{state.Name}"`)
			end,
			__newindex = function(self, name, value)
				if state[name] == nil and not nameless[name] then error(`{name} is not a valid member of {className} "{state.Name}"`) end
				if place.onWrite then value = place.onWrite(self, name, value) end
				local before = state[name]
				note(function() rawset(state, "destroyed", nil) self[name] = before end)
				if name == "Parent" then
					if state.destroyed and value then error("The Parent property is locked") end
					if value == before then return end
					local moving = { self, table.unpack(self:GetDescendants()) }
					local function tell(above, kind)
						while above ~= nil do
							for _, instance in if above.state.signals[kind] then moving else {} do above[kind]:Fire(instance) end
							above = above.Parent
						end
					end
					if before then
						tell(before, "DescendantRemoving")
						table.remove(before.state.children, table.find(before.state.children, self))
					end
					state.Parent = value
					if value then
						table.insert(value.state.children, self)
						tell(value, "DescendantAdded")
					end
					for _, instance in moving do
						if instance.state.signals.AncestryChanged then instance.AncestryChanged:Fire(self, value) end
					end
					place.tell(self, name)
					return
				end
				state[name] = value
				if value ~= before then place.tell(self, name) end
			end,
			__tostring = function() return state.Name end,
		})
		if parent then instance.Parent = parent end
		return instance
	end
	place.new = new
	-- Who watches an instance, or the whole game, hears of each value.
	function place.tell(instance, name)
		local heard = instance.state.signals
		if place.game == nil then return end
		if place.game.state.signals.ItemChanged then place.game.ItemChanged:Fire(instance, name) end
		if heard[name .. "="] then heard[name .. "="]:Fire() end
		if heard.Changed then
			if not instance:IsA("ValueBase") then heard.Changed:Fire(name) elseif name == "Value" then heard.Changed:Fire(instance.Value) end
		end
	end
	function methods.signal(self, name)
		local signals = self.state.signals
		if signals[name] == nil then signals[name] = signal() end
		return signals[name]
	end
	function methods.GetPropertyChangedSignal(self, name) return methods.signal(self, name .. "=") end
	function methods.GetAttributeChangedSignal(self, name) return methods.signal(self, "@" .. name) end

	function methods.GetChildren(self) return table.clone(self.state.children) end
	function methods.GetDescendants(self)
		local all = {}
		local function add(instance)
			for _, child in instance.state.children do
				table.insert(all, child)
				add(child)
			end
		end
		add(self)
		return all
	end
	function methods.QueryDescendants(self, selector)
		local found = {}
		for _, instance in self:GetDescendants() do
			for _, className in string.split(selector, ", ") do
				if instance:IsA(className) then
					table.insert(found, instance)
					break
				end
			end
		end
		return found
	end
	function methods.FindFirstChild(self, name, recursive)
		for _, child in if recursive then self:GetDescendants() else self.state.children do
			if child.Name == name then return child end
		end
		return nil
	end
	function methods.FindFirstChildWhichIsA(self, className, recursive)
		for _, child in if recursive then self:GetDescendants() else self.state.children do
			if child:IsA(className) then return child end
		end
		return nil
	end
	methods.FindFirstChildOfClass = methods.FindFirstChildWhichIsA
	function methods.IsA(self, className)
		local class = CLASSES[self.ClassName]
		return className == "Instance" or self.ClassName == className or class ~= nil and table.find(class.is or {}, className) ~= nil
	end
	function methods.IsDescendantOf(self, above)
		local at = self.Parent
		while at ~= nil and at ~= above do at = at.Parent end
		return at ~= nil
	end
	function methods.IsAncestorOf(self, below) return below:IsDescendantOf(self) end
	function methods.GetFullName(self)
		return if self.Parent and self.Parent.Parent then `{self.Parent:GetFullName()}.{self.Name}` else self.Name
	end
	function methods.GetDebugId(self) return `0_{self.state.id}` end
	function methods.Destroy(self)
		self.Parent = nil
		self.state.destroyed = true
		for _, child in self:GetChildren() do child:Destroy() end
	end
	function methods.Clone(self)
		local copy = new(self.ClassName)
		for name, value in self.state do
			if name ~= "children" and name ~= "Parent" and name ~= "id" then
				copy.state[name] = if type(value) == "table" and getmetatable(value) == nil then table.clone(value) else value
			end
		end
		for _, child in self.state.children do
			if child.Archivable then child:Clone().Parent = copy end
		end
		return copy
	end
	function methods.GetAttribute(self, name) return self.state.attributes[name] end
	function methods.GetAttributes(self) return table.clone(self.state.attributes) end
	function methods.SetAttribute(self, name, value)
		local before = self.state.attributes[name]
		note(function() self:SetAttribute(name, before) end)
		self.state.attributes[name] = value
		if value ~= before then
			if self.state.signals.AttributeChanged then self.AttributeChanged:Fire(name) end
			if self.state.signals["@" .. name] then self.state.signals["@" .. name]:Fire() end
		end
	end
	function methods.AddTag(self, tag)
		if self:HasTag(tag) then return end
		note(function() self:RemoveTag(tag) end)
		table.insert(self.state.tags, tag)
		place.tagged("Added", tag, self)
	end
	function methods.RemoveTag(self, tag)
		if not self:HasTag(tag) then return end
		note(function() self:AddTag(tag) end)
		table.remove(self.state.tags, table.find(self.state.tags, tag))
		place.tagged("Removed", tag, self)
	end
	function methods.HasTag(self, tag) return table.find(self.state.tags, tag) ~= nil end
	function methods.GetTags(self) return table.clone(self.state.tags) end
	function methods.GetJoints() return {} end
	function methods.GetConnectedParts(self) return { self } end
	function methods.GetPivot(self) return self.WorldPivot or self.CFrame end
	function methods.GetScale(self) return self.state.scale or 1 end
	function methods.ScaleTo(self, scale)
		local by, about = scale / self:GetScale(), self:GetPivot().Position
		self.state.scale = scale
		for _, part in self:GetDescendants() do
			if part:IsA("BasePart") then
				part.Size *= by
				part.CFrame = part.CFrame.Rotation + about + (part.CFrame.Position - about) * by
			end
		end
	end

	place.services = { DataModel = {}, Workspace = { references = { "CurrentCamera" } } }
	local provided = given or {}
	for _, name in services do place.services[name] = place.services[name] or {} end
	local game = new("DataModel")
	game.Name = "Game"
	place.game = game
	place.services.CoreGui = {}
	for _, name in services do new(name, game) end
	new("CoreGui", game)
	if not game:FindFirstChild("Workspace") then new("Workspace", game) end
	local selection = {}
	local tagSignals = { Added = {}, Removed = {}, TagAdded = signal(), TagRemoved = signal() }
	local function tagSignal(kind, tag)
		tagSignals[kind][tag] = tagSignals[kind][tag] or signal()
		return tagSignals[kind][tag]
	end
	local function all(tag)
		local found = {}
		for _, instance in game:GetDescendants() do
			if tag == nil or instance:HasTag(tag) then table.insert(found, instance) end
		end
		return found
	end
	function place.tagged(kind, tag, instance)
		if kind == "Added" and #all(tag) == 1 then tagSignals.TagAdded:Fire(tag) end
		tagSignal(kind, tag):Fire(instance)
	end
	local ownServices = {
		CollectionService = {
			GetTags = function(_, instance) return instance:GetTags() end,
			HasTag = function(_, instance, tag) return instance:HasTag(tag) end,
			AddTag = function(_, instance, tag) instance:AddTag(tag) end,
			RemoveTag = function(_, instance, tag) instance:RemoveTag(tag) end,
			GetTagged = function(_, tag) return all(tag) end,
			GetAllTags = function()
				local tags = {}
				for _, instance in all() do
					for _, tag in instance:GetTags() do
						if not table.find(tags, tag) then table.insert(tags, tag) end
					end
				end
				return tags
			end,
			GetInstanceAddedSignal = function(_, tag) return tagSignal("Added", tag) end,
			GetInstanceRemovedSignal = function(_, tag) return tagSignal("Removed", tag) end,
			TagAdded = tagSignals.TagAdded, TagRemoved = tagSignals.TagRemoved,
		},
		ChangeHistoryService = { FinishRecording = function(_, token, operation)
			if not token:find("^__RTx:") then return end
			local undo = done or {}
			done = nil
			if operation == roblox.Enum.FinishRecordingOperation.Cancel then
				for index = #undo, 1, -1 do undo[index]() end
			end
		end, GetCanUndo = function() return false end, GetCanRedo = function() return false end, OnUndo = signal(), OnRedo = signal(), OnRecordingFinished = signal() },
		ReflectionService = { GetPropertiesOfClass = function() return {} end },
		EncodingService = { Base64Encode = function(_, bytes) return bytes end, Base64Decode = function(_, bytes) return bytes end },
		RunService = { Heartbeat = setmetatable({ Wait = function() place.frames += 1 end }, { __index = signal() }) },
		Selection = { Get = function() return selection end, Set = function(_, chosen) selection = chosen end },
		SerializationService = {},
		ScriptContext = { SetTimeout = function() end }, ContentProvider = {}, Players = {}, StudioService = {},
		MaterialService = {}, PhysicsService = {}, HttpService = { GenerateGUID = function()
			place.count += 1
			return `guid-{place.count}`
		end },
		ScriptEditorService = {
			FindScriptDocument = function() return nil end, GetScriptDocuments = function() return {} end,
			GetEditorSource = function(_, script) return script.Source end,
			UpdateSourceAsync = function(_, script, change) script.Source = change(script.Source) end,
		},
	}
	methods.GetService = function(self, name)
		return provided[name] or self:FindFirstChild(name) or ownServices[name] or error(`no service {name}`)
	end
	methods.FindService = methods.GetService

	local function kindOf(value)
		local meta = if type(value) == "table" then getmetatable(value) else nil
		return if meta ~= nil and meta.__newindex ~= nil then "Instance" else typeof(value)
	end
	local environment = {
		game = game, workspace = game:FindFirstChild("Workspace"), typeof = kindOf,
		Instance = { new = function(className, parent)
			if className == "BindableEvent" then
				local event = signal()
				return { Event = event, Fire = function(_, ...) event:Fire(...) end, Destroy = function() end }
			end
			return new(assert(CLASSES[className] and className, `{className} cannot be created`), parent) end, fromExisting = function(instance)
			local copy = instance:Clone()
			for _, child in copy:GetChildren() do child.Parent = nil end
			return copy
		end },
		os = { clock = function() return place.clock end, time = function() return 1e9 + place.clock end },
		task = {
			spawn = start,
			defer = function(call, ...) return if type(call) == "thread" then place.after(0, call, ...) else start(call, ...) end,
			delay = function(seconds, call, ...) return place.after(seconds or 0, call, ...) end,
			cancel = function(thread)
				for index, timer in place.timers do
					if timer.thread == thread then
						table.remove(place.timers, index)
						return
					end
				end
			end,
			wait = function(seconds)
				place.frames += 1
				local thread = coroutine.running()
				if not own[thread] then
					place.clock += seconds or 0
					return
				end
				place.after(seconds or 1 / 60, thread)
				coroutine.yield()
			end,
		},
		settings = function() return { Studio = { ScriptTimeoutLength = 10 } } end,
	}
	for _, name in { "Enum", "CFrame", "Vector3", "Vector2", "Color3", "UDim", "UDim2", "Font", "NumberRange", "BrickColor", "Rect" } do
		environment[name] = (roblox :: any)[name]
	end
	place.environment = environment
	place.modules.RbxDom = {
		getContentPropertyAliases = function() return {} end,
		findCanonicalPropertyDescriptor = function(className, name)
			local class = CLASSES[className]
			return if class and (class.values and class.values[name] ~= nil or class.references and table.find(class.references, name)) then { serialization = "Serializes", dataType = if name == "Transparency" then "Float32" else nil } else nil
		end,
		getReferencePropertyNames = function(className) return CLASSES[className] and CLASSES[className].references or {} end,
		getObjectContentPropertyNames = function() return {} end,
		getWritablePropertyNames = function(className)
			local names = { "Name" }
			for name in CLASSES[className] and CLASSES[className].values or {} do table.insert(names, name) end
			return names
		end,
		readProperty = function() return false end,
		writeProperty = function() return false end,
	}
	environment.script = { Parent = setmetatable({}, { __index = function(_, name) return name end }) }
	function place.load(name)
		if place.modules[name] == nil then
			place.modules[name] = luau.load(fs.readFile(`tools/plugin_ws_bridge/{name}.module.luau`), { debugName = name, environment = environment })()
		end
		return place.modules[name]
	end
	environment.require = place.load
	-- What stands below an instance, one line each, without what is as in a new one.
	function place.tree(instance)
		local lines = {}
		local function add(at, depth)
			for _, child in at:GetChildren() do
				table.insert(lines, `{string.rep(" ", depth)}{child.Name}:{child.ClassName}`)
				add(child, depth + 1)
			end
		end
		add(instance, 0)
		return table.concat(lines, "\n")
	end
	return place
end

-- The module that applies Renium's changes, in a place with these services.
function module.editor(services: { string }, given: { [string]: any }?, tracked: boolean?)
	local place = module.new(services, given)
	local made = { place = place, generations = {}, lease = nil }
	local allowed = {}
	for _, name in services do allowed[name] = true end
	local expected = function() return {} end
	local state = { instanceIdByInstance = {}, debugIdByInstance = {}, refPathPartsByInstance = {}, instances = {} }
	local ctx = {
		allowedServices = allowed,
		luaSourceClass = { Script = true, ModuleScript = true, LocalScript = true },
		matchedSettingsInstancesByService = {}, matchedSettingsIdByInstance = {}, matchedSettingsIdVersion = 0,
		runtimeId = "runtime", stats = {}, maxChangesPerRequest = 5000, maxInstanceEntriesPerChange = 5000, maxPathSegments = 128,
		leases = { current = function() return made.lease end, assertActive = function() end },
		identityModule = place.load("BridgeIdentity"),
		getSyncOptions = function() return { liveHydrate = true, keepUnknowns = made.keepUnknowns } end,
		includeExportInstance = function(_, instance) return instance.ClassName ~= "Camera" end,
		studioChangeGeneration = function(name) return made.generations[name] or 0 end,
		assertSessionOwnership = function() end, captureSessionOwnership = function() return 1 end, currentSessionOwnership = function() return 1 end,
		withSessionOwnership = function(_, call) return call() end,
		serializeValue = function(value) return value end,
		attributeObservation = {}, savedArchivable = {},
		drainStudioChangeJournal = function() return {} end, finishStudioChangeJournal = function() return {} end,
		getPropertySchema = function(className)
			local schema = {}
			for name in (CLASSES[className] or {}).values or {} do table.insert(schema, { name, 0, false }) end
			return schema
		end, getState = function() return state end, programConnected = function() return true end,
		afterBridgeExclusiveIdle = function(call) return call() end,
		isItemChangedActive = function() return true end,
		structureGeneration = function() return 0 end, hierarchyGeneration = function() return 0 end, nativeExportGeneration = function() return 0 end,
		expectPropertyEvent = expected, expectAttributeEvent = expected, expectTagChange = expected, expectParentChange = expected,
	}
	for _, name in { "beginStudioChangeJournal", "retireStudioChangeJournal", "expireStudioChangeJournal", "invalidateService", "updateStatus", "cancelExpectedEvent", "noteWriting",
		"beginStudioChangeSuppression", "endStudioChangeSuppression", "finishEditorTransactionExpectation", "samplePropertyChange", "noteBulkExportChange", "forgetTerrainProof",
		"noteCollisionGroups", "setBulkExpectedProperties" } do
		ctx[name] = function() end
	end
	if tracked then
		-- The module that tells the edits of the one who works in Studio from
		-- those of Renium, joined to it as the plugin joins them.
		local tracker = place.load("BridgeStudioChanges").create({
			bridgeRole = "edit", bridgeRuntimeId = "runtime", LUA_SOURCE_CLASS = ctx.luaSourceClass,
			loadPendingStudioChanges = function() end, savePendingStudioChanges = function() end,
			shouldIgnoreInstance = function() return false end, invalidateRuntimeExportCache = function() end, invalidateTerrainExport = function() end,
			exportProofGeneration = function() return 0 end, includeExportInstance = function() return true end, neverSerializedClasses = {},
			exportInclusionUnder = function() return function() return true end end,
			collisionGroups = { haveChanged = function() return false end }, quietValues = place.load("BridgeQuietValues"),
			terrainProof = { colors = function() return "" end, forget = function() end, wantsObserver = function() return false end, observe = function() end },
		}, allowed)
		made.tracker = tracker
		for name, of in {
			setBulkExpectedProperties = "setBulkExpectedProperties", isItemChangedActive = "isItemChangedActive", hasBulkSideEffectObserved = "hasBulkSideEffectObserved",
			expectParentChange = "expectParentChange", expectPropertyEvent = "expectPropertyEvent", samplePropertyChange = "samplePropertyChange", noteWriting = "noteWriting",
			noteCollisionGroups = "noteCollisionGroups", expectAttributeEvent = "expectAttributeEvent", expectTagChange = "expectTagChange", cancelExpectedEvent = "cancelExpectedEvent",
			beginStudioChangeSuppression = "beginSuppress", endStudioChangeSuppression = "endSuppress", beginStudioChangeJournal = "beginChangeJournal",
			drainStudioChangeJournal = "drainChangeJournal", finishStudioChangeJournal = "finishChangeJournal", expireStudioChangeJournal = "expireChangeJournal",
			retireStudioChangeJournal = "retireChangeJournal", studioChangeGeneration = "editGeneration", isStudioChangeTracking = "isTracking",
			describeJournalChange = "describeJournalChange", isInIncomingCharacter = "isInIncomingCharacter", attributeObservation = "attributeObservation",
		} do
			ctx[name] = assert(tracker[of], of)
		end
		ctx.finishEditorTransactionExpectation = function(transactionId)
			if made.expected == transactionId then
				made.expected = nil
				tracker.endSuppress()
			end
		end
	end
	-- Begins a push as the plugin does, with Studio's own undo from there on.
	function made.begin(params)
		local defaults = { transactionId = "t", nativePropertiesAvailable = false, nativeHistorySuppress = true }
		for name, value in params do defaults[name] = value end
		local result = made.api.beginTransaction(defaults)
		assert(result.ok, "the transaction begins")
		if tracked then
			made.expected = defaults.transactionId
			made.tracker.beginSuppress(nil, defaults)
		end
		place.record()
		return result
	end
	made.ctx = ctx
	made.api = place.load("BridgeEditorSync").create(ctx)
	made.failures = function() return made.api.getTransactionState({ transactionId = "t" }).cleanupFailures or {} end
	return made
end

return module
