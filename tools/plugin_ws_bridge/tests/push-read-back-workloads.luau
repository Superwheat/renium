-- What a push says of the values Studio did not take, and the ones it does not
-- blame Studio for.
local base = require("./transaction-recovery-harness")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")
local NAMES = {
	"applyTags", "verifyChangedProperty", "changedPropertyNames", "writePropertyForSync", "propertyValuesEqual",
	"describeUnresolvedPrevious", "deleteAttribute", "applyChangedAttribute", "verifySourceWrite",
}
local h = base.harness(function(source)
	local inside = {}
	for _, name in NAMES do
		assert(source:find(`local function {name}(`, 1, true), name)
		inside[#inside + 1] = `{name} = {name}`
	end
	return (source:gsub("return BridgeEditorSync%s*$", function()
		return `BridgeEditorSync.inside = \{ {table.concat(inside, ", ")} \}\nreturn BridgeEditorSync\n`
	end))
end)
local push = h.modules.BridgeEditorSync.inside
local ctx = setmetatable({
	expectTagChange = function() return {} end, expectAttributeEvent = function() return {} end,
	expectPropertyEvent = function() return {} end, cancelExpectedEvent = function() end,
	followers = nil,
}, { __index = h.ctx })
local function part(name, extra)
	local node = base.outsideNode(h, name, h.realGame, "Part")
	for key, value in extra or {} do node[key] = value end
	return node
end
local function verified(node, name, value)
	local stats = { verified = 0, verifyMismatches = {} }
	push.verifyChangedProperty(node, name, value, { pathSegments = { "Workspace", node.Name } }, ctx, stats, nil, "Workspace")
	return stats.verified, stats.verifyMismatches[1]
end

-- Tags are written and read back through the tags of the instance.
local door = part("Door", { tags = { "Old", "Kept" } })
local stats = { propertyUpdated = 0, noops = 0 }
push.applyTags(door, { "Kept", "New" }, stats, ctx)
table.sort(door.tags)
assert(table.concat(door.tags, ",") == "Kept,New" and stats.propertyUpdated == 1)
push.applyTags(door, { "New", "Kept" }, stats, ctx)
assert(stats.noops == 1 and stats.propertyUpdated == 1)
assert(verified(door, "Tags", { "New", "Kept" }) == 1)
assert(select(2, verified(door, "Tags", { "New" })) == "Workspace.Door.Tags has unexpected tag Kept")
assert(select(2, verified(door, "Tags", { "New", "Kept", "Third" })) == "Workspace.Door.Tags is missing tag Third")

-- Studio keeps the color of a part in bytes, which it cuts off; the files mean
-- the nearest ones, worked out in Float32.
local wanted = roblox.Color3.new(0.3, 0.7, 1)
local held = roblox.Color3.fromRGB(77, 179, 255)
local painted, lamp = part("Painted"), part("Lamp")
function painted:IsA(class) return class == "Part" or class == "BasePart" end
assert(push.propertyValuesEqual(painted, "Color", held, wanted))
for _, cut in { roblox.Color3.fromRGB(76, 179, 255), roblox.Color3.fromRGB(77, 178, 255), roblox.Color3.fromRGB(77, 179, 254) } do
	assert(not push.propertyValuesEqual(painted, "Color", cut, wanted))
end
assert(not push.propertyValuesEqual(lamp, "Color", held, wanted), "Only a part keeps bytes")
assert(push.writePropertyForSync(painted, "Color", wanted, ctx) and painted.Color == held, tostring(painted.Color))
assert(push.writePropertyForSync(painted, "Color", roblox.Color3.new(2, -1, 0), ctx) and painted.Color == roblox.Color3.new(1, 0, 0))
assert(push.writePropertyForSync(lamp, "Color", wanted, ctx) and lamp.Color == wanted)

-- Scaled text wraps, whatever the files say of it.
local label = base.outsideNode(h, "Label", h.realGame, "TextLabel")
label.TextScaled, label.TextWrapped = true, true
assert(verified(label, "TextWrapped", false) == 1)
local function order(properties, forVerification)
	return table.concat(push.changedPropertyNames(properties, forVerification), ",")
end
assert(order({ TextScaled = true, TextWrapped = false }) == "TextScaled")
assert(order({ TextScaled = true, TextWrapped = false }, true) == "TextWrapped,TextScaled")
assert(order({ TextScaled = false, TextWrapped = false }) == "TextWrapped,TextScaled")
-- A part that is anchored first stays where the push puts it.
local placed = order({ CFrame = 1, Anchored = true, MeshId = "a", MeshSize = 2 })
assert(placed:find("MeshId,MeshSize,Anchored", 1, true), placed)
assert(placed:find("Anchored", 1, true) < placed:find("CFrame", 1, true), placed)

-- A part that a joint holds stays where it is, and the refusal names the joint.
local there, here = roblox.CFrame.new(1, 2, 3), roblox.CFrame.new(0, 5, 0)
for _, class in { "Motor6D", "WeldConstraint" } do
	local joint = base.outsideNode(h, "Hinge", h.realGame, class)
	function joint:IsA(name) return name == (if class == "Motor6D" then "JointInstance" else class) end
	local stuck = base.outsideNode(h, "Stuck", h.realGame, "Part")
	stuck.Anchored = false
	function stuck:IsA(name) return name == "Part" or name == "BasePart" end
	function stuck:GetJoints() return { joint } end
	local node = setmetatable({}, {
		__index = function(_, key) return if key == "CFrame" then here else stuck[key] end,
		__newindex = function() end,
	})
	local took, why = push.writePropertyForSync(node, "CFrame", there, ctx)
	assert(not took and why:find("the part is held by Hinge, so move the assembly root", 1, true), tostring(why))
end

-- Why what the push is about was not found in Studio.
local claimed = part("Claimed")
local entry = { previousPathSegments = { "Workspace", "Claimed" }, className = "Model" }
h.r.setResolver(function() return claimed end)
assert(push.describeUnresolvedPrevious(entry, { [claimed] = "Workspace/Other" })
	== "Claimed is already claimed by entry Workspace/Other")
assert(push.describeUnresolvedPrevious(entry, {}) == "Claimed is a Part, not Model")
entry.previousClassName = "Folder"
assert(push.describeUnresolvedPrevious(entry, {}) == "Claimed is a Part, not Model or Folder")
h.r.setResolver(function() return nil end)
assert(push.describeUnresolvedPrevious(entry, {}) == "no instance at the previous path")
entry.previousSettingsId = "editor:5"
assert(push.describeUnresolvedPrevious(entry, {})
	== "no instance at the previous path and identity editor:5 is not in Studio")

-- Attributes: a new one, one that is the same, one that goes.
local change = { pathSegments = { "Workspace", "Door" } }
local counted = { attributeUpdated = 0, noops = 0 }
push.applyChangedAttribute(door, "Owner", "Ada", change, ctx, counted)
push.applyChangedAttribute(door, "Owner", "Ada", change, ctx, counted)
assert(door.attributes.Owner == "Ada" and counted.attributeUpdated == 1 and counted.noops == 1)
push.deleteAttribute(door, "Owner", change, ctx, counted)
push.deleteAttribute(door, "Owner", change, ctx, counted)
assert(door.attributes.Owner == nil and counted.attributeUpdated == 2 and counted.noops == 2)
print("Push read-back: tags, part colors, scaled text, held parts, unresolved instances and attributes.")

-- The engine's measures of a mesh are written by path, and Studio may order
-- parts of one name otherwise than the files: the path is the live one.
do
	local text = require("@lune/fs").readFile("tools/plugin_ws_bridge/BridgeEditorSync.module.luau"):gsub("\r\n", "\n")
	local first = assert(text:find('\tif instance:IsA("MeshPart") and isMeshGeometryProperty(propertyName) then', 1, true))
	local after = assert(text:find('\tif type(unreadableNames) == "table"', first, true))
	local function mesh(name) return { Name = name, ClassName = "MeshPart", IsA = function(_, class) return class == "MeshPart" end } end
	local wanted, other, loose = mesh("Rock"), mesh("Rock"), mesh("Loose")
	local live = { ["Workspace/Rock#1"] = other, ["Workspace/Rock#2"] = wanted }
	local function at(segments, ordinals) return live[`{table.concat(segments, "/")}#{ordinals[#ordinals]}`] end
	local refused = {}
	local write = luau.load("return function(instance, propertyName, rawValue, change, ctx, stats)\n"
		.. text:sub(first, after - 1) .. "\nend", { environment = {
			isMeshGeometryProperty = function(name) return name == "UnscaledVolume" end,
			resolvePathSegments = function(segments, _, ordinals) return at(segments, ordinals) end,
			BridgeIdentity = { getRefPathParts = function(instance)
				if instance == wanted then return { "Workspace", "Rock" }, { 1, 2 } end
				return nil, nil
			end },
			recordProtectedWrite = function(_, _, _, name) table.insert(refused, name) end,
			markLiveMutation = function() end,
		} })()
	local function sent(instance, transaction, name)
		local stats = { propertyUpdated = 0, noops = 0 }
		local session = { createdInstances = {}, nativePropertiesAvailable = true }
		for key, value in transaction or {} do session[key] = value end
		write(instance, name or "UnscaledVolume", 4.5, { pathSegments = { "Workspace", instance.Name }, pathOrdinals = { 1, 1 } },
			{ editorTransaction = session }, stats)
		return stats.nativeGeometryWrites and stats.nativeGeometryWrites[1], stats
	end
	local written = assert(sent(wanted))
	assert(written.pathOrdinals[2] == 2 and written.name == "UnscaledVolume" and written.value == 4.5, "The part the store means, where Studio has it")
	assert(assert(sent(other)).pathOrdinals[2] == 1)
	local gone, why = pcall(sent, loose)
	assert(not gone and string.find(why, "Mesh geometry target is not addressable", 1, true), why)
	local _, stats = sent(wanted, { createdInstances = { [wanted] = "loaded" } })
	assert(stats.noops == 1 and stats.nativeGeometryWrites == nil, "A mesh Studio just loaded has its measures")
	_, stats = sent(wanted, { nativePropertiesAvailable = false })
	assert(stats.nativeGeometryWrites == nil and refused[1] == "UnscaledVolume", "Without native writes the field is told as one the plugin cannot set")
end
