local RbxDomModule = require(script.Parent.RbxDom)
local BridgeFollowers = {}

-- What Studio changes along with a value a push writes: the parts joined to a
-- moved part, for which it raises no event, and what a scaled model holds. A
-- push keeps what they held before its writes.
export type Followers = { instances: { Instance }, before: { [Instance]: { [string]: any } } }

local PLACE = { "CFrame" }
local JOINT = { "C0", "C1" }
local JOINT_WRITES = { C0 = true, C1 = true, Part0 = true, Part1 = true, Enabled = true }
local SCALED_TYPES = {
	number = true,
	Vector2 = true,
	Vector3 = true,
	CFrame = true,
	UDim = true,
	UDim2 = true,
	NumberRange = true,
	NumberSequence = true,
}

function BridgeFollowers.new(): Followers
	return { instances = {}, before = {} }
end

function BridgeFollowers.mayLead(name: string): boolean
	return name == "CFrame" or name == "Scale" or JOINT_WRITES[name] == true
end

local function watch(followers: Followers, instance: Instance, names: { string }, read)
	local before = followers.before[instance]
	if before == nil then
		before = {}
		followers.before[instance] = before
		table.insert(followers.instances, instance)
	end
	for _, name in ipairs(names) do
		if before[name] == nil then
			local okRead, value = read(instance, name)
			if okRead and SCALED_TYPES[typeof(value)] then
				before[name] = value
			end
		end
	end
end

local function readField(instance: any, name: string): (boolean, any)
	return true, instance[name]
end

local function watchAssembly(followers: Followers, part: BasePart): { BasePart }
	local connected = part:GetConnectedParts(true)
	if #connected > 1 then
		for _, other in ipairs(connected) do
			watch(followers, other, PLACE, readField)
		end
	end
	return connected :: { BasePart }
end

local function hasMoved(followers: Followers, part: BasePart): boolean
	local before = followers.before[part]
	return before ~= nil and before.CFrame ~= nil and before.CFrame ~= part.CFrame
end

-- Called ahead of a write. True for a part whose assembly this push already
-- moved: writing its CFrame would move the others again, `place` does not.
function BridgeFollowers.beforeWrite(
	followers: Followers,
	instance: any,
	name: string,
	value: any,
	read,
	scaledNames: (string) -> { { any } }
): boolean
	if name == "CFrame" then
		if not instance:IsA("BasePart") then
			return false
		end
		for _, part in ipairs(watchAssembly(followers, instance)) do
			if hasMoved(followers, part) then
				for _, joint in ipairs(instance:GetJoints()) do
					if joint:IsA("JointInstance") then
						watch(followers, joint, JOINT, readField)
					end
				end
				return true
			end
		end
	elseif name == "Scale" then
		if not instance:IsA("Model") then
			return false
		end
		local namesByClass, assembled = {}, {}
		for _, descendant in ipairs(instance:GetDescendants()) do
			local names = namesByClass[descendant.ClassName]
			if names == nil then
				-- A Model saves its pivot under another name.
				names = if descendant:IsA("Model") then { "WorldPivot" } else {}
				for _, entry in ipairs(scaledNames(descendant.ClassName)) do
					local descriptor = RbxDomModule.findCanonicalPropertyDescriptor(descendant.ClassName, entry[1])
					if descriptor ~= nil and descriptor.serialization ~= "DoesNotSerialize" then
						table.insert(names, entry[1])
					end
				end
				namesByClass[descendant.ClassName] = names
			end
			watch(followers, descendant, names, read)
			if descendant:IsA("BasePart") and not assembled[descendant] then
				for _, part in ipairs(watchAssembly(followers, descendant)) do
					assembled[part] = true
				end
			end
		end
	elseif JOINT_WRITES[name] and instance:IsA("JointInstance") then
		for _, part in { instance.Part0, instance.Part1, value } do
			if typeof(part) == "Instance" and part:IsA("BasePart") then
				watchAssembly(followers, part)
			end
		end
	end
	return false
end

-- Tells the tracker that what `model` holds changed with its scale.
function BridgeFollowers.expectScaled(followers: Followers, model: Instance, read, expect)
	for _, descendant in ipairs(model:GetDescendants()) do
		for name, old in pairs(followers.before[descendant] or {}) do
			local okRead, current = read(descendant, name)
			if okRead and current ~= old then
				expect(descendant, name, current)
			end
		end
	end
end

-- Moves one part and leaves the parts joined to it where they are; Studio fits
-- the joint to the new places. Orientation loses its precision near a quarter
-- turn about X and Rotation near one about Y, never both.
function BridgeFollowers.place(part: any, target: CFrame)
	local current = part.CFrame
	if current.Rotation ~= target.Rotation then
		local _, _, _, _, _, _, _, _, r12 = target:GetComponents()
		if math.abs(r12) < 0.8 then
			local x, y, z = target:ToOrientation()
			part.Orientation = Vector3.new(math.deg(x), math.deg(y), math.deg(z))
		else
			local x, y, z = target:ToEulerAnglesXYZ()
			part.Rotation = Vector3.new(math.deg(x), math.deg(y), math.deg(z))
		end
	end
	part.Position = target.Position
end

-- The watched instances from `first` on that hold other values now, at most
-- `limit` of them, and where the next page starts.
function BridgeFollowers.changed(followers: Followers, first: number, limit: number, read, same): ({ any }, number?)
	local rows = {}
	for index = first, #followers.instances do
		if #rows == limit then
			return rows, index
		end
		local instance = followers.instances[index]
		local before, after = {}, {}
		for name, old in pairs(followers.before[instance]) do
			local okRead, current = read(instance, name)
			if okRead and not same(instance, name, current, old) then
				before[name], after[name] = old, current
			end
		end
		if next(after) ~= nil then
			table.insert(rows, { instance = instance, before = before, after = after })
		end
	end
	return rows, nil
end

return BridgeFollowers
