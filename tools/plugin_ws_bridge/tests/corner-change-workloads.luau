local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")
local serde = require("@lune/serde")

local rbxDomSource = fs.readFile("tools/plugin_ws_bridge/rbx_dom_lua/init.module.luau")
local aliasStart = assert(rbxDomSource:find("local contentPropertyAliasesByClass =", 1, true))
local aliasEnd = assert(rbxDomSource:find("local function getPropertyNames(", aliasStart, true))
local contentAliases = luau.load(rbxDomSource:sub(aliasStart, aliasEnd - 1) .. "\nreturn getContentPropertyAliases", {
	environment = { database = serde.decode("json", fs.readFile("tools/vendor/rbx-dom/rbx_dom_lua/src/database.json")) },
})()
assert(contentAliases("Beam").texture == "TextureContent")
assert(contentAliases("MeshPart").meshid == "MeshContent")
assert(contentAliases("ImageLabel").image == "ImageContent")
assert(contentAliases("Beam") == contentAliases("Beam"), "content metadata must be cached by class")
assert(contentAliases("Part").texture == nil and next(contentAliases("UnknownClass")) == nil)
do
	local findStart = assert(rbxDomSource:find("local function describeProperty(", 1, true))
	local findEnd = assert(rbxDomSource:find("local function readProperty(", findStart, true))
	local described = 0
	local findDescriptor = luau.load(rbxDomSource:sub(findStart, findEnd - 1) .. "\nreturn findCanonicalPropertyDescriptor", {
		environment = {
			database = serde.decode("json", fs.readFile("tools/vendor/rbx-dom/rbx_dom_lua/src/database.json")),
			PropertyDescriptor = { fromRaw = function(_, class, name)
				described += 1
				return { className = class, name = name }
			end },
		},
	})()
	for _ = 1, 2 do
		assert(findDescriptor("Part", "Transparency").className == "BasePart")
		assert(findDescriptor("Part", "size").name == "Size")
		assert(findDescriptor("Part", "NoSuchProperty") == nil and findDescriptor("NoSuchClass", "Size") == nil)
	end
	assert(described == 2, "a property is described once for each class")
end
local contentTypes = { None = { Name = "None" }, Uri = { Name = "Uri" }, Object = { Name = "Object" } }
local function content(uri)
	return { __type = "Content", SourceType = if uri == "" then contentTypes.None else contentTypes.Uri, Uri = uri }
end

local failDisconnect = false
local function signal()
	local callbacks = {}
	return {
		Count = function() local count = 0 for _ in callbacks do count += 1 end return count end,
		Connect = function(_, callback)
			callbacks[callback] = true
			return { Disconnect = function()
				if failDisconnect then error("injected observer cleanup failure", 0) end
				callbacks[callback] = nil
			end }
		end,
		Fire = function(_, ...)
			for callback in table.clone(callbacks) do callback(...) end
		end,
		Wait = function(self)
			local thread = coroutine.running()
			local connection
			connection = self:Connect(function(...)
				connection:Disconnect()
				assert(coroutine.resume(thread, ...))
			end)
			return coroutine.yield()
		end,
	}
end

local function instance(className, name, parent)
	local item = { ClassName = className, Name = name, Parent = parent, Archivable = true, children = {} }
	if parent then table.insert(parent.children, item) end
	for _, name in { "Changed", "AncestryChanged", "AttributeChanged", "DescendantAdded", "DescendantRemoving" } do
		item[name] = signal()
	end
	function item:IsA(class) return self.ClassName == class or class == "Instance"
		or class == "BaseScript" and (self.ClassName == "Script" or self.ClassName == "LocalScript")
		or class == "BasePart" and (self.ClassName == "Part" or self.ClassName == "MeshPart")
		or class == "Decal" and self.ClassName == "Texture"
		or class == "ValueBase" and self.ClassName == "StringValue"
		or class == "JointInstance" and (self.ClassName == "Weld" or self.ClassName == "Motor6D")
		or class == "Constraint" and (self.ClassName == "RigidConstraint" or self.ClassName == "HingeConstraint") end
	function item:GetJoints() return self.joints or {} end
	function item:GetConnectedParts() return { self, table.unpack(self.connected or {}) } end
	function item:FindFirstChildOfClass(class)
		for _, child in self.children do
			if child.ClassName == class then return child end
		end
		return nil
	end
	local propertySignals = {}
	function item:GetPropertyChangedSignal(property)
		if not propertySignals[property] then propertySignals[property] = signal() end
		return propertySignals[property]
	end
	function item:IsDescendantOf(ancestor)
		local cursor = self.Parent
		while cursor do
			if cursor == ancestor then return true end
			cursor = cursor.Parent
		end
		return false
	end
	function item:GetChildren() return self.children end
	function item:GetDescendants()
		local out = {}
		for _, child in self.children do
			table.insert(out, child)
			for _, descendant in child:GetDescendants() do table.insert(out, descendant) end
		end
		return out
	end
	function item:GetAttributes() return {} end
	function item:GetFullName() return if self.Parent then self.Parent:GetFullName() .. "." .. self.Name else self.Name end
	return item
end

local testGame = instance("DataModel", "game")
local storage = instance("ReplicatedStorage", "ReplicatedStorage", testGame)
local workspace = instance("Workspace", "Workspace", testGame)
local corner = instance("UICorner", "Corner", storage)
local left = instance("Folder", "Left", storage)
local right = instance("Folder", "Right", storage)
local moving = instance("Part", "Duplicate", left)
local sibling = instance("Part", "Duplicate", left)
local value = instance("StringValue", "ValueDuplicate", left)
local valueSibling = instance("StringValue", "ValueDuplicate", left)
local mesh = instance("MeshPart", "Mesh", storage)
local camera = instance("Camera", "Camera", storage)
local beam = instance("Beam", "Beam", storage)
local shirt = instance("Shirt", "Shirt", storage)
local texture = instance("Texture", "Texture", storage)
local gui = instance("ScreenGui", "Gui", storage)
gui.ScreenInsets = roblox.Enum.ScreenInsets.CoreUISafeInsets
local localScript = instance("LocalScript", "LocalScript", storage)
local lighting = instance("Lighting", "Lighting", storage)
localScript.Disabled = false
local terrain = setmetatable(instance("Terrain", "Terrain", storage), { __index = function(_, key)
	if key == "Decoration" then error("Decoration is not a readable member") end
	return nil
end })
beam.TextureContent = content("")
shirt.ShirtTemplateContent = content("")
mesh.MeshContent = content("")
camera.FieldOfView = 70
camera.MaxAxisFieldOfView = 70
camera.DiagonalFieldOfView = 80
mesh.CollisionFidelity = "Box"
mesh.Color = roblox.Color3.new(1, 1, 1)
mesh.BrickColor = roblox.BrickColor.new(mesh.Color)
local names = { "TopLeftRadius", "TopRightRadius", "BottomLeftRadius", "BottomRightRadius" }
for _, name in names do corner[name] = roblox.UDim.new(0, 8) end
local nextRelay = 0
local services = {
	ReplicatedStorage = storage, Workspace = workspace, EncodingService = {},
	ChangeHistoryService = { GetCanUndo = function() return false end, GetCanRedo = function() return false end },
	CollectionService = { GetTags = function() return {} end, GetAllTags = function() return {} end,
		GetTagged = function() return {} end, GetInstanceAddedSignal = function() return signal() end,
		GetInstanceRemovedSignal = function() return signal() end,
		HasTag = function(self, target, tag) return table.find(self:GetTags(target), tag) ~= nil end,
		TagAdded = signal(), TagRemoved = signal() },
	CoreGui = instance("CoreGui", "CoreGui", testGame),
	HttpService = { GenerateGUID = function() nextRelay += 1 return `owned-relay-test-{nextRelay}` end },
	RunService = { Heartbeat = signal() },
	ScriptContext = { limits = {}, SetTimeout = function(self, seconds) table.insert(self.limits, seconds) end },
}
function testGame:GetService(name) return assert(services[name], name) end
local codec = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeValueCodec.module.luau"), { environment = { game = testGame } })()
local dependencies = { BridgeScriptDocuments = { readSource = function(instance) return true, instance.Source end, unsaved = function() return {} end }, BridgeValueCodec = codec, BridgeValueEquality = require("../BridgeValueEquality.module"),
	BridgeIdentity = require("../BridgeIdentity.module"),
	BridgeContent = require("../BridgeContent.module"),
	RbxDom = { getContentPropertyAliases = contentAliases,
		getReferencePropertyNames = function(className) return if className == "SpringConstraint" then { "Attachment0", "Attachment1" } else {} end,
		findCanonicalPropertyDescriptor = function(_, property)
			local saved = { AbsoluteSize = "DoesNotSerialize", MeshId = { Migrate = { To = "MeshContent" } }, Size = { SerializesAs = "size" } }
			return { dataType = "UDim", serialization = saved[property] }
		end } }
dependencies.BridgeFollowers = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeFollowers.module.luau"),
	{ environment = { game = testGame, workspace = workspace, script = { Parent = dependencies }, require = function(module) return module end } })()
for name, isView in { AbsoluteSize = true, MeshId = true, Size = false, Transparency = false } do
	assert(dependencies.BridgeFollowers.isView("Part", name) == isView, name)
end
local deferred = nil
local capturedDelays = nil
local function flushDeferred()
	while #deferred > 0 do
		local callbacks = deferred
		deferred = {}
		for _, callback in callbacks do callback() end
	end
end
local createdRelays = {}
-- The native handshake, then the request that starts tracking on it.
function createdRelays.arm(observer, relay, watched, guardId, lazy)
	relay.Changed:Fire(relay)
	observer.getState({ services = watched, trackingGuardId = guardId, lazyTracking = lazy })
end
local trackerSource = fs.readFile("tools/plugin_ws_bridge/BridgeStudioChanges.module.luau"):gsub("\r\n", "\n")
trackerSource = trackerSource:gsub("\n\treturn api\nend", "\n\tapi.reviewState = state\n\tapi.reviewRetiring = retiringJournals\n\treturn api\nend")
local trackerEnvironment = {
		game = testGame,
		typeof = function(value) return if type(value) == "table" and value.__type then value.__type
			else if type(value) == "table" and value.ClassName then "Instance" else typeof(value) end,
		Enum = { ContentSourceType = contentTypes, ScreenInsets = roblox.Enum.ScreenInsets },
		script = { Parent = dependencies }, require = function(module) return module end,
		settings = function() return { Studio = { ScriptTimeoutLength = 7 } } end,
		Instance = { new = function(class)
			if class == "ObjectValue" or class == "BoolValue" then
				local relay = instance(class, "Notify")
				function relay:Destroy() self.destroyed = true self.Parent = nil end
				function relay:SetAttribute(name, value) self[name] = value end
				table.insert(createdRelays, relay)
				return relay
			end
			assert(class == "BindableEvent")
			local event = signal()
			return { Event = event, Fire = function(_, ...) event:Fire(...) end, Destroy = function() end }
		end },
		task = { delay = function(seconds, callback)
			if capturedDelays then table.insert(capturedDelays, { seconds = seconds, callback = callback }) end
		end, spawn = function() end, defer = function(callback)
			if deferred then table.insert(deferred, callback) else callback() end
		end },
}
dependencies.BridgeParallel = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeParallel.module.luau"),
	{ environment = trackerEnvironment })()
local trackerModule = luau.load(trackerSource, { environment = trackerEnvironment })()
local trackerConfig = {
	bridgeRole = "edit", bridgeRuntimeId = "test", LUA_SOURCE_CLASS = {},
	loadPendingStudioChanges = function() end, savePendingStudioChanges = function() end,
	shouldIgnoreInstance = function() return false end, invalidateRuntimeExportCache = function() end,
	collisionGroups = { haveChanged = function() return false end },
	quietValues = { create = function()
		return { came = function() end, wrote = function() end, look = function() end, glance = function() return 1 end }
	end },
	terrainProof = { colors = function() return "" end },
}
for _, finish in { "finishChangeJournal", "expireChangeJournal" } do
	local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
	local state = observer.reviewState
	state.persistentTracking = true
	state.itemChangedAvailable = true
	state.serviceRoots.ReplicatedStorage = storage
	local root = instance("Folder", "RetiringJournal", storage)
	local changed = signal()
	state.fallbackPropertyConnections[root] = { changed:Connect(function() end) }
	state.connectionServiceByInstance[root] = "ReplicatedStorage"
	observer.beginChangeJournal("old", { "ReplicatedStorage" })
	local record = { instance = root, properties = { Name = {captured = true, value = "Outside"} } }
	state.changeJournal.records = { record }
	state.changeJournal.detachedInstances[root] = "ReplicatedStorage"
	failDisconnect = true
	assert(not pcall(observer.finishChangeJournal, "old"))
	assert(state.changeJournal == nil and observer.reviewRetiring.old.records[1] == record)
	assert(changed:Count() == 1, "failed cleanup must retain its observer")
	observer.beginChangeJournal("new", { "ReplicatedStorage" })
	state.changeJournal.detachedInstances[root] = "ReplicatedStorage"
	failDisconnect = false
	local records = observer[finish]("old")
	if finish == "finishChangeJournal" then assert(records[1] == record) end
	assert(observer.reviewRetiring.old == nil)
	assert(state.changeJournal.id == "new" and changed:Count() == 1, "old cleanup must not release the new journal")
	observer.finishChangeJournal("new")
	assert(changed:Count() == 0)
end
local tracker = trackerModule.create(trackerConfig, { ReplicatedStorage = true, Workspace = true })
local candidates = table.clone(names)
table.insert(candidates, "CornerRadius")
tracker.configurePropertyCandidates({ UICorner = candidates, Part = { "Transparency" }, StringValue = { "Value" }, MeshPart = { "MeshContent", "CollisionFidelity", "Color", "BrickColor" }, Beam = { "TextureContent" }, Camera = { "FieldOfView", "MaxAxisFieldOfView", "DiagonalFieldOfView" } })
tracker.getState({ services = { "ReplicatedStorage" } })
assert(moving.Changed:Count() == 1 and moving.AttributeChanged:Count() == 1 and moving.AncestryChanged:Count() == 0)
assert(value:GetPropertyChangedSignal("Parent"):Count() == 1)
tracker.beginSuppress()
tracker.beginChangeJournal("corner", { "ReplicatedStorage" })
local generation = tracker.serviceGeneration("ReplicatedStorage")
value.Changed:Fire(value.Value)
assert(tracker.serviceGeneration("ReplicatedStorage") == generation,
	"A generic Changed notification without a Value property event invented an edit")
assert(#tracker.drainChangeJournal("corner") == 0)
for _ = 1, 100 do tracker.samplePropertyChange(terrain, "Decoration") end
assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "failed synthetic reads must not invent edits")
gui.CurrentAngle = 1
gui.Changed:Fire("CurrentAngle")
assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "Studio turns a motor by itself, which it never saves")
assert(#tracker.drainChangeJournal("corner") == 0)
tracker.expectPropertyEvent(terrain, "Decoration", true)
terrain.Changed:Fire("Decoration")
generation += 1
assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "actual unreadable-property events must still conflict")
local unreadableJournal = tracker.drainChangeJournal("corner")
assert(#unreadableJournal == 1 and unreadableJournal[1].properties.Decoration.captured == false)
for index = 1, 100 do
	local disabled = index % 2 == 1
	tracker.expectPropertyEvent(localScript, if index % 3 == 0 then "Enabled" else "Disabled",
		if index % 3 == 0 then not disabled else disabled)
	localScript.Disabled = disabled
	for _, name in (if index % 2 == 0 then { "Enabled", "Disabled" } else { "Disabled", "Enabled" }) do localScript.Changed:Fire(name) end
	assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "Enabled/Disabled aliases became outside edits")
end
local scriptToken = tracker.expectPropertyEvent(localScript, "Enabled", false)
tracker.cancelExpectedEvent(scriptToken)
localScript.Disabled = true
localScript.Changed:Fire("Enabled")
localScript.Changed:Fire("Disabled")
generation += 1
assert(tracker.serviceGeneration("ReplicatedStorage") == generation)
local scriptJournal = tracker.drainChangeJournal("corner")
assert(#scriptJournal == 1 and scriptJournal[1].properties.Disabled.value == true and scriptJournal[1].properties.Enabled == nil)
trackerConfig.LUA_SOURCE_CLASS.LocalScript = true
localScript.Source = "old"
tracker.expectPropertyEvent(localScript, "Source", "return 41\r\n")
localScript.Source = "return 41\n"
localScript.Changed:Fire("Source")
assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "Source newline normalization became an outside edit")
localScript.Source = "return 42\n"
localScript.Changed:Fire("Source")
generation += 1
assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "A real Source edit was hidden by newline normalization")
local sourceJournal = tracker.drainChangeJournal("corner")
assert(#sourceJournal == 1 and sourceJournal[1].properties.Source.value == "return 42\n")
trackerConfig.LUA_SOURCE_CLASS.LocalScript = nil
for index = 1, 50 do
	for _, inset in roblox.Enum.ScreenInsets:GetEnumItems() do
		tracker.expectPropertyEvent(gui, "ScreenInsets", inset)
		gui.ScreenInsets = inset
		for _, name in (if index % 2 == 0 then { "IgnoreGuiInset", "ScreenInsets" } else { "ScreenInsets", "IgnoreGuiInset" }) do gui.Changed:Fire(name) end
		assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "own inset alias became an outside edit")
	end
end
for _, initial in roblox.Enum.ScreenInsets:GetEnumItems() do
	gui.ScreenInsets = initial
	gui.Changed:Fire("ScreenInsets")
	generation = tracker.serviceGeneration("ReplicatedStorage")
	tracker.drainChangeJournal("corner")
	for _, value in { true, false, true } do
		local token = tracker.expectPropertyEvent(gui, "IgnoreGuiInset", value)
		gui.ScreenInsets = if not value then roblox.Enum.ScreenInsets.CoreUISafeInsets
			elseif gui.ScreenInsets == roblox.Enum.ScreenInsets.CoreUISafeInsets then roblox.Enum.ScreenInsets.DeviceSafeInsets else gui.ScreenInsets
		gui.Changed:Fire("IgnoreGuiInset")
		gui.Changed:Fire("ScreenInsets")
		tracker.cancelExpectedEvent(token)
		assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "legacy inset expectation lost the safe-area mode")
	end
end
tracker.drainChangeJournal("corner")
local insetToken = tracker.expectPropertyEvent(gui, "ScreenInsets", roblox.Enum.ScreenInsets.None)
tracker.cancelExpectedEvent(insetToken)
gui.ScreenInsets = roblox.Enum.ScreenInsets.None
gui.Changed:Fire("IgnoreGuiInset")
gui.Changed:Fire("ScreenInsets")
generation += 1
assert(tracker.serviceGeneration("ReplicatedStorage") == generation, `expected {generation}, got {tracker.serviceGeneration("ReplicatedStorage")}`)
local insetJournal = tracker.drainChangeJournal("corner")
assert(#insetJournal == 1 and insetJournal[1].properties.ScreenInsets.value == gui.ScreenInsets
	and insetJournal[1].properties.IgnoreGuiInset == nil, "outside insets must replay the exact enum, not its boolean alias")
for _, written in { "TimeOfDay", "ClockTime" } do
	lighting.TimeOfDay, lighting.ClockTime = "14:00:00", 14
	lighting.Changed:Fire("TimeOfDay")
	lighting.Changed:Fire("ClockTime")
	generation = tracker.serviceGeneration("ReplicatedStorage")
	tracker.drainChangeJournal("corner")
	local token = tracker.expectPropertyEvent(lighting, written, if written == "TimeOfDay" then "13:24:40" else 13.5)
	lighting.TimeOfDay, lighting.ClockTime = "13:24:40", 13.5
	lighting.Changed:Fire(written)
	lighting.Changed:Fire(if written == "TimeOfDay" then "ClockTime" else "TimeOfDay")
	tracker.cancelExpectedEvent(token)
	assert(tracker.serviceGeneration("ReplicatedStorage") == generation, `a write of Lighting.{written} made its other name an outside edit`)
end
lighting.TimeOfDay, lighting.ClockTime = "09:00:00", 9
lighting.Changed:Fire("ClockTime")
generation += 1
assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "an outside change of Lighting's time must still count")
tracker.drainChangeJournal("corner")
for _, test in { { beam, "Texture", "TextureContent" }, { mesh, "MeshId", "MeshContent" }, { shirt, "ShirtTemplate", "ShirtTemplateContent" } } do
	local target, alias, canonical = table.unpack(test)
	for index = 1, 100 do
		local uri = if index % 3 == 0 then "" else `rbxassetid://{index}`
		tracker.expectPropertyEvent(target, if index % 2 == 0 then alias else canonical, uri)
		target[canonical] = content(uri)
		for _, name in (if index % 2 == 0 then { alias, canonical } else { canonical, alias }) do target.Changed:Fire(name) end
		assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "own Content URI/None or legacy alias became an outside edit")
	end
	assert(#tracker.drainChangeJournal("corner") == 0)
	local cancelled = tracker.expectPropertyEvent(target, canonical, "rbxassetid://outside")
	tracker.cancelExpectedEvent(cancelled)
	target[canonical] = content("rbxassetid://outside")
	target.Changed:Fire(alias)
	target.Changed:Fire(canonical)
	generation += 1
	assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "outside Content edit must conflict exactly once")
	local journal = tracker.drainChangeJournal("corner")
	assert(#journal == 1 and journal[1].properties[canonical].value == target[canonical])
	assert(journal[1].properties[alias] == nil, "rollback must not overwrite Object Content through a URI alias")
	local object = instance("Folder", "ContentObject")
	local objectContent = { __type = "Content", SourceType = contentTypes.Object, Object = object }
	tracker.expectPropertyEvent(target, canonical, objectContent)
	target[canonical] = objectContent
	target.Changed:Fire(canonical)
	assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "Object Content must retain its reference")
	target[canonical] = content("")
	target.Changed:Fire(alias)
	generation += 1
	assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "Object Content must not compare equal to an empty URI")
	tracker.drainChangeJournal("corner")
end
for index = 1, 100 do
	local uri = if index % 3 == 0 then "" else `rbxassetid://{index}`
	tracker.expectPropertyEvent(texture, if index % 2 == 0 then "Texture" else "TextureContent", uri)
	texture.TextureContent = content(uri)
	texture.ColorMapContent = texture.TextureContent
	local order = if index % 2 == 0 then { "ColorMapContent", "TextureContent", "Texture", "ColorMap" }
		else { "Texture", "TextureContent", "ColorMap", "ColorMapContent" }
	for _, name in order do texture.Changed:Fire(name) end
	assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "a Decal's ColorMapContent echo became an outside edit")
end
assert(#tracker.drainChangeJournal("corner") == 0)
texture.TextureContent = content("rbxassetid://outside")
texture.ColorMapContent = texture.TextureContent
texture.Changed:Fire("ColorMapContent")
texture.Changed:Fire("TextureContent")
generation += 1
assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "outside Decal texture edit must conflict exactly once")
local textureJournal = tracker.drainChangeJournal("corner")
assert(#textureJournal == 1 and textureJournal[1].properties.TextureContent.value == texture.TextureContent
	and textureJournal[1].properties.ColorMapContent == nil, "a Decal journals its texture, not the mirrored color map")
print("Content aliases: 300 own URI/None writes, Decal color map echoes, both signal orders, cancellation and Object Content preserved")
local function change(name, value, aliasFirst)
	corner[name] = value
	if name == "TopLeftRadius" and aliasFirst then corner.Changed:Fire("CornerRadius") end
	corner.Changed:Fire(name)
	if name == "TopLeftRadius" and not aliasFirst then corner.Changed:Fire("CornerRadius") end
end
for index = 1, 200 do
	local value = roblox.UDim.new(index / 200, 0)
	tracker.expectPropertyEvent(corner, "TopLeftRadius", value)
	change("TopLeftRadius", value, index % 2 == 0)
	assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "own coupled property event became a Studio edit")
end
assert(#tracker.drainChangeJournal("corner") == 0)
local all = roblox.UDim.new(0.25, 3)
tracker.expectPropertyEvent(corner, "CornerRadius", all)
for _, name in names do change(name, all, true) end
assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "legacy write must expect all four radii")
local external = roblox.UDim.new(0.5, 7)
for index = 1, 200 do
	local color = roblox.Color3.new(index / 200, 0.125, 0.75)
	tracker.expectPropertyEvent(mesh, "Color", color)
	mesh.Color = color
	mesh.BrickColor = roblox.BrickColor.new(color)
	for _, name in (if index % 2 == 0 then { "Color", "BrickColor" } else { "BrickColor", "Color" }) do mesh.Changed:Fire(name) end
	assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "Color's BrickColor alias became an outside edit")
end
local brick = roblox.BrickColor.new("Bright red")
tracker.expectPropertyEvent(mesh, "BrickColor", brick)
mesh.BrickColor = brick
mesh.Color = brick.Color
mesh.Changed:Fire("Color")
mesh.Changed:Fire("BrickColor")
assert(tracker.serviceGeneration("ReplicatedStorage") == generation)
assert(#tracker.drainChangeJournal("corner") == 0)
local colorToken = tracker.expectPropertyEvent(mesh, "Color", roblox.Color3.new(0, 0, 0))
tracker.cancelExpectedEvent(colorToken)
mesh.Color = roblox.Color3.new(0.234, 0.456, 0.678)
mesh.BrickColor = roblox.BrickColor.new(mesh.Color)
mesh.Changed:Fire("BrickColor")
mesh.Changed:Fire("Color")
assert(tracker.serviceGeneration("ReplicatedStorage") == generation + 1)
local colorJournal = tracker.drainChangeJournal("corner")
assert(#colorJournal == 1 and colorJournal[1].properties.Color.value == mesh.Color)
assert(colorJournal[1].properties.BrickColor == nil, "Replay must preserve exact Color, not the quantized BrickColor")
generation += 1
for _, defers in { false, true } do
	deferred = {}
	local edits = tracker.serviceGeneration("ReplicatedStorage")
	local function write(target, beside, name, value)
		if beside then
			tracker.noteWriting(target, beside)
		else
			tracker.expectPropertyEvent(target, "Enabled", true)
		end
		target[name] = value
		if defers then
			table.insert(deferred, function() target.Changed:Fire(name) end)
		else
			target.Changed:Fire(name)
		end
	end
	write(mesh, "Color", "Color", roblox.Color3.new(0.5, 0.25, if defers then 0.75 else 0.125))
	write(gui, nil, if defers then "ResetOnSpawn" else "DisplayOrder", 3) -- nobody had read it
	flushDeferred()
	write(mesh, "Color", "Color", roblox.Color3.new(0.75, 0.25, if defers then 0.75 else 0.125)) -- the only one of a push
	flushDeferred()
	assert(tracker.serviceGeneration("ReplicatedStorage") == edits, "What a setter changed along became an edit")
	write(mesh, "Transparency", "Color", roblox.Color3.new(0.125, 0.25, if defers then 0.75 else 0.5))
	flushDeferred()
	assert(tracker.serviceGeneration("ReplicatedStorage") == edits + 1, "No setter changes this value along")
end
deferred = nil
generation += 1
mesh.Color = roblox.Color3.new(0.25, 0.5, 0.125)
mesh.Changed:Fire("Color")
assert(tracker.serviceGeneration("ReplicatedStorage") == generation + 2, "An edit after the setter must still conflict")
tracker.drainChangeJournal("corner")
generation += 2
for _, requested in { "FieldOfView", "MaxAxisFieldOfView", "DiagonalFieldOfView" } do
	tracker.expectPropertyEvent(camera, requested, 85)
	camera.FieldOfView += 1
	camera[requested] = 84.99999237060547
	for _, signalName in { "DiagonalFieldOfView", "FieldOfView", "MaxAxisFieldOfView" } do
		camera.Changed:Fire(signalName)
	end
	assert(tracker.serviceGeneration("ReplicatedStorage") == generation, "rounded FOV and aliases became outside edits")
end
local fovToken = tracker.expectPropertyEvent(camera, "FieldOfView", 85)
tracker.cancelExpectedEvent(fovToken)
camera.FieldOfView = 60
for _, signalName in { "DiagonalFieldOfView", "FieldOfView", "MaxAxisFieldOfView" } do camera.Changed:Fire(signalName) end
assert(tracker.serviceGeneration("ReplicatedStorage") == generation + 1, "outside FOV change must still conflict exactly once")
local fovJournal = tracker.drainChangeJournal("corner")
assert(#fovJournal == 1 and fovJournal[1].properties.FieldOfView.value == 60)
generation += 1
local token = tracker.expectPropertyEvent(corner, "CornerRadius", external)
tracker.cancelExpectedEvent(token)
change("TopLeftRadius", external, true)
assert(tracker.serviceGeneration("ReplicatedStorage") == generation + 1, "real edit must still conflict")
local journal = tracker.drainChangeJournal("corner")
assert(#journal == 1 and journal[1].properties.TopLeftRadius.value == external)
assert(journal[1].properties.CornerRadius == nil, "journal must not replay the legacy all-corners setter")
local function changeAndReadOrdinal(target, index)
	if target:IsA("ValueBase") then
		target.Value = tostring(index)
		target.Changed:Fire(target.Value)
		target:GetPropertyChangedSignal("Value"):Fire()
	else target.Transparency = index / 1000 target.Changed:Fire("Transparency") end
	local records = tracker.drainChangeJournal("corner")
	for _, record in records do
		if record.instance == target then return record.pathOrdinals[#record.pathOrdinals] end
	end
	error("missing property change")
end
local function move(target, parent)
	table.remove(target.Parent.children, assert(table.find(target.Parent.children, target)))
	table.insert(parent.children, target)
	target.Parent = parent
	if target:IsA("ValueBase") then target:GetPropertyChangedSignal("Parent"):Fire()
	else target.Changed:Fire("Parent") end
	tracker.drainChangeJournal("corner")
end
for index = 1, 100 do
	assert(changeAndReadOrdinal(sibling, index * 2) == 2)
	move(moving, right)
	assert(changeAndReadOrdinal(sibling, index * 2 + 1) == 1, "source sibling ordinal stayed stale")
	move(moving, left)
	-- Put it back in front, firing the same two parent transitions used by Studio.
	move(sibling, right) move(sibling, left)
	-- ValueBase never emits Changed("Parent"). Its narrow signal must invalidate both parents.
	local before = changeAndReadOrdinal(valueSibling, index * 2)
	move(value, right)
	assert(changeAndReadOrdinal(valueSibling, index * 2 + 1) == before - 1)
	move(value, left)
	move(valueSibling, right) move(valueSibling, left)
end
tracker.endSuppress(0)

-- Use the production tracker for net structural changes, including deferred
-- removal callbacks which run after Parent has already become nil in Studio.
local function resetPending()
	tracker.getState({ reset = true })
end
local function add(target, parent, childFirst)
	target.Parent = parent
	table.insert(parent.children, target)
	local service = if target:IsDescendantOf(storage) then storage else workspace
	local descendants = target:GetDescendants()
	if childFirst then
		for index = #descendants, 1, -1 do service.DescendantAdded:Fire(descendants[index]) end
		service.DescendantAdded:Fire(target)
	else
		service.DescendantAdded:Fire(target)
		for _, descendant in descendants do service.DescendantAdded:Fire(descendant) end
	end
end
local function remove(target)
	local descendants = target:GetDescendants()
	local service = if target:IsDescendantOf(storage) then storage else workspace
	table.remove(target.Parent.children, assert(table.find(target.Parent.children, target)))
	target.Parent = nil
	-- Fire Parent while the tracker is still connected, as happens with deferred
	-- Studio signals; the structural event is authoritative for leaving a service.
	target.Changed:Fire("Parent")
	service.DescendantRemoving:Fire(target)
	for _, descendant in descendants do service.DescendantRemoving:Fire(descendant) end
end
local function pending(expected, label)
	assert(tracker.pendingChangeCount() == expected, label .. ": UI count")
	local state = tracker.getState({})
	assert(state.changeCount == expected, label .. ": command count")
	assert((#state.dirtyServices == 0) == (expected == 0), label .. ": dirty service")
	assert((#state.fullSyncServices == 0) == (expected == 0), label .. ": full sync service")
	for _, entry in state.changes do assert(entry.instance == nil and entry.firstSeq == nil) end
	return state
end
resetPending()
local before = tracker.serviceGeneration("ReplicatedStorage")
for _ = 1, 200 do
	local root = instance("Folder", "Temporary")
	for _ = 1, 75 do instance("Folder", "Duplicate", root) end
	add(root, storage)
	root.Name = "Renamed"
	root.Changed:Fire("Name")
	remove(root)
	pending(0, "new subtree deleted before sync")
end
assert(tracker.serviceGeneration("ReplicatedStorage") > before, "cancellation must not rewind concurrency generation")

resetPending()
for _ = 1, 1200 do
	local root = instance("Folder", "Burst")
	add(root, storage)
	remove(root)
end
local survivor = instance("Folder", "Survivor")
add(survivor, storage)
pending(1, "rapid cancellation cannot overflow retention or erase the next addition")
remove(survivor)
pending(0, "rapid cancellation cleanup")

resetPending()
local temporary = instance("Folder", "Temporary")
add(temporary, storage)
local captured = tracker.getState({})
remove(temporary)
pending(0, "captured but unacknowledged addition removed")
tracker.getState({ ackSeq = captured.seq, runtimeId = "test" })
assert(tracker.pendingChangeCount() > 0, "late addition acknowledgment must retain the deletion")
local deleted = tracker.getState({})
tracker.getState({ ackSeq = deleted.seq, runtimeId = "test" })
pending(0, "deletion acknowledged")

resetPending()
local existing = instance("Folder", "Existing")
add(existing, storage)
local saved = tracker.getState({})
local acknowledged = tracker.getState({ ackSeq = saved.seq, runtimeId = "test" })
assert(acknowledged.seq == saved.seq and acknowledged.snapshotSeq > saved.snapshotSeq,
	"acknowledgments must order pending-state snapshots without inventing mutations")
assert(acknowledged.changeCount == 0 and saved.changeCount > 0)
local polled = tracker.getState({ compact = true })
assert(polled.seq == acknowledged.seq and polled.snapshotSeq > acknowledged.snapshotSeq,
	"compact polling must preserve snapshot order")
remove(existing)
assert(tracker.pendingChangeCount() > 0, "deleting a saved object must stay pending")

resetPending()
add(existing, storage)
saved = tracker.getState({})
tracker.getState({ ackSeq = saved.seq, runtimeId = "test" })
remove(existing)
add(existing, right)
remove(existing)
assert(tracker.pendingChangeCount() > 0, "moving and then deleting a saved object is not a cancelled creation")

resetPending()
local first = instance("Folder", "SameName")
local second = instance("Folder", "SameName")
add(first, storage)
add(second, storage)
remove(first)
pending(1, "duplicate-name identity preserves the surviving object")
remove(second)
pending(0, "both duplicate additions cancelled")

resetPending()
corner.TopRightRadius = roblox.UDim.new(0, 19)
corner.Changed:Fire("TopRightRadius")
temporary = instance("Folder", "Temporary")
add(temporary, storage)
remove(temporary)
pending(1, "unrelated existing property edit survives cancellation")

resetPending()
add(existing, storage)
saved = tracker.getState({})
tracker.getState({ ackSeq = saved.seq, runtimeId = "test" })
remove(existing)
add(existing, workspace)
local moved = tracker.getState({})
assert(table.find(moved.dirtyServices, "ReplicatedStorage") and table.find(moved.dirtyServices, "Workspace"), "both sides of cross-service move must remain pending")
remove(existing)
local removedMove = tracker.getState({})
assert(#removedMove.dirtyServices == 1 and removedMove.dirtyServices[1] == "ReplicatedStorage", "cancel only the unpublished destination, not the saved source deletion")
print("Pending changes: 15,200 transient instances, duplicate identities, moves and delayed acknowledgments passed")
local beforeGeometry = tracker.serviceGeneration("ReplicatedStorage")
deferred = {}
tracker.beginSuppress()
for _, requested in { "Hull", "Box", "Hull", "Box" } do
	tracker.expectPropertyEvent(mesh, "CollisionFidelity", requested)
	mesh.Changed:Fire("CollisionFidelity")
	flushDeferred() -- Cooking is still pending when the deferred signal runs.
	mesh.CollisionFidelity = requested -- No final engine signal.
	tracker.samplePropertyChange(mesh, "CollisionFidelity")
	assert(tracker.serviceGeneration("ReplicatedStorage") == beforeGeometry,
		"verified cooking completion must not leave a stale fingerprint for the next transaction")
end
tracker.expectPropertyEvent(mesh, "CollisionFidelity", "Hull")
mesh.Changed:Fire("CollisionFidelity") -- Async setter reports its unchanged old value first.
mesh.CollisionFidelity = "Hull"
mesh.Changed:Fire("CollisionFidelity")
flushDeferred()
assert(tracker.serviceGeneration("ReplicatedStorage") == beforeGeometry, "unchanged async pre-write event is not a concurrent edit")
mesh.CollisionFidelity = "Box" -- A genuine change whose notification has not arrived yet.
tracker.expectPropertyEvent(mesh, "CollisionFidelity", "Hull")
mesh.Changed:Fire("CollisionFidelity")
flushDeferred()
assert(tracker.serviceGeneration("ReplicatedStorage") > beforeGeometry, "expectation must not overwrite an established fingerprint")
mesh.CollisionFidelity = "Hull"
mesh.Changed:Fire("CollisionFidelity")
flushDeferred()
local beforeBox = tracker.serviceGeneration("ReplicatedStorage")
mesh.Changed:Fire("CollisionFidelity") -- Box only notifies before changing its value.
mesh.CollisionFidelity = "Box"
assert(tracker.serviceGeneration("ReplicatedStorage") == beforeBox)
flushDeferred()
assert(tracker.serviceGeneration("ReplicatedStorage") > beforeBox, "pre-setter notification must capture the final Box value")
tracker.endSuppress(0)
-- A manual native write can finish after both engine samples saw its old value.
resetPending()
mesh.Changed:Fire("CollisionFidelity")
flushDeferred()
mesh.CollisionFidelity = "Hull"
tracker.samplePropertyChange(mesh, "CollisionFidelity")
local manualGeometry = tracker.getState({})
assert(manualGeometry.changeCount > 0, "completed manual native edits must remain pending")
tracker.beginSuppress()
tracker.expectPropertyEvent(mesh, "CollisionFidelity", "Box")
mesh.Changed:Fire("CollisionFidelity")
flushDeferred()
mesh.CollisionFidelity = "Box"
tracker.samplePropertyChange(mesh, "CollisionFidelity")
assert(tracker.serviceGeneration("ReplicatedStorage") == manualGeometry.seq,
	"a completed earlier edit must not become a false conflict in the next native transaction")
tracker.endSuppress(0)
tracker.stop()
deferred = nil
local restoredConfig = table.clone(trackerConfig)
restoredConfig.loadPendingStudioChanges = function()
	return { services = { "ReplicatedStorage" }, epoch = "prior", runtimeId = "previous" }
end
tracker = trackerModule.create(restoredConfig, { ReplicatedStorage = true })
tracker.getState({})
temporary = instance("Folder", "Temporary")
add(temporary, storage)
remove(temporary)
pending(1, "cancellation must not discard unknown changes restored after reconnect")
resetPending()
local crowd = instance("Folder", "Crowd")
for _ = 1, 3000 do instance("Folder", "Member", crowd) end
add(crowd, storage)
local whole = pending(2, "more instances than the log holds are the service's, not entries of their own")
instance("Folder", "Late", crowd)
storage.DescendantAdded:Fire(crowd.children[#crowd.children])
tracker.getState({ ackSeq = whole.seq, runtimeId = "test" })
assert(tracker.pendingChangeCount() > 0, "what came after a capture of so many must stay pending")
remove(crowd)
tracker.getState({ ackSeq = tracker.getState({}).seq, runtimeId = "test" })
pending(0, "so many removals acknowledged")
crowd = instance("Folder", "Crowd")
add(crowd, storage)
assert(pending(1, "an addition after that has its entry again").changes[1].path == "ReplicatedStorage.Crowd")
tracker.stop()
print("Corner property tracking: 200 coupled writes, legacy writes, cancellation and genuine concurrent edits passed")

-- A real DataModel.ItemChanged reports property names even for ValueBase.
-- Keep the fallback workload above, then verify shared observation separately.
testGame.ItemChanged = signal()
tracker = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
tracker.configurePropertyCandidates({ Part = { "Transparency" }, StringValue = { "Value" }, MeshPart = { "CollisionFidelity", "FluidFidelity" } })
tracker.getState({})
assert(testGame.ItemChanged:Count() == 1)
do
	-- Studio tells of a FluidFidelity through ItemChanged before it takes it.
	local function take(value, token)
		testGame.ItemChanged:Fire(mesh, "FluidFidelity")
		if token then
			token.writing = nil -- the setter ends here
		end
		assert(mesh.Changed:Count() == 1)
		mesh.FluidFidelity = value
		mesh.Changed:Fire("FluidFidelity")
		assert(mesh.Changed:Count() == 0, "one signal tells what it became")
	end
	mesh.FluidFidelity = "Automatic"
	take("UseCollisionGeometry")
	resetPending()
	take("Automatic")
	local own = tracker.getState({})
	assert(own.changeCount == 1, "Studio's own change is seen")
	tracker.beginSuppress()
	local token = tracker.expectPropertyEvent(mesh, "FluidFidelity", "UseCollisionGeometry")
	token.writing = true
	take("UseCollisionGeometry", token)
	assert(tracker.serviceGeneration("ReplicatedStorage") == own.seq, "a push that takes it back is no change of Studio's")
	tracker.endSuppress(0)
	resetPending()
	-- A push writes while nothing is tracked, and what the value was before it
	-- tells nothing of a later signal.
	tracker.stop()
	sibling.Transparency = 0.5
	tracker.expectPropertyEvent(sibling, "Transparency", 0)
	sibling.Transparency = 0
	tracker.getState({})
	local before = tracker.serviceGeneration("ReplicatedStorage")
	deferred = {}
	tracker.noteWriting(sibling)
	testGame.ItemChanged:Fire(sibling, "Transparency")
	assert(tracker.serviceGeneration("ReplicatedStorage") == before, "a signal beside a write is no change where none is known")
	flushDeferred()
	deferred = nil
end
assert(moving.Changed:Count() == 0 and moving.AttributeChanged:Count() == 1)
assert(value:GetPropertyChangedSignal("Parent"):Count() == 0)
tracker.beginChangeJournal("shared", { "ReplicatedStorage" })
for index = 1, 200 do
	value.Value = tostring(index)
	testGame.ItemChanged:Fire(value, "Value")
	local records = tracker.drainChangeJournal("shared")
	assert(#records == 1 and records[1].properties.Value.value == tostring(index))
end
local generationBeforeExpected = tracker.serviceGeneration("ReplicatedStorage")
tracker.beginSuppress()
tracker.expectPropertyEvent(value, "Value", "expected")
value.Value = "expected"
testGame.ItemChanged:Fire(value, "Value")
assert(tracker.serviceGeneration("ReplicatedStorage") == generationBeforeExpected)
tracker.endSuppress(0)
value.Name = "RenamedValue"
testGame.ItemChanged:Fire(value, "Name")
assert(tracker.serviceGeneration("ReplicatedStorage") > generationBeforeExpected)
moving.GetAttribute = function() return 17 end
moving.GetAttributes = function() return { Probe = 17 } end
moving.AttributeChanged:Fire("Probe")
local records = tracker.drainChangeJournal("shared")
local attributeFound = false
for _, record in records do
	if record.instance == moving and record.attributes.Probe then
		attributeFound = record.attributes.Probe.value == 17
	end
end
assert(attributeFound, "shared properties must retain separate attribute observation")
tracker.stop()
assert(testGame.ItemChanged:Count() == 0 and moving.AttributeChanged:Count() == 0)
print("Shared property observation: ValueBase changes, rename, expectations, attributes and teardown passed")

do
	local history = services.ChangeHistoryService
	history.OnUndo, history.OnRedo, history.OnRecordingFinished = signal(), signal(), signal()
	local step, now = nil, 0
	history.GetCanUndo = function() return step ~= nil, step end
	dependencies.BridgePace = { unixMillis = function() return now end }
	testGame.FindService = function(_, name) return services[name] end
	testGame.ItemChanged = signal()
	capturedDelays = {}
	tracker = luau.load(trackerSource, { environment = trackerEnvironment })().create(trackerConfig, { ReplicatedStorage = true })
	assert(tracker.changedAt() == nil, "only a watched place says when it changed")
	tracker.watchChanges()
	assert(tracker.changedAt() == 0)
	local outside = instance("Folder", "Outside", services.CoreGui)
	for name, row in {
		property = { true, function() testGame.ItemChanged:Fire(value, "Value") end },
		attribute = { true, function() step = "Edit Attribute" end },
		added = { true, function() testGame.DescendantAdded:Fire(moving) end },
		removed = { true, function() storage.DescendantRemoving:Fire(moving) end },
		undo = { true, function() history.OnUndo:Fire("Move") end },
		groups = { true, function()
			local haveChanged = trackerConfig.collisionGroups.haveChanged
			trackerConfig.collisionGroups.haveChanged = function() return true end
			tracker.noteCollisionGroups()
			trackerConfig.collisionGroups.haveChanged = haveChanged
		end },
		push = { true, function() tracker.beginSuppress() tracker.endSuppress(0) end },
		runtime = { false, function() testGame.ItemChanged:Fire(gui, "AbsoluteSize") end },
		interface = { false, function() testGame.ItemChanged:Fire(outside, "Name") end },
		firstRead = { false, function() step = "rbx (read)" end },
		ownChange = { false, function() step = "Move" tracker.changedAt() now += 1 step = "Move (read)" end },
		service = { false, function() testGame.DescendantAdded:Fire(storage) end },
		read = { false, function() end },
	} do
		local changes, change = row[1], row[2]
		now += 1
		change()
		assert((tracker.changedAt() == now) == changes, `{name}: a save writes {if changes then "this" else "nothing of this"}`)
		for _, entry in capturedDelays do entry.callback() end
		table.clear(capturedDelays)
		assert(testGame.ItemChanged:Count() == 1, `{name} must leave one observer`)
	end
	storage.DescendantRemoving = signal()
	capturedDelays = nil
end
print("Unsaved changes: edits, undo steps and pushes count, reads, runtime values and new services do not")

do
	local groups, last = "one", "one"
	local none = trackerConfig.collisionGroups
	trackerConfig.collisionGroups = {
		haveChanged = function() local changed = groups ~= last last = groups return changed end,
		read = function() return groups end,
		encode = function(data) return { _type = "BinaryString", base64 = data } end,
	}
	testGame.ItemChanged = signal()
	tracker = trackerModule.create(trackerConfig, { ReplicatedStorage = true, Workspace = true })
	tracker.configurePropertyCandidates({ Workspace = { "Gravity" } })
	local exported = {}
	tracker.observeExports(function() end, function(item, property) table.insert(exported, `{item.Name}.{property}`) end)
	tracker.getState({ services = { "ReplicatedStorage", "Workspace" } })
	local function changes(data, own)
		local before = tracker.serviceGeneration("Workspace")
		groups = data
		tracker.noteCollisionGroups()
		tracker.noteCollisionGroups()
		assert(#exported == 1 and exported[1] == "Workspace.CollisionGroupData", "an export must read changed groups once more")
		table.clear(exported)
		local found = tracker.getState({ start = false }).propertyChanges
		assert(#found == (if own then 0 else 1) and (tracker.serviceGeneration("Workspace") > before) == not own)
		if not own then
			assert(found[1].property == "CollisionGroupData" and found[1].value.base64 == data)
			tracker.getState({ start = false, clearPending = true })
		end
	end
	changes("two", false)
	tracker.beginSuppress()
	tracker.expectPropertyEvent(workspace, "CollisionGroupData", "three")
	changes("three", true)
	tracker.endSuppress(0)
	changes("four", false)
	tracker.stop()
	trackerConfig.collisionGroups = none
end
print("Collision groups: a change in Studio is told once, a push's own is not")

do
	local none = trackerConfig.quietValues
	local told = { looks = 0, glances = 0 }
	trackerConfig.currentCommand = function() return "this command" end
	trackerConfig.quietValues = { create = function(_, isSynced, note, command, isGlancing)
		told.isSynced, told.note, told.command, told.isGlancing = isSynced, note, command, isGlancing
		local quiet = none.create()
		quiet.glance = function()
			told.glances += 1
			return 1
		end
		quiet.look = function()
			told.looks += 1
		end
		quiet.came = function(item) told.came = item end
		quiet.wrote = function(item) told.wrote = item end
		return quiet
	end }
	testGame.ItemChanged = signal()
	tracker = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
	tracker.configurePropertyCandidates({ FloatCurve = { "Name" } })
	local exported = {}
	tracker.observeExports(function() end, function(item, property) table.insert(exported, `{item.Name}.{property}`) end)
	tracker.getState({ services = { "ReplicatedStorage" } })
	local curve = instance("FloatCurve", "Curve", storage)
	assert(told.isSynced(curve) and not told.isSynced(instance("FloatCurve", "Loose", nil)))
	local before = tracker.serviceGeneration("ReplicatedStorage")
	told.note(curve, "ValuesAndTimes")
	assert(#exported == 1 and exported[1] == "Curve.ValuesAndTimes", "an export must read the keys of the curve again")
	assert(tracker.serviceGeneration("ReplicatedStorage") > before, "Live Sync must hear of the keys of a curve")
	storage.DescendantAdded:Fire(curve)
	tracker.expectPropertyEvent(curve, "Name", "Curve")
	assert(told.came == curve and told.wrote == curve, "what comes and what is written must reach the comparison")
	assert(told.command() == "this command" and told.glances == 0)
	local wait = coroutine.create(function() tracker.getState({ start = false, compact = true, waitSeconds = 25 }, "wait") end)
	tracker.getState({ reset = true })
	local task = trackerEnvironment.task
	local spawn = task.spawn
	task.spawn, task.wait = function(run) assert(coroutine.resume(coroutine.create(run))) end, coroutine.yield
	assert(told.isGlancing() and coroutine.resume(wait) and told.glances > 0, "Live Sync must have them compared while it waits")
	task.spawn, task.wait = spawn, nil
	tracker.cancelWait()
	tracker.stop()
	assert(not told.isGlancing(), "without Live Sync nobody compares them but a command")
	trackerConfig.quietValues, trackerConfig.currentCommand = none, nil
end
print("Values without events: a change reaches exports and Live Sync")

for _, shared in { false, true } do
	testGame.ItemChanged = if shared then signal() else nil
	for index = 1, 30 do
		tracker = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
		local exportEvents = 0
		local withExports = index % 2 == 0
		if withExports then
			tracker.observeExports(function(serviceName)
				assert(serviceName == "ReplicatedStorage")
				exportEvents += 1
			end, function()
				exportEvents += 1
			end)
		end
		tracker.getState({})
		assert(storage.DescendantAdded:Count() == 1 and storage.DescendantRemoving:Count() == 1)
		if shared then assert(testGame.ItemChanged:Count() == 1) end
		assert(moving.AttributeChanged:Count() == 1)
		assert(moving.Changed:Count() == (if shared then 0 else 1))
		local generation = tracker.serviceGeneration("ReplicatedStorage")
		moving.GetAttribute = function() return index end
		moving.AttributeChanged:Fire("Probe")
		assert(tracker.serviceGeneration("ReplicatedStorage") > generation)
		tracker.getState({ stop = true })
		assert(moving.AttributeChanged:Count() == 0 and moving.Changed:Count() == 0)
		local before = exportEvents
		storage.DescendantAdded:Fire(moving)
		storage.DescendantRemoving:Fire(moving)
		if shared then testGame.ItemChanged:Fire(moving, "Name") end
		assert(exportEvents == before + (if withExports then (if shared then 3 else 2) else 0))
		tracker.getState({})
		assert(moving.AttributeChanged:Count() == 1 and storage.DescendantAdded:Count() == 1)
		tracker.stop()
		assert(moving.AttributeChanged:Count() == 0 and moving.Changed:Count() == 0)
		assert(value:GetPropertyChangedSignal("Parent"):Count() == 0)
		assert(storage.DescendantAdded:Count() == 0 and storage.DescendantRemoving:Count() == 0)
		if shared then assert(testGame.ItemChanged:Count() == 0) end
	end
end
print("Tracker restart: attributes and listener cleanup passed in both observation modes")

-- Initial indexing must retain source-bearing ancestors and use the same
-- export filter for both the instance list and the non-Archivable count.
local codeRoot = instance("Folder", "CodeRoot", storage)
local codeBranch = instance("Folder", "CodeBranch", codeRoot)
local nestedScript = instance("ModuleScript", "Nested", codeBranch)
local emptyBranch = instance("Folder", "EmptyBranch", codeRoot)
local indexedConfig = table.clone(trackerConfig)
indexedConfig.LUA_SOURCE_CLASS = { ModuleScript = true }
indexedConfig.includeExportInstance = function(_, target) return target ~= sibling end
sibling.Archivable = false
moving.Archivable = false
tracker = trackerModule.create(indexedConfig, { ReplicatedStorage = true })
tracker.setOptions({ onlyCodeMode = true })
tracker.getState({})
assert(codeRoot.AttributeChanged:Count() == 1 and codeBranch.AttributeChanged:Count() == 1)
assert(nestedScript.AttributeChanged:Count() == 1 and emptyBranch.AttributeChanged:Count() == 0)
assert(moving.AttributeChanged:Count() == 0 and tracker.hasNonArchivable("ReplicatedStorage") == nil)
assert(#tracker.getState({ start = false }).dirtyServices == 0)
tracker.setOptions({ syncbackProperties = false })
testGame.ItemChanged:Fire(codeRoot, "Archivable")
testGame.ItemChanged:Fire(emptyBranch, "Name")
assert(#tracker.getState({ start = false }).dirtyServices == 0, "a held-back edit was told")
testGame.ItemChanged:Fire(codeRoot, "Name")
assert(#tracker.getState({ start = false }).dirtyServices == 1, "a rename is no value to hold back")
do
	local told = tracker.getState({ start = false })
	assert(told.syncbackProperties == false and told.onlyCodeMode == true)
	tracker.getState({ start = false, ackSeq = told.seq, runtimeId = trackerConfig.bridgeRuntimeId })
end
assert(#tracker.getState({ start = false }).dirtyServices == 0)
tracker.setOptions({ syncbackProperties = false, onlyCodeMode = true })
assert(#tracker.getState({ start = false }).dirtyServices == 0, "the same switches again told of an edit")
tracker.setOptions({ syncbackProperties = true, onlyCodeMode = false })
assert(#tracker.getState({ start = false }).dirtyServices == 1, "what the switches held back was not told")
assert(moving.AttributeChanged:Count() == 1 and sibling.AttributeChanged:Count() == 0)
assert(tracker.hasNonArchivable("ReplicatedStorage") == true)
local exported = tracker.exportInstances("ReplicatedStorage")
assert(exported[1] == storage and table.find(exported, moving) and not table.find(exported, sibling))
moving.Archivable = true
testGame.ItemChanged:Fire(moving, "Archivable")
assert(tracker.hasNonArchivable("ReplicatedStorage") == false, "excluded instances must not inflate the count")
tracker.invalidateExportCache("ReplicatedStorage")
assert(tracker.hasNonArchivable("ReplicatedStorage") == false)
assert(not table.find(tracker.exportInstances("ReplicatedStorage"), sibling))
do
	local getDescendants = storage.GetDescendants
	local scans = 0
	storage.GetDescendants = function(self)
		scans += 1
		return getDescendants(self)
	end
	-- Model the interval before deferred add/remove signals are delivered.
	local first = instance("Folder", "DeferredFirst", storage)
	local second = instance("Folder", "DeferredSecond", storage)
	first.Archivable = false
	second.Archivable = false
	tracker.invalidateExportCache("ReplicatedStorage")
	tracker.invalidateExportCache("ReplicatedStorage")
	assert(scans == 0, "invalidation must not rebuild the tree")
	assert(tracker.hasNonArchivable("ReplicatedStorage") == true)
	assert(scans == 1 and table.find(tracker.exportInstances("ReplicatedStorage"), first))
	assert(scans == 1, "count and instance list must share one refresh")
	storage.DescendantAdded:Fire(first)
	storage.DescendantAdded:Fire(second)
	assert(tracker.hasNonArchivable("ReplicatedStorage") == true)
	assert(scans == 2)
	for index, target in { first, second } do
		table.remove(storage.children, assert(table.find(storage.children, target)))
		target.Parent = nil
		tracker.invalidateExportCache("ReplicatedStorage")
		assert(tracker.hasNonArchivable("ReplicatedStorage") == (index == 1))
		assert(not table.find(tracker.exportInstances("ReplicatedStorage"), target))
		storage.DescendantRemoving:Fire(target)
		assert(tracker.hasNonArchivable("ReplicatedStorage") == (index == 1),
			"late removal must not erase another non-Archivable instance")
	end
	assert(scans == 6)
	storage.GetDescendants = getDescendants
end
tracker.setOptions({ onlyCodeMode = true })
deferred = {}
storage.DescendantRemoving:Fire(nestedScript)
table.remove(codeBranch.children, assert(table.find(codeBranch.children, nestedScript)))
nestedScript.Parent = nil
flushDeferred()
assert(codeRoot.AttributeChanged:Count() == 0 and codeBranch.AttributeChanged:Count() == 0)
tracker.stop()
deferred = nil
do
	-- Tracking asks the export filter once per instance; the export list
	-- waits for the export that reads it.
	local asked = 0
	local countingConfig = table.clone(trackerConfig)
	countingConfig.includeExportInstance = function()
		asked += 1
		return true
	end
	local counted = trackerModule.create(countingConfig, { ReplicatedStorage = true })
	counted.getState({})
	local walked = #storage:GetDescendants()
	assert(asked == walked, `starting tracking asked {asked} times for {walked} instances`)
	assert(#counted.exportInstances("ReplicatedStorage") == walked + 1 and asked == 2 * walked)
	counted.stop()
end
print("Tracker indexing: nested source counts, mode transitions, export filtering and Archivable changes passed")

-- Adding one subtree does not change the internal sibling order 2400 times.
tracker = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
tracker.configurePropertyCandidates({ Part = { "Transparency", "CFrame", "Color", "Label", "Unset", "Flag" } })
tracker.getState({ reset = true })
do
	local wrapper = instance("Folder", "DetachedWrapper")
	local root = instance("Folder", "DetachedRoot", wrapper)
	for _ = 1, 100 do instance("Part", "Child", root) end
	local getDescendants = root.GetDescendants
	root.GetDescendants = function() error("detached parent expectation must not scan its subtree") end
	tracker.beginSuppress()
	local token = tracker.expectParentChange(root, nil)
	assert(#token.tokens == 1, "retain only the root Parent expectation while detached")
	root.GetDescendants = getDescendants
	root.Parent = nil
	local generation = tracker.serviceGeneration("ReplicatedStorage")
	add(root, storage)
	assert(tracker.serviceGeneration("ReplicatedStorage") > generation, "detached preparation must not swallow a live addition")
	generation = tracker.serviceGeneration("ReplicatedStorage")
	remove(root)
	assert(tracker.serviceGeneration("ReplicatedStorage") > generation, "detached preparation must not swallow a later live removal")
	tracker.endSuppress(0)
	tracker.getState({ reset = true })
end
do
	-- Studio itself keeps the color of a description in a child.
	local description = instance("HumanoidDescription", "Described")
	add(description, storage)
	for index, written in { "value", "part", "nothing" } do
		local part = instance("BodyPartDescription", "BodyPartDescription")
		if written == "part" then
			add(part, description)
		end
		tracker.beginSuppress()
		if written == "value" then
			tracker.expectPropertyEvent(description, "HeadColor", roblox.Color3.new(1, 0, 0))
		elseif written == "part" then
			tracker.expectParentChange(part, nil)
		end
		local generation = tracker.serviceGeneration("ReplicatedStorage")
		if written == "value" then
			add(part, description)
		end
		if written ~= "nothing" then
			remove(part)
		end
		description.HeadColor = roblox.Color3.new(0, index / 4, 0)
		tracker.samplePropertyChange(description, "HeadColor")
		assert((tracker.serviceGeneration("ReplicatedStorage") == generation) == (written ~= "nothing"), `written {written}`)
		tracker.endSuppress(0)
		tracker.getState({ reset = true })
	end
	remove(description)
	tracker.getState({ reset = true })
end
local deepRoot = instance("Folder", "DeepRoot")
local deepParent = deepRoot
local ancestorVisits = 0
for index = 1, 24 do
	deepParent = instance("Folder", `Depth{index}`, deepParent)
	local isDescendant = deepParent.IsDescendantOf
	deepParent.IsDescendantOf = function(self, ancestor)
		ancestorVisits += 1
		return isDescendant(self, ancestor)
	end
end
tracker.beginSuppress()
tracker.expectParentChange(deepRoot, storage)
add(deepRoot, storage, true)
tracker.endSuppress(0)
ancestorVisits = 0
local wide = instance("Folder", "Wide")
for _ = 1, 2400 do
	local child = instance("Part", "Duplicate", wide)
	child.Transparency = 0
	child.CFrame = roblox.CFrame.new(1, 2, 3)
	child.Color = roblox.Color3.new(0.1, 0.2, 0.3)
	child.Label = string.rep("unchanged", 32)
	child.Flag = false
end
local siblingScans = 0
function wide:GetChildren()
	siblingScans += 1
	return self.children
end
local connectedBeforeWide = tracker.getState({}).connectedInstances
tracker.beginSuppress()
tracker.expectParentChange(wide, deepParent)
add(wide, deepParent, true)
tracker.endSuppress(0)
assert(tracker.getState({}).connectedInstances - connectedBeforeWide == 2401,
	"descendant-first attachment must connect the ancestors reached through a child event")
assert(siblingScans <= 2, `bulk attachment rescanned siblings {siblingScans} times`)
assert(ancestorVisits < 30, `bulk attachment revisited connected ancestors {ancestorVisits} times`)
assert(tracker.pendingChangeCount() == 0)
tracker.beginChangeJournal("wide", { "ReplicatedStorage" })
local last = wide.children[#wide.children]
for _, property in { "Transparency", "CFrame", "Color", "Label", "Unset", "Flag" } do
	testGame.ItemChanged:Fire(last, property)
end
assert(#tracker.drainChangeJournal("wide") == 0, "lazy baselines must suppress unchanged first events")
last.Unset = "nil"
last.Flag = true
testGame.ItemChanged:Fire(last, "Unset")
testGame.ItemChanged:Fire(last, "Flag")
local primitiveJournal = tracker.drainChangeJournal("wide")
assert(#primitiveJournal == 1 and primitiveJournal[1].properties.Unset.value == "nil"
	and primitiveJournal[1].properties.Flag.value == true, "raw nil/false baselines must not hide first edits")
last.CFrame = roblox.CFrame.new(4, 5, 6)
testGame.ItemChanged:Fire(last, "CFrame")
assert(#tracker.drainChangeJournal("wide") == 1, "lazy baseline must retain a changed first event")
last.Transparency = 0.25
testGame.ItemChanged:Fire(last, "Transparency")
local journal = tracker.drainChangeJournal("wide")
assert(#journal == 1 and journal[1].pathOrdinals[#journal[1].pathOrdinals] == 2400)
local removed = wide.children[1]
deferred = {}
remove(removed)
testGame.ItemChanged:Fire(removed, "Parent")
flushDeferred()
deferred = nil
tracker.drainChangeJournal("wide")
last.Transparency = 0.5
testGame.ItemChanged:Fire(last, "Transparency")
journal = tracker.drainChangeJournal("wide")
assert(#journal == 1 and journal[1].pathOrdinals[#journal[1].pathOrdinals] == 2399)
-- A burst of additions under one parent walks its siblings once at most, and
-- each child still takes the ordinal of its place among its namesakes.
siblingScans = 0
local burst = {}
for index = 1, 600 do
	burst[index] = instance("Part", if index % 3 == 0 then "Other" else "Duplicate")
	add(burst[index], wide)
end
local removedFromBurst = burst[2]
deferred = {}
remove(removedFromBurst)
testGame.ItemChanged:Fire(removedFromBurst, "Parent")
flushDeferred()
deferred = nil
local late = instance("Part", "Duplicate")
add(late, wide)
journal = tracker.drainChangeJournal("wide")
local burstOrdinals = {}
for _, record in journal do
	if record.structural and record.instance ~= removedFromBurst then
		burstOrdinals[record.instance] = record.pathOrdinals[#record.pathOrdinals]
	end
end
local namesakes = {}
for _, child in wide.children do
	namesakes[child.Name] = (namesakes[child.Name] or 0) + 1
	if child == late or table.find(burst, child) then
		assert(burstOrdinals[child] == namesakes[child.Name] or child ~= late and child.Name == "Duplicate"
			and burstOrdinals[child] == namesakes[child.Name] + 1,
			`added sibling {namesakes[child.Name]} of {child.Name} recorded ordinal {burstOrdinals[child]}`)
	end
end
assert(burstOrdinals[late] == namesakes.Duplicate, "an addition after a removal must read its siblings anew")
assert(siblingScans <= 3, `an addition burst rescanned siblings {siblingScans} times`)
-- A namesake nothing listens to moves in beside them, which only ItemChanged
-- reports: the next addition is numbered behind it.
local ghost = instance("Part", "Duplicate")
trackerConfig.shouldIgnoreInstance = function(item) return item == ghost end
local function enter(item, parent)
	item.Parent = parent
	table.insert(parent.children, item)
	testGame.ItemChanged:Fire(item, "Parent")
	storage.DescendantAdded:Fire(item)
end
enter(ghost, deepParent)
table.remove(deepParent.children, assert(table.find(deepParent.children, ghost)))
table.insert(wide.children, ghost)
ghost.Parent = wide
testGame.ItemChanged:Fire(ghost, "Parent")
local behind = instance("Part", "Duplicate")
enter(behind, wide)
siblingScans = 0
local following = instance("Part", "Duplicate")
enter(following, wide)
journal = tracker.drainChangeJournal("wide")
trackerConfig.shouldIgnoreInstance = function() return false end
local foundBehind = 0
for _, record in journal do
	if record.instance == behind or record.instance == following then
		local expected = namesakes.Duplicate + (if record.instance == behind then 2 else 3)
		assert(record.pathOrdinals[#record.pathOrdinals] == expected,
			`an addition behind an unobserved move recorded ordinal {record.pathOrdinals[#record.pathOrdinals]}, not {expected}`)
		foundBehind += 1
	end
end
assert(foundBehind == 2 and siblingScans == 0, `an addition after the repair rescanned siblings {siblingScans} times`)
tracker.stop()
remove(wide)
remove(deepRoot)
print("Bulk subtree tracking: bounded ancestor/sibling scans, exact duplicate ordinals and subsequent deletion preserved")

-- One that leaves two parents within one script run leaves both to be numbered
-- anew, though its going was numbered while it still stood there.
do
	tracker = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
	tracker.getState({ reset = true })
	local first, second = instance("Folder", "First"), instance("Folder", "Second")
	local passing = instance("Part", "Passing", first)
	add(first, storage)
	add(second, storage)
	deferred = {}
	for _, parent in { first, second } do
		if passing.Parent ~= parent then add(passing, parent) end
		storage.DescendantRemoving:Fire(passing)
		table.clear(parent.children)
		passing.Parent = nil
	end
	local ordinals = tracker.reviewState.ordinalCacheByParent
	for _, parent in { first, second } do ordinals[parent] = { ordinals = {}, counts = {} } end
	flushDeferred()
	deferred = nil
	assert(ordinals[first].dirtyFrame ~= nil and ordinals[second].dirtyFrame ~= nil, "a parent kept its ordinals")
	tracker.stop()
	remove(first)
	remove(second)
end

-- Parent observations compare object identity; names/ordinals have their own events.
tracker = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
tracker.getState({ reset = true })
local parentRoot = instance("Folder", "Parents")
local parentA = instance("Folder", "Duplicate", parentRoot)
local parentB = instance("Folder", "Duplicate", parentRoot)
local parentChild = instance("Part", "Child", parentA)
local parentLeaf = instance("Folder", "Leaf", parentChild)
tracker.beginSuppress()
tracker.expectParentChange(parentRoot, storage)
add(parentRoot, storage, true)
tracker.endSuppress(0)
tracker.beginChangeJournal("parents", { "ReplicatedStorage" })
for cycle = 1, 100 do
	parentRoot.Name = `Parents{cycle}`
	testGame.ItemChanged:Fire(parentRoot, "Name")
	tracker.drainChangeJournal("parents")
	testGame.ItemChanged:Fire(parentChild, "Parent")
	assert(#tracker.drainChangeJournal("parents") == 0, "ancestor rename invented a Parent change")
	table.remove(parentA.children, assert(table.find(parentA.children, parentChild)))
	table.insert(parentB.children, parentChild)
	parentChild.Parent = parentB
	testGame.ItemChanged:Fire(parentChild, "Parent")
	local records = tracker.drainChangeJournal("parents")
	assert(#records == 1 and records[1].properties.Parent.value == parentB, "same-named parent move was lost")
	tracker.beginSuppress()
	tracker.expectParentChange(parentChild, parentA)
	table.remove(parentB.children, assert(table.find(parentB.children, parentChild)))
	table.insert(parentA.children, parentChild)
	parentChild.Parent = parentA
	testGame.ItemChanged:Fire(parentChild, "Parent")
	assert(#tracker.drainChangeJournal("parents") == 0, "expected Parent move was reported as external")
	tracker.endSuppress(0)
end
tracker.beginSuppress()
tracker.expectPropertyEvent(parentChild, "parent", parentA)
testGame.ItemChanged:Fire(parentChild, "Parent")
for _, parent in { parentB, parentA } do
	table.remove(parentChild.Parent.children, assert(table.find(parentChild.Parent.children, parentChild)))
	table.insert(parent.children, parentChild)
	parentChild.Parent = parent
	testGame.ItemChanged:Fire(parentChild, "Parent")
	local records = tracker.drainChangeJournal("parents")
	assert(#records == 1 and records[1].properties.Parent.value == parent, "no-op expectation swallowed a later parent change")
end
tracker.expectParentChange(parentChild, parentB)
table.remove(parentA.children, assert(table.find(parentA.children, parentChild)))
table.insert(parentB.children, parentChild)
parentChild.Parent = parentB
testGame.ItemChanged:Fire(parentChild, "Parent")
remove(parentLeaf)
assert(#tracker.drainChangeJournal("parents") == 1, "a move within the service hid the removal of what stood below")
tracker.endSuppress(0)
tracker.stop()
remove(parentRoot)
print("Parent baselines: 100 ancestor renames, same-named parent moves and exact expected moves passed")

tracker = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
tracker.configurePropertyCandidates({ ObjectValue = { "Value" }, Part = { "Name" } })
tracker.getState({ reset = true })
local referenceRoot = instance("Folder", "References")
local referenced = instance("Part", "Same", referenceRoot)
local otherReferenced = instance("Part", "Same", referenceRoot)
local holder = instance("ObjectValue", "Holder", referenceRoot)
holder.Value = referenced
tracker.beginSuppress()
tracker.expectParentChange(referenceRoot, storage)
add(referenceRoot, storage, true)
tracker.endSuppress(0)
tracker.beginChangeJournal("references", { "ReplicatedStorage" })
for cycle = 1, 100 do
	referenced.Name = `Renamed{cycle}`
	testGame.ItemChanged:Fire(referenced, "Name")
	assert(tracker.getState({ start = false }).referencePathsMayChange, "rename must still refresh exported references")
	tracker.drainChangeJournal("references")
	testGame.ItemChanged:Fire(holder, "Value")
	assert(#tracker.drainChangeJournal("references") == 0, "referent rename invented a Ref edit")
	holder.Value = otherReferenced
	testGame.ItemChanged:Fire(holder, "Value")
	local records = tracker.drainChangeJournal("references")
	assert(#records == 1 and records[1].properties.Value.value == otherReferenced, "new Ref identity was lost")
	tracker.beginSuppress()
	tracker.expectPropertyEvent(holder, "Value", referenced)
	holder.Value = referenced
	testGame.ItemChanged:Fire(holder, "Value")
	assert(#tracker.drainChangeJournal("references") == 0, "expected Ref assignment became an outside edit")
	tracker.endSuppress(0)
end
tracker.beginSuppress()
local samePathObject = table.clone(referenced)
holder.Value = samePathObject
testGame.ItemChanged:Fire(holder, "Value")
local replacementRecords = tracker.drainChangeJournal("references")
assert(#replacementRecords == 1 and replacementRecords[1].properties.Value.value == samePathObject,
	"distinct objects with identical names, parents and values must not compare equal")
tracker.expectPropertyEvent(holder, "Value", referenced)
holder.Value = referenced
testGame.ItemChanged:Fire(holder, "Value")
assert(#tracker.drainChangeJournal("references") == 0)
local referenceToken = tracker.expectPropertyEvent(holder, "Value", otherReferenced)
tracker.cancelExpectedEvent(referenceToken)
holder.Value = otherReferenced
testGame.ItemChanged:Fire(holder, "Value")
local referenceRecords = tracker.drainChangeJournal("references")
assert(#referenceRecords == 1 and referenceRecords[1].properties.Value.value == otherReferenced)
tracker.endSuppress(0)
tracker.stop()
remove(referenceRoot)
print("Reference baselines: 100 referent renames, identity changes, expected assignments and cancellation passed")

local previousDescriptor = dependencies.RbxDom.findCanonicalPropertyDescriptor
dependencies.RbxDom.findCanonicalPropertyDescriptor = function(class, name)
	if name == "Origin" or name == "Pivot Offset" then
		return { className = "PVInstance", scriptability = "None", serialization = "DoesNotSerialize" }
	elseif name == "SavedProtected" then
		return { className = "PVInstance", scriptability = "None", serialization = "Serializes" }
	elseif name == "OtherDisplay" then
		return { className = "OtherClass", scriptability = "None", serialization = "DoesNotSerialize" }
	end
	return previousDescriptor(class, name)
end
tracker = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
tracker.configurePropertyCandidates({ Part = { "Origin", "Pivot Offset", "PivotOffset", "SavedProtected", "OtherDisplay", "Unknown" },
	Model = { "Scale" } })
tracker.getState({ reset = true })
local pivotRoot = instance("Folder", "PivotBaseline")
local reads = {}
local pivotPart = setmetatable(instance("Part", "Part", pivotRoot), { __index = function(_, name)
	if name == "Origin" or name == "Pivot Offset" or name == "SavedProtected" or name == "OtherDisplay" or name == "Unknown" then
		reads[name] = (reads[name] or 0) + 1
		error("no direct getter")
	end
	return nil
end })
pivotPart.PivotOffset = roblox.CFrame.new()
local scaledModel = instance("Model", "Model", pivotRoot)
local scale = 1
function scaledModel:GetScale() return scale end
tracker.beginSuppress()
tracker.expectParentChange(pivotRoot, storage)
add(pivotRoot, storage, true)
tracker.endSuppress(0)
assert(reads.Origin == nil and reads["Pivot Offset"] == nil, "priming attempted inspector-only getters")
assert(reads.SavedProtected == 1 and reads.OtherDisplay == 1 and reads.Unknown == 1,
	"virtual-pivot optimization discarded saved, unrelated or unknown properties")
tracker.beginChangeJournal("pivot-baselines", { "ReplicatedStorage" })
testGame.ItemChanged:Fire(pivotPart, "PivotOffset")
testGame.ItemChanged:Fire(scaledModel, "Scale")
assert(#tracker.drainChangeJournal("pivot-baselines") == 0, "real pivot/scale baselines were omitted")
pivotPart.PivotOffset = roblox.CFrame.new(1, 2, 3)
scale = 2
testGame.ItemChanged:Fire(pivotPart, "PivotOffset")
testGame.ItemChanged:Fire(scaledModel, "Scale")
local pivotRecords = tracker.drainChangeJournal("pivot-baselines")
assert(#pivotRecords == 2 and pivotRecords[1].properties.PivotOffset.value == pivotPart.PivotOffset
	and pivotRecords[2].properties.Scale.value == 2)
tracker.stop()
remove(pivotRoot)
dependencies.RbxDom.findCanonicalPropertyDescriptor = previousDescriptor
print("Pivot baselines: virtual inspector fields skipped, saved/unknown fields attempted, real pivot and scale edits retained")

do
	tracker = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
	tracker.configurePropertyCandidates({ Part = {
		"CFrame", "Position", "Orientation", "Rotation", "Color", "BrickColor", "Color3uint8",
		"AssemblyLinearVelocity", "CurrentPhysicalProperties", "Flag", "Unset",
	}, Beam = { "Texture", "TextureContent" }, DragDetector = { "Axis", "Orientation" }, AlignOrientation = { "CFrame", "PrimaryAxis" },
		Attachment = { "CFrame", "WorldAxis" } })
	tracker.getState({ reset = true })
	local root = instance("Folder", "CanonicalBaselines")
	local views = { DragDetector = { "Axis", "Orientation" }, AlignOrientation = { "PrimaryAxis", "CFrame" }, Attachment = { "WorldAxis", "CFrame" } }
	for class, view in views do
		view.instance = instance(class, `Viewed{class}`, root)
		view.instance[view[1]], view.instance[view[2]] = "axis", "saved"
	end
	local parts, valuesByPart, readsByPart = {}, {}, {}
	for i = 1, 100 do
		local values = { CFrame = roblox.CFrame.new(i, 0, 0), Color = roblox.Color3.new(0.1, 0.2, 0.3), Flag = false }
		local readsForPart = {}
		local part = setmetatable(instance("Part", `Part{i}`, root), { __index = function(_, name)
			readsForPart[name] = (readsForPart[name] or 0) + 1
			return values[name]
		end })
		parts[i], valuesByPart[part], readsByPart[part] = part, values, readsForPart
	end
	local fallbackReads = {}
	local fallbackTexture = "rbxassetid://123"
	local fallbackBeam = setmetatable(instance("Beam", "LegacyTexture", root), { __index = function(_, name)
		fallbackReads[name] = (fallbackReads[name] or 0) + 1
		if name == "TextureContent" then error("canonical getter unavailable") end
		return if name == "Texture" then fallbackTexture else nil
	end })
	tracker.beginSuppress()
	tracker.expectParentChange(root, storage)
	add(root, storage, true)
	tracker.endSuppress(0)
	tracker.beginChangeJournal("canonical-baselines", { "ReplicatedStorage" })
	for class, view in views do
		testGame.ItemChanged:Fire(view.instance, view[1])
		assert(#tracker.drainChangeJournal("canonical-baselines") == 0, class)
		view.instance[view[1]], view.instance[view[2]] = "turned", "other"
		testGame.ItemChanged:Fire(view.instance, view[1])
		local records = tracker.drainChangeJournal("canonical-baselines")
		assert(#records == 1 and records[1].properties[view[1]] == nil and records[1].properties[view[2]].value == "other",
			`{class}.{view[1]} is only another view of {view[2]}`)
	end
	for _, part in parts do
		local propertyReads = readsByPart[part]
		assert(propertyReads.CFrame == 1 and propertyReads.Color == 1, "canonical baseline read more than once")
		assert(propertyReads.Position == nil and propertyReads.Rotation == nil and propertyReads.Orientation == nil
			and propertyReads.BrickColor == nil and propertyReads.Color3uint8 == nil, "read alias after canonical getter succeeded")
		assert(propertyReads.AssemblyLinearVelocity == nil and propertyReads.CurrentPhysicalProperties == nil,
			"read a property the change tracker unconditionally ignores")
		assert(propertyReads.Flag == 1 and propertyReads.Unset == 1)
		for _, name in { "CFrame", "Position", "Orientation", "Rotation", "Color", "BrickColor", "Flag", "Unset" } do
			testGame.ItemChanged:Fire(part, name)
		end
	end
	assert(fallbackReads.TextureContent == 1 and fallbackReads.Texture == 1, "lost or repeated raw alias fallback")
	assert(#tracker.drainChangeJournal("canonical-baselines") == 0, "first unchanged alias became an outside edit")
	-- Actual unreadable events remain guarded even when priming found a raw fallback.
	testGame.ItemChanged:Fire(fallbackBeam, "Texture")
	local unreadableRecords = tracker.drainChangeJournal("canonical-baselines")
	assert(#unreadableRecords == 1 and unreadableRecords[1].instance == fallbackBeam
		and unreadableRecords[1].properties.TextureContent.captured == false)
	for _, part in parts do
		local values = valuesByPart[part]
		values.CFrame = roblox.CFrame.new(4, 5, 6)
		values.Color = roblox.Color3.new(0.5, 0.6, 0.7)
		values.Flag = true
		values.Unset = "set"
		for _, name in { "Position", "CFrame", "BrickColor", "Color", "Flag", "Unset" } do
			testGame.ItemChanged:Fire(part, name)
		end
	end
	local records = tracker.drainChangeJournal("canonical-baselines")
	assert(#records == 100, "canonical baseline deduplication lost a real edit")
	for _, record in records do
		assert(record.properties.CFrame.value == roblox.CFrame.new(4, 5, 6)
			and record.properties.Color.value == roblox.Color3.new(0.5, 0.6, 0.7)
			and record.properties.Flag.value == true and record.properties.Unset.value == "set")
	end
	tracker.beginSuppress()
	for i, part in parts do
		local target = roblox.CFrame.new(i, 10, 20)
		local token = tracker.expectPropertyEvent(part, "CFrame", target)
		valuesByPart[part].CFrame = target
		for _, name in if i % 2 == 0 then { "Position", "Orientation", "CFrame", "Rotation" }
			else { "CFrame", "Rotation", "Position", "Orientation" } do
			testGame.ItemChanged:Fire(part, name)
		end
		assert(not token.active, "alias-first own write did not consume its exact canonical expectation")
	end
	assert(#tracker.drainChangeJournal("canonical-baselines") == 0, "own CFrame alias became an outside edit")
	for _, part in parts do
		local cancelled = tracker.expectPropertyEvent(part, "CFrame", roblox.CFrame.new(50, 60, 70))
		tracker.cancelExpectedEvent(cancelled)
		valuesByPart[part].CFrame = roblox.CFrame.new(50, 60, 70)
		testGame.ItemChanged:Fire(part, "Orientation")
	end
	local cancelledRecords = tracker.drainChangeJournal("canonical-baselines")
	assert(#cancelledRecords == 100)
	for _, record in cancelledRecords do
		assert(record.properties.CFrame.value == roblox.CFrame.new(50, 60, 70) and record.properties.Orientation == nil)
	end
	local first = parts[1]
	local expected = tracker.expectPropertyEvent(first, "CFrame", roblox.CFrame.new(80, 90, 100))
	valuesByPart[first].CFrame = roblox.CFrame.new(1, 2, 3)
	testGame.ItemChanged:Fire(first, "Rotation")
	local outsideRecords = tracker.drainChangeJournal("canonical-baselines")
	assert(expected.active and #outsideRecords == 1
		and outsideRecords[1].properties.CFrame.value == roblox.CFrame.new(1, 2, 3))
	tracker.cancelExpectedEvent(expected)
	tracker.endSuppress(0)
	tracker.stop()
	remove(root)
end

-- What Renium writes is expected under the names it changes and no other, and a
-- write that changed nothing is no edit when Studio tells of it all the same.
do
	local holder = instance("Folder", "Expected", storage)
	local light, part, folder = instance("Lighting", "Light", holder), instance("Part", "Part", holder), instance("Folder", "Folder", holder)
	light.ClockTime, light.TimeOfDay, light.Brightness, part.CFrame = 14, "14:00:00", 1, roblox.CFrame.new(1, 2, 3)
	folder.ClockTime, folder.TimeOfDay = 1, "one"
	local drag, beam, relay = instance("DragDetector", "Drag", holder), instance("Beam", "Beam", holder), instance("Attachment", "Attachment", holder)
	drag.Axis, drag.Orientation, drag.Responsiveness, beam.Axis, relay.WorldAxis, relay.CFrame = "x", "0", 10, "x", "x", "here"
	local tracker = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
	tracker.configurePropertyCandidates({ Attachment = { "CFrame" } })
	tracker.getState({ reset = true })
	tracker.beginSuppress()
	tracker.beginChangeJournal("expected", { "ReplicatedStorage" })
	local function told(target, name)
		if name then testGame.ItemChanged:Fire(target, name) end
		local names = {}
		for _, record in tracker.drainChangeJournal("expected") do
			assert(record.instance == target)
			for property in record.properties do table.insert(names, property) end
		end
		table.sort(names)
		return table.concat(names, " ")
	end
	for _, name in { "ClockTime", "TimeOfDay" } do
		local written = tracker.expectPropertyEvent(light, name, light[name])
		tracker.cancelExpectedEvent(written)
		assert(told(light, "ClockTime") == "" and told(light, "TimeOfDay") == "", `a write of {name} that changed nothing`)
		tracker.reviewState.propertyFingerprintByInstance[light] = nil
	end
	tracker.cancelExpectedEvent(tracker.expectPropertyEvent(part, "CFrame", part.CFrame))
	assert(told(part, "CFrame") == "", "a write of a place that changed nothing")
	told(light, "TimeOfDay")
	local brightness = tracker.expectPropertyEvent(light, "Brightness", 2)
	light.TimeOfDay, light.ClockTime = "15:00:00", 15
	assert(told(light, "TimeOfDay") == "TimeOfDay", "an edit of the time beside a write of something else")
	tracker.cancelExpectedEvent(brightness)
	told(folder, "TimeOfDay")
	local clock = tracker.expectPropertyEvent(folder, "ClockTime", 2)
	folder.TimeOfDay = "two"
	assert(told(folder, "TimeOfDay") == "TimeOfDay", "only Lighting keeps one value under both names")
	tracker.cancelExpectedEvent(clock)

	-- A view of a turn is the turn it shows, also where nothing lists it, and
	-- what is no view keeps its name.
	for _, name in { "Axis", "Responsiveness" } do told(drag, name) end
	told(beam, "Axis")
	drag.Axis, drag.Orientation, drag.Responsiveness, beam.Axis = "y", "90", 5, "y"
	assert(told(drag, "Axis") == "Orientation" and told(drag, "Responsiveness") == "Responsiveness", "what a DragDetector tells")
	assert(told(beam, "Axis") == "Axis", "an axis that shows no turn")
	relay.WorldAxis, relay.CFrame = "y", "there"
	tracker.samplePropertyChange(relay, "WorldAxis")
	assert(told(relay) == "CFrame", "an axis that is looked at after a write")
	tracker.finishChangeJournal("expected")
	tracker.endSuppress(0)
	tracker.stop()
	remove(holder)
end
print("Canonical priming: 100 first-event/alias edits, single reads, ignored fields, nil/false and unavailable canonical getter passed")

do
	tracker = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
	tracker.configurePropertyCandidates({ Part = { "Flag", "Unset", "Label" } })
	tracker.getState({ reset = true })
	local root = instance("Folder", "BaselineSchemaRefresh")
	local old = instance("Part", "Old", root)
	old.Flag, old.Label = false, "original"
	tracker.beginSuppress()
	tracker.expectParentChange(root, storage)
	add(root, storage, true)
	tracker.endSuppress(0)
	tracker.configurePropertyCandidates({ Part = { "NewField", "Label", "Unset", "Flag" } })
	local fresh = instance("Part", "New")
	fresh.Flag, fresh.Label, fresh.NewField = true, "fresh", 42
	tracker.beginSuppress()
	tracker.expectParentChange(fresh, root)
	add(fresh, root, true)
	tracker.endSuppress(0)
	tracker.beginChangeJournal("baseline-schema-refresh", { "ReplicatedStorage" })
	for _, target in { old, fresh } do
		for _, property in { "Flag", "Unset", "Label" } do testGame.ItemChanged:Fire(target, property) end
	end
	testGame.ItemChanged:Fire(fresh, "NewField")
	assert(#tracker.drainChangeJournal("baseline-schema-refresh") == 0, "schema refresh changed a captured baseline")
	old.Flag, old.Unset, fresh.Label = true, "new value", "changed"
	testGame.ItemChanged:Fire(old, "Flag")
	testGame.ItemChanged:Fire(old, "Unset")
	testGame.ItemChanged:Fire(fresh, "Label")
	local records = tracker.drainChangeJournal("baseline-schema-refresh")
	assert(#records == 2, "schema refresh lost a real first edit")
	tracker.stop()
	remove(root)
end
print("Property baseline schema refresh: existing/new instances, nil/false and first edits preserved")

tracker = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
tracker.getState({ reset = true })
local function waiting(lease)
	local result
	local thread = coroutine.create(function()
		result = tracker.getState({ start = false, compact = true, waitSeconds = 25 }, lease)
	end)
	assert(coroutine.resume(thread))
	assert(coroutine.status(thread) == "suspended")
	return function(cancelled)
		if cancelled then
			assert(coroutine.status(thread) == "dead" and result.waitCancelled and not result.waitTimedOut)
		else
			assert(coroutine.status(thread) == "suspended" and result == nil)
		end
	end
end
for cycle = 1, 100 do
	local first, sameLease, other = waiting("old"), waiting("old"), waiting("new")
	tracker.cancelWait("unrelated")
	first(false) sameLease(false) other(false)
	tracker.cancelWait("old")
	first(true) sameLease(true) other(false)
	tracker.cancelWait("old")
	other(false)
	tracker.cancelWait()
	other(true)
end
tracker.stop()
assert(not tracker.getState({ start = false }).tracking, "observer restarted stopped tracking")
print("Studio wait cancellation: 100 lease-isolated cycles, multiple waits, global cancel and stopped observer passed")
-- Exercise the actual tracker with the existing instance/signal fixtures. Force
-- the foreign callback first: the fixture's ordinary signal map is unordered.
do
	local savedItemChanged = testGame.ItemChanged
	for _, useItemChanged in { true, false } do
		testGame.ItemChanged = if useItemChanged then signal() else nil
		local function propertyEvent(target, name)
			if useItemChanged then testGame.ItemChanged:Fire(target, name)
			elseif target:IsA("ValueBase") then target:GetPropertyChangedSignal(name):Fire()
			else target.Changed:Fire(name) end
		end
		for _, delayedAdds in { false, true } do
			for _, mode in { "outside", "outside-then-own", "own-only" } do
			for _, serializedInsertion in { false, true } do
				local root = instance("Folder", "PreExposure")
				local first = instance("Part", "Duplicate", root)
				local later = instance("Part", "Duplicate", root)
				later.Transparency = 0.25
				local attributes = { Update = "before", Delete = "before" }
				local attributeReads = 0
				function later:GetAttributes() attributeReads += 1 return table.clone(attributes) end
				function later:GetAttribute(name) return attributes[name] end
				local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
				observer.configurePropertyCandidates({ Part = { "Transparency" } })
				local fire = storage.DescendantAdded.Fire
				local queued, laterDelivered, foreignCalls = {}, false, 0
				storage.DescendantAdded.Fire = function(self, target)
					local function deliver()
						if target == first then
							foreignCalls += 1
							assert(not laterDelivered, "foreign edit must precede the later node's add callback")
							if not serializedInsertion then
								propertyEvent(later, "Transparency") -- no-op control at the original value
							end
							if mode ~= "own-only" then
								later.Transparency = 0.5
								propertyEvent(later, "Transparency")
								attributes.Add, attributes.Update, attributes.Delete = "foreign", "foreign", nil
								for _, name in { "Add", "Update", "Delete" } do later.AttributeChanged:Fire(name) end
							end
							if mode ~= "outside" then
								observer.expectPropertyEvent(later, "Transparency", 0.75)
								later.Transparency = 0.75
								propertyEvent(later, "Transparency")
								for _, name in { "Add", "Update", "Delete" } do
									observer.expectAttributeEvent(later, name, "own")
									attributes[name] = "own"
									later.AttributeChanged:Fire(name)
								end
							end
						end
						fire(self, target)
						if target == later then laterDelivered = true end
					end
					if delayedAdds then table.insert(queued, deliver) else deliver() end
				end
				observer.getState({ services = { "ReplicatedStorage" } })
				observer.beginSuppress()
				observer.beginChangeJournal("pre-exposure", { "ReplicatedStorage" })
				local before = observer.serviceGeneration("ReplicatedStorage")
				local token = observer.expectParentChange(root, storage, serializedInsertion)
				assert(attributeReads == (if serializedInsertion then 0 else 1),
					"finished native payload eagerly copied attribute baselines")
				assert(later.AttributeChanged:Count() == 1,
					"fresh full-mode subtree must be observed before exposure")
				add(root, storage)
				propertyEvent(root, "Parent")
				local complete = assert(token.complete)
				if mode == "own-only" and not delayedAdds then observer.cancelExpectedEvent(token) end
				complete() complete()
				assert(token.complete == nil and later.AttributeChanged:Count() == 1,
					"completion/cancellation must retain an acquired observer once it is live")
				-- Delay structural delivery past complete(), not property sampling. This
				-- checks deferred expectation lifetime, not a simulated engine scheduler.
				for _, deliver in queued do deliver() end
				assert(foreignCalls == 1 and laterDelivered,
					"DescendantAdded must not re-prime an already prepared observer")
				for _, expected in token.tokens do assert(not expected.active, "own structural/Parent event was not consumed") end
				local records = observer.finishChangeJournal("pre-exposure")
				if mode == "own-only" then
					assert(#records == 0 and observer.serviceGeneration("ReplicatedStorage") == before,
						"own attachment, setters and unchanged property events must produce zero self-journal entries")
				else
					assert(#records == 1 and records[1].instance == later and not records[1].structural)
					local record = records[1]
					assert(record.pathOrdinals[#record.pathOrdinals] == 2, "duplicate identity was lost")
					assert(record.properties.Transparency.captured and record.properties.Transparency.value == 0.5)
					assert(record.attributes.Add.captured and record.attributes.Add.value == "foreign")
					assert(record.attributes.Update.captured and record.attributes.Update.value == "foreign")
					assert(record.attributes.Delete.captured and record.attributes.Delete.value == nil,
						"own overwrite must retain the observed outside deletion")
					assert(observer.serviceGeneration("ReplicatedStorage") == before + 4)
					assert(later.Transparency == (if mode == "outside" then 0.5 else 0.75))
				end
				observer.endSuppress(0)
				observer.stop() observer.stop()
				assert(later.AttributeChanged:Count() == 0 and later.Changed:Count() == 0)
				storage.DescendantAdded.Fire = fire
				remove(root)
			end
			end
		end

		for _, failure in { "cancel", "attributes", "attribute-connect", "parent-connect" } do
			if useItemChanged and failure == "parent-connect" then continue end
			local prior = instance("StringValue", "PriorObserver", storage)
			prior.Value = "before"
			local reads = 0
			function prior:GetAttributes() reads += 1 return {} end
			local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true, Workspace = true })
			observer.configurePropertyCandidates({ StringValue = { "Value" } })
			observer.getState({ services = { "ReplicatedStorage", "Workspace" } })
			propertyEvent(prior, "Value")
			deferred = {}
			remove(prior) -- old observer survives until the queued removal cleanup
			local root = instance("Folder", "CancelledPreExposure")
			prior.Parent = root
			table.insert(root.children, prior)
			local fresh = instance("StringValue", "Fresh", root)
			fresh.Value = "before"
			local readsBefore = reads
			local observation = assert(observer.attributeObservation("ReplicatedStorage"))
			local getAttributes, connectAttributes = fresh.GetAttributes, fresh.AttributeChanged.Connect
			local connectParent = fresh:GetPropertyChangedSignal("Parent").Connect
			local fail = function() error("preconnect setup fault", 0) end
			if failure == "attributes" then fresh.GetAttributes = fail
			elseif failure == "attribute-connect" then fresh.AttributeChanged.Connect = fail
			elseif failure == "parent-connect" then fresh:GetPropertyChangedSignal("Parent").Connect = fail end
			observer.beginSuppress()
			local ok, token = pcall(observer.expectParentChange, root, workspace)
			if failure == "cancel" then
				assert(ok and fresh.AttributeChanged:Count() == 1)
				local complete = assert(token.complete)
				observer.cancelExpectedEvent(token) observer.cancelExpectedEvent(token)
				complete(true) complete(true)
				assert(token.complete == nil)
				for _, expected in token.tokens do assert(not expected.active) end
			else
				assert(not ok and tostring(token):find("preconnect setup fault", 1, true), "original setup failure must propagate")
			end
			assert(root.AttributeChanged:Count() == 0 and root.Changed:Count() == 0)
			assert(fresh.AttributeChanged:Count() == 0 and fresh:GetPropertyChangedSignal("Value"):Count() == 0
				and fresh:GetPropertyChangedSignal("Parent"):Count() == 0, `partial {failure} setup leaked a listener`)
			assert(prior.AttributeChanged:Count() == 1 and prior:GetPropertyChangedSignal("Value"):Count() == (if useItemChanged then 0 else 1)
				and observation.connections[prior] == "ReplicatedStorage" and reads == readsBefore,
				"cancelled cross-service preparation must not replace or re-prime a prior observer")
			-- Re-expose without another expectation: cancelled/failed preparation
			-- must not swallow a later outside add or its first real property edit.
			local before = observer.serviceGeneration("Workspace")
			fresh.GetAttributes = getAttributes
			fresh.AttributeChanged.Connect = connectAttributes
			fresh:GetPropertyChangedSignal("Parent").Connect = connectParent
			observer.beginChangeJournal("cancelled-pre-exposure", { "Workspace" })
			add(root, workspace)
			propertyEvent(prior, "Value")
			local records = observer.drainChangeJournal("cancelled-pre-exposure")
			assert(#records == 3 and observer.serviceGeneration("Workspace") > before,
				"failed preparation left active own-add expectations")
			fresh.Value = "outside"
			propertyEvent(fresh, "Value")
			records = observer.finishChangeJournal("cancelled-pre-exposure")
			assert(#records == 1 and records[1].instance == fresh and records[1].properties.Value.value == "outside")
			flushDeferred()
			deferred = nil
			observer.endSuppress(0)
			observer.stop() observer.stop()
			assert(prior.AttributeChanged:Count() == 0 and fresh:GetPropertyChangedSignal("Value"):Count() == 0)
			remove(root)
		end
	end
	testGame.ItemChanged = savedItemChanged
end
print("Pre-exposure tracking: event-time outside edits/own overwrites, deferred adds, cancellation, partial setup and prior observers passed")

do
	local savedItemChanged = testGame.ItemChanged
	for _, shared in { true, false } do
		for _, initiallyDetached in { true, false } do
			for _, reattach in { true, false } do
				testGame.ItemChanged = if shared then signal() else nil
				local root = instance("Folder", "DetachedJournal", if initiallyDetached then nil else storage)
				local child = instance("Part", "Child", root)
				child.Transparency = 0.25
				local attributes = { Keep = "before", Delete = "before" }
				function child:GetAttributes() return table.clone(attributes) end
				function child:GetAttribute(name) return attributes[name] end
				local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
				observer.configurePropertyCandidates({ Part = { "Transparency" } })
				observer.getState({ services = { "ReplicatedStorage" } })
				observer.beginSuppress()
				observer.beginChangeJournal("detached", { "ReplicatedStorage" })
				local parentToken
				if initiallyDetached then
					parentToken = observer.expectParentChange(root, storage)
				else
					observer.expectParentChange(root, nil)
					deferred = {}
					local fire = storage.DescendantRemoving.Fire
					storage.DescendantRemoving.Fire = function(self, target)
						if target == root then
							child.Transparency = 0.4
							child.Changed:Fire("Transparency")
						end
						fire(self, target)
					end
					remove(root)
					storage.DescendantRemoving.Fire = fire
					flushDeferred()
					deferred = nil
					local records = observer.drainChangeJournal("detached")
					local found
					for _, record in records do if record.instance == child then found = record end end
					assert(found and found.properties.Transparency.value == 0.4,
						"an earlier removal callback bypassed the local transaction observer")
				end
				assert(child.Changed:Count() == 1 and child.AttributeChanged:Count() == 1,
					"detached transaction object lost its local observers")
				-- ItemChanged is deliberately not fired: real Studio does not emit it here.
				child.Transparency = 0.5
				child.Changed:Fire("Transparency")
				attributes.Keep, attributes.Delete = "outside", nil
				child.AttributeChanged:Fire("Keep") child.AttributeChanged:Fire("Delete")
				observer.expectPropertyEvent(child, "Transparency", 0.75)
				child.Transparency = 0.75
				child.Changed:Fire("Transparency")
				for _, name in { "Keep", "Delete" } do
					observer.expectAttributeEvent(child, name, "own")
					attributes[name] = "own"
					child.AttributeChanged:Fire(name)
				end
				if reattach then
					parentToken = parentToken or observer.expectParentChange(root, storage)
					add(root, storage)
					if shared then testGame.ItemChanged:Fire(root, "Parent") else root.Changed:Fire("Parent") end
					if parentToken.complete then parentToken.complete() end
					assert(child.Changed:Count() == (if shared then 0 else 1), "temporary listener survived reattachment")
				end
				local records = observer.finishChangeJournal("detached")
				local found
				for _, record in records do if record.instance == child then found = record end end
				assert(found and found.properties.Transparency.value == 0.5)
				assert(found.attributes.Keep.value == "outside" and found.attributes.Delete.captured
					and found.attributes.Delete.value == nil, "own detached writes replaced the outside journal")
				if not reattach then
					assert(child.Changed:Count() == 0 and child.AttributeChanged:Count() == 0,
						"finished detached journal leaked observers")
				end
				if parentToken then observer.cancelExpectedEvent(parentToken) end
				observer.endSuppress(0)
				observer.stop()
				if root.Parent then remove(root) end
			end
		end
	end
	testGame.ItemChanged = savedItemChanged
end
print("Detached journals: pre-attachment/removal edits, own overwrites, deferred cleanup, reattachment and finish cleanup passed")

-- A native insertion's old roots leave together, and Studio delivers their
-- removal events afterwards. Until the journal finishes, an outside edit inside
-- either tree (a property, a rename, an attribute, a removal) is journaled,
-- whether the transaction commits or a rollback puts the trees back.
do
	local savedItemChanged = testGame.ItemChanged
	for _, restore in { false, true } do
		testGame.ItemChanged = signal()
		local first = instance("Folder", "ImportFirst", storage)
		local firstChild = instance("Part", "Child", first)
		local firstLeaf = instance("Part", "Leaf", firstChild)
		local doomed = instance("Part", "Doomed", firstChild)
		local second = instance("Folder", "ImportSecond", storage)
		local secondChild = instance("Part", "Child", second)
		firstLeaf.Transparency, secondChild.Transparency = 0, 0
		local attributes = { Mark = "before" }
		function firstChild:GetAttributes() return table.clone(attributes) end
		function firstChild:GetAttribute(name) return attributes[name] end
		local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
		observer.configurePropertyCandidates({ Part = { "Transparency" } })
		observer.getState({ services = { "ReplicatedStorage" } })
		observer.beginSuppress()
		observer.beginChangeJournal("import", { "ReplicatedStorage" })
		deferred = {}
		for _, root in { first, second } do
			local descendants = root:GetDescendants()
			local token = observer.expectParentChange(root, nil, nil)
			table.remove(storage.children, assert(table.find(storage.children, root)))
			root.Parent = nil
			table.insert(deferred, function() testGame.ItemChanged:Fire(root, "Parent") end)
			table.insert(deferred, function() storage.DescendantRemoving:Fire(root) end)
			for _, descendant in descendants do
				table.insert(deferred, function() storage.DescendantRemoving:Fire(descendant) end)
			end
			if token.complete then token.complete() end
		end
		flushDeferred()
		deferred = nil
		assert(#observer.drainChangeJournal("import") == 0, "the import's own detach was journaled")
		for _, item in { firstChild, firstLeaf, doomed, secondChild } do
			assert(item.Changed:Count() == 1, `{item.Name} lost its observer while detached`)
		end
		firstLeaf.Transparency = 0.5
		firstLeaf.Changed:Fire("Transparency")
		secondChild.Name = "Renamed"
		secondChild.Changed:Fire("Name")
		attributes.Mark = "outside"
		firstChild.AttributeChanged:Fire("Mark")
		table.remove(firstChild.children, assert(table.find(firstChild.children, doomed)))
		doomed.Parent = nil
		doomed.Changed:Fire("Parent")
		if restore then
			for _, root in { first, second } do
				local token = observer.expectParentChange(root, storage)
				add(root, storage)
				testGame.ItemChanged:Fire(root, "Parent")
				if token.complete then token.complete() end
			end
		end
		local records = observer.finishChangeJournal("import")
		local byInstance = {}
		for _, record in records do byInstance[record.instance] = record end
		local leaf, child, renamed, removed = byInstance[firstLeaf], byInstance[firstChild], byInstance[secondChild], byInstance[doomed]
		assert(leaf and leaf.properties.Transparency and leaf.properties.Transparency.value == 0.5,
			"an outside property edit inside a detached old tree went unseen")
		assert(renamed and renamed.properties.Name and renamed.properties.Name.value == "Renamed",
			"an outside rename inside a detached old tree went unseen")
		assert(child and child.attributes and child.attributes.Mark and child.attributes.Mark.value == "outside",
			"an outside attribute edit inside a detached old tree went unseen")
		assert(removed ~= nil, "an outside removal inside a detached old tree went unseen")
		observer.endSuppress(0)
		observer.stop()
		for _, root in { first, second } do
			if root.Parent then remove(root) end
		end
	end
	testGame.ItemChanged = savedItemChanged
end
print("Detached old roots: outside property, rename, attribute and removal edits inside them are journaled on commit and on rollback")

do
	local savedItemChanged = testGame.ItemChanged
	local savedDescriptor = dependencies.RbxDom.findCanonicalPropertyDescriptor
	dependencies.RbxDom.findCanonicalPropertyDescriptor = function(class, name)
		return if class == "StringValue" and name == "Sandboxed" then { scriptability = "ReadWrite" }
			else savedDescriptor(class, name)
	end
	for _, shared in { true, false } do
		testGame.ItemChanged = if shared then signal() else nil
		local root = instance("Folder", "DetachedValueJournal", storage)
		local target = instance("StringValue", "Before", root)
		local destination = instance("Folder", "DetachedDestination", root)
		target.Value = "before"
		local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
		observer.configurePropertyCandidates({ StringValue = { "Value", "Archivable" } })
		observer.getState({ services = { "ReplicatedStorage" } })
		observer.beginSuppress()
		observer.beginChangeJournal("detached-value", { "ReplicatedStorage" })
		local token = observer.expectParentChange(root, nil)
		remove(root)
		observer.configurePropertyCandidates({ StringValue = { "Value", "Archivable", "Sandboxed" } })
		observer.configurePropertyCandidates({ StringValue = { "Sandboxed", "Archivable", "Value" } })
		assert(target:GetPropertyChangedSignal("Sandboxed"):Count() == 1, "schema refresh did not update the existing ValueBase listener")
		observer.configurePropertyCandidates({ StringValue = { "Value", "Archivable" } })
		assert(target:GetPropertyChangedSignal("Sandboxed"):Count() == 0, "schema removal retained an obsolete ValueBase listener")
		observer.configurePropertyCandidates({ StringValue = { "Value", "Archivable", "Sandboxed" } })
		assert(target:GetPropertyChangedSignal("Sandboxed"):Count() == 1, "unchanged schema lost the next ValueBase refresh")
		for _, change in { { "Name", "Outside" }, { "Archivable", false }, { "Parent", destination }, { "Sandboxed", false } } do
			local name, value = change[1], change[2]
			target[name] = value
			-- ValueBase.Changed does not report these properties, and a detached
			-- object emits no DataModel.ItemChanged. Use the real signal contract.
			target:GetPropertyChangedSignal(name):Fire()
			observer.expectPropertyEvent(target, name, if name == "Parent" then root else if name == "Name" then "Own" else true)
			target[name] = if name == "Parent" then root else if name == "Name" then "Own" else true
			target:GetPropertyChangedSignal(name):Fire()
		end
		local found
		for _, record in observer.finishChangeJournal("detached-value") do
			if record.instance == target then found = record end
		end
		assert(found and found.properties.Name and found.properties.Name.value == "Outside",
			"detached ValueBase rename was lost")
		assert(found.properties.Archivable and found.properties.Archivable.value == false,
			"detached ValueBase Archivable edit was lost")
		assert(found.properties.Parent and found.properties.Parent.value == destination,
			"detached ValueBase move was lost")
		assert(found.properties.Sandboxed and found.properties.Sandboxed.value == false,
			"refreshed ValueBase property was lost")
		observer.cancelExpectedEvent(token)
		observer.endSuppress(0)
		observer.stop()
		for _, name in { "Name", "Parent", "Archivable", "Sandboxed" } do
			assert(target:GetPropertyChangedSignal(name):Count() == 0, "ValueBase fallback leaked a connection")
		end
	end
	testGame.ItemChanged = savedItemChanged
	dependencies.RbxDom.findCanonicalPropertyDescriptor = savedDescriptor
end
print("Detached ValueBase journals: outside names, parents and Archivable survive own overwrites and release all listeners")

do
	local savedItemChanged = testGame.ItemChanged
	for _, persistent in { false, true } do
		testGame.ItemChanged = signal()
		local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
		observer.configurePropertyCandidates({ Part = { "Transparency" } })
		if persistent then observer.getState({ services = { "ReplicatedStorage" } }) end
		observer.getState({ services = { "ReplicatedStorage" }, trackingGuardId = "push-completion" })
		moving.Transparency = 0.2
		testGame.ItemChanged:Fire(moving, "Transparency")
		local accepted = observer.getState({ start = false })
		moving.Transparency = 0.4
		testGame.ItemChanged:Fire(moving, "Transparency")
		local request = { services = { "ReplicatedStorage" }, start = false,
			ackSeq = accepted.seq, runtimeId = "test", releaseTrackingGuardId = "push-completion" }
		for _ = 1, 2 do
			local result = observer.getState(request)
			assert(result.tracking == persistent and result.persistentTracking == persistent)
			assert((result.connectedInstances > 0) == persistent)
			assert(result.changeCount > 0 and result.seq > accepted.seq,
				"Combined completion acknowledged an edit newer than its accepted snapshot")
		end
		observer.stop()
	end
	testGame.ItemChanged = savedItemChanged
end
print("Push completion: combined acknowledgment/release retains newer edits and persistent tracking; repeated completion is safe")

do
	local savedItemChanged = testGame.ItemChanged
	testGame.ItemChanged = signal()
	local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
	observer.configurePropertyCandidates({ Part = { "Transparency" } })
	observer.getState({ services = { "ReplicatedStorage" }, trackingGuardId = "preflight" })
	observer.beginChangeJournal("import", { "ReplicatedStorage" })
	local generation = observer.serviceGeneration("ReplicatedStorage")
	observer.getState({ start = false, releaseTrackingGuardId = "preflight" })
	assert(observer.serviceGeneration("ReplicatedStorage") == generation,
		"Export guard release invalidated the active import fence")
	assert(observer.getState({ start = false }).tracking, "Transaction lost its listeners")
	moving.Transparency = 0.731
	testGame.ItemChanged:Fire(moving, "Transparency")
	local records = observer.finishChangeJournal("import")
	assert(#records == 1 and records[1].instance == moving
		and records[1].properties.Transparency.value == 0.731,
		"Concurrent edits after export guard release must survive rollback")
	assert(not observer.getState({ start = false }).tracking, "Completed transaction leaked transient tracking")
	observer.stop()
	testGame.ItemChanged = savedItemChanged
end
print("Import journal retains tracking after export guard release and releases it at completion")

do
	local savedItemChanged = testGame.ItemChanged
	for _, shared in { false, true } do
		for _, native in { false, true } do
			testGame.ItemChanged = if shared then signal() else nil
			local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
			observer.configurePropertyCandidates({ SpringConstraint = { "Attachment0", "Attachment1", "Thickness", "Radius", "FreeLength" } })
			observer.getState({ services = { "ReplicatedStorage" }, trackingGuardId = "references" })
			observer.beginChangeJournal("references", { "ReplicatedStorage" })
			observer.beginSuppress()
			local fresh = instance("SpringConstraint", "IncomingConstraint")
			function fresh:IsA(class) return class == "SpringConstraint" or class == "Constraint" or class == "Instance" end
			function fresh:GetDebugId() return "incoming-constraint" end
			fresh.Attachment0 = moving
			fresh.Thickness, fresh.Radius, fresh.FreeLength = 0.13, 0.7, 3.7
			local token
			if native then
				observer.beginNativeImportObservations("references")
			else
				token = observer.expectParentChange(fresh, storage, nil, true)
			end
			fresh.Parent = storage
			table.insert(storage.children, fresh)
			storage.DescendantAdded:Fire(fresh)
			if token and token.complete then token.complete() end
			local generation = observer.serviceGeneration("ReplicatedStorage")
			local function changed(name)
				if shared then testGame.ItemChanged:Fire(fresh, name) else fresh.Changed:Fire(name) end
			end
			changed("Attachment0")
			changed("Attachment1")
			changed("Thickness")
			changed("Radius")
			changed("FreeLength")
			assert(observer.serviceGeneration("ReplicatedStorage") == generation,
				"Loaded reference notifications must not invent an outside edit")
			fresh.Attachment0 = sibling
			changed("Attachment0")
			fresh.Attachment1 = moving
			changed("Attachment1")
			fresh.FreeLength = 5
			changed("FreeLength")
			if native then observer.finishNativeImportObservations("references", { ["incoming-constraint"] = "SpringConstraint" }) end
			local records = observer.drainChangeJournal("references")
			assert(#records == 1 and records[1].properties.Attachment0.value == sibling
				and records[1].properties.Attachment1.value == moving,
				"Actual edits of loaded and null references must survive rollback")
			assert(records[1].properties.FreeLength.value == 5 and records[1].properties.Radius == nil
				and records[1].properties.Thickness == nil, "Keep real scalar edits without journaling unchanged initialization")
			fresh.Attachment0 = nil
			changed("Attachment0")
			records = observer.finishChangeJournal("references")
			assert(#records == 1 and records[1].properties.Attachment0.captured
				and records[1].properties.Attachment0.value == nil)
			observer.endSuppress(0)
			observer.stop()
			assert(fresh.Changed:Count() == 0, "Imported reference listener leaked")
			table.remove(storage.children, table.find(storage.children, fresh))
		end
	end
	testGame.ItemChanged = savedItemChanged
end
print("Imported references: repeated notifications are no-ops; changed targets and cleared references remain journaled")
do
	local savedItemChanged = testGame.ItemChanged
	testGame.ItemChanged = nil
	local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
	observer.configurePropertyCandidates({ BallSocketConstraint = { "Attachment0", "Attachment1" } })
	observer.getState({ services = { "ReplicatedStorage" }, trackingGuardId = "settling" })
	observer.beginChangeJournal("settling", { "ReplicatedStorage" })
	observer.beginSuppress()
	local socket = instance("BallSocketConstraint", "IncomingSocket")
	function socket:IsA(class) return class == "BallSocketConstraint" or class == "Constraint" or class == "Instance" end
	function socket:GetDebugId() return "incoming-socket" end
	local anchor = instance("Attachment", "IncomingAttachment")
	function anchor:GetDebugId() return "incoming-attachment" end
	local relinked = instance("Attachment", "RelinkedAttachment")
	function relinked:GetDebugId() return "relinked-attachment" end
	socket.Attachment1 = anchor
	observer.beginNativeImportObservations("settling")
	socket.Parent = storage
	table.insert(storage.children, socket)
	storage.DescendantAdded:Fire(socket)
	anchor.Parent = socket
	table.insert(socket.children, anchor)
	storage.DescendantAdded:Fire(anchor)
	relinked.Parent = socket
	table.insert(socket.children, relinked)
	storage.DescendantAdded:Fire(relinked)
	local generation = observer.serviceGeneration("ReplicatedStorage")
	socket.Attachment0 = anchor
	socket.Changed:Fire("Attachment0")
	socket.Attachment1 = relinked
	socket.Changed:Fire("Attachment1")
	assert(observer.serviceGeneration("ReplicatedStorage") == generation,
		"A reference the engine resolves or relinks inside an imported tree is initialization, not an edit")
	socket.Attachment1 = sibling
	socket.Changed:Fire("Attachment1")
	observer.finishNativeImportObservations("settling", { ["incoming-socket"] = "BallSocketConstraint", ["incoming-attachment"] = "Attachment", ["relinked-attachment"] = "Attachment" })
	local records = observer.finishChangeJournal("settling")
	assert(#records == 1 and records[1].properties.Attachment0 == nil
		and records[1].properties.Attachment1.value == sibling,
		"An edit that points an imported reference outside the tree is still journaled")
	observer.endSuppress(0)
	observer.stop()
	table.remove(socket.children, table.find(socket.children, relinked))
	table.remove(socket.children, table.find(socket.children, anchor))
	table.remove(storage.children, table.find(storage.children, socket))
	testGame.ItemChanged = savedItemChanged
end
print("Imported references: resolutions inside the tree are initialization; retargeting outside the tree is journaled")
do
	local fresh = instance("SpringConstraint", "ExistingConstraint")
	function fresh:IsA(class) return class == "SpringConstraint" or class == "Constraint" or class == "Instance" end
	fresh.Radius, fresh.Thickness, fresh.FreeLength = 0.7, 0.13, 3.7
	fresh.Parent = storage
	table.insert(storage.children, fresh)
	local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
	observer.configurePropertyCandidates({ SpringConstraint = { "Radius", "Thickness", "FreeLength" } })
	observer.getState({ services = { "ReplicatedStorage" } })
	observer.beginChangeJournal("existing-constraint", { "ReplicatedStorage" })
	local function changed(name)
		if testGame.ItemChanged then testGame.ItemChanged:Fire(fresh, name) else fresh.Changed:Fire(name) end
	end
	changed("Radius")
	changed("Thickness")
	changed("FreeLength")
	assert(#observer.drainChangeJournal("existing-constraint") == 0, "Existing package constraints need their loaded scalar baseline too")
	fresh.FreeLength = 7
	changed("FreeLength")
	local records = observer.finishChangeJournal("existing-constraint")
	assert(#records == 1 and records[1].properties.FreeLength.value == 7)
	observer.stop()
	table.remove(storage.children, table.find(storage.children, fresh))
end

do
	local savedItemChanged = testGame.ItemChanged
	for _, mode in { "unarm", "persistent", "release", "own" } do
		for cycle = 1, 25 do
			testGame.ItemChanged = signal()
			local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
			local state = observer.getState({ services = { "ReplicatedStorage" }, trackingGuardId = "relay",
				nativeAttributeRelay = true })
			local relay = createdRelays[#createdRelays]
			assert(state.trackingStarted and state.nativeAttributeRelay[1] == "CoreGui")
			relay.Changed:Fire(relay)
			services.RunService.Heartbeat:Fire()
			assert(relay.Frame == 1, "native frame observation did not start")
			observer.beginChangeJournal("relay", { "ReplicatedStorage" })
			observer.beginNativeImportObservations("relay", if cycle % 2 == 0 then { Folder = true } else nil)
			local fresh = instance("Folder", "RelayIncoming", storage)
			function fresh:GetDebugId() return "relay-fresh" end
			local attributes, reads = { Keep = false, Removed = 7 }, 0
			function fresh:GetAttributes() reads += 1 return table.clone(attributes) end
			function fresh:GetAttribute(name) return attributes[name] end
			storage.DescendantAdded:Fire(fresh)
			local parentGeneration = observer.serviceGeneration("ReplicatedStorage")
			testGame.ItemChanged:Fire(fresh, "Parent")
			assert(observer.serviceGeneration("ReplicatedStorage") == parentGeneration,
				"native receipt did not supply the initial parent baseline")
			assert(reads == 0 and fresh.AttributeChanged:Count() == 0,
				"transient native insertion eagerly primed attributes or installed a local listener")
			attributes.Removed = nil
			relay.Changed:Fire(fresh)
			observer.finishNativeImportObservations("relay", { ["relay-fresh"] = "Folder" })
			assert(observer.describeJournalChange("ReplicatedStorage") == "RelayIncoming (attributes; native incoming)", observer.describeJournalChange("ReplicatedStorage"))
			local records = observer.drainChangeJournal("relay")
			assert(#records == 1 and records[1].attributesSnapshot.Keep == false
				and records[1].attributesSnapshot.Removed == nil, "native snapshot lost false or deletion")
			testGame.ItemChanged:Fire(fresh, "Parent")
			assert(#observer.drainChangeJournal("relay") == 0, "native receipt baseline was lost after import completion")
			if mode == "unarm" then
				relay.Changed:Fire(nil)
				services.RunService.Heartbeat:Fire()
				assert(relay.Frame == 1, "unarmed relay continued native frame signaling")
			elseif mode == "persistent" then
				observer.getState({ services = { "ReplicatedStorage" } })
			elseif mode == "release" then
				observer.getState({ start = false, releaseTrackingGuardId = "relay" })
			else
				observer.beginSuppress()
				local generation = observer.serviceGeneration("ReplicatedStorage")
				observer.expectAttributeEvent(fresh, "Own", 12)
				attributes.Own = 12
				fresh.AttributeChanged:Fire("Own")
				relay.Changed:Fire(fresh)
				assert(observer.serviceGeneration("ReplicatedStorage") == generation, "promoted own attribute became a conflict")
				observer.endSuppress(0)
			end
			assert(fresh.AttributeChanged:Count() == (if mode == "release" then 0 else 1),
				"native observer transition lost or duplicated the local listener")
			if mode ~= "release" then
				attributes.After = 19
				fresh.AttributeChanged:Fire("After")
				local later = observer.drainChangeJournal("relay")
				assert(#later == 1 and later[1].attributes.After.value == 19, "transition lost a later attribute edit")
			end
			observer.stop()
			assert(relay.destroyed and relay.Changed:Count() == 0 and services.RunService.Heartbeat:Count() == 0)
			assert(fresh.AttributeChanged:Count() == 0, "stopped observer leaked a promoted connection")
			table.remove(storage.children, table.find(storage.children, fresh))
		end
	end
	testGame.ItemChanged = savedItemChanged
end
print("Native attribute journal: 100 cancellation/persistent/lease/own-write transitions, deletion snapshots and listener cleanup passed")

do
	local savedItemChanged = testGame.ItemChanged
	for _, mode in { "native", "fallback", "cancel", "persistent" } do
		for _ = 1, 25 do
			testGame.ItemChanged = signal()
			local existing = instance("Folder", "RelayExisting", storage)
			local attributes = { Keep = false, Removed = 7 }
			function existing:GetAttributes() return table.clone(attributes) end
			function existing:GetAttribute(name) return attributes[name] end
			local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true, Workspace = true })
			local request = { services = { "ReplicatedStorage" }, trackingGuardId = "deferred-relay",
				nativeAttributeRelay = true, deferNativeTracking = true }
			local pending = observer.getState(request)
			local relay = createdRelays[#createdRelays]
			assert(pending.nativeTrackingDeferred and existing.AttributeChanged:Count() == 0)
			assert(not observer.getState({ start = false }).tracking)
			if mode == "cancel" then
				observer.getState({ start = false, releaseTrackingGuardId = "deferred-relay" })
				relay.Changed:Fire(relay)
				assert(not observer.getState({ start = false }).tracking,
					"a late native handshake restarted a cancelled lease")
			else
				if mode == "persistent" then
					observer.getState({ services = { "ReplicatedStorage" } })
				end
				if mode ~= "fallback" then relay.Changed:Fire(relay) end
				local state = observer.getState({ services = request.services, trackingGuardId = request.trackingGuardId,
					includeGenerations = true })
				assert(state.tracking and existing.AttributeChanged:Count() == (if mode == "native" then 0 else 1))
				observer.getState({ services = { "Workspace" }, trackingGuardId = "other-service" })
				assert(workspace.AttributeChanged:Count() == 1,
					"A service outside the native observation scope lost its local listener")
				observer.beginChangeJournal("deferred-relay", request.services)
				attributes.Removed = nil
				if mode == "native" then relay.Changed:Fire(existing) else existing.AttributeChanged:Fire("Removed") end
				local records = observer.drainChangeJournal("deferred-relay")
				assert(#records == 1, "deferred tracking lost the first outside attribute deletion")
				if mode == "native" then
					assert(records[1].attributesSnapshot.Keep == false and records[1].attributesSnapshot.Removed == nil)
					relay.Changed:Fire(nil)
					assert(existing.AttributeChanged:Count() == 1, "native cancellation lost existing-instance observation")
					attributes.After = false
					existing.AttributeChanged:Fire("After")
					assert(observer.drainChangeJournal("deferred-relay")[1].attributes.After.value == false)
				end
			end
			observer.stop()
			assert(relay.destroyed and relay.Changed:Count() == 0 and services.RunService.Heartbeat:Count() == 0)
			assert(existing.AttributeChanged:Count() == 0)
			table.remove(storage.children, table.find(storage.children, existing))
		end
	end
	for _, armed in { true, false } do
		testGame.ItemChanged = signal()
		local existing = instance("Folder", "LiveExisting", storage)
		local attributes = { Keep = false }
		function existing:GetAttributes() return table.clone(attributes) end
		function existing:GetAttribute(name) return attributes[name] end
		local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
		local start = { services = { "ReplicatedStorage" }, start = true, reset = true, replaceServices = true,
			lazyTracking = true, deferNativeTracking = true }
		local pending = observer.getState(start)
		local relay = createdRelays[#createdRelays]
		assert(pending.nativeTrackingDeferred and pending.nativeAttributeRelay[2] == relay.Name
			and not observer.getState({ start = false }).tracking, "Live Sync tracks Studio before its native observer")
		if armed then relay.Changed:Fire(relay) end
		start.deferNativeTracking = false
		assert(observer.getState(start).tracking and existing.AttributeChanged:Count() == (if armed then 0 else 1),
			"Live Sync connects to every instance only where no native observer began")
		attributes.Keep = true
		if armed then relay.Changed:Fire(existing) else existing.AttributeChanged:Fire("Keep") end
		assert(observer.getState({ start = false }).dirtyServices[1] == "ReplicatedStorage", "Live Sync lost an attribute")
		start.deferNativeTracking = true
		assert(observer.getState(start).nativeTrackingDeferred == nil, "Live Sync that runs waits for an observer again")
		observer.getState({ stop = true })
		assert(relay.destroyed and existing.AttributeChanged:Count() == 0)
		table.remove(storage.children, table.find(storage.children, existing))
	end
	testGame.ItemChanged = savedItemChanged
end
print("Native tracking startup: 100 existing-instance, fallback, cancelled-lease and persistent transitions retain first edits and clean up")
do
	local collection = services.CollectionService
	local saved = table.clone(collection)
	local tagged = false
	local added, removed = signal(), signal()
	collection.GetTags = function(_, target) return if target == moving and tagged then { "Immediate" } else {} end
	collection.GetAllTags = function() return if tagged then { "Immediate" } else {} end
	collection.GetTagged = function() return if tagged then { moving } else {} end
	collection.GetInstanceAddedSignal = function() return added end
	collection.GetInstanceRemovedSignal = function() return removed end
	testGame.ItemChanged = signal()
	local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
	observer.getState({ services = { "ReplicatedStorage" }, reset = true })
	for iteration = 1, 100 do
		local before = observer.serviceGeneration("ReplicatedStorage")
		tagged = true
		collection.TagAdded:Fire("Immediate")
		local after = observer.serviceGeneration("ReplicatedStorage")
		assert(after > before, "new tag waited for polling before advancing the transaction guard")
		added:Fire(moving)
		assert(observer.serviceGeneration("ReplicatedStorage") == after, "first tag membership was reported twice")
		tagged = false
		if iteration % 2 == 0 then removed:Fire(moving) end
		collection.TagRemoved:Fire("Immediate")
		local final = observer.serviceGeneration("ReplicatedStorage")
		assert(final > after, "last tag membership was lost when global removal arrived first")
		removed:Fire(moving)
		assert(observer.serviceGeneration("ReplicatedStorage") == final)
		assert(added:Count() == 0 and removed:Count() == 0, "retired tag listeners leaked")
	end
	observer.stop()
	assert(collection.TagAdded:Count() == 0 and collection.TagRemoved:Count() == 0)
	table.clear(collection)
	for key, value in pairs(saved) do collection[key] = value end
end
print("Tag discovery: 100 immediate first/last memberships, both removal orders, reuse and listener cleanup passed")
do
	local collection = services.CollectionService
	local saved = table.clone(collection)
	local held = {}
	local added, removed = signal(), signal()
	collection.GetTags = function() return table.clone(held) end
	collection.GetAllTags = function() return { "Carried" } end
	collection.GetInstanceAddedSignal = function() return added end
	collection.GetInstanceRemovedSignal = function() return removed end
	testGame.ItemChanged = signal()
	local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
	observer.getState({ services = { "ReplicatedStorage" }, reset = true })
	local carrier, plain = instance("Folder", "Carrier", storage), instance("Folder", "Plain", storage)
	local function advances(event, tags, target)
		held = tags
		local before = observer.serviceGeneration("ReplicatedStorage")
		event:Fire(target or carrier)
		return observer.serviceGeneration("ReplicatedStorage") > before
	end
	assert(advances(storage.DescendantAdded, { "Carried" }), "an instance that came was missed")
	assert(not advances(added, { "Carried" }), "the tag an instance came with was taken for an edit")
	assert(advances(removed, {}) and advances(added, { "Carried" }), "a tag edit after an arrival was missed")
	assert(advances(storage.DescendantRemoving, { "Carried" }), "an instance that left was missed")
	assert(not advances(removed, { "Carried" }), "the tag an instance left with was taken for an edit")
	assert(advances(storage.DescendantAdded, {}, plain) and advances(added, { "Carried" }, plain),
		"the first tag of an instance that came without one was missed")
	assert(not advances(added, { "Carried" }, plain) and advances(removed, {}, plain), "a tag taken away again was missed")
	-- Where only scripts are synced, the tag of a folder without one is no edit.
	observer.setOptions({ onlyCodeMode = true })
	assert(not advances(added, { "Carried" }, plain), "the tag of what is not synced was taken for an edit")
	observer.stop()
	for _, child in { carrier, plain } do table.remove(storage.children, table.find(storage.children, child)) end
	table.clear(collection)
	for key, value in pairs(saved) do collection[key] = value end
end
print("Carried tags: what an instance comes and goes with is no edit, and an edit right after it is")
do
	local limits = services.ScriptContext.limits
	deferred = {}
	local observer = trackerModule.create(trackerConfig, { ReplicatedStorage = true })
	local root = instance("Folder", "Long")
	table.clear(limits)
	observer.expectParentChange(root, storage)
	observer.expectParentChange(root, storage)
	assert(#limits == 1 and limits[1] > 60, "a long change of Renium's own kept Studio's short script limit")
	flushDeferred()
	assert(#limits == 2 and limits[2] == 7, "the user's script limit did not come back")
	deferred = nil
	observer.stop()
end
print("Script limit: raised once for Renium's own change and set back to the user's")

do
	local savedItemChanged = testGame.ItemChanged
	local savedCapture = dependencies.BridgeScriptDocuments.unsaved
	local collection = services.CollectionService
	local savedCollection = table.clone(collection)
	local tagAdded, tagRemoved = signal(), signal()
	collection.GetAllTags = function() return { "ProofTag" } end
	collection.GetTagged = function() return { localScript } end
	collection.GetInstanceAddedSignal = function() return tagAdded end
	collection.GetInstanceRemovedSignal = function() return tagRemoved end
	for _, mode in { "attribute", "property", "quiet", "document", "close", "unarm", "stop", "restart", "persistent", "tag-added", "tag-removed", "member-added", "member-removed" } do
		for _ = 1, 20 do
			testGame.ItemChanged = signal()
			local contentGeneration = 0
			local documents = { [localScript] = "original" }
			dependencies.BridgeScriptDocuments.unsaved = function() return table.clone(documents) end
			local proofConfig = table.clone(trackerConfig)
			proofConfig.exportProofGeneration = function() return contentGeneration end
			local isQuietChange = false
			proofConfig.quietValues = { create = function()
				local quiet = trackerConfig.quietValues.create()
				quiet.look = function()
					contentGeneration += if isQuietChange then 1 else 0
					isQuietChange = false
				end
				return quiet
			end }
			local observer = trackerModule.create(proofConfig, { ReplicatedStorage = true })
			observer.getState({ services = { "ReplicatedStorage" }, trackingGuardId = "proof",
				nativeAttributeRelay = true, deferNativeTracking = true })
			local relay = createdRelays[#createdRelays]
			createdRelays.arm(observer, relay, { "ReplicatedStorage" }, "proof")
			local proof = assert(observer.capturePushProof())
			assert(observer.verifyPushProof(proof) and not observer.verifyPushProof(proof + 1))
			local released = observer.getState({ start = false, releaseTrackingGuardId = "proof", retainPushProof = proof })
			assert(released.tracking and released.retainedPushProof == proof and not relay.destroyed,
				"a retained proof keeps the native lease armed for the next push")
			assert(localScript.AttributeChanged:Count() == 0, "cached equality retained per-instance listeners")
			local answer = observer.getState({ start = false, verifyPushProof = proof })
			assert(answer.pushProofMatches)
			assert(answer.syncbackProperties == true and answer.onlyCodeMode == false,
				"an answer about a proof does not tell the switches of the panel")
			if mode == "attribute" then
				local before = observer.attributeGeneration("ReplicatedStorage")
				relay.Changed:Fire(localScript)
				assert(observer.attributeGeneration("ReplicatedStorage") > before,
					"a copy of the service from before an attribute change passed for the newest")
			elseif mode == "property" then contentGeneration += 1
			elseif mode == "quiet" then isQuietChange = true
			elseif mode == "document" then documents[localScript] = "outside edit"
			elseif mode == "close" then documents = {}
			elseif mode == "tag-added" then services.CollectionService.TagAdded:Fire("New")
			elseif mode == "tag-removed" then services.CollectionService.TagRemoved:Fire("Old")
			elseif mode == "member-added" then tagAdded:Fire(moving)
			elseif mode == "member-removed" then tagRemoved:Fire(localScript)
			elseif mode == "unarm" then relay.Changed:Fire(nil)
			elseif mode == "restart" then
				observer.getState({ services = { "ReplicatedStorage" }, trackingGuardId = "new-host",
					nativeAttributeRelay = true, deferNativeTracking = true })
				local nextRelay = createdRelays[#createdRelays]
				assert(nextRelay ~= relay and relay.destroyed)
				createdRelays.arm(observer, nextRelay, { "ReplicatedStorage" }, "new-host")
				relay.Changed:Fire(nil)
				observer.beginChangeJournal("new-host", { "ReplicatedStorage" })
				nextRelay.Changed:Fire(localScript)
				assert(#observer.drainChangeJournal("new-host") == 1, "host restart lost its first native attribute event")
			elseif mode == "persistent" then
				observer.getState({ services = { "ReplicatedStorage" } })
				relay.Changed:Fire(nil)
				assert(localScript.AttributeChanged:Count() == 1, "cached proof lost persistent observation")
			else
				local asked = { start = false, verifyPushProof = proof, scopeFrom = proof, capturePushProof = true }
				local alone = observer.getState(asked)
				assert(alone.pushProofMatches and alone.verifiedPushProof == nil, "a proof that holds was followed by another")
				asked.keepForSettlement = true
				local both = observer.getState(asked)
				assert(both.pushProofMatches and both.verifiedPushProof ~= nil and both.pushProofScope ~= nil,
					"a proof that holds left out the new one and where Studio moved")
				observer.getState({ stop = true })
			end
			assert(not observer.getState({ start = false, verifyPushProof = proof }).pushProofMatches,
				"cached equality survived an outside edit or observation loss")
			observer.stop()
			assert(relay.destroyed and relay.Changed:Count() == 0 and services.RunService.Heartbeat:Count() == 0)
			assert(services.CollectionService.TagAdded:Count() == 0 and services.CollectionService.TagRemoved:Count() == 0)
			assert(tagAdded:Count() == 0 and tagRemoved:Count() == 0, "cached tag memberships leaked listeners")
		end
	end
	dependencies.BridgeScriptDocuments.unsaved = savedCapture
	table.clear(collection)
	for key, value in pairs(savedCollection) do collection[key] = value end
	testGame.ItemChanged = savedItemChanged
end
print("Verified push cache: 240 edit/document/tag/membership/expiry/stop/restart/persistent transitions invalidate equality and release listeners")

do
	local savedItemChanged = testGame.ItemChanged
	local savedCapture = dependencies.BridgeScriptDocuments.unsaved
	for _, mode in { "stable", "terrain", "property", "document", "unarm", "unavailable" } do
		for _ = 1, 20 do
			testGame.ItemChanged = signal()
			local generation, fault, typed = 0, false, "same"
			local proofConfig = table.clone(trackerConfig)
			proofConfig.exportProofGeneration = function() return generation end
			dependencies.BridgeScriptDocuments.unsaved = function() return { [localScript] = typed } end
			local relay
			proofConfig.captureTerrainProof = function()
				if fault then
					if mode == "terrain" then return "different voxels"
					elseif mode == "property" then generation += 1
					elseif mode == "document" then typed = "other"
					elseif mode == "unarm" then relay.Changed:Fire(nil)
					elseif mode == "unavailable" then error("DataModel closed during serialization") end
				elseif generation == 0 then
					-- The last writes of a push are reported meanwhile.
					generation += 1
				end
				return "native terrain digest"
			end
			local observer = trackerModule.create(proofConfig, { Workspace = true, ReplicatedStorage = true })
			observer.getState({ services = { "Workspace", "ReplicatedStorage" }, trackingGuardId = "terrain-proof",
				nativeAttributeRelay = true, deferNativeTracking = true })
			relay = createdRelays[#createdRelays]
			createdRelays.arm(observer, relay, { "Workspace", "ReplicatedStorage" }, "terrain-proof")
			local proof = assert(observer.capturePushProof())
			observer.getState({ start = false, releaseTrackingGuardId = "terrain-proof", retainPushProof = proof })
			fault = true
			assert(observer.verifyPushProof(proof) == (mode == "stable"), "asynchronous Terrain proof accepted changed state")
			observer.stop()
			assert(relay.destroyed and services.RunService.Heartbeat:Count() == 0)
		end
	end
	dependencies.BridgeScriptDocuments.unsaved = savedCapture
	testGame.ItemChanged = savedItemChanged
end
print("Terrain proof: 120 voxel/property/document/observation-loss/serialization-failure cases preserve the asynchronous fence")

-- The relay of the native Terrain observer: offered, attached, told of a
-- change, kept over the end of tracking and gone with the plugin.
do
	local savedItemChanged, savedDeferred = testGame.ItemChanged, deferred
	testGame.ItemChanged, deferred = signal(), {}
	local wants, forgotten, changing = false, 0, nil
	local relayConfig = table.clone(trackerConfig)
	relayConfig.invalidateTerrainExport = function() end
	relayConfig.terrainProof = {
		wantsObserver = function() return wants end,
		forget = function() forgotten += 1 end,
		observe = function(isChanging) changing = isChanging end,
		colors = function() return "" end,
	}
	local watched = { "Workspace", "ReplicatedStorage" }
	local observer = trackerModule.create(relayConfig, { Workspace = true, ReplicatedStorage = true })
	local function offer(): (any, any)
		observer.getState({ services = watched, trackingGuardId = "relay" })
		local path = observer.getState({ start = false, attachTerrainRelay = true }).terrainRelay
		return path, createdRelays[#createdRelays]
	end
	assert(offer() == nil, "a small Terrain was offered to the observer")
	wants = true
	local path, relay = offer()
	assert(path[2] == relay.Name and relay.Parent == services.CoreGui)
	observer.getState({ start = false, releaseTrackingGuardId = "relay" })
	assert(relay.destroyed and changing == nil, "a relay that nobody attached outlived tracking")
	path, relay = offer()
	observer.getState({ start = false, terrainRelayAttached = "another" })
	assert(changing == nil, "a relay counts as attached under another name")
	observer.getState({ start = false, terrainRelayAttached = path[2] })
	assert(changing ~= nil and not changing(), "the attached relay is not in use")
	observer.getState({ start = false, releaseTrackingGuardId = "relay" })
	assert(not relay.destroyed and changing ~= nil, "the end of tracking took the observer away")
	relay.Value = true
	relay:GetPropertyChangedSignal("Value"):Fire()
	assert(forgotten == 1 and changing(), "a change of voxels did not count at once")
	flushDeferred()
	assert(forgotten == 2 and relay.Value == false and not changing(), "the relay does not wait for the next change")
	observer.stop()
	assert(relay.destroyed and changing == nil, "the relay outlived the plugin")
	testGame.ItemChanged, deferred = savedItemChanged, savedDeferred
end



do
	local savedItemChanged, savedCamera = testGame.ItemChanged, workspace.CurrentCamera
	local savedCapture = dependencies.BridgeScriptDocuments.unsaved
	local function scheduled(seconds: number): number
		local count = 0
		for _, timer in capturedDelays do
			if timer.seconds == seconds then count += 1 end
		end
		return count
	end
	local function fire(seconds: number): number
		for _, timer in capturedDelays do
			if timer.seconds == seconds then timer.callback() end
		end
		return scheduled(seconds)
	end
	for _, observation in { "native", "local" } do
		for _, mode in { "stable", "nothing", "terrain", "document", "wrong-id", "camera-attribute", "refused", "live" } do
			if observation == "native" and mode == "camera-attribute" then continue end
			testGame.ItemChanged = signal()
			workspace.CurrentCamera = camera
			capturedDelays = {}
			local generation, digest = 0, "voxels"
			local documents = { [localScript] = "original" }
			local config = table.clone(trackerConfig)
			config.exportProofGeneration = function() return generation end
			config.captureTerrainProof = function() return digest end
			dependencies.BridgeScriptDocuments.unsaved = function() return table.clone(documents) end
			local observer = trackerModule.create(config, { ReplicatedStorage = true, Workspace = true })
			local watched = { "ReplicatedStorage", "Workspace" }
			local relay = nil
			if observation == "native" then
				observer.getState({ services = watched, trackingGuardId = "first", nativeAttributeRelay = true, deferNativeTracking = true })
				relay = createdRelays[#createdRelays]
				createdRelays.arm(observer, relay, watched, "first")
			else
				observer.getState({ services = watched, trackingGuardId = "first", captureLocalPushProof = true })
			end
			local held = assert(observer.capturePushProof())
			observer.getState({ start = false, releaseTrackingGuardId = "first", retainPushProof = held, retainSeconds = 100 })
			assert(scheduled(100) == 1, "the retained proof did not take its lifetime")
			observer.getState({ start = false, verifyPushProof = held, retainSeconds = 200 })
			assert(scheduled(200) == 1, `a use of a {observation} baseline did not renew its listeners`)
			if mode == "refused" then generation += 1
			elseif mode == "live" then
				observer.getState({ services = watched, reset = true, replaceServices = true })
				held = assert(observer.getState({ start = false, capturePushProof = true, captureLocalPushProof = true }).verifiedPushProof,
					`{observation}: a live session gave no proof of its last sync`)
				local stopped = observer.getState({ stop = true, keepCachedProof = true, retainSeconds = 300 })
				assert(not stopped.tracking and stopped.trackedServices == 0 and stopped.connectedInstances == 0, "a stopped session still tracks")
				assert(stopped.retainedPushProof == held and stopped.retainedPushProofLocal == (observation == "local"), "a stop does not tell the proof it keeps")
				observer.getState({ services = watched, reset = true, replaceServices = true })
				assert(observer.getState({ start = false }).tracking, "a session started again does not track")
			end
			local lease = observer.getState({ start = true, services = watched, trackingGuardId = "lease", includeGenerations = true,
				captureLocalPushProof = true, verifyPushProof = held, requirePushProof = true })
			if mode == "refused" then
				assert(lease.pushProofMatches == false and lease.serviceGenerations == nil, "a stale baseline started a lease")
			else
				assert(lease.pushProofMatches and lease.serviceGenerations ~= nil,
					`{observation} {mode}: the lease refused a held baseline ({lease.pushProofMismatch})`)
				assert(if observation == "native" then lease.nativeRelayContinued else camera.AttributeChanged:Count() == 1,
					"the lease did not continue the baseline's observation")
				if mode == "terrain" then digest = "pushed voxels"
				elseif mode == "document" then documents = { [localScript] = "typed" }
				elseif mode == "camera-attribute" then camera.AttributeChanged:Fire("Probe") end
				local released = observer.getState({ start = false, releaseTrackingGuardId = "lease", retainPushProof = if mode == "nothing" then held else true,
					continuesPushProof = if mode == "wrong-id" then held + 1 else held, retainSeconds = 90 })
				local kept = released.retainedPushProof
				assert(kept ~= nil and (kept == held) == (mode == "nothing") and released.pushProofContinues == (mode == "stable" or mode == "nothing" or mode == "live"),
					`{observation} {mode}: continuation misjudged ({released.pushProofMismatch})`)
				fire(100)
				assert(observer.getState({ start = false }).tracking, "the replaced proof's guard ended the new one's tracking")
				assert(fire(90) == 1 and observer.getState({ start = false }).tracking == (mode == "live"), "the retained proof outlived its lifetime")
			end
			observer.stop()
			assert(relay == nil or relay.destroyed)
			assert(moving.AttributeChanged:Count() == 0 and camera.AttributeChanged:Count() == 0)
		end
	end
	capturedDelays = nil
	dependencies.BridgeScriptDocuments.unsaved = savedCapture
	testGame.ItemChanged, workspace.CurrentCamera = savedItemChanged, savedCamera
end
print("Baseline continuation: native and local leases continue, renew, refuse stale proofs and judge Terrain, buffer and camera continuity")
do
	local renamedGame = instance("DataModel", "game")
	local vault = instance("ServerStorage", "Vault", renamedGame)
	local namesake = instance("Folder", "ServerStorage", renamedGame)
	local part = instance("Part", "Item", vault)
	local stray = instance("Part", "Item", namesake)
	part.Transparency = 0
	local renamedServices = table.clone(services)
	renamedServices.ServerStorage = vault
	function renamedGame:GetService(name) return assert(renamedServices[name], name) end
	function renamedGame:FindService(name) return renamedServices[name] end
	local renamedDependencies = table.clone(dependencies)
	renamedDependencies.BridgeIdentity = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeIdentity.module.luau"), {
		environment = { game = renamedGame },
	})()
	local environment = table.clone(trackerEnvironment)
	environment.game = renamedGame
	environment.script = { Parent = renamedDependencies }
	local observer = luau.load(trackerSource, { environment = environment })().create(trackerConfig, { ServerStorage = true })
	observer.configurePropertyCandidates({ Part = { "Transparency" } })
	observer.getState({ services = { "ServerStorage" } })
	observer.getState({ reset = true })
	part.Transparency = 0.5
	part.Changed:Fire("Transparency")
	stray.Transparency = 0.5
	stray.Changed:Fire("Transparency")
	local state = observer.getState({})
	assert(state.propertyChangeCount == 1 and state.changeCount == 1,
		`A lone edit in a renamed service must stay pending, got {state.propertyChangeCount} of {state.changeCount}`)
	for _, change in state.changes do
		assert(change.service == "ServerStorage" and change.pathSegments[1] == "ServerStorage" and change.pathSegments[2] == "Item"
			and change.pathOrdinals[1] == 1, "A change in a renamed service is addressed by class name")
	end
	observer.stop()
end
print("Renamed service: a lone property edit stays pending under the service's class name")

do
	-- A broken proof's answer: the services Studio moved in since it, each
	-- with the instances touched, read from the export observers alone.
	local savedItemChanged, savedTerrain = testGame.ItemChanged, workspace.Terrain
	local savedCapture = dependencies.BridgeScriptDocuments.unsaved
	local collection = services.CollectionService
	local savedCollection = table.clone(collection)
	local tagAdded = signal()
	collection.GetAllTags = function() return { "ProofTag" } end
	collection.GetTagged = function() return {} end
	collection.GetInstanceAddedSignal = function() return tagAdded end
	collection.GetInstanceRemovedSignal = function() return signal() end
	local scopedDependencies = table.clone(dependencies)
	scopedDependencies.BridgeIdentity = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeIdentity.module.luau"), {
		environment = { game = testGame },
	})()
	local environment = table.clone(trackerEnvironment)
	environment.script = { Parent = scopedDependencies }
	-- Studio numbers instances as it creates them; a proof's probe is one.
	local creations = 0
	local function numbered(item, scope)
		creations += 1
		local id = `{scope or 0}_{creations}`
		function item:GetDebugId() return id end
		return item
	end
	local function made(class, name, parent)
		return numbered(instance(class, name, parent))
	end
	numbered(storage)
	numbered(workspace)
	environment.Instance = { new = function(class)
		if class == "Folder" then return numbered({}) end
		return trackerEnvironment.Instance.new(class)
	end }
	local scopedModule = luau.load(trackerSource, { environment = environment })()
	local watched = { "ReplicatedStorage", "Workspace" }
	local function serviceOf(item)
		while item.Parent ~= testGame do item = item.Parent end
		return item.ClassName
	end
	local function relocate(item, parent)
		if item.Parent then table.remove(item.Parent.children, assert(table.find(item.Parent.children, item))) end
		item.Parent = parent
		if parent then table.insert(parent.children, item) end
	end
	-- An observer holding a retained native proof of both services, as a
	-- pull leaves it. `generations` stand for the export observers' counts.
	local function start(module)
		testGame.ItemChanged = signal()
		local context = { generations = { ReplicatedStorage = 0, Workspace = 0 }, digest = "voxels", exported = true,
			documents = { [localScript] = "original" } }
		dependencies.BridgeScriptDocuments.unsaved = function() return table.clone(context.documents) end
		local config = table.clone(trackerConfig)
		config.exportProofGeneration = function(service) return context.generations[service] end
		config.captureTerrainProof = function() return context.digest end
		config.terrainProof = { colors = function() return context.colors end }
		local observer = (module or scopedModule).create(config, { ReplicatedStorage = true, Workspace = true })
		observer.observeExports(function(service)
			context.generations[service] += 1
			return true
		end, function(item, property)
			if not context.exported then return end
			local service = serviceOf(item)
			context.generations[service] += 1
			observer.noteExportChange(service, item, property)
		end)
		observer.configurePropertyCandidates({ Part = { "Transparency" } })
		observer.getState({ services = watched, trackingGuardId = "first", nativeAttributeRelay = true, deferNativeTracking = true })
		context.relay = createdRelays[#createdRelays]
		createdRelays.arm(observer, context.relay, watched, "first")
		context.proof = assert(observer.capturePushProof())
		observer.getState({ start = false, releaseTrackingGuardId = "first", retainPushProof = context.proof, retainSeconds = 100 })
		context.observer = observer
		return context
	end
	local function scope(context)
		local state = context.observer.getState({ start = false, capturePushProof = true, scopeFrom = context.proof })
		context.proof = assert(state.verifiedPushProof, "Studio took no new proof")
		return state.pushProofScope
	end
	local function touched(answer, service)
		if answer.touched[service] == "whole" then return "whole" end
		local found = {}
		for _, entry in answer.touched[service] do
			assert(#entry.pathSegments == #entry.pathOrdinals)
			found[#found + 1] = table.concat(entry.pathSegments, ".") .. ":" .. entry.kind
				.. if entry.debugIds then `({#entry.debugIds})` else ""
		end
		table.sort(found)
		return table.concat(found, ",")
	end
	local function named(answer)
		return table.concat(answer.services, ",")
	end

	local context = start()
	testGame.ItemChanged:Fire(corner, "TopLeftRadius")
	local answer = scope(context)
	assert(named(answer) == "ReplicatedStorage" and touched(answer, "ReplicatedStorage") == "ReplicatedStorage.Corner:values",
		"one property change names its instance")
	local again = scope(context)
	assert(again.unknown == nil and #again.services == 0 and next(again.touched) == nil, "a new proof starts empty")
	testGame.ItemChanged:Fire(moving, "Transparency")
	assert(touched(scope(context), "ReplicatedStorage") == "ReplicatedStorage.Left.Duplicate:values",
		"a new proof names only what changed since it")
	context.observer.stop()

	-- The proof of the last pull answers through the pushes since: what Studio
	-- changed before, between and after them, and what they wrote.
	for _, case in { "named", "whole", "untold" } do
		context = start()
		local observer, pulled = context.observer, context.proof
		testGame.ItemChanged:Fire(corner, "TopLeftRadius")
		for push, written in { { moving }, { mesh } } do
			local lease = observer.getState({ start = true, services = watched, trackingGuardId = `push{push}`, nativeAttributeRelay = true,
				deferNativeTracking = true, lazyTracking = true, verifyPushProof = context.proof, scopePushProof = true,
				continueNativeRelay = true, pulledPushProof = if case ~= "untold" then pulled else nil })
			assert(lease.nativeRelayContinued and lease.pushProofMatches == (push == 2), "a push continues the observation")
			context.generations.ReplicatedStorage += 1
			observer.noteBulkExportChange("ReplicatedStorage", "Transparency", if case == "whole" and push == 1 then nil else written)
			observer.setBulkExpectedProperties({ ["@attributes"] = { [localScript] = { relaySnapshot = localScript:GetAttributes() } } })
			context.proof = assert(observer.capturePushProof())
			observer.setBulkExpectedProperties(nil)
			local released = observer.getState({ start = false, releaseTrackingGuardId = `push{push}`, retainPushProof = context.proof })
			assert(released.retainedPushProof == context.proof, "the push keeps its proof")
			context.relay.Changed:Fire(localScript)
			assert(observer.verifyPushProof(context.proof), "Studio reports the attributes a push wrote after it, and that is no change since")
		end
		local held = localScript.GetAttributes
		function localScript:GetAttributes() return { Level = 5 } end
		context.relay.Changed:Fire(localScript)
		assert(not observer.verifyPushProof(context.proof), "another attribute of the same instance is a change")
		localScript.GetAttributes = held
		testGame.ItemChanged:Fire(beam, "Width0")
		context.proof = pulled
		answer = scope(context)
		if case == "untold" then
			assert(answer.unknown == "proof retired", "a pull no lease named is not answered for")
		else
			assert(touched(answer, "ReplicatedStorage") == if case == "whole" then "whole" else "ReplicatedStorage.Beam:values,"
				.. "ReplicatedStorage.Corner:values,ReplicatedStorage.Left.Duplicate:values,ReplicatedStorage.LocalScript:values,"
				.. "ReplicatedStorage.Mesh:values",
				`pull after two pushes, {case}: {touched(answer, "ReplicatedStorage")}`)
		end
		observer.stop()
	end

	-- A first push has read all of Studio itself: the next pull hears from there
	-- on what the push wrote.
	for _, kept in { true, false } do
		context = start()
		local observer = context.observer
		testGame.ItemChanged:Fire(corner, "TopLeftRadius")
		observer.getState({ services = watched, trackingGuardId = "whole", nativeAttributeRelay = true, deferNativeTracking = true })
		context.relay = createdRelays[#createdRelays]
		createdRelays.arm(observer, context.relay, watched, "whole")
		local before = observer.getState({ start = false, capturePushProof = true, keepForPull = kept })
		assert(before.verifiedPushProof ~= nil and before.keptForPull == (if kept then true else nil), "the proof is kept for a pull")
		context.generations.ReplicatedStorage += 1
		observer.noteBulkExportChange("ReplicatedStorage", "Transparency", { moving })
		context.proof = assert(observer.capturePushProof())
		observer.getState({ start = false, releaseTrackingGuardId = "whole", retainPushProof = context.proof })
		testGame.ItemChanged:Fire(beam, "Width0")
		context.proof = before.verifiedPushProof
		answer = scope(context)
		if kept then
			assert(touched(answer, "ReplicatedStorage") == "ReplicatedStorage.Beam:values,ReplicatedStorage.Left.Duplicate:values",
				`pull after a first push: {touched(answer, "ReplicatedStorage")}`)
		else
			assert(answer.unknown == "proof retired", "a proof nobody keeps is not answered for")
		end
		observer.stop()
	end

	context = start()
	workspace.Terrain = instance("Terrain", "Terrain", workspace)
	testGame.ItemChanged:Fire(corner, "TopLeftRadius")
	context.relay.Changed:Fire(mesh)
	tagAdded:Fire(beam)
	testGame.ItemChanged:Fire(left, "Name")
	context.documents = { [localScript] = "typed" }
	context.digest = "dug"
	answer = scope(context)
	assert(named(answer) == "ReplicatedStorage,Workspace", named(answer))
	assert(touched(answer, "ReplicatedStorage") == "ReplicatedStorage.Beam:values,ReplicatedStorage.Corner:values,"
		.. "ReplicatedStorage.Left:subtree,ReplicatedStorage.LocalScript:values,ReplicatedStorage.Mesh:values,ReplicatedStorage:children",
		"property, attribute, tag, rename and buffer: " .. touched(answer, "ReplicatedStorage"))
	assert(touched(answer, "Workspace") == "Workspace.Terrain:values", "voxels belong to Workspace")
	assert(answer.terrainOnlyWorkspace and answer.changedClassProps.Workspace == nil, "voxels alone changed")
	context.digest, context.colors = "painted", "ice"
	answer = scope(context)
	assert(not answer.terrainOnlyWorkspace and answer.changedClassProps.Workspace.Terrain[1] == "MaterialColors",
		"the colors of Terrain's materials change with no event")
	context.observer.stop()
	function workspace.Terrain:GetDebugId() return "Terrain-id" end
	context = start()
	context.digest = "dug"
	answer = scope(context).touched.Workspace[1]
	assert(answer.debugId == "Terrain-id" and table.concat(answer.properties, ",") == "SmoothGrid", "changed voxels are named")
	relocate(workspace.Terrain, nil)
	workspace.Terrain = savedTerrain
	context.observer.stop()

	-- A values entry names what changed, with the instance's identity; a
	-- buffer, or more names than the cap, leaves it naming nothing.
	for _, item in { corner, beam, mesh, localScript } do
		function item:GetDebugId(scope) return if scope == 32 then `{self.Name}-id` else nil end
	end
	context = start()
	testGame.ItemChanged:Fire(corner, "TopLeftRadius")
	testGame.ItemChanged:Fire(corner, "BottomRightRadius")
	testGame.ItemChanged:Fire(corner, "TopLeftRadius")
	context.relay.Changed:Fire(mesh)
	tagAdded:Fire(beam)
	context.documents = { [localScript] = "typed" }
	answer = scope(context)
	local entries = {}
	for _, entry in answer.touched.ReplicatedStorage do entries[entry.pathSegments[2]] = entry end
	assert(entries.Corner.debugId == "Corner-id" and table.concat(entries.Corner.properties, ",") == "BottomRightRadius,TopLeftRadius"
		and entries.Corner.attributes == false and entries.Corner.tags == false, "a property change names the property")
	assert(entries.Mesh.debugId == "Mesh-id" and entries.Mesh.attributes == true and #entries.Mesh.properties == 0,
		"an attribute change names attributes")
	assert(entries.Beam.tags == true and entries.Beam.attributes == false, "a tag change names tags")
	assert(entries.LocalScript.kind == "values" and entries.LocalScript.debugId == nil, "a buffer names nothing")
	context.observer.stop()
	context = start()
	for index = 1, 17 do testGame.ItemChanged:Fire(corner, `P{index}`) end
	answer = scope(context)
	assert(#answer.touched.ReplicatedStorage == 1 and answer.touched.ReplicatedStorage[1].debugId == nil,
		"past the cap an entry names nothing")
	context.observer.stop()
	for _, item in { corner, beam, mesh, localScript } do item.GetDebugId = nil end

	-- Studio moves what a joint holds, fits the joint and moves a model's pivot
	-- with its primary part with no event: these are named with the entry they
	-- follow. A package's link moves the same way, and what a constraint, an
	-- attachment of a joined part or a joint with another part moves is unknown.
	local rig = instance("Model", "Rig", storage)
	local loose, hub = instance("Part", "Loose", rig), instance("Part", "Hub", rig)
	local joints = { motor = instance("Motor6D", "Motor", rig), weld = instance("WeldConstraint", "Weld", rig),
		rigid = instance("RigidConstraint", "Rigid", rig), apart = instance("NoCollisionConstraint", "Apart", rig),
		group = "Hub:CFrame Loose:CFrame Weld:C0,C1,CFrame0,State" }
	local free = instance("Part", "Free", storage)
	local kit = instance("Model", "Kit", storage)
	instance("PackageLink", "PackageLink", kit)
	local car = instance("Model", "Car", storage)
	car.PrimaryPart = instance("Part", "Body", instance("Folder", "Frame", car))
	for _, joint in { joints.motor, joints.weld } do joint.Part0, joint.Part1 = loose, hub end
	loose.joints, loose.connected = { joints.rigid, joints.weld }, { hub }
	hub.connected = { loose }
	local function names(item, property: string?)
		local items = table.clone(storage:GetDescendants())
		for index, item in items do
			function item:GetDebugId() return `0_{index}` end
		end
		context = start()
		if type(item) == "function" then
			item()
		else
			testGame.ItemChanged:Fire(item, property or "CFrame")
		end
		local found = {}
		for _, entry in scope(context).touched.ReplicatedStorage do
			if entry.kind == "values" then
				found[#found + 1] = entry.pathSegments[#entry.pathSegments] .. ":"
					.. if entry.debugId == nil then "?" else table.concat(entry.properties, ",")
			end
		end
		context.observer.stop()
		for _, item in items do item.GetDebugId = nil end
		table.sort(found)
		return table.concat(found, " ")
	end
	assert(names(loose) == joints.group and names(hub) == joints.group, "a moved part names those joined to it and their joints")
	assert(names(joints.weld, "Enabled") == "Hub:CFrame Loose:CFrame Weld:C0,C1,CFrame0,Enabled,State", "a joint names what it joins")
	assert(names(joints.motor, "C0") == "Hub:CFrame Loose:CFrame Motor:C0,C1,CFrame0,State Weld:C0,C1,CFrame0,State", "and the other joints of that")
	assert(names(car.PrimaryPart) == "Body:CFrame Car:WorldPivot", "a primary part names its model's pivot")
	assert(names(joints.weld, "Part1") == "Weld:?", "a joint does not tell the part it had")
	for _, item in { instance("Attachment", "Socket", hub), joints.rigid, joints.apart, kit, instance("Part", "Packed", instance("Folder", "Inside", kit)) } do
		assert(string.find(names(item), `{item.Name}:?`, 1, true), `{item.Name} names nothing`)
	end
	assert(names(free) == "Free:CFrame" and names(instance("Attachment", "Held", free)) == "Held:CFrame", "an unjoined part and its attachment name themselves")
	for _, item in { loose, hub, car.PrimaryPart } do
		assert(names(item, "Transparency") == `{item.Name}:Transparency`, `the look of {item.Name} moves nothing it is joined to`)
	end
	assert(names(kit.children[2], "Transparency") == "Inside:?", "what a package holds names nothing of its look either")
	-- A joint that is gone may have moved its parts before.
	assert(names(function()
		storage.DescendantRemoving:Fire(joints.motor)
		relocate(joints.motor, nil)
	end) == joints.group, "a joint that left names what it joined")
	-- Scaling a model resizes its parts and changes its stored scale with no
	-- event on the model: a size named under a model names nothing.
	local crate = instance("Model", "Crate", storage)
	local plank = instance("Part", "Plank", instance("Folder", "Sides", crate))
	assert(names(plank, "Size") == "Plank:?", "a part resized under a model names nothing")
	assert(names(plank, "Transparency") == "Plank:Transparency" and names(plank) == "Plank:CFrame", "its other values keep their names")
	assert(names(free, "Size") == "Free:CFrame,Size", "a part resized outside any model keeps its names")
	-- The rule's cost at the most entries a service answers with, each part
	-- eight folders deep, against the same answer without the rule.
	local deep = instance("Folder", "Level1", storage)
	local inner = deep
	for depth = 2, 8 do inner = instance("Folder", `Level{depth}`, inner) end
	local calls = 0
	local function counted(item, method)
		local plain = item[method]
		item[method] = function(...)
			calls += 1
			return plain(...)
		end
	end
	for index = 1, 256 do
		local part = instance("Part", `Deep{index}`, inner)
		function part:GetDebugId(scope) return if scope == 32 then `{self.Name}-id` else nil end
		for _, method in { "GetJoints", "GetConnectedParts", "FindFirstChildOfClass" } do counted(part, method) end
	end
	for _, folder in deep:GetDescendants() do
		if folder.ClassName == "Folder" then counted(folder, "FindFirstChildOfClass") end
	end
	counted(deep, "FindFirstChildOfClass")
	local unruledSource, rules = trackerSource:gsub("pcall%(BridgeFollowers%.name, [^)]*%)", "true, true")
	assert(rules == 1, "the rule stands where the test takes it out")
	local unruled = luau.load(unruledSource, { environment = environment })()
	local function answered(module)
		local best, entries = math.huge, nil
		for _ = 1, 10 do
			context = start(module)
			for _, part in inner.children do testGame.ItemChanged:Fire(part, "CFrame") end
			local began = os.clock()
			entries = scope(context).touched.ReplicatedStorage
			best = math.min(best, os.clock() - began)
			context.observer.stop()
		end
		return entries, best
	end
	local _, without = answered(unruled)
	calls = 0
	local entries, with = answered(nil)
	assert(#entries == 256 and entries[1].debugId ~= nil, "unjoined parts keep their names")
	print(string.format("Joint rule: 256 entries answered in %.2f ms, %.2f ms without the rule; %d engine calls per answer",
		with * 1000, without * 1000, calls // 10))
	for _, item in { rig, free, kit, car, deep } do relocate(item, nil) end

	local many = made("Folder", "Many", storage)
	for index = 1, 2049 do made("Part", `P{index}`, many) end
	function many:GetChildren()
		self.scans = (self.scans or 0) + 1
		return self.children
	end
	for _, limit in { 2048, 2049 } do
		context = start()
		for index = 1, limit do testGame.ItemChanged:Fire(many.children[index], "Transparency") end
		many.scans = 0
		answer = scope(context)
		assert(many.scans < 2, `naming {limit} siblings walked them {many.scans} times`)
		assert(if limit == 2048 then #answer.touched.ReplicatedStorage == 2048 else answer.touched.ReplicatedStorage == "whole",
			`{limit} touched instances`)
		context.observer.stop()
	end
	for _, part in many.children do made("Part", "Inner", part) end
	context = start()
	storage.DescendantRemoving:Fire(many)
	for _, part in many.children do
		storage.DescendantRemoving:Fire(part)
		storage.DescendantRemoving:Fire(part.children[1])
	end
	relocate(many, nil)
	answer = scope(context)
	assert(touched(answer, "ReplicatedStorage") == "ReplicatedStorage:children,ReplicatedStorage:gone(4099)",
		"a removed subtree is its parent's children and all that left: " .. touched(answer, "ReplicatedStorage"))
	context.observer.stop()

	local box = made("Folder", "Box", storage)
	local inner = made("Part", "Inner", box)
	context = start()
	testGame.ItemChanged:Fire(inner, "Transparency")
	storage.DescendantRemoving:Fire(inner)
	relocate(inner, nil)
	answer = scope(context)
	assert(touched(answer, "ReplicatedStorage") == "ReplicatedStorage.Box:children,ReplicatedStorage:gone(1)",
		"a touched, then removed instance is its parent's children: " .. touched(answer, "ReplicatedStorage"))
	-- Studio defers its signals: the handler finds a removed instance nowhere.
	relocate(inner, box)
	context.observer.stop()
	context = start()
	local passing = made("Part", "Passing", box)
	relocate(inner, nil)
	storage.DescendantRemoving:Fire(inner)
	storage.DescendantAdded:Fire(passing)
	storage.DescendantRemoving:Fire(passing)
	relocate(passing, nil)
	answer = scope(context)
	assert(touched(answer, "ReplicatedStorage") == "ReplicatedStorage.Box:children,ReplicatedStorage:left(1)"
		and answer.touched.ReplicatedStorage[2].debugIds[1] == inner:GetDebugId(),
		"what came and left again did not: " .. touched(answer, "ReplicatedStorage"))
	context.observer.stop()

	local crate = made("Folder", "Crate", box)
	made("Part", "Content", crate)
	context = start()
	testGame.ItemChanged:Fire(crate.children[1], "Transparency")
	storage.DescendantRemoving:Fire(crate)
	storage.DescendantRemoving:Fire(crate.children[1])
	relocate(crate, workspace)
	workspace.DescendantAdded:Fire(crate)
	workspace.DescendantAdded:Fire(crate.children[1])
	testGame.ItemChanged:Fire(crate, "Parent")
	answer = scope(context)
	assert(named(answer) == "ReplicatedStorage,Workspace", "a move marks both services")
	assert(touched(answer, "ReplicatedStorage") == "ReplicatedStorage.Box:children,ReplicatedStorage:gone(2)")
	assert(touched(answer, "Workspace") == "Workspace.Crate:subtree,Workspace:came(2),Workspace:children", touched(answer, "Workspace"))
	context.observer.stop()

	-- Removed before the proof, then back: a reference to it from another
	-- service's store was written as no value while it was away.
	relocate(crate, nil)
	context = start()
	relocate(crate, box)
	storage.DescendantAdded:Fire(crate)
	answer = scope(context)
	assert(answer.services == nil and answer.unknown ~= nil, "an instance back from outside every service has no answer")
	context.observer.stop()
	-- Removed after the proof and back again: its old place is in the files.
	context = start()
	storage.DescendantRemoving:Fire(crate)
	relocate(crate, nil)
	relocate(crate, box)
	storage.DescendantAdded:Fire(crate)
	answer = scope(context)
	assert(named(answer) == "ReplicatedStorage" and touched(answer, "ReplicatedStorage") == "ReplicatedStorage.Box.Crate:subtree,ReplicatedStorage.Box:children,ReplicatedStorage:left(0)",
		"an instance removed and restored since the proof: " .. touched(answer, "ReplicatedStorage"))
	context.observer.stop()
	-- Created since the proof: nothing could refer to it before it existed.
	local back = made("Folder", "Back", nil)
	local old = made("Part", "Old", nil)
	context = start()
	local fresh = made("Folder", "Fresh", nil)
	made("Part", "Inside", fresh)
	relocate(fresh, workspace)
	workspace.DescendantAdded:Fire(fresh)
	workspace.DescendantAdded:Fire(fresh.children[1])
	answer = scope(context)
	assert(answer.unknown == nil and named(answer) == "Workspace"
		and touched(answer, "Workspace") == "Workspace.Fresh:subtree,Workspace:came(2),Workspace:children",
		"an instance created since the proof belongs to its service")
	relocate(back, workspace)
	workspace.DescendantAdded:Fire(back)
	assert(scope(context).unknown ~= nil, "an instance made before the proof has no answer")
	local wrapper = made("Folder", "Wrapper", nil)
	relocate(old, wrapper)
	relocate(wrapper, workspace)
	workspace.DescendantAdded:Fire(wrapper)
	workspace.DescendantAdded:Fire(old)
	assert(scope(context).unknown ~= nil, "an older instance inside a new one has no answer")
	local foreign = numbered(instance("Folder", "Foreign", nil), 7)
	relocate(foreign, workspace)
	workspace.DescendantAdded:Fire(foreign)
	assert(scope(context).unknown ~= nil, "a number of another scope has no answer")
	creations += 1000
	scope(context)
	creations -= 500
	scope(context)
	local late = made("Folder", "Late", nil)
	creations += 1000
	relocate(late, workspace)
	workspace.DescendantAdded:Fire(late)
	assert(scope(context).unknown ~= nil, "after a probe numbered below an earlier one, no arrival is new")
	context.observer.stop()
	for _, item in { fresh, back, wrapper, foreign, late } do relocate(item, nil) end
	context = start()
	collection.TagAdded:Fire("Created")
	assert(scope(context).unknown ~= nil, "a tag created anywhere has no answer")
	context.observer.stop()
	context = start()
	local twin = made("Folder", "Twin", storage)
	relocate(crate, twin)
	testGame.ItemChanged:Fire(box, "Parent")
	testGame.ItemChanged:Fire(twin, "Name")
	testGame.ItemChanged:Fire(crate, "Parent")
	testGame.ItemChanged:Fire(crate.children[1], "Parent")
	testGame.ItemChanged:Fire(box, "Parent")
	answer = scope(context)
	assert(touched(answer, "ReplicatedStorage")
		== "ReplicatedStorage.Box:subtree,ReplicatedStorage.Twin:subtree,ReplicatedStorage:children,ReplicatedStorage:left(0)",
		"a move within a service has no old parent to name: " .. touched(answer, "ReplicatedStorage"))
	for _, entry in answer.touched.ReplicatedStorage do
		local item = if entry.kind == "subtree" then if entry.arrived then box else twin else nil
		assert(item == nil or entry.debugId == item:GetDebugId() and entry.parentDebugId == storage:GetDebugId(),
			"a moved instance is told from a renamed one")
	end
	context.observer.stop()
	relocate(crate, box)
	relocate(twin, nil)
	-- More instances than an answer names leave the whole service.
	for _, limit in { 16384, 16385 } do
		context = start()
		for _ = 1, limit do
			storage.DescendantRemoving:Fire(made("Part", "Gone", box))
		end
		answer = scope(context)
		assert(touched(answer, "ReplicatedStorage") == if limit == 16384 then "ReplicatedStorage.Box:children,ReplicatedStorage:gone(16384)" else "whole",
			`{limit} instances left`)
		context.observer.stop()
		for _ = 1, limit do relocate(box.children[#box.children], nil) end
	end
	relocate(box, nil)
	storage.GetDebugId, workspace.GetDebugId = nil, nil
	print("Scoped proof answer: one change, several kinds, the cap of instances, removed and moved instances, a fresh proof and the unanswerable cases")
end

do
	local collection = services.CollectionService
	local savedCollection = table.clone(collection)
	local savedItemChanged = testGame.ItemChanged
	testGame.ItemChanged = signal()
	local holder = instance("Folder", "BulkHolder", storage)
	local plain = instance("Part", "BulkPlain", holder)
	local tagged = instance("Part", "BulkTagged", holder)
	local left = instance("Status", "BulkLeftOut", holder)
	local hinge = instance("HingeConstraint", "BulkHinge", holder)
	plain.Anchored = true
	hinge.Enabled = true
	local tagReads = 0
	collection.GetTags = function(_, target)
		tagReads += 1
		return if target == tagged then { "Zeta", "Alpha" } else {}
	end
	collection.GetAllTags = function() return { "Alpha", "Zeta" } end
	collection.GetTagged = function() return { tagged } end
	local function observed(inclusion)
		local config = table.clone(trackerConfig)
		config.includeExportInstance = function(_, target) return target.ClassName ~= "Status" end
		config.exportInclusionUnder = inclusion
		local observer = trackerModule.create(config, { ReplicatedStorage = true })
		observer.configurePropertyCandidates({ Part = { "Anchored" }, HingeConstraint = { "Enabled" } })
		tagReads = 0
		observer.getState({ services = { "ReplicatedStorage" }, reset = true })
		local state = observer.reviewState
		local seen = {
			reads = tagReads,
			plain = state.connectionServiceByInstance[plain],
			left = state.connectionServiceByInstance[left],
			hinge = state.connectionServiceByInstance[hinge],
			hingePrimed = state.propertyBaselineByInstance[hinge] ~= nil,
			plainPrimed = state.propertyBaselineByInstance[plain] ~= nil,
			tags = state.tagFingerprintByInstance[tagged],
			plainTags = state.tagFingerprintByInstance[plain],
			count = state.connectedInstanceCount,
		}
		observer.stop()
		return seen
	end
	local each = observed(nil)
	local unknown = observed(function() return nil end)
	local bulk = observed(function(serviceName, service)
		assert(serviceName == "ReplicatedStorage" and service == storage, "inclusion is asked for the watched service")
		return function(_, className) return className ~= "Status" end
	end)
	assert(each.plain == "ReplicatedStorage" and each.left == nil and each.hinge == "ReplicatedStorage"
		and each.tags == "Alpha\0Zeta" and each.plainTags == nil and each.count > 3
		and each.hingePrimed and not each.plainPrimed, "instance by instance tracking start")
	for name, value in each do
		if name ~= "reads" then
			assert(unknown[name] == value, `a service that may hold a lock tracks {name} instance by instance`)
			assert(bulk[name] == value, `tracking a service at once differs in {name}`)
		end
	end
	assert(unknown.reads == each.reads, "a service that may hold a lock reads every instance's tags")
	assert(bulk.reads < each.reads and bulk.reads <= 2, `tracking a service at once read tags {bulk.reads} times`)
	remove(holder)
	table.clear(collection)
	for key, value in pairs(savedCollection) do collection[key] = value end
	testGame.ItemChanged = savedItemChanged
end
print("Tracking start: a service tracked at once holds what instance by instance tracking holds, reading tags of tagged instances alone")

do
	local collection = services.CollectionService
	local savedCollection = table.clone(collection)
	local savedItemChanged = testGame.ItemChanged
	testGame.ItemChanged = signal()
	local holder = instance("Folder", "LazyTagHolder", storage)
	local tagged = instance("Part", "LazyTagged", holder)
	local getTagsCalls = 0
	collection.GetTags = function(_, target)
		if target == tagged then
			getTagsCalls += 1
			return { "Beta", "Alpha" }
		end
		return {}
	end
	collection.GetAllTags = function() return { "Beta", "Alpha" } end
	collection.GetTagged = function(_, tag)
		if tag == "Alpha" or tag == "Beta" then
			return { tagged }
		end
		return {}
	end
	local relayConfig = table.clone(trackerConfig)
	relayConfig.exportProofGeneration = function() return 0 end
	relayConfig.captureTerrainProof = function() return "terrain" end
	local observer = trackerModule.create(relayConfig, { ReplicatedStorage = true, Workspace = true })
	local deferred = observer.getState({
		start = true,
		services = { "ReplicatedStorage", "Workspace" },
		trackingGuardId = "lazy-tag-guard",
		nativeAttributeRelay = true,
		deferNativeTracking = true,
		lazyTracking = true,
		syncbackProperties = true,
	})
	assert(deferred.nativeTrackingDeferred == true, "lazy tag test must defer tracking until relay arms")
	local relay = createdRelays[#createdRelays]
	assert(relay ~= nil, "lazy tag test must create native attribute relay")
	relay.Changed:Fire(relay)
	observer.getState({
		start = true,
		services = { "ReplicatedStorage", "Workspace" },
		trackingGuardId = "lazy-tag-guard",
		lazyTracking = true,
	})
	assert(
		observer.reviewState.lazyObservedServices["ReplicatedStorage"] == true,
		"lazy tag test must keep ReplicatedStorage in lazyObservedServices"
	)
	assert(observer.reviewState.tagFingerprintByInstance[tagged] == "Alpha\0Beta", "lazy tracking must build sorted tag fingerprint directly")
	assert(getTagsCalls == 0, `lazy tracking must not call GetTags per tagged instance (got {getTagsCalls})`)
	observer.stop()
	remove(holder)
	table.clear(collection)
	for key, value in pairs(savedCollection) do collection[key] = value end
	testGame.ItemChanged = savedItemChanged
end
print("Lazy tag startup: single-pass sorted tag fingerprint without per-instance GetTags passed")

do
	local savedItemChanged = testGame.ItemChanged
	testGame.ItemChanged = signal()
	local relayConfig = table.clone(trackerConfig)
	relayConfig.exportProofGeneration = function() return 0 end
	relayConfig.captureTerrainProof = function() return "terrain" end
	relayConfig.exportInclusionUnder = function() return function() return true end end

	local observer = trackerModule.create(relayConfig, { Workspace = true })
	observer.getState({ start = true, services = { "Workspace" }, trackingGuardId = "rig-deferred-guard" })
	observer.beginChangeJournal("rig-deferred", { "Workspace" })
	observer.beginNativeImportObservations("rig-deferred", nil, { Workspace = true })
	local beforeGen = observer.serviceGeneration("Workspace")

	local function makeArbitraryEngineNode(prefix, className, nodeName)
		local folder = instance("Folder", prefix .. "Folder", workspace)
		local node = instance(className, nodeName, folder)
		for idx, obj in ipairs({ folder, node }) do
			local id = prefix .. "-id-" .. tostring(idx)
			function obj:GetDebugId() return id end
		end
		return folder, node
	end

	local ownedFolder, ownedNode = makeArbitraryEngineNode("owned", "Attachment", "ArbitraryEngineAnchor")
	local engineAdded = instance("Motor6D", "ArbitraryEngineJoint", ownedFolder)
	function engineAdded:GetDebugId() return "engine-created-id-1" end
	workspace.DescendantAdded:Fire(ownedFolder)
	workspace.DescendantAdded:Fire(ownedNode)
	workspace.DescendantAdded:Fire(engineAdded)
	ownedNode.Parent = nil
	workspace.DescendantRemoving:Fire(ownedNode)
	assert(
		observer.serviceGeneration("Workspace") == beforeGen,
		"pending native removal must wait for lock-time engineRemovedById receipt"
	)
	local createdById = {
		[ownedFolder:GetDebugId()] = "Folder",
		[ownedNode:GetDebugId()] = "Attachment",
	}
	observer.finishNativeImportObservations(
		"rig-deferred",
		createdById,
		{ [ownedNode:GetDebugId()] = true },
		{ [engineAdded:GetDebugId()] = true }
	)
	assert(
		observer.serviceGeneration("Workspace") == beforeGen,
		"proven lock-time engine-removed and engine-created instances (any class/name) must stay clean"
	)

	local unownedFolder, unownedNode = makeArbitraryEngineNode("unowned", "Weld", "AccessoryWeld")
	unownedNode.Parent = nil
	workspace.DescendantRemoving:Fire(unownedNode)
	assert(
		observer.serviceGeneration("Workspace") > beforeGen,
		"removal not in lock-time engineRemovedById must mark Workspace dirty"
	)
	observer.finishChangeJournal("rig-deferred")
	remove(ownedFolder)
	remove(unownedFolder)

	observer.beginChangeJournal("user-edit-during-import", { "Workspace" })
	observer.beginNativeImportObservations("user-edit-during-import", nil, { Workspace = true })
	local beforeUserRemoveGen = observer.serviceGeneration("Workspace")
	local userDelFolder, userDelNode = makeArbitraryEngineNode("userdel", "Weld", "AccessoryWeld")
	workspace.DescendantAdded:Fire(userDelFolder)
	workspace.DescendantAdded:Fire(userDelNode)
	userDelNode.Parent = nil
	workspace.DescendantRemoving:Fire(userDelNode)
	observer.finishNativeImportObservations(
		"user-edit-during-import",
		{ [userDelFolder:GetDebugId()] = "Folder", [userDelNode:GetDebugId()] = "Weld" },
		nil,
		nil
	)
	assert(
		observer.serviceGeneration("Workspace") > beforeUserRemoveGen,
		"user removal during native import without lock-time engineRemovedById must mark Workspace dirty"
	)
	observer.finishChangeJournal("user-edit-during-import")
	remove(userDelFolder)

	observer.beginChangeJournal("user-insert-during-import", { "Workspace" })
	observer.beginNativeImportObservations("user-insert-during-import", nil, { Workspace = true })
	local beforeUserInsertGen = observer.serviceGeneration("Workspace")
	local userAddFolder, userAddNode = makeArbitraryEngineNode("useradd", "Weld", "HeadWeld")
	workspace.DescendantAdded:Fire(userAddFolder)
	workspace.DescendantAdded:Fire(userAddNode)
	observer.finishNativeImportObservations(
		"user-insert-during-import",
		{ [userAddFolder:GetDebugId()] = "Folder" },
		nil,
		nil
	)
	assert(
		observer.serviceGeneration("Workspace") > beforeUserInsertGen,
		"user insertion during native import without lock-time engineCreatedById must mark Workspace dirty"
	)
	observer.finishChangeJournal("user-insert-during-import")
	remove(userAddFolder)
	observer.stop()

	local holder = instance("Folder", "ExpiryHolder", storage)
	local part = instance("Part", "ExpiryPart", holder)
	local expiryObserver = trackerModule.create(relayConfig, { ReplicatedStorage = true, Workspace = true })
	expiryObserver.getState({
		start = true,
		services = { "ReplicatedStorage", "Workspace" },
		trackingGuardId = "expiry-guard",
		nativeAttributeRelay = true,
		deferNativeTracking = true,
		lazyTracking = true,
		syncbackProperties = true,
	})
	local relay = createdRelays[#createdRelays]
	assert(relay ~= nil, "expiry test must create native attribute relay")
	createdRelays.arm(expiryObserver, relay, { "ReplicatedStorage", "Workspace" }, "expiry-guard", true)
	local proofId = assert(expiryObserver.capturePushProof())
	expiryObserver.getState({
		start = false,
		services = { "ReplicatedStorage", "Workspace" },
		releaseTrackingGuardId = "expiry-guard",
		retainPushProof = proofId,
		retainSeconds = 60,
	})
	assert(part.AttributeChanged:Count() == 0, "lazy part must not have local AttributeChanged before expiry")
	local promotedCount = 0
	local origConnect = part.AttributeChanged.Connect
	part.AttributeChanged.Connect = function(self, cb)
		promotedCount += 1
		return origConnect(self, cb)
	end
	relay.Changed:Fire(nil)
	assert(promotedCount == 0, `cached relay expiry must not promote AttributeChanged connections (got {promotedCount})`)
	assert(expiryObserver.reviewState.started == false, "cached relay expiry with sole retained guard must stop tracking")
	remove(holder)
	expiryObserver.stop()
	testGame.ItemChanged = savedItemChanged
end
-- However many parts of an assembly changed, Studio is asked once for all of it.
for _, size in { 200, 256, 300 } do
	local parts, asked = {}, 0
	for index = 1, size do
		local part = instance("Part", `Joined{index}`)
		function part:GetConnectedParts()
			asked += 1
			return table.clone(parts)
		end
		parts[index] = part
	end
	local followed = { parts = 0, named = {} }
	for _, part in parts do
		local all = dependencies.BridgeFollowers.name(followed, part, { CFrame = true }, 256)
		assert(all == (size <= 256), `{size} joined parts are {if all then "" else "not "}named`)
	end
	assert(asked == 1, `{size} joined parts were listed {asked} times`)
	if size == 256 then
		assert(not dependencies.BridgeFollowers.name(followed, instance("Part", "Alone"), { CFrame = true }, 256), "one part more than the limit is named")
	end
end
-- Studio says nothing of a Position written to a part that a Weld holds.
do
	local watch = dependencies.BridgeFollowers.watchPositions
	local arm, post = instance("Part", "Arm"), instance("Part", "Post")
	local moved, still = instance("Weld", "Moved"), instance("Motor6D", "Still")
	for _, joint in { moved, still } do
		joint.Part0, joint.Part1, joint.C0, joint.C1 = post, arm, 1, 1
	end
	function workspace:QueryDescendants(class) return if class == "JointInstance" then { moved, still } else {} end
	for _, code in { "p.CFrame += v", "print(p.Position)", "if p.Position == v then end", "local Positions = {}" } do
		assert(watch(code) == nil, `{code} writes no Position`)
	end
	for _, code in { "p.Position = v", "p.Position += v", 'p["Position"] = v' } do
		local tell, told = watch(code), {}
		moved.C1 += 1
		tell(function(item, name) table.insert(told, `{item.Name}.{name}`) end)
		assert(table.concat(told, " ") == "Moved.C1 Arm.CFrame", `{code}: {table.concat(told, " ")}`)
	end
	workspace.QueryDescendants = nil
end
print("Lock-time engine mutation receipt (unlisted class/name + user edit rejection) and cached relay expiry without promotion passed")
