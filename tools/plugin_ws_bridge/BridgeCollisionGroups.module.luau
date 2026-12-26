local CoreGui = game:GetService("CoreGui")
local EncodingService = game:GetService("EncodingService")
local PhysicsService = game:GetService("PhysicsService")
local CollisionGroups = {}

local world, part = Instance.new("WorldModel"), Instance.new("Part")
part.Parent = world

function CollisionGroups.decode(data: string): { any }
	assert(type(data) == "string" and #data >= 2, "Invalid collision group data")
	local version, count, cursor = string.unpack("<BB", data)
	assert(version == 1 and count >= 1 and count <= 32, "Unsupported collision group data layout")
	local groups, names, ids = {}, {}, {}
	for _ = 1, count do
		local id, maskType, mask, name
		id, maskType, mask, name, cursor = string.unpack("<BBi4s1", data, cursor)
		assert(maskType == 4 and id < 32 and #name > 0 and not names[name] and not ids[id], "Invalid collision group entry")
		names[name], ids[id] = true, name
		groups[#groups + 1] = { id = id, name = name, mask = mask }
	end
	assert(cursor == #data + 1 and ids[0] == "Default", "Invalid collision group data")
	table.sort(groups, function(a, b)
		return a.id < b.id
	end)
	for _, group in ipairs(groups) do
		for _, other in ipairs(groups) do
			assert((bit32.band(group.mask, bit32.lshift(1, other.id)) ~= 0)
				== (bit32.band(other.mask, bit32.lshift(1, group.id)) ~= 0), "Asymmetric collision group masks")
		end
	end
	return groups
end

-- The groups with their numbers, in the order of those.
local function numbered(): { any }
	-- GetCollisionGroups tells the numbers too, but prints a warning. A part has
	-- the number of its group in a world that shares them.
	local groups = PhysicsService:GetRegisteredCollisionGroups()
	if #groups > 1 then
		world.UseWorkspaceCollisionGroups = true
		world.Parent = CoreGui
	end
	for _, group in ipairs(groups) do
		part.CollisionGroup = group.name
		group.id = part.CollisionGroupId
	end
	world.Parent = nil
	table.sort(groups, function(a, b)
		return a.id < b.id
	end)
	for index = 2, #groups do
		assert(groups[index].id > groups[index - 1].id, "Studio did not tell the numbers of the collision groups")
	end
	return groups
end

function CollisionGroups.read(): string
	local groups = numbered()
	local parts = { string.pack("<BB", 1, #groups) }
	for _, group in ipairs(groups) do
		parts[#parts + 1] = string.pack("<BBi4s1", group.id, 4, group.mask, group.name)
	end
	return table.concat(parts)
end

-- The value a project file holds of that.
function CollisionGroups.encode(data: string): any
	return {
		_type = "BinaryString",
		base64 = buffer.tostring(EncodingService:Base64Encode(buffer.fromstring(data))),
	}
end

-- Whether the groups are others than when this was last asked. Studio tells
-- nobody that they changed.
local last: string? = nil
function CollisionGroups.haveChanged(): boolean
	local parts = {}
	for index, group in ipairs(PhysicsService:GetRegisteredCollisionGroups()) do
		parts[index] = `{group.mask} {group.name}`
	end
	local before = last
	last = table.concat(parts, "\0")
	return before ~= nil and before ~= last
end

function CollisionGroups.write(data: string)
	local groups = CollisionGroups.decode(data)
	local desired, kept = {}, {}
	for _, group in ipairs(groups) do
		desired[group.id] = group.name
	end
	for _, group in ipairs(numbered()) do
		if desired[group.id] == group.name then
			kept[group.id] = true
		else
			PhysicsService:UnregisterCollisionGroup(group.name)
		end
	end
	-- A group gets the lowest free number, so the ones that stay free are taken
	-- for as long as this registers.
	local taken = {}
	for id = 1, groups[#groups].id do
		if not kept[id] then
			local name = desired[id] or `Renium keeps {id} free`
			PhysicsService:RegisterCollisionGroup(name)
			if desired[id] == nil then
				taken[#taken + 1] = name
			end
		end
	end
	for _, name in ipairs(taken) do
		PhysicsService:UnregisterCollisionGroup(name)
	end
	for index, group in ipairs(groups) do
		for otherIndex = index, #groups do
			local other = groups[otherIndex]
			local collidable = bit32.band(group.mask, bit32.lshift(1, other.id)) ~= 0
			if PhysicsService:CollisionGroupsAreCollidable(group.name, other.name) ~= collidable then
				PhysicsService:CollisionGroupSetCollidable(group.name, other.name, collidable)
			end
		end
	end
end

-- Studio takes any name, but parts in a group the place has not registered
-- collide as Default, so a push says which ones it wrote.
function CollisionGroups.noteWrite(stats, name: string)
	if PhysicsService:IsCollisionGroupRegistered(name) then
		return
	end
	local counts = stats.unregisteredCollisionGroups
	if counts == nil then
		counts = {}
		stats.unregisteredCollisionGroups = counts
		local registered = {}
		for _, group in ipairs(PhysicsService:GetRegisteredCollisionGroups()) do
			table.insert(registered, group.name)
		end
		stats.registeredCollisionGroups = registered
	end
	counts[name] = (counts[name] or 0) + 1
end

return CollisionGroups
