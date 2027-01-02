-- The values of one instance that a push writes, resets and looks at again:
-- what Studio kept of a value decides whether its write holds, and one that it
-- did not keep is told with what stands there.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")
local source = fs.readFile("tools/plugin_ws_bridge/BridgeEditorSync.module.luau")

local function slice(first: string, after: string): string
	local start = assert(source:find(first, 1, true), first)
	return source:sub(start, assert(source:find(after, start, true), after) - 1)
end
local function equal(actual, expected, label)
	assert(actual == expected, `{label}: {actual}, expected {expected}`)
end
local Enum, CFrame, Vector3 = roblox.Enum, roblox.CFrame, roblox.Vector3
local ANCESTORS = {
	Part = { "BasePart" }, MeshPart = { "TriangleMeshPart", "BasePart" }, Model = { "PVInstance" },
	Weld = { "JointInstance" }, RigidConstraint = { "Constraint" },
}

-- An instance whose values `set` may refuse or change on the way in.
local function new(className, values, set)
	local held = { ClassName = className, Name = values.Name or className }
	for name, value in values do held[name] = value end
	local instance = setmetatable({}, {
		__index = held,
		__newindex = function(self, name, value)
			if held[name] == nil then error(`{name} is not a valid member of {className}`) end
			if set ~= nil then value = set(name, value, held, self) end
			held[name] = value
		end,
	})
	held.attributes, held.tags = values.attributes or {}, values.tags or {}
	held.GetAttribute = function(_, name) return held.attributes[name] end
	held.SetAttribute = function(_, name, value)
		if name == "Locked" then error("CoreScript permission required") end
		held.attributes[name] = if values.keepAttribute then values.keepAttribute(value) else value
	end
	held.Destroy = function() end
	held.IsA = function(_, name) return name == className or table.find(ANCESTORS[className] or {}, name) ~= nil end
	held.GetFullName = function() return `Workspace.{held.Name}` end
	held.GetDescendants = function() return values.below or {} end
	held.GetJoints = function() return if type(values.joints) == "function" then values.joints() else values.joints or {} end
	held.GetConnectedParts = function() return { instance } end
	return instance
end

local function studio()
	local made = { expected = {}, cancelled = 0, waits = 0, clock = 0, sampled = 0, mutated = 0 }
	local game = { GetService = function() return { DeserializeInstancesAsync = function(_, model)
		local bytes = buffer.tostring(model)
		made.decal = roblox.deserializeModel(bytes)[1].ClassName
		made.deserialized = string.unpack("<s4", bytes, assert(string.find(bytes, "rbxruntime", 1, true)) - 4)
		return { { TextureContent = { SourceType = { Name = "Opaque" }, of = made.deserialized } } }
	end } end }
	local schema = { { "Size" }, { "CFrame" }, { "Name" } }
	local function kindOf(value)
		return if type(value) == "table" and value.SourceType then "Content" elseif type(value) == "table" and value.ClassName then "Instance" else typeof(value)
	end
	local function addressOf(value)
		return if kindOf(value) == "Content" then value.Uri or "" else value
	end
	local followers = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeFollowers.module.luau"), { environment = {
		typeof = kindOf, script = { Parent = {} },
		require = function() return { findCanonicalPropertyDescriptor = function() return { serialization = "Serializes" } end } end,
	} })()
	local function read(instance, name)
		return pcall(function()
			if instance[name] == nil then error("no such value") end
			return instance[name]
		end)
	end
	local code = "local ctxOfWrites\n" .. slice("local function writeProperty(", "-- Sets one value of a column")
		.. slice("local function setAttributeForSync(", "-- Undo uses an already serialized donor")
		.. slice("local function setTagForSync(", "local function replaceInstanceClass(")
		.. slice("local function recordProtectedWrite(", "local function expectContainerSettings(")
		.. "\nreturn writePropertyForSync, { property = applyChangedProperty, reset = resetProperty, attribute = applyChangedAttribute,"
		.. " noAttribute = deleteAttribute, verify = verifyPropertyChange }"
	made.write, made.apply = luau.load(code, { environment = {
		typeof = kindOf, game = game, Workspace = {}, Enum = Enum,
		os = { clock = function() return made.clock end },
		RunService = { Heartbeat = { Wait = function()
			made.waits += 1
			made.clock += 0.5
			if made.onWait then made.onWait(made.waits) end
		end } },
		Content = { none = { SourceType = { Name = "None" } }, fromUri = function(uri) return { SourceType = { Name = "Uri" }, Uri = uri } end },
		BridgeCollisionGroups = { write = function() error("no groups here") end },
		BridgeContent = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeContent.module.luau"), { environment = { game = game } })(),
		BridgeMaterialService = { writeOverride = function() return false, nil end },
		RbxDomModule = { writeProperty = function() return false end },
		BridgeFollowers = followers,
		BridgeEditorSync = { _quietValues = { isPacked = function() return false end } },
		readProperty = read,
		valuesEqual = function(a, b) return a == b end,
		exactValuesEqual = function(a, b) return a == b end,
		decodeValue = function(value) return value ~= "unreadable", value end,
		decodePropertyValue = function(_, _, value) return value ~= "unreadable", value end,
		classHasProperty = function(instance, name) return instance[name] ~= nil end,
		isEngineManagedAttribute = function(name) return name:sub(1, 4) == "RBX_" end,
		setNameForSync = function(instance, name) instance.Name = name end,
		CollectionService = {
			GetTags = function(_, instance) return table.clone(instance.tags) end,
			HasTag = function(_, instance, tag) return table.find(instance.tags, tag) ~= nil end,
			AddTag = function(_, instance, tag) if tag ~= "Refused" then table.insert(instance.tags, tag) end end,
			RemoveTag = function(_, instance, tag) table.remove(instance.tags, table.find(instance.tags, tag)) end,
		},
		Instance = { new = function(className) return assert(made.fresh[className], "no such class") end },
		propertyValuesEqual = function(_, _, a, b) return addressOf(a) == addressOf(b) end,
		cancelExpectedEvent = function(_, token) if token then made.cancelled += 1 end end,
		markLiveMutation = function() made.mutated += 1 end,
	} })()
	made.ctx = {
		assertSessionOwnership = function() made.owned = (made.owned or 0) + 1 end,
		expectTagChange = function() return {} end,
		expectAttributeEvent = function(_, name, value)
			table.insert(made.expected, { name = name, value = value })
			return {}
		end,
		serializeValue = function(value) return `<{value}>` end,
		expectPropertyEvent = function(instance, name, value)
			table.insert(made.expected, { instance = instance, name = name, value = value })
			return {}
		end,
		noteWriting = function(_, name) made.noted = name end,
		noteCollisionGroups = function() end,
		samplePropertyChange = function() made.sampled += 1 end,
		getPropertySchema = function() return schema end,
	}
	return made
end

local function told(made, instance, name, value)
	local ok, err = made.write(instance, name, value, made.ctx)
	return ok, tostring(err)
end

-- What Studio does not keep is told, with both values, and expected as it stands.
do
	local made = studio()
	local part = new("Part", { Transparency = 0 }, function(_, value) return math.min(value, 1) end)
	local ok, err = told(made, part, "Transparency", 3)
	equal(ok, false, "a value that Studio clamps holds")
	equal(err, "Roblox did not retain Transparency (wanted 3; has 1)", "what is told of it")
	equal(made.cancelled, 1, "the event of the wanted value is no longer expected")
	equal(made.expected[2].value, 1, "the value that stands there is expected")
	equal(told(made, part, "Transparency", 0.5), true, "a value that it keeps")
	local bytes = new("Part", { Data = "" }, function() return "\255\254" end)
	equal(select(2, told(made, bytes, "Data", "\255")), "Roblox did not retain Data (wanted 1 bytes; has 2 bytes)", "bytes are told by their count")
	equal(told(made, new("PackageLink", { AutoUpdate = false }), "AutoUpdate", true), false, "a package link takes no value")
	equal(told(made, new("Part", {}), "Missing", 1), false, "a value the class does not have")
end

-- A part that a joint holds where it is names the joint.
do
	local made = studio()
	local weld = new("Weld", { Name = "Grip" })
	local part = new("Part", { CFrame = CFrame.new(0, 1, 0), Anchored = false, joints = { weld } }, function(_, _, held) return held.CFrame end)
	local ok, err = told(made, part, "CFrame", CFrame.new(0, 9, 0))
	equal(ok, false, "a part that stays where it is")
	assert(err:find("held by Workspace.Grip", 1, true), err)
	local free = new("Part", { CFrame = CFrame.new(0, 1, 0), Anchored = false }, function(_, _, held) return held.CFrame end)
	local _, plain = told(made, free, "CFrame", CFrame.new(0, 9, 0))
	assert(plain:find("did not retain CFrame (wanted", 1, true) and plain:find("anchored false", 1, true), plain)
	-- Anything else is no reason: another kind of joint, one that is no part, a
	-- part whose joints Studio does not tell, and one that moved all the same.
	for label, case in {
		["a constraint"] = { "Part", { new("RigidConstraint", { Name = "Rod" }) } },
		["a model"] = { "Model", { weld } },
		["joints nobody tells"] = { "Part", function() error("the part is gone") end },
		["no list of joints"] = { "Part", function() return nil end },
	} do
		local held = new(case[1], { CFrame = CFrame.new(0, 1, 0), Anchored = false, joints = case[2] }, function(_, _, held) return held.CFrame end)
		local ok, other = told(made, held, "CFrame", CFrame.new(0, 9, 0))
		assert(not ok and other:find("did not retain CFrame (wanted", 1, true), `{label}: {other}`)
	end
	local moved = new("Part", { CFrame = CFrame.new(0, 1, 0), Anchored = false, joints = { weld } }, function() return CFrame.new(0, 5, 0) end)
	_, plain = told(made, moved, "CFrame", CFrame.new(0, 9, 0))
	assert(plain:find("did not retain CFrame (wanted", 1, true), plain)
end

-- A scroll position is whatever the canvas leaves of it.
do
	local made = studio()
	local frame = new("ScrollingFrame", { CanvasPosition = 0 }, function() return 40 end)
	equal(told(made, frame, "CanvasPosition", 900), true, "a scroll position past the canvas")
	equal(made.cancelled, 0, "its event is still expected")
end

-- Collision geometry that is still being made is waited for, and a part that
-- never gets it is told.
do
	local made = studio()
	local mesh
	mesh = new("MeshPart", { CollisionFidelity = "Box", Ready = false }, function(name, value, held)
		if name == "CollisionFidelity" and not held.Ready then return "Box" end
		return value
	end)
	made.onWait = function(count)
		if count == 3 then
			mesh.Ready = true
			mesh.CollisionFidelity = "Hull"
		end
	end
	equal(told(made, mesh, "CollisionFidelity", "Hull"), true, "geometry that is there after a moment")
	equal(made.waits, 3, "frames waited for it")
	equal(made.sampled, 1, "the value is taken once it is there")
	made.onWait, made.waits = nil, 0
	equal(told(made, mesh, "CollisionFidelity", "Hull"), true, "geometry that is there already")
	equal(made.waits, 0, "frames waited for what is there")
	local never = new("MeshPart", { CollisionFidelity = "Box" }, function() return "Box" end)
	equal(told(made, never, "CollisionFidelity", "Hull"), false, "geometry that never comes")
	equal(made.waits, 20, "frames of ten seconds")
end

-- A direction of a constraint that is not one in the world goes in through the
-- world, and the constraint is as it was afterwards.
do
	local made = studio()
	local relative = Enum.ActuatorRelativeTo
	local line = new("LineForce", { RelativeTo = relative.Attachment0, LineDirection = Vector3.new(1, 0, 0) }, function(name, value, held)
		if name == "LineDirection" and held.RelativeTo ~= relative.World then return held.LineDirection end
		return value
	end)
	equal(told(made, line, "LineDirection", Vector3.new(0, 1, 0)), true, "a direction beside an attachment")
	equal(line.LineDirection, Vector3.new(0, 1, 0), "the direction")
	equal(line.RelativeTo, relative.Attachment0, "what it is relative to")
	local stuck = new("LineForce", { RelativeTo = relative.Attachment0, LineDirection = 0 }, function(name, value, held)
		return if name == "RelativeTo" then held.RelativeTo else value
	end)
	equal(told(made, stuck, "LineDirection", 1), false, "one that cannot be turned to the world")
	equal(stuck.LineDirection, 0, "its direction stays")
end

-- The colors of a decal are saved under the name of its texture.
do
	local made = studio()
	local decal = new("Decal", { TextureContent = { SourceType = { Name = "Uri" }, Uri = "" } }, function(_, value)
		if type(value) == "string" then error("Content expected, got string") end
		return value
	end)
	equal(told(made, decal, "ColorMapContent", "rbxassetid://7"), true, "a color map")
	equal(decal.TextureContent.Uri, "rbxassetid://7", "the texture it is")
	equal(told(made, decal, "TextureContent", ""), true, "no texture")
	equal(decal.TextureContent.SourceType.Name, "None", "an address of nothing is no content")
	-- What only this session holds goes in by way of a model that carries its address.
	made.write(decal, "TextureContent", "rbxruntime://12", made.ctx)
	equal(made.decal, "Decal", "the model that carries it")
	equal(made.deserialized, "rbxruntime://12", "the address in the model")
	equal(decal.TextureContent.of, "rbxruntime://12", "the content that comes out of it")
end

-- The scale of a model goes through Studio's own call, and what it changes
-- below the model is expected, so that it is not taken for an edit.
do
	local made = studio()
	local arm = new("Part", { Name = "Arm", Size = Vector3.new(1, 2, 3), CFrame = CFrame.new(0, 2, 0) })
	local still = new("Part", { Name = "Still", Size = Vector3.new(1, 1, 1), CFrame = CFrame.new() })
	local model
	model = new("Model", { Scale = 1, below = { arm, still }, ScaleTo = function(self, scale)
		arm.Size *= scale
		arm.CFrame = CFrame.new(arm.CFrame.Position * scale)
		rawget(getmetatable(self), "__index").Scale = scale
	end, PivotTo = function(self, at) rawget(getmetatable(self), "__index").Origin = at end, Origin = CFrame.new(), WorldPivot = CFrame.new() })
	equal(told(made, model, "Scale", 2), true, "a scale")
	equal(arm.Size, Vector3.new(2, 4, 6), "the part below it")
	local names = {}
	for _, entry in made.expected do table.insert(names, `{entry.instance.Name}.{entry.name}`) end
	table.sort(names)
	equal(table.concat(names, " "), "Arm.CFrame Arm.Size Model.Scale", "what is expected to change")
	equal(told(made, model, "Origin", CFrame.new(1, 2, 3)), true, "the place of a model")
	equal(told(made, model, "WorldPivotData", CFrame.new(4, 5, 6)), false, "a pivot's saved name, read under itself")
	equal(model.WorldPivot, CFrame.new(4, 5, 6), "the pivot it sets")
end

-- What a push changes of an instance, counted, and what it could not change,
-- with what Studio holds there instead.
do
	local made = studio()
	made.fresh = { Part = new("Part", { Transparency = 0, Massless = false, Material = "Plastic" }), Broken = new("Broken", { Size = 1 }) }
	made.fresh.Broken.Size = nil
	local part = new("Part", { Name = "Wall", Transparency = 0, Massless = true, Material = "Wood", attributes = { Team = "red", Old = 1 }, tags = { "Lava", "Ice" } }, function(name, value, held)
		if name == "Transparency" then return math.min(value, 1) end
		if name == "Material" then error("lacking capability to write Material") end
		if name == "Massless" and value == 13 then error("no boolean") end
		return value
	end)
	local change = { service = "Workspace", settingsId = "id", pathSegments = { "Workspace", "Wall" }, className = "Part", properties = {} }
	local stats
	local function begin()
		stats = { noops = 0, propertyUpdated = 0, attributeUpdated = 0, protectedWrites = {}, verified = 0, verifyMismatches = {}, unverifiedProperties = {} }
	end
	local function counts(noops, updated, attributes, label)
		equal(`{stats.noops} {stats.propertyUpdated} {stats.attributeUpdated}`, `{noops} {updated} {attributes}`, label)
	end
	local function set(name, value, unreadable) made.apply.property(part, name, value, change, made.ctx, stats, unreadable, "Workspace") end
	local function refused(text, label, call, ...)
		local ok, err = pcall(call, ...)
		assert(not ok and tostring(err):find(text, 1, true), `{label}: {err}`)
	end
	begin()
	set("Massless", false)
	set("Massless", false)
	counts(1, 1, 0, "a value, and the same once more")
	set("Name", "Wall")
	set("Name", "Gate")
	set("ClassName", "Part")
	set("Source", "ignored")
	counts(4, 2, 0, "a name")
	equal(part.Name, "Gate", "its name")
	refused("ClassName changes are not supported", "another class", set, "ClassName", "Seat")
	refused("moves by its path", "a parent", set, "Parent", "x")
	refused("Failed to decode Massless", "a value nobody can read", set, "Massless", "unreadable")
	refused("Failed to write Massless on Workspace.Gate", "a value that Studio cannot take", set, "Massless", 13)
	begin()
	set("Transparency", 7)
	set("Material", "Ice")
	set("Wings", 2)
	set("Massless", true, { Massless = true })
	counts(4, 0, 0, "values that did not go in")
	local rows = stats.protectedWrites
	equal(#rows, 4, "what is told of them")
	assert(rows[1].notKept:find("did not retain Transparency", 1, true), rows[1].notKept)
	equal(rows[1].holds, "<1>", "what stands there")
	equal(`{rows[2].name} {rows[2].notKept} {rows[2].holds} {rows[2].value} {rows[2].deleted}`, "Material nil <Wood> Ice nil", "a value that a script may not set")
	equal(`{rows[3].notKept} {rows[3].holds}`, "Wings is not a property of Part nil", "a value the class does not have")
	equal(`{rows[4].name} {rows[4].service} {table.concat(rows[4].pathSegments, ".")} {rows[4].kind}`, "Massless Workspace Workspace.Wall property", "one that plugins cannot read")
end

-- Back to what a new instance holds.
do
	local made = studio()
	made.fresh = { Part = new("Part", { Transparency = 0, Massless = false, Material = "Plastic", Locked = false }) }
	local part = new("Part", { Transparency = 0.5, Massless = false, Material = "Wood", Locked = true, tags = { "Lava" }, attributes = { Team = "red" } }, function(name, value, held)
		if name == "Material" then error("lacking capability to write Material") end
		return if name == "Locked" then held.Locked else value
	end)
	local change = { service = "Workspace", pathSegments = { "Workspace", "Part" } }
	local stats = { noops = 0, propertyUpdated = 0, attributeUpdated = 0, protectedWrites = {} }
	local function reset(name, unreadable) made.apply.reset(part, name, change, made.ctx, stats, unreadable) end
	reset("Transparency")
	reset("Massless")
	reset("Tags")
	equal(`{part.Transparency} {#part.tags}`, "0 0", "its values")
	equal(`{stats.noops} {stats.propertyUpdated}`, "1 2", "what changed")
	for _, name in { "Parent", "Name", "ClassName", "Source" } do
		local ok, err = pcall(reset, name)
		assert(not ok and tostring(err):find("reset", 1, true), `{name}: {err}`)
	end
	reset("Wings")
	reset("Massless", { Massless = true })
	reset("Material")
	reset("Locked")
	made.fresh.Part = nil
	part = new("Gone", { Transparency = 1 })
	reset("Transparency")
	local told = {}
	for _, row in stats.protectedWrites do table.insert(told, `{row.name} {row.deleted} {row.notKept and string.match(row.notKept, "^%S+ %S+ %S+")} {row.holds}`) end
	equal(table.concat(told, "; "), "Wings true Wings is not nil; Massless true Cannot reset unreadable nil; Material nil nil <Wood>; "
		.. "Locked nil Failed to reset <true>; Transparency true Cannot determine the nil", "what could not be reset")
	equal(stats.propertyUpdated, 2, "what changed in the end")
end

-- Attributes.
do
	local made = studio()
	local part = new("Part", { attributes = { Team = "red", Old = 1, RBX_Kept = 1, Locked = 3 } })
	local change = { service = "Workspace", pathSegments = { "Workspace", "Part" } }
	local stats = { noops = 0, propertyUpdated = 0, attributeUpdated = 0, protectedWrites = {} }
	local function set(name, value) made.apply.attribute(part, name, value, change, made.ctx, stats) end
	set("Team", "red")
	set("Team", "blue")
	set("RBX_Kept", 2)
	made.apply.noAttribute(part, "Old", change, made.ctx, stats)
	made.apply.noAttribute(part, "Old", change, made.ctx, stats)
	equal(`{part.attributes.Team} {part.attributes.Old} {part.attributes.RBX_Kept}`, "blue nil 1", "the attributes")
	equal(`{stats.noops} {stats.attributeUpdated}`, "3 2", "what changed")
	local ok, err = pcall(set, "Team", "unreadable")
	assert(not ok and tostring(err):find("Failed to decode attribute Team", 1, true), err)
	set("Locked", 4)
	made.apply.noAttribute(part, "Locked", change, made.ctx, stats)
	local rows = stats.protectedWrites
	equal(`{#rows} {rows[1].kind} {rows[1].value} {rows[1].holds} {rows[2].deleted}`, "2 attribute 4 <3> true", "one that Studio keeps to itself")
	local clamped = new("Part", { keepAttribute = function() return 5 end })
	part = clamped
	set("Level", 9)
	assert(rows[3].notKept:find("did not retain attribute Level", 1, true), "one that it keeps otherwise")
	equal(rows[3].holds, "<5>", "what stands there")
	equal(made.expected[#made.expected].value, 5, "the value that stands there is expected")
end

-- The look afterwards, whether Studio has what was sent.
do
	local made = studio()
	made.fresh = { Part = new("Part", { Transparency = 0, Locked = false }) }
	local part = new("Part", { Name = "Wall", Transparency = 0, Locked = true, Color = "red", Hidden = 1, tags = { "Lava" }, attributes = { Team = "red", Old = 1 } })
	local function look(change, unreadable)
		local stats = { verified = 0, verifyMismatches = {}, unverifiedProperties = {} }
		change.pathSegments = { "Workspace", "Wall" }
		made.apply.verify(part, change, made.ctx, stats, unreadable, "Workspace")
		table.sort(stats.verifyMismatches)
		local unsure = {}
		for _, row in stats.unverifiedProperties do table.insert(unsure, row.name) end
		return `{stats.verified} [{table.concat(stats.verifyMismatches, "; ")}] [{table.concat(unsure, " ")}]`
	end
	equal(look({ properties = { Name = "Wall", Color = "red", Tags = { "Lava" } }, attributes = { Team = "red" }, deletedAttributes = { "Gone" }, resetProperties = { "Transparency" } }), "6 [] []", "all there")
	equal(look({ properties = { Name = "Gate" } }), "0 [Workspace.Wall.Name] []", "another name")
	equal(look({ properties = { Color = "blue" } }), "0 [Workspace.Wall.Color] []", "another value")
	equal(look({ properties = { Wings = 2 } }), "0 [Workspace.Wall.Wings is not a property] []", "a value the class does not have")
	equal(look({ properties = { Tags = {} } }), "0 [Workspace.Wall.Tags has unexpected tag Lava] []", "a tag too many")
	equal(look({ properties = { Tags = { "Lava", "Ice" } } }), "0 [Workspace.Wall.Tags is missing tag Ice] []", "a tag too few")
	equal(look({ attributes = { Team = "blue" } }), "0 [Workspace.Wall.Team (attribute)] []", "another attribute")
	equal(look({ deletedAttributes = { "Old" } }), "0 [Workspace.Wall.Old (attribute not removed)] []", "an attribute too many")
	equal(look({ resetProperties = { "Locked", "Wings" } }), "0 [Workspace.Wall.Locked] [Wings]", "a value that was not reset")
	equal(look({ properties = { Hidden = 1 } }, { Hidden = true }), "0 [] [Hidden]", "one that plugins cannot read")
	-- A label that scales its text wraps it, whatever it was told.
	for _, scaled in { true, false } do
		part = new("TextLabel", { Name = "Wall", TextScaled = scaled, TextWrapped = scaled, Text = "a" })
		equal(look({ properties = { TextWrapped = not scaled } }), if scaled then "1 [] []" else "0 [Workspace.Wall.TextWrapped] []", `wrapping where TextScaled is {scaled}`)
		equal(look({ properties = { Text = "b" } }), "0 [Workspace.Wall.Text] []", "its text all the same")
	end
end
