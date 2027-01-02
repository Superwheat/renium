-- An import replaces what a service holds, but the package roots in it stay the
-- instances they are: what comes for them goes into them, what points at their
-- double points at them, and a rollback gives back what was there.
local fs = require("@lune/fs")
local luau = require("@lune/luau")

-- Lune gives an instance as another value each time, and these are looked up in
-- tables by what they are.
local methods = {}
local function new(className)
	local state = { ClassName = className, Name = className, children = {}, attributes = {}, tags = {} }
	return setmetatable({}, {
		__index = function(self, name)
			if methods[name] then return methods[name] end
			if name == "state" then return state end
			if state[name] ~= nil or name == "Parent" or name == "Value" then return state[name] end
			return self:FindFirstChild(name) or error(`{name} is not a member of {state.Name}`)
		end,
		__newindex = function(self, name, value)
			if name == "Parent" then
				if state.Parent then table.remove(state.Parent.state.children, table.find(state.Parent.state.children, self)) end
				if value then table.insert(value.state.children, self) end
			end
			state[name] = value
		end,
		__tostring = function() return state.Name end,
	})
end
function methods.GetChildren(self) return table.clone(self.state.children) end
function methods.GetDescendants(self)
	local all = {}
	for _, child in self.state.children do
		table.insert(all, child)
		table.move(child:GetDescendants(), 1, 1e3, #all + 1, all)
	end
	return all
end
function methods.FindFirstChild(self, name)
	for _, child in self.state.children do
		if child.Name == name then return child end
	end
	return nil
end
function methods.IsA(self, className) return self.ClassName == className end
function methods.IsDescendantOf(self, above)
	local at = self.Parent
	while at ~= nil and at ~= above do at = at.Parent end
	return at ~= nil
end
function methods.GetFullName(self)
	return if self.Parent and self.Parent.Parent then `{self.Parent:GetFullName()}.{self.Name}` else self.Name
end
function methods.Destroy(self) self.Parent = nil end
function methods.ClearAllChildren(self)
	for _, child in self:GetChildren() do child.Parent = nil end
end
function methods.GetAttribute(self, name) return self.state.attributes[name] end
function methods.GetAttributes(self) return table.clone(self.state.attributes) end
function methods.SetAttribute(self, name, value) self.state.attributes[name] = value end
function methods.AddTag(self, tag) self.state.tags[tag] = true end
function methods.RemoveTag(self, tag) self.state.tags[tag] = nil end
function methods.HasTag(self, tag) return self.state.tags[tag] == true end
function methods.GetTags(self)
	local tags = {}
	for tag in self.state.tags do table.insert(tags, tag) end
	return tags
end

local game = new("DataModel")
game.Name = "Game"
methods.GetService = function(self, name) return self:FindFirstChild(name) end
for _, name in { "ReplicatedStorage", "ServerStorage", "CoreGui" } do new(name).Parent = game end
local storage, outside = game.ReplicatedStorage, game.ServerStorage
-- What lune has no property for: the content that is an instance.
local looks = {}
local function content(object)
	return { SourceType = "Object", Object = object, isContent = true }
end
local environment = {
	game = game,
	typeof = function(value) 
		return if type(value) ~= "table" then typeof(value) elseif rawget(value, "isContent") then "Content" elseif getmetatable(value) then "Instance" else "table"
	end,
	Enum = { ContentSourceType = { Object = "Object" } },
	Content = { fromObject = content },
	Instance = { new = new },
}
local function load(name)
	return luau.load(fs.readFile(`tools/plugin_ws_bridge/{name}.module.luau`), { environment = environment })()
end
local BridgeIdentity = load("BridgeIdentity")
local refused = {}
local function pathOf(segments, ordinals)
	return table.concat(segments, "/") .. ":" .. table.concat(ordinals or table.create(#segments, 1), "/")
end
local function resolve(segments, _, ordinals)
	local current = game:GetService(segments[1])
	for index = 2, #segments do
		current = current and BridgeIdentity.resolveOrdinalChild(current, segments[index], if ordinals then ordinals[index] else 1)
	end
	return current
end
local function holds(root)
	for _, instance in root:GetDescendants() do
		if instance:IsA("PackageLink") then return true end
	end
	return root:IsA("PackageLink")
end
local names = { ObjectValue = { "Value" } }
local Overlay = load("BridgeReferenceOverlay").create({
	BridgeIdentity = BridgeIdentity,
	BridgeReferenceRetarget = load("BridgeReferenceRetarget"),
	CollectionService = {
		GetTags = function(_, instance) return instance:GetTags() end,
		HasTag = function(_, instance, tag) return instance:HasTag(tag) end,
	},
	RbxDomModule = {
		getReferencePropertyNames = function(className) return names[className] or {} end,
		getObjectContentPropertyNames = function(className) return if className == "ObjectValue" then { "Look" } else {} end,
		getWritablePropertyNames = function(className) return if className == "Model" then { "Name", "Scale", "Tags" } else {} end,
	},
	captureExplorerSelection = function() return {} end,
	restoreExplorerSelection = function() end,
	containsPackageLink = holds,
	isProtectedWorkspaceCameraInstance = function() return false end,
	pathCacheKey = pathOf,
	readProperty = function(instance, name)
		if name == "Look" then return true, looks[instance] end
		if name == "Scale" then return true, instance:GetAttribute("testScale") or 1 end
		return pcall(function() return instance[name] end)
	end,
	writePropertyForSync = function(instance, name, value)
		if refused[instance] then return false, refused[instance] end
		if refused[name] then return false, refused[name] end
		if name == "Look" then looks[instance] = value
		elseif name == "Scale" then instance:SetAttribute("testScale", value)
		else instance[name] = value end
		return true
	end,
	removeInstanceForUndo = function(instance, _, parent) instance.Parent = parent end,
	resolveOrdinalChild = BridgeIdentity.resolveOrdinalChild,
	resolvePathSegments = resolve,
	setAttributeForSync = function(instance, name, value) instance:SetAttribute(name, value) return true end,
	setCurrentCameraForSync = function() end,
	setParentForSync = function(instance, parent) instance.Parent = parent end,
	setTagForSync = function(instance, tag, on) if on then instance:AddTag(tag) else instance:RemoveTag(tag) end end,
	valuesEqual = function(a, b) return a == b end,
})
local ctx = { allowedServices = { ReplicatedStorage = true, ServerStorage = true }, invalidateService = function() end }

local function make(className, name, parent)
	local made = new(className)
	made.Name = name
	made.Parent = parent
	return made
end
-- A kit as the place has it and as it comes: a package with a part, in it a
-- second package, and beside them what no package holds.
local function kit(parent)
	local root = make("Model", "Kit", parent)
	local link = make("PackageLink", "PackageLink", root)
	local body = make("Part", "Body", root)
	local inner = make("Model", "Inner", root)
	local innerLink = make("PackageLink", "PackageLink", inner)
	local bolt = make("Part", "Bolt", inner)
	return { root = root, link = link, body = body, inner = inner, innerLink = innerLink, bolt = bolt }
end
local function staged()
	for _, service in { storage, outside } do service:ClearAllChildren() end
	table.clear(looks)
	table.clear(refused)
	local live, old = kit(storage), make("Part", "Old", storage)
	live.root:SetAttribute("only", "live")
	live.root:AddTag("live")
	local watcher = make("ObjectValue", "Watcher", outside)
	watcher.Value, looks[watcher] = live.body, content(live.bolt)
	local double, pointer, new = kit(nil), make("ObjectValue", "Pointer", nil), make("Part", "Old", nil)
	double.root:SetAttribute("size", 2)
	double.root:SetAttribute("testScale", 3)
	double.root:AddTag("come")
	pointer.Value, looks[pointer] = double.root, content(double.innerLink)
	local function at(name) return { "ReplicatedStorage", name }, { 1, 1 } end
	local paths = {}
	for index, name in { "Kit", "Pointer", "Old" } do
		local segments, ordinals = at(name)
		paths[index] = { pathSegments = segments, pathOrdinals = ordinals }
	end
	local retained = { payloadIndex = 1, pathSegments = paths[1].pathSegments, pathOrdinals = paths[1].pathOrdinals, className = "Model", instanceCount = 6 }
	local group = {
		serviceName = "ReplicatedStorage", service = storage, target = storage, targetPath = { "ReplicatedStorage" },
		incoming = { double.root, pointer, new }, outgoing = { live.root, old },
		incomingByPayloadIndex = { double.root, pointer, new }, rootPaths = paths, retainedRoots = { retained },
		packageRoots = { retained },
	}
	return { live = live, old = old, watcher = watcher, double = double, pointer = pointer, new = new, retained = retained, group = group }
end
local function prepare(there, postApplied)
	local undo = Overlay.prepareRetained({ there.group }, ctx, postApplied == true)
	undo.prepared, undo.nativeInserted, undo.generationsByService = { there.group }, false, {}
	return undo
end

do
	local there = staged()
	local live, double = there.live, there.double
	local undo = prepare(there)
	assert(undo.packageAliases[double.root] == live.root and undo.packageAliases[double.inner] == live.inner
		and undo.packageAliases[double.link] == live.link and undo.packageAliases[double.innerLink] == live.innerLink, "packages and their links stay")
	assert(undo.packageAliases[double.body] == nil and undo.packageAliases[double.bolt] == nil, "what they hold comes new")
	assert(undo.retainedDuplicateInstanceCount == 4, `{undo.retainedDuplicateInstanceCount} instances stay`)
	assert(#there.group.incoming == 2 and #there.group.outgoing == 1 and undo.removedRootCount == 3, "only what is no package is replaced")
	assert(there.pointer.Value == live.root and looks[there.pointer].Object == live.innerLink, "what comes points at the packages that stay")
	assert(undo.referenceUpdates == 2, `{undo.referenceUpdates} references`)

	Overlay.commitNative(undo, ctx, function() end)
	assert(live.root.Parent == storage and live.link.Parent == live.root and live.innerLink.Parent == live.inner, "the packages are the ones that were there")
	assert(double.body.Parent == live.root and double.bolt.Parent == live.inner and live.body.Parent == nil and live.bolt.Parent == nil, "with the parts that came")
	assert(there.old.Parent == nil and there.new.Parent == storage and there.pointer.Parent == storage and double.root.Parent == nil)
	assert(there.watcher.Value == double.body and looks[there.watcher].Object == double.bolt, "what stands elsewhere points at the new parts")
	assert(live.root:GetAttribute("only") == nil and live.root:GetAttribute("size") == 2 and live.root:GetAttribute("testScale") == 3, "and its values")
	assert(live.root:HasTag("come") and not live.root:HasTag("live"), "and tags")
	assert(#storage:GetChildren() == 3)

	local incoming = Overlay.rollbackNative(undo, ctx)
	assert(live.root.Parent == storage and live.body.Parent == live.root and live.bolt.Parent == live.inner and there.old.Parent == storage, "a rollback gives back what was there")
	assert(double.body.Parent == nil and double.bolt.Parent == nil and there.new.Parent == nil and #incoming == 5, `and takes out the {#incoming} that came`)
	assert(there.watcher.Value == live.body and looks[there.watcher].Object == live.bolt, "with what pointed at it")
	assert(live.root:GetAttribute("only") == "live" and live.root:GetAttribute("size") == nil and live.root:HasTag("live") and not live.root:HasTag("come"))

	-- A write that Studio refuses is told, and ends the push.
	there = staged()
	undo = prepare(there)
	refused[there.watcher] = "Value is closed"
	local ok, problem = pcall(Overlay.commitNative, undo, ctx, function() end)
	assert(not ok and string.find(tostring(problem), "Could not retarget 1 native import references; first failure: ServerStorage.Watcher.Value: Value is closed", 1, true), tostring(problem))
	there = staged()
	refused[there.pointer] = "Value is closed"
	ok, problem = pcall(prepare, there)
	assert(not ok and string.find(tostring(problem), "Could not retain 1 package references", 1, true), tostring(problem))
	there = staged()
	refused.Look = "no content"
	ok, problem = pcall(prepare, there)
	assert(not ok and string.find(tostring(problem), "Could not retain 1 package content references", 1, true), tostring(problem))
	there = staged()
	undo = prepare(there)
	Overlay.commitNative(undo, ctx, function() end)
	refused.Look = "no content"
	ok, problem = pcall(Overlay.rollbackNative, undo, ctx)
	assert(not ok and string.find(tostring(problem), "Could not roll back 1 native import content references", 1, true), tostring(problem))

	-- So does an edit beside the push, by its name.
	there = staged()
	undo = prepare(there)
	undo.generationsByService.ServerStorage = 4
	ok, problem = pcall(Overlay.commitNative, undo, {
		allowedServices = ctx.allowedServices, studioChangeGeneration = function() return 5 end,
		describeJournalChange = function(name) return `{name}.Wall (Size; live)` end,
	}, function() end)
	assert(not ok and string.find(tostring(problem), "Studio changed ServerStorage while native import was staged: ServerStorage.Wall (Size; live)", 1, true), tostring(problem))
end

do
	-- A package that was left out of the import comes as an empty root.
	local there = staged()
	there.double.root:ClearAllChildren()
	there.retained.payloadOmitted = true
	local undo = prepare(there)
	assert(undo.packageAliases[there.double.root] == there.live.root and #undo.packageMerges == 0 and there.pointer.Value == there.live.root)
	Overlay.commitNative(undo, ctx, function() end)
	assert(there.live.body.Parent == there.live.root and there.watcher.Value == there.live.body and there.old.Parent == nil, "it stays as it is")

	-- A package link right below a service.
	there = staged()
	local live, double = make("PackageLink", "Link", storage), make("PackageLink", "Link", nil)
	make("Folder", "Below", live)
	make("Folder", "Below", double)
	local link = { payloadIndex = 1, pathSegments = { "ReplicatedStorage", "Link" }, pathOrdinals = { 1, 1 }, className = "PackageLink", instanceCount = 2 }
	there.group.incoming, there.group.outgoing, there.group.incomingByPayloadIndex = { double }, { live }, { double }
	there.group.rootPaths, there.group.retainedRoots = { link }, { link }
	undo = prepare(there)
	assert(undo.packageAliases[double] == live and undo.packageAliases[double.Below] == live.Below and undo.retainedDuplicateInstanceCount == 2)

	-- Whatever no longer fits what the push was made for stops it.
	local function refuses(label, change, expected)
		there = staged()
		change(there)
		local ok, problem = pcall(prepare, there)
		assert(not ok and string.find(tostring(problem), expected or "Retained package root ReplicatedStorage.Kit changed during import", 1, true), `{label}: {ok} {problem}`)
	end
	refuses("removed", function(made) made.live.root.Parent = nil end)
	refuses("moved", function(made) made.live.root.Parent = outside end)
	refuses("no package any more", function(made) made.live.link:Destroy() made.live.innerLink:Destroy() end)
	refuses("another class", function(made) made.retained.className = "Folder" end)
	refuses("another one in its place", function(made) table.remove(made.group.outgoing, 1) end)
	refuses("omitted with children", function(made) made.retained.payloadOmitted = true end)
	refuses("omitted and changed", function(made)
		made.retained.payloadOmitted = true
		made.double.root:ClearAllChildren()
		make("Part", "More", made.live.root)
	end)
	refuses("its inner package is gone", function(made) made.live.inner:Destroy() end, "Package root ReplicatedStorage.Kit changed during import")
	refuses("a link that holds more", function(made) make("Folder", "More", made.live.innerLink) end, "Retained package root ReplicatedStorage.Kit.Inner.PackageLink changed during import")
	refuses("a link that holds another", function(made)
		make("Folder", "One", made.live.innerLink)
		make("Folder", "Two", made.double.innerLink)
	end, "Retained package root ReplicatedStorage.Kit.Inner.PackageLink changed during import")
end
print("Package roots: kept with what comes for them, and given back on a rollback")
