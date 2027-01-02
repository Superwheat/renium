-- Vehicles, lifts and walls that move as written here, and what BridgeMachines
-- tells of them.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local Vector3, CFrame, Enum = roblox.Vector3, roblox.CFrame, roblox.Enum
local FRAME = 1 / 60
local PARENTS = {
	Part = { "BasePart", "PVInstance" },
	VehicleSeat = { "BasePart", "PVInstance" },
	Model = { "PVInstance" },
}

local Fake = {}
local function new(class, parent, props)
	local instance = setmetatable({ ClassName = class, Name = class, children = {}, Parent = parent }, Fake)
	for key, value in props or {} do
		instance[key] = value
	end
	if parent then
		table.insert(parent.children, instance)
	end
	return instance
end
Fake.__index = function(instance, key)
	local place = rawget(instance, "CFrame")
	if key == "Position" and place then
		return place.Position
	elseif key == "AssemblyRootPart" then
		return if instance.weldedTo then instance.weldedTo.AssemblyRootPart else instance
	elseif key == "WorldPosition" then
		return instance.Parent.CFrame:PointToWorldSpace(instance.at)
	elseif key == "WorldAxis" then
		return instance.Parent.CFrame:VectorToWorldSpace(instance.axis)
	end
	return Fake[key]
end
function Fake:IsA(class)
	return self.ClassName == class
		or table.find(PARENTS[self.ClassName] or {}, class) ~= nil
		or class == "Constraint" and self.isConstraint == true
end
function Fake:QueryDescendants(class)
	local found = {}
	for _, child in self.children do
		if child:IsA(class) then
			table.insert(found, child)
		end
		table.move(child:QueryDescendants(class), 1, 1e4, #found + 1, found)
	end
	return found
end
function Fake:FindFirstChildWhichIsA(class, deep)
	for _, found in self:QueryDescendants(class) do
		if deep or found.Parent == self then
			return found
		end
	end
	return nil
end
function Fake:FindFirstChildOfClass(class)
	return self:QueryDescendants(class)[1]
end
function Fake:FindFirstAncestorWhichIsA()
	return self.Parent
end
function Fake:IsDescendantOf(ancestor)
	local parent = self.Parent
	while parent and parent ~= ancestor do
		parent = parent.Parent
	end
	return parent ~= nil
end
function Fake:CanCollideWith()
	return true
end
function Fake:GetJoints()
	return if self.hungBy then { self.hungBy } else {}
end
function Fake:GetNetworkOwner()
	return self.owner
end

local Workspace, players, role
local function touches(part, other)
	local way, reach = part.Position - other.Position, (part.Size + other.Size) / 2
	return math.abs(way.X) < reach.X and math.abs(way.Y) < reach.Y and math.abs(way.Z) < reach.Z
end
local function overlapping(self, part, _, params)
	part = params or part
	local found = {}
	for _, other in part.FilterDescendantsInstances do
		if touches(self.asked, other) then
			table.insert(found, other)
		end
	end
	return found
end
local function studio(isServer)
	role, players = isServer, {}
	Workspace = new("Workspace", nil, {
		Gravity = 196.2, FallenPartsDestroyHeight = -500,
		GetPartBoundsInBox = function(self, place, size, only)
			self.asked = { Position = place.Position, Size = size }
			return overlapping(self, only)
		end,
		GetPartsInPart = function(self, part, only)
			self.asked = part
			return overlapping(self, only)
		end,
		-- The ground is at height 0, and a ray that asks for one thing alone
		-- meets the top of its parts.
		Raycast = function(_, from, direction, cast)
			local top = if cast.FilterType then nil else 0
			for _, target in if cast.FilterType then cast.FilterDescendantsInstances else {} do
				local parts = target:QueryDescendants("BasePart")
				table.insert(parts, if target:IsA("BasePart") then target else nil)
				for _, part in parts do
					local way = from - part.Position
					if math.abs(way.X) < part.Size.X / 2 and math.abs(way.Z) < part.Size.Z / 2 then
						top = part.Position.Y + part.Size.Y / 2
					end
				end
			end
			return if top and from.Y >= top and from.Y + direction.Y <= top then { Position = Vector3.new(from.X, top, from.Z) } else nil
		end,
	})
	local services = {
		RunService = { IsServer = function() return role end },
		Players = {
			GetPlayers = function() return players end,
			GetPlayerFromCharacter = function(_, model)
				for _, player in players do
					if player.Character == model then return player end
				end
				return nil
			end,
		},
	}
	return luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeMachines.module.luau"), { debugName = "BridgeMachines", environment = {
		game = { GetService = function(_, name) return services[name] end },
		workspace = Workspace, Vector3 = Vector3, Enum = Enum,
		RaycastParams = { new = function() return {} end },
		OverlapParams = { new = function() return {} end },
	} })()
end

local function part(parent, name, position, size, props)
	local made = new("Part", parent, {
		Name = name, CFrame = CFrame.new(position), Size = size, Mass = size.X * size.Y * size.Z * 0.7, Anchored = false, CanCollide = true,
		AssemblyLinearVelocity = Vector3.zero, AssemblyAngularVelocity = Vector3.zero,
	})
	made.AssemblyMass = made.Mass
	for key, value in props or {} do
		made[key] = value
	end
	return made
end
local function joint(class, first, second, props)
	local made = new(class, first, {
		isConstraint = true, Enabled = true,
		Attachment0 = first and new("Attachment", first, { at = Vector3.zero, axis = Vector3.xAxis }),
		Attachment1 = second and new("Attachment", second, { at = first.Position - second.Position, axis = Vector3.xAxis }),
	})
	for key, value in props or {} do
		made[key] = value
	end
	return made
end
local function join(name, at)
	local character = new("Model", Workspace, { Name = name })
	local root = part(character, "HumanoidRootPart", at, Vector3.new(2, 2, 1))
	new("Humanoid", character, { RootPart = root, Health = 100, HipHeight = 2, Jump = false, MoveDirection = Vector3.zero })
	local player = { Name = name, Character = character }
	table.insert(players, player)
	return player, root, character.children[2]
end

-- Runs `place(t)` for each frame: where the body is then. What it moves by is
-- its velocity too, unless that is given or it is anchored.
local function run(watched, body, seconds, place, velocity)
	for frame = 1, math.round(seconds / FRAME) do
		local before = body.CFrame
		body.CFrame = place(frame * FRAME)
		local step = body.Position - before.Position
		if not body.Anchored and step.Magnitude < 20 then
			body.AssemblyLinearVelocity = velocity or step / FRAME
		end
		watched.step(FRAME)
	end
	return table.concat(watched.lines(), "\n")
end
local function has(name, told, wanted, unwanted)
	for _, text in wanted do
		assert(string.find(told, text, 1, true), `{name}: "{text}" is missing in\n{told}`)
	end
	for _, text in unwanted or {} do
		assert(not string.find(told, text, 1, true), `{name}: "{text}" is in\n{told}`)
	end
end

-- A car that accelerates by 25 to 100 studs/s, goes on, brakes by 50 to 40
-- studs/s, drives a circle 120 studs across, and stops.
local function car(isServer)
	local machines = studio(isServer)
	local model = new("Model", Workspace, { Name = "Car" })
	local seat = part(model, "Seat", Vector3.new(0, 3, 0), Vector3.new(4, 1, 8), { ClassName = "VehicleSeat", ThrottleFloat = 0, SteerFloat = 0 })
	return machines, model, seat
end
local machines, model, seat = car(true)
local ann, _, sitting = join("Ann", Vector3.new(0, 5, 0))
seat.Occupant, seat.owner, sitting.SeatPart = sitting, ann, seat
local position, heading, speed = seat.Position, 0, 0
local drive = function(t)
	local target = if t < 1 then 0 elseif t < 9 then 100 elseif t < 20 then 40 else 0
	speed = if speed < target then math.min(speed + 25 * FRAME, target) else math.max(speed - 50 * FRAME, target)
	seat.ThrottleFloat = if target > 0 then 1 else 0
	seat.SteerFloat = if t > 11 and t < 20 then 1 else 0
	heading += seat.SteerFloat * speed / 60 * FRAME
	position += Vector3.new(-math.sin(heading), 0, -math.cos(heading)) * speed * FRAME
	return CFrame.new(position) * CFrame.Angles(0, heading, 0)
end
has("a good car", run(machines.watch(model), seat, 24, drive), {
	"24 s, 1092 studs, top speed 100; from rest to 50 in 2.1 s and to 90 in 3.7 s; from 40 to a stop in 0.8 s and 17 studs",
	"tightest circle 120 studs across at 40 studs/s, goes straight at top speed",
	"Ann sat in it for 23.9 s",
}, { "shook", "leaned", "air", "simulates", "jumped", "stood still", "rested" })

-- The same body pulls to one side, falls from a ramp and bounces while the
-- server owns it, then shakes, is thrown back and lies on its side.
machines, model, seat = car(true)
ann, _, sitting = join("Ann", Vector3.new(0, 5, 0))
seat.Occupant, sitting.SeatPart = sitting, seat
local fall = function(t)
	local x = math.min(t, 8) * 60
	local y = if t < 1 then 23
		elseif t < 1.45 then 23 - 98.1 * (t - 1) ^ 2
		elseif t < 4 then 3 + 1.2 * math.exp(-4 * (t - 1.45)) * math.sin(12 * (t - 1.45))
		elseif t < 7 then 3 + 0.12 * math.sin(40 * t)
		else 3
	return CFrame.new(x - (if t > 7.5 then 40 else 0), y, 1.2 * math.min(t, 8) ^ 2) * CFrame.Angles(if t > 8 then math.rad(90) else 0, 0, 0)
end
has("a bad car", run(machines.watch(model), seat, 10, fall), {
	"came down at 1.4 s with 76.8 studs/s and settled 1 s later", "tipped over at 8 s and 0 studs/s",
	"shook for 3.2 s between 4.5 and 7.7 s, last at 63 studs/s", "jumped 39 studs at 7.5 s, to 411,3,", "the server simulates it while Ann drives",
	"slid sideways by up to 90 degrees", "turns by 5.3 degrees in 2 s at top speed with no steering",
}, { "goes straight", "circle" })

machines, model, seat = car(true)
position, speed = seat.Position, 0
has("a car without brakes", run(machines.watch(model), seat, 6, function(t)
	seat.ThrottleFloat = if t < 3 then 1 else 0
	speed += if t < 3 then 20 * FRAME else -5 * FRAME
	position -= Vector3.zAxis * speed * FRAME
	return CFrame.new(position)
end), { "top speed 59.4; still at 45 studs/s 3 s after the throttle was let go at 58" }, { "to a stop" })

-- On a client a car that somebody else drives moves only every third frame.
machines, model, seat = car(false)
has("a car that stutters", run(machines.watch(model), seat, 4, function(t)
	return CFrame.new(math.floor(t * 20 + 0.01) / 20 * 50, 3, 0)
end, Vector3.xAxis * 50), { "stood still in 67% of the frames while it was moving, so it stutters here" }, { "simulates", "jumped" })
seat.ThrottleFloat = 1
seat.Occupant = select(3, join("Bob", Vector3.new(0, 5, 0)))
has("a car that is stuck", run(machines.watch(model), seat, 4, function()
	return seat.CFrame
end), { "did not move for 3.8 s while Bob held the throttle" }, { "s, 0 studs" })

-- A lift of a shaft and a platform that goes from 5 to 45, and one that a
-- script moves sideways by its CFrame.
machines = studio(true)
model = new("Model", Workspace, { Name = "Lift" })
part(model, "Shaft", Vector3.new(0, 30, 12), Vector3.new(12, 60, 2), { Anchored = true })
local platform = part(model, "Platform", Vector3.new(0, 5, 0), Vector3.new(10, 1, 10))
local _, root = join("Ann", Vector3.new(0, 8.5, 0))
local function up(t)
	return 5 + 40 * math.clamp(if t < 8 then (t - 2) / 4 else (13 - t) / 4, 0, 1)
end
has("a lift", run(machines.watch(model), platform, 15, function(t)
	root.CFrame = CFrame.new(0, up(t) + 3.5, 0)
	return CFrame.new(0, up(t), 0)
end), {
	"15 s between height 5 and 45, at up to 10 studs/s",
	"rested at height 5 for 2 s x2, height 45 for 3 s", "Ann stood on it for 14.9 s, slid 0 studs",
}, { "left behind", "top speed", "network owner" })
machines = studio(true)
model = new("Model", Workspace, { Name = "Ferry" })
part(model, "Dock", Vector3.new(0, 5, 30), Vector3.new(40, 1, 10), { Anchored = true })
platform = part(model, "Deck", Vector3.new(0, 5, 0), Vector3.new(10, 1, 10), { Anchored = true })
join("Ann", Vector3.new(0, 8.5, 0))
has("a ferry moved by its CFrame", run(machines.watch(model), platform, 6, function(t)
	return CFrame.new(10 * math.clamp(t - 1, 0, 3), 5, 0)
end), {
	"6 s, 29 studs, top speed 10", "rested at 0,5,0 for 1.1 s, 30,5,0 for 1.8 s", "and was left behind at 1.5 s: Deck is anchored and moved by CFrame, which carries nobody along",
})

-- A door on a post that opens by 90 degrees, a fan, and a limp body that only
-- sinks.
machines = studio(true)
model = new("Model", Workspace, { Name = "Gate" })
local post = part(model, "Post", Vector3.new(0, 5, 0), Vector3.new(1, 10, 1), { Anchored = true })
local door = part(model, "Door", Vector3.new(4, 5, 0), Vector3.new(6, 9, 1))
door.hungBy = joint("HingeConstraint", post, door)
has("a door", run(machines.watch(model), door, 3, function(t)
	return CFrame.Angles(0, math.rad(180 * math.clamp(t - 1, 0, 0.5)), 0) * CFrame.new(4, 5, 0)
end), {
	"3 s, 6 studs, top speed 12.6\n", "turned by 90 degrees in all, at up to 180 degrees/s",
	"rested at 4,5,0 for 0.9 s, 0,5,-4 turned by 90 degrees for 1.5 s",
}, { "circle", "from rest" })
local fan = part(Workspace, "Fan", Vector3.new(0, 20, 0), Vector3.new(8, 1, 1), { Anchored = true })
has("a fan", run(machines.watch(fan), fan, 2, function(t)
	return CFrame.new(0, 20, 0) * CFrame.Angles(0, t, 0)
end), { "2 s, turned by 113 degrees in all, at up to 57 degrees/s" }, { "moved", "studs" })
_, root = join("Zoe", Vector3.new(0, 4, 0))
for _, anchored in { false, true } do
	root.Anchored = anchored
	local told = run(machines.watch(root.Parent), root, 2, function() return CFrame.new(0, 4, 0) end)
	assert(told == if anchored then "did not move in 2 s: HumanoidRootPart is anchored" else "", `a body that lies still: {told}`)
end
_, root = join("Bob", Vector3.new(0, 4, 0))
has("a body that sinks", run(machines.watch(root.Parent), root, 2, function(t)
	return CFrame.new(0, 4 - math.min(t, 1) * 2, 0)
end), { "2 s, moved by up to 2 studs" }, { "did not move", "turned" })

-- A wall whose welds, and the hinge of its door, go after a second.
machines = studio(true)
model = new("Model", Workspace, { Name = "Wall" })
local bricks = {}
for index = 1, 12 do
	bricks[index] = part(model, "Brick", Vector3.new(4 * index, 2, 0), Vector3.new(4, 4, 2), { weldedTo = bricks[1] })
end
bricks[2].weldedTo = nil
local hinge = joint("HingeConstraint", bricks[1], bricks[2])
has("a wall that breaks", run(machines.watch(model), bricks[12], 5, function(t)
	for _, brick in bricks do
		brick.weldedTo = if t < 1 and brick ~= bricks[1] and brick ~= bricks[2] then bricks[1] else nil
		brick.AssemblyLinearVelocity = if t > 1 and t < 3 then Vector3.yAxis * -5 else Vector3.zero
	end
	hinge.Enabled = t < 1
	return bricks[12].CFrame
end), { "broke from 1 into 12 pieces by 1.1 s, all at rest at 3 s" }, { "did not move" })

-- What is wrong with joints before anything runs.
machines = studio(false)
local function told(target)
	local lines = {}
	machines.faults(target, function(_, element, text, other)
		table.insert(lines, `{element.Name} {string.gsub(text, "%%s", function() return other.Name end)}`)
	end)
	return table.concat(lines, "; ")
end
for _, case in {
	{ "a joint with one attachment", "HingeConstraint", { Attachment1 = false }, "HingeConstraint has no Attachment1, so it does nothing" },
	{ "a joint that is off", "HingeConstraint", { Attachment1 = false, Enabled = false }, "" },
	{ "a good hinge", "HingeConstraint", {}, "" },
	{ "a spring without stiffness", "SpringConstraint", { Stiffness = 0 }, "SpringConstraint has Stiffness 0, so it carries nothing" },
	{ "points apart", "BallSocketConstraint", {}, "BallSocketConstraint joins two points that are 2 studs apart, so its parts jump together when the game runs", { at = Vector3.zero } },
	{ "an axis that differs", "HingeConstraint", {}, "HingeConstraint turns Wheel by 90 degrees when the game runs: the Axis of its two attachments differs", { axis = Vector3.yAxis } },
	{ "a cylinder with the wheel along its rotation axis", "CylindricalConstraint", { WorldRotationAxis = -Vector3.xAxis, ActuatorType = { Name = "None" } }, "" },
	{ "a wheel in the body", "HingeConstraint", {}, "Wheel is inside Body and both collide, so it rubs or sticks; add a NoCollisionConstraint", {}, { Size = Vector3.new(2, 2, 2) } },
	{ "a force on a held part", "VectorForce", { Attachment1 = false }, "VectorForce moves nothing: Body is anchored", {}, {}, { Anchored = true } },
	{ "a rope of a scenery", "RopeConstraint", { Visible = true }, "", {}, { Anchored = true }, { Anchored = true } },
	{ "a rope nobody sees", "RopeConstraint", {}, "RopeConstraint moves nothing: Body is anchored", {}, { Anchored = true }, { Anchored = true } },
	{ "a servo that is too weak", "PrismaticConstraint", { ActuatorType = { Name = "Servo" }, ServoMaxForce = 200 }, "PrismaticConstraint cannot lift Wheel, which weighs 1373: its ServoMaxForce is 200; each player on it adds about 2600", { axis = Vector3.yAxis }, { AssemblyMass = 7 }, { Anchored = true }, Vector3.yAxis },
	{ "a servo that is strong enough", "PrismaticConstraint", { ActuatorType = { Name = "Servo" }, ServoMaxForce = 20000 }, "", { axis = Vector3.yAxis }, { AssemblyMass = 7 }, { Anchored = true }, Vector3.yAxis },
} do
	local thing = new("Model", Workspace, { Name = "Thing" })
	local body = part(thing, "Body", Vector3.new(0, 10, 0), Vector3.new(4, 1, 4), case[7])
	local wheel = part(thing, "Wheel", Vector3.new(0, 8, 0), Vector3.new(1, 1, 1), case[6])
	wheel.CFrame = if case[1] == "a wheel in the body" then CFrame.new(0, 9.5, 0) else wheel.CFrame
	local made = joint(case[2], body, wheel, {})
	for key, value in case[5] or {} do
		made.Attachment1[key] = value
	end
	made.Attachment0.axis = case[8] or made.Attachment0.axis
	for key, value in case[3] do
		made[key] = value or nil
	end
	assert(told(thing) == case[4], `{case[1]}:\n  told  {told(thing)}\n  meant {case[4]}`)
end
local _, torso = join("Cleo", Vector3.new(30, 3, 0))
local hand = part(torso.Parent, "Hand", Vector3.new(32, 3, 0), Vector3.one, { weldedTo = torso })
joint("BallSocketConstraint", hand, torso)
assert(told(hand) == "", `a hand, held by a motor as its whole character is: {told(hand)}`)
local _, wreck, wreckSeat = car(false)
machines = studio(false)
wreck.Parent = Workspace
part(wreck, "Bumper", Vector3.new(0, 3, 6), Vector3.new(4, 1, 1))
assert(told(wreck) == "Bumper is joined to nothing and falls off when the game runs", told(wreck))
wreckSeat.Anchored = true
assert(told(wreck) == "Seat is anchored, so Car stands still until a script unanchors it", told(wreck))

-- A test of it begins with the same faults, the worst first.
machines = studio(true)
local cart = new("Model", Workspace, { Name = "Cart" })
local body = part(cart, "Body", Vector3.new(0, 10, 0), Vector3.new(4, 1, 4))
local wheel = part(cart, "Wheel", Vector3.new(0, 9.5, 0), Vector3.new(2, 2, 2))
joint("SpringConstraint", body, wheel, { Stiffness = 0 })
joint("HingeConstraint", body, wheel)
local begun = run(machines.watch(cart), body, 1, function() return body.CFrame end)
assert(string.find(begun, "^Wheel is inside Body and both collide[^\n]+\nSpringConstraint has Stiffness 0"), begun)
