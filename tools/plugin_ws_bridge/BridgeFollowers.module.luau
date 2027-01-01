local RbxDomModule = require(script.Parent.RbxDom)
local BridgeFollowers = {}

-- What Studio changes along with a value a push writes: the parts joined to a
-- moved part, for which it raises no event, what a scaled model holds, and
-- another saved value of the same instance, which `beside` names. A push keeps
-- what they held before its writes.
export type Followers = {
	instances: { Instance },
	before: { [Instance]: { [string]: any } },
	beside: { [Instance]: { [string]: boolean } },
}

-- By the name and class of a value, the one that its setter changes too, or
-- that it sets the bounds of.
local BESIDE: { [string]: { [string]: string } } = {
	AcousticSimulationEnabled = { AudioEmitter = "SimulationFidelity", AudioListener = "SimulationFidelity" },
	BinType = { HopperBin = "TextureContent" },
	LimitEnabled = { TorsionSpringConstraint = "LimitsEnabled" },
	LimitsEnabled = { TorsionSpringConstraint = "LimitEnabled" },
	MaxHealth = { Humanoid = "Health" },
	MaxValue = { DoubleConstrainedValue = "Value", IntConstrainedValue = "Value" },
	MeshContent = { SpecialMesh = "MeshType" },
	MeshId = { SpecialMesh = "MeshType" },
	MinValue = { DoubleConstrainedValue = "Value", IntConstrainedValue = "Value" },
	OverlayTextureContent = { CharacterMesh = "OverlayTextureId" },
	OverlayTextureId = { CharacterMesh = "OverlayTextureContent" },
	PressedThreshold = { InputBinding = "ReleasedThreshold" },
	PrimaryAxisOnly = { AlignOrientation = "AlignType" },
	PrimaryTangentAxis = { LinearVelocity = "SecondaryTangentAxis" },
	SimulationFidelity = { AudioEmitter = "AcousticSimulationEnabled", AudioListener = "AcousticSimulationEnabled" },
	Steer = { VehicleSeat = "SteerFloat" },
	SteerFloat = { VehicleSeat = "Steer" },
	TextureContent = { SpecialMesh = "MeshType" },
	TextureId = { SpecialMesh = "MeshType" },
	Throttle = { VehicleSeat = "ThrottleFloat" },
	ThrottleFloat = { VehicleSeat = "Throttle" },
	VRTiltAndRollEnabled = { Camera = "CFrame" },
	VelocityConstraintMode = { LinearVelocity = "ForceLimitMode" },
}

-- Two names of one value: a write to either signals both.
local OTHER_NAME: { [string]: { [string]: string } } = {
	ClockTime = { Lighting = "TimeOfDay" },
	TimeOfDay = { Lighting = "ClockTime" },
}

local PLACE = { "CFrame" }
local JOINT = { "C0", "C1" }
local MOVED = { CFrame = true }
local JOINED = { C0 = true, C1 = true, CFrame0 = true, State = true }
local PIVOTED = { WorldPivot = true }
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
	return { instances = {}, before = {}, beside = {} }
end

-- Whether a value is only another view of what is saved, as the axes of an
-- attachment are. Enabled is saved under other names.
function BridgeFollowers.isView(className: string, name: string): boolean
	local descriptor = RbxDomModule.findCanonicalPropertyDescriptor(className, name)
	local saved = descriptor and descriptor.serialization
	return name ~= "Enabled" and (saved == "DoesNotSerialize" or type(saved) == "table" and saved.Migrate ~= nil)
end

-- The value that a write of `name` can change too, and what it holds now.
function BridgeFollowers.beside(instance: Instance, name: string, read): (string?, any)
	local classes = BESIDE[name]
	local beside = if classes ~= nil then classes[instance.ClassName] else nil
	if beside == nil then
		return nil, nil
	end
	return beside, select(2, read(instance, beside))
end

-- The other name that a write of `name` signals too.
function BridgeFollowers.otherName(instance: Instance, name: string): string?
	local classes = OTHER_NAME[name]
	return if classes ~= nil then classes[instance.ClassName] else nil
end

-- Whether the value `name` goes ahead of those that it can change.
function BridgeFollowers.leads(name: string): boolean
	return BESIDE[name] ~= nil
end

-- Called after a write that could change the value `name` of `instance` too,
-- which was `old`.
function BridgeFollowers.noteBeside(followers: Followers, instance: Instance, name: string, old: any, read)
	if select(2, read(instance, name)) == old then
		return
	end
	local before = followers.before[instance]
	if before == nil then
		before = {}
		followers.before[instance] = before
		table.insert(followers.instances, instance)
	end
	if before[name] == nil then
		before[name] = old
		followers.beside[instance] = followers.beside[instance] or {}
		followers.beside[instance][name] = true
	end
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

-- Names in `followed` what Studio may have changed along with `instance`, of
-- which it says that `names` changed: the parts joined to it, the joints it fits
-- to them, and the pivots of the models they are primary parts of. False where
-- that is not all, or once `followed` would hold more than `limit` parts.
function BridgeFollowers.name(
	followed: { parts: number, named: { [Instance]: { [string]: boolean } } },
	instance: any,
	names: { [string]: boolean },
	limit: number
): boolean
	local named = followed.named
	local leads = { instance }
	if instance:IsA("WeldConstraint") or instance:IsA("JointInstance") then
		leads = { instance.Part0, instance.Part1 }
		if names.Part0 or names.Part1 or leads[1] == nil or leads[2] == nil then
			return false
		end
		named[instance] = JOINED
	elseif instance:IsA("Constraint") or instance:IsA("NoCollisionConstraint") then
		return false
	elseif instance:IsA("Attachment") and instance.Parent:IsA("BasePart") then
		return #instance.Parent:GetConnectedParts() < 2
	elseif not instance:IsA("BasePart") then
		return true
	end
	for _, lead in leads do
		-- One that an earlier part named has all of its own named too.
		local connected = if named[lead] or followed.parts > limit then {} else lead:GetConnectedParts(true)
		followed.parts += #connected
		if followed.parts > limit then
			return false
		end
		table.insert(connected, lead)
		for _, part in connected do
			if named[part] == nil then
				named[part] = MOVED
				for _, joint in part:GetJoints() do
					if joint:IsA("WeldConstraint") or joint:IsA("JointInstance") then
						named[joint] = JOINED
					end
				end
				local above = part.Parent
				while above ~= nil and above ~= game do
					if above:IsA("Model") and above.PrimaryPart == part then
						named[above] = PIVOTED
					end
					above = above.Parent
				end
			end
		end
	end
	return true
end

-- Studio raises no event for a Position written to a part that a Weld or a
-- Motor6D holds, and fits the joints to it. Called ahead of `code`, where that
-- writes one; what it returns then tells `note` of each part moved so.
function BridgeFollowers.watchPositions(code: string): ((note: (Instance, string) -> ()) -> ())?
	if not string.find(code, "Position[\"'%]]*%s*[%+%-%*/]?=[^=]") then
		return nil
	end
	local joints: { any } = workspace:QueryDescendants("JointInstance")
	local before = { C0 = table.create(#joints), C1 = table.create(#joints) }
	for index, joint in joints do
		before.C0[index], before.C1[index] = joint.C0, joint.C1
	end
	return function(note)
		for index, joint in joints do
			for side, part in { C0 = "Part0", C1 = "Part1" } do
				if joint[side] ~= before[side][index] then
					note(joint, side)
					if joint[part] ~= nil then
						note(joint[part], "CFrame")
					end
				end
			end
		end
	end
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
