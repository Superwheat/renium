local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local Vector3, Enum = roblox.Vector3, roblox.Enum
local CFrame = {
	new = roblox.CFrame.new,
	Angles = roblox.CFrame.Angles,
	lookAlong = function(position, way)
		return roblox.CFrame.lookAt(position, position + way)
	end,
}
local FRAME = 1 / 60
local HIPS, STAND, TOP = 1.967, 2.967, 5.2

local clock = 0
local world
local Fake = {}
Fake.__index = Fake

local function new(class, parent, props)
	local instance = setmetatable({ ClassName = class, Name = class, children = {} }, Fake)
	for key, value in props or {} do
		instance[key] = value
	end
	instance.Parent = parent
	if parent then
		table.insert(parent.children, instance)
	end
	return instance
end
function Fake:IsA(class)
	local isPart = self.ClassName == "Part" or self.ClassName == "SpawnLocation"
	return self.ClassName == class or class == "BasePart" and isPart or class == "PVInstance" and (isPart or self.ClassName == "Model")
end
function Fake:GetChildren()
	return table.clone(self.children)
end
function Fake:GetDescendants()
	local found = {}
	for _, child in self.children do
		table.insert(found, child)
		for _, descendant in child:GetDescendants() do
			table.insert(found, descendant)
		end
	end
	return found
end
function Fake:FindFirstChild(name)
	for _, child in self.children do
		if child.Name == name then
			return child
		end
	end
	return nil
end
function Fake:FindFirstChildOfClass(class)
	for _, child in self.children do
		if child.ClassName == class then
			return child
		end
	end
	return nil
end
function Fake:FindFirstChildWhichIsA(class, recursive)
	for _, child in if recursive then self:GetDescendants() else self.children do
		if child:IsA(class) then
			return child
		end
	end
	return nil
end
function Fake:FindFirstAncestorWhichIsA(class)
	local parent = self.Parent
	while parent and not parent:IsA(class) do
		parent = parent.Parent
	end
	return parent
end
function Fake:QueryDescendants(selector)
	local found, class = {}, string.match(selector, "^%a+")
	for _, instance in self:GetDescendants() do
		if instance:IsA(class) then
			table.insert(found, instance)
		end
	end
	return found
end
function Fake:GetTags()
	return self.tags or {}
end
function Fake:IsDescendantOf(ancestor)
	local parent = self.Parent
	while parent and parent ~= ancestor do
		parent = parent.Parent
	end
	return parent == ancestor
end
function Fake:GetFullName()
	return if self.Parent then `{self.Parent:GetFullName()}.{self.Name}` else self.Name
end
function Fake:GetBoundingBox()
	local low, high = Vector3.one * math.huge, Vector3.one * -math.huge
	for _, part in self:QueryDescendants("BasePart") do
		low, high = low:Min(part.CFrame.Position - part.Size / 2), high:Max(part.CFrame.Position + part.Size / 2)
	end
	return CFrame.new((low + high) / 2), high - low
end
function Fake:GetPivot()
	return if self.ClassName == "Model" then (self:GetBoundingBox()) else self.CFrame
end
function Fake:Destroy()
	table.remove(self.Parent.children, table.find(self.Parent.children, self))
	self.Parent = nil
end

local Workspace = new("Workspace", nil, { Gravity = 196.2 })
local camera = { CameraType = Enum.CameraType.Custom }
Workspace.CurrentCamera = camera
local joined = {}
Workspace.DescendantAdded = {
	Connect = function(_, call)
		joined[call] = true
		return { Disconnect = function() joined[call] = nil end }
	end,
}

local function boundsOf(part)
	local position, size = part.CFrame.Position, part.Size / 2
	return { position.X, position.Y, position.Z, size.X, size.Y, size.Z }
end

-- People are in the way of whoever walks, and of a cast unless it leaves them
-- `out`.
local function sweep(center, size, offset, out)
	local fromX, fromY, fromZ = center.X, center.Y, center.Z
	local alongX, alongY, alongZ = offset.X, offset.Y, offset.Z
	local halfX, halfY, halfZ = size.X / 2 - 1e-6, size.Y / 2 - 1e-6, size.Z / 2 - 1e-6
	local nearest, hit = 1, nil
	local enter, leave
	local function clip(from, along, reach)
		if math.abs(along) < 1e-9 then
			if math.abs(from) >= reach then
				enter = math.huge
			end
		else
			local first, second = (-reach - from) / along, (reach - from) / along
			enter, leave = math.max(enter, math.min(first, second)), math.min(leave, math.max(first, second))
		end
	end
	local middleX, middleZ = fromX + alongX / 2, fromZ + alongZ / 2
	local reachX, reachZ = halfX + math.abs(alongX) / 2, halfZ + math.abs(alongZ) / 2
	local function meet(part, bounds)
		if math.abs(middleX - bounds[1]) > bounds[4] + reachX or math.abs(middleZ - bounds[3]) > bounds[6] + reachZ then
			return
		end
		enter, leave = -math.huge, math.huge
		clip(fromX - bounds[1], alongX, bounds[4] + halfX)
		clip(fromZ - bounds[3], alongZ, bounds[6] + halfZ)
		clip(fromY - bounds[2], alongY, bounds[5] + halfY)
		if enter < leave and enter >= -1e-6 and enter < nearest then
			nearest, hit = math.max(enter, 0), part
		end
	end
	for part, bounds in world.solid do
		meet(part, bounds)
	end
	for part, bounds in world.people do
		if out == nil or not table.find(out, part.Parent) then
			meet(part, bounds)
		end
	end
	return if hit then { Instance = hit, Position = center + offset * nearest, Distance = nearest * offset.Magnitude } else nil
end

local function overlapping(center, size, parts)
	local found = {}
	local x, y, z, halfX, halfY, halfZ = center.X, center.Y, center.Z, size.X / 2, size.Y / 2, size.Z / 2
	for _, part in parts do
		local bounds = world.bounds[part]
		if bounds and math.abs(bounds[1] - x) < bounds[4] + halfX
			and math.abs(bounds[2] - y) < bounds[5] + halfY
			and math.abs(bounds[3] - z) < bounds[6] + halfZ then
			table.insert(found, part)
		end
	end
	return found
end

local character = {}
local function survey()
	local previous = world.bounds or {}
	world.parts, world.solid, world.bounds, world.people = {}, {}, {}, {}
	for _, instance in Workspace:GetDescendants() do
		if instance:IsA("BasePart") and not instance.limb then
			local bounds = boundsOf(instance)
			table.insert(world.parts, instance)
			world.bounds[instance] = bounds
			world.solid[instance] = if instance.CanCollide then bounds else nil
			local was = previous[instance]
			if was and instance == character.floor then
				character.feet += Vector3.new(bounds[1] - was[1], bounds[2] - was[2], bounds[3] - was[3])
			end
		elseif instance.somebody then
			world.people[instance] = boundsOf(instance)
		end
	end
end

function character.moveBody(offset)
	local height = TOP - HIPS
	local center = character.feet + Vector3.new(0, HIPS + 0.05 + height / 2, 0)
	local hit = offset.Magnitude > 0 and sweep(center, Vector3.new(1.6, height, 1.6), offset)
	if hit and hit.Instance.isLoose then
		hit.Instance.CFrame += offset
		hit = nil
	end
	if offset.Magnitude > 0 and not hit then
		character.feet += offset
		return true
	end
	return offset.Magnitude == 0
end

function character.pose()
	character.root.Position = character.feet + Vector3.new(0, STAND, 0)
	character.root.CFrame = CFrame.lookAlong(character.root.Position, character.facing)
	character.root.AssemblyLinearVelocity = character.walk + Vector3.new(0, character.fall, 0)
	character.head.Position = character.feet + Vector3.new(0, TOP - 0.6, 0)
	character.head.CFrame = CFrame.new(character.head.Position)
end

local function floorUnder(drop)
	local hit = sweep(character.feet + Vector3.new(0, HIPS, 0), Vector3.new(1.6, 0, 1.6), Vector3.new(0, -HIPS - drop, 0))
	return if hit then character.feet.Y + HIPS - hit.Distance else nil, hit and hit.Instance
end

local bound = {}
local function watch()
	local look = camera.CFrame.LookVector
	camera.Focus = CFrame.new(character.root.Position + Vector3.new(0, 1.5, 0))
	camera.CFrame = CFrame.lookAlong(camera.Focus.Position - look * 12, look)
end

local function step(drawn)
	clock += FRAME
	if drawn then
		for _, action in table.clone(bound) do
			action(FRAME)
		end
		watch()
	end
	if world.onFrame then
		world.onFrame()
	end
	survey()
	local humanoid = character.humanoid
	humanoid.Jump = false
	local before = character.feet
	if character.root.Parent and humanoid.Health > 0 and not character.root.Anchored then
		if character.goal then
			local way = (character.goal - character.root.Position) * Vector3.new(1, 0, 1)
			character.order = if way.Magnitude > 1 then way.Unit else Vector3.zero
		end
		local wanted = (character.order or Vector3.zero) * humanoid.WalkSpeed
		local change = wanted - character.walk
		local grip = if character.floor then 7.5 else 2.4
		character.walk += if change.Magnitude > grip then change.Unit * grip else change
		for _, axis in { Vector3.new(1, 0, 0), Vector3.new(0, 0, 1) } do
			if not character.moveBody(character.walk * axis * FRAME) then
				character.walk -= character.walk * axis * (if character.fall > 0 then 2.5 else 1)
			end
		end
		if character.fall > 0 then
			if not character.moveBody(Vector3.new(0, character.fall * FRAME, 0)) then
				character.fall = 0
			end
			character.fall -= 196.2 * FRAME
			character.floor = nil
		else
			local drop = math.max(-character.fall * FRAME, 0.05)
			local floor
			floor, character.floor = floorUnder(drop)
			if floor then
				character.feet = Vector3.new(character.feet.X, floor, character.feet.Z)
				character.fall, character.state = 0, Enum.HumanoidStateType.Running
			else
				character.feet += Vector3.new(0, character.fall * FRAME, 0)
				character.fall -= 196.2 * FRAME
				-- Off an edge a Humanoid runs on for 0.1 s.
				if character.fall < -23 then
					character.state = Enum.HumanoidStateType.Freefall
				end
			end
		end
		humanoid.FloorMaterial = if character.floor then Enum.Material.Plastic else Enum.Material.Air
		local body = overlapping(character.feet + Vector3.new(0, TOP / 2, 0), Vector3.new(2, TOP + 0.2, 2), world.parts)
		if character.fall <= 0 then
			-- A Humanoid that walks touches what its middle is over, up to 2 studs down.
			local below = sweep(character.feet + Vector3.new(0, HIPS, 0), Vector3.new(0.2, 0, 0.2), Vector3.new(0, -HIPS - 1.9, 0))
			table.insert(body, if below and not table.find(body, below.Instance) then below.Instance else nil)
		end
		for _, part in body do
			if not table.find(character.contacts, part) then
				character.touched(part)
				if part.onTouch then
					part.onTouch(part)
				end
			end
		end
		character.contacts = body
		if character.leaps then
			-- The frame after the order is still one of walking.
			character.fall, character.state, character.leaps = 53.15, Enum.HumanoidStateType.Freefall, false
		end
		if character.feet.Y < -50 then
			character.root:Destroy()
		end
	end
	character.fastest = math.max(character.fastest, ((character.feet - before) * Vector3.new(1, 0, 1)).Magnitude / FRAME)
	character.pose()
	assert(clock < world.limit, `walk did not end by {world.limit} s at {character.feet}`)
end

-- Where pictures are slow, several steps of the physics pass between two.
local function picture()
	local steps = world.stepsPerPicture or 1
	for index = 1, steps do
		step(index == 1)
	end
	return steps * FRAME
end

local players = { LocalPlayer = {} }
function players.LocalPlayer:Move(way)
	assert(way.Magnitude < 1.001, `ordered to walk at {way.Magnitude}`)
	character.order = way
	if way.Magnitude > 0 then
		character.goal = nil
	end
end
function players:GetPlayers()
	return { players.LocalPlayer }
end
function Workspace:Blockcast(frame, size, offset, params)
	return sweep(frame.Position, size, offset, params.FilterDescendantsInstances)
end
function Workspace:Raycast(origin, offset, params)
	return sweep(origin, Vector3.zero, offset, params and params.FilterDescendantsInstances)
end
function Workspace:GetPartBoundsInRadius(center, radius)
	return overlapping(center, Vector3.one * 2 * radius, world.parts)
end
function Workspace:GetPartBoundsInBox(frame, size, params)
	return overlapping(frame.Position, size, if params.RespectCanCollide then world.parts else params.FilterDescendantsInstances)
end
local function castParams()
	return {
		AddToFilter = function(self, left)
			assert(typeof(left) == "table", "nothing left out")
			table.insert(self.FilterDescendantsInstances, left)
		end,
	}
end
local environment
local function load(name)
	return luau.load(fs.readFile(`tools/plugin_ws_bridge/{name}.module.luau`), { environment = environment })()
end
environment = {
	script = { Parent = { BridgeCrowd = "BridgeCrowd", BridgeGaze = "BridgeGaze", BridgeVisit = "BridgeVisit", BridgeWhich = "BridgeWhich" } },
	require = load,
	game = {
		GetService = function(_, name)
			return assert(({
				Players = players,
				RunService = {
					Heartbeat = { Wait = picture, Connect = function() return { Disconnect = function() end } end },
					PreSimulation = { Connect = function() return { Disconnect = function() end } end },
					IsServer = function() return false end,
					BindToRenderStep = function(_, name, _, action) bound[name] = action end,
					UnbindFromRenderStep = function(_, name) bound[name] = nil end,
				},
				UserInputService = { KeyboardEnabled = false },
				PhysicsService = { CollisionGroupsAreCollidable = function() return true end },
				ProximityPromptService = {
					PromptShown = { Connect = function() end },
					PromptHidden = { Connect = function() end },
				},
				StarterPlayer = {
					CharacterWalkSpeed = 16, CharacterUseJumpPower = false, CharacterJumpPower = 50, CharacterJumpHeight = 7.2,
					FindFirstChild = function() end,
				},
			})[name], name)
		end,
	},
	workspace = Workspace,
	Vector2 = roblox.Vector2,
	Vector3 = Vector3,
	CFrame = CFrame,
	Enum = Enum,
	RaycastParams = { new = castParams },
	OverlapParams = { new = castParams },
	os = { clock = function() return clock end },
	task = { wait = function() clock += FRAME end, spawn = function() end },
	typeof = function(value)
		return if getmetatable(value) == Fake then "Instance" else typeof(value)
	end,
}

local function spawnCharacter()
	local model = new("Model", Workspace, { Name = "Player" })
	character.root = new("Part", model, { Name = "HumanoidRootPart", limb = true, Size = Vector3.new(2, 2, 1), CollisionGroup = "Default", Anchored = false })
	character.head = new("Part", model, { Name = "Head", limb = true, Size = Vector3.new(1.2, 1.2, 1.2) })
	character.feet, character.walk, character.fall = Vector3.zero, Vector3.zero, 0
	character.goal, character.order, character.contacts, character.fastest, character.jumps, character.floor = nil, nil, {}, 0, 0, nil
	character.state, character.facing = Enum.HumanoidStateType.Running, Vector3.new(0, 0, -1)
	character.pose()
	camera.CFrame = CFrame.lookAlong(Vector3.zero, Vector3.new(0, -0.3, -1))
	watch()
	local humanoid = new("Humanoid", model, {
		HipHeight = HIPS, WalkSpeed = 16, JumpPower = 50, JumpHeight = 7.2, UseJumpPower = true, Health = 100, RootPart = character.root,
	})
	function humanoid:GetStateEnabled() return true end
	function humanoid:GetState() return character.state end
	function humanoid:MoveTo(point)
		character.goal = point
	end
	function humanoid:ChangeState(state)
		assert(state == Enum.HumanoidStateType.Jumping and character.state == Enum.HumanoidStateType.Running, "jumped in the air")
		character.jumps += 1
		character.leaps = true
	end
	humanoid.Touched = {
		Connect = function(_, callback)
			character.touched = callback
			return { Disconnect = function() character.touched = function() end end }
		end,
	}
	character.touched = function() end
	character.humanoid = humanoid
	players.LocalPlayer.Character = model
	function model:GetPivot()
		return character.root.CFrame
	end
	function model:PivotTo(frame)
		character.feet, character.goal, character.order = frame.Position - Vector3.new(0, STAND, 0), nil, nil
		character.facing = frame.LookVector
		character.pose()
	end
end

local function scene(limit)
	clock = 0
	world = { limit = limit or 60 }
	table.clear(Workspace.children)
	spawnCharacter()
end

local function part(parent, name, position, size, onTouch)
	local instance = new("Part", parent, { Name = name, CFrame = CFrame.new(position), Position = position, Size = size, CanCollide = true })
	if onTouch then
		new("TouchTransmitter", instance, { Name = "TouchInterest" })
		instance.onTouch = onTouch
	end
	return instance
end

-- A character of the game: 4 studs wide with its arms, 5 high.
local function somebody(name, feet)
	local model = new("Model", Workspace, { Name = name })
	local root = new("Part", model, { Name = "HumanoidRootPart", CanCollide = true, limb = true, somebody = true, CollisionGroup = "Default", Size = Vector3.new(2, 2, 1) })
	local body = new("Part", model, { Name = "Torso", CanCollide = true, limb = true, somebody = true, CollisionGroup = "Default", Size = Vector3.new(3, 3, 1) })
	new("Humanoid", model, { Health = 100, HipHeight = 2, RootPart = root })
	local other = { model = model }
	function other.put(at)
		other.feet = at
		root.Position, body.Position = at + Vector3.new(0, 3, 0), at + Vector3.new(0, 3.5, 0)
		root.CFrame, body.CFrame = CFrame.new(root.Position), CFrame.new(body.Position)
	end
	other.put(feet)
	return other
end

local function kill()
	character.humanoid.Health = 0
end

local walker = load("BridgeWalk").create({
	guard = function()
		return function()
			if world.cancelled and world.cancelled() then
				error("Renium operation was cancelled")
			end
		end
	end,
	resolve = function(path, from, passed)
		if path == "Coins.Any" then
			local coins, nearest = Workspace:FindFirstChild("Coins").children, nil
			for _, coin in coins do
				local before = passed and passed[coin]
				if not before and (nearest == nil or from and (coin.Position - from).Magnitude < (nearest.Position - from).Magnitude) then
					nearest = coin
				end
			end
			return nearest, "add [n]", #coins
		end
		local instance = Workspace
		for name in string.gmatch(path, "[^%.]+") do
			instance = instance:FindFirstChild(name)
			if instance == nil then
				return nil, `no {path}`
			end
		end
		return instance
	end,
	pathOf = function(instance)
		return instance:GetFullName()
	end,
	-- All that is at a path, or why nothing is.
	all = function(path)
		local found = {}
		for _, child in Workspace:GetChildren() do
			if child.Name == path then table.insert(found, child) end
		end
		return if #found > 0 then found else nil, if #found > 0 then nil else `no {path}`
	end,
})
local function go(targets, options)
	local params = { targets = targets, near = 0, tp = false, timeout = 300, speedMultiplier = 1 }
	for key, value in options or {} do
		params[key] = value
	end
	if params.near == "own" then
		params.near = nil
	end
	survey()
	local result = walker.walkCharacter(params, {
		take = function() return false end,
		letGo = function() end,
		look = function(target) return `on {target:GetFullName()}` end,
	})
	assert(next(bound) == nil, "a walk that ended still steers")
	assert(character.humanoid.WalkSpeed == 16, "walk speed restored")
	-- Who bumps into something in a jump bounces off it.
	assert(character.fastest < (options and options.bounces or 18), `moved at {character.fastest} studs/s, which is no walk`)
	return result
end
local function says(result, text, label)
	assert(result.ok == false and string.find(result.error, text, 1, true), `{label}: expected "{text}", got {result.error or table.concat(result.reached, ", ")}`)
end
local function arrives(result, count, label)
	assert(result.ok, `{label}: {result.error}`)
	assert(#result.reached == count, `{label}: reached {table.concat(result.reached, ", ")}`)
end

local function course()
	scene(120)
	local obby = new("Folder", Workspace, { Name = "Obby" })
	local pads, platforms, kills = new("Folder", obby, { Name = "Pads" }), new("Folder", obby, { Name = "Platforms" }), new("Folder", obby, { Name = "Kills" })
	local z, top, stage, last = 6, 0, 0, nil
	local passed, targets = {}, {}
	local function plat(gap, width, depth, x, climb)
		top += climb or 0
		last = part(platforms, `P{#platforms.children + 1}`, Vector3.new(x or 0, top - 0.5, z - gap - depth / 2), Vector3.new(width, 1, depth))
		z -= gap + depth
	end
	local function pad(gap)
		stage += 1
		part(pads, `Pad{stage}`, Vector3.new(0, top - 0.5, z - gap - 6), Vector3.new(12, 1, 12), function(touched)
			table.insert(passed, touched.Name)
		end)
		z -= gap + 12
		table.insert(targets, `Obby.Pads.Pad{stage}`)
	end
	local function hurdle(fromNear)
		local center = last.CFrame.Position
		part(kills, "Bar", Vector3.new(center.X, top + 0.5, center.Z + last.Size.Z / 2 - fromNear), Vector3.new(last.Size.X, 1, 1), kill)
	end
	pad(0)
	for _ = 1, 3 do plat(4, 8, 8) end
	pad(4)
	for index = 1, 4 do plat(5, 6, 6, if index % 2 == 0 then 4 else -4) end
	pad(5)
	for _ = 1, 4 do plat(4, 6, 6, 0, 3) end
	pad(4)
	for _ = 1, 3 do plat(5, 8, 16) hurdle(8) end
	pad(5)
	for index = 1, 4 do plat(5, 2, 12, if index % 2 == 0 then 2 else -2) end
	pad(5)
	for index = 1, 5 do plat(5, 3, 3, if index % 2 == 0 then 3 else -3) end
	pad(5)
	for index = 1, 4 do
		local x = if index % 2 == 0 then 3 else -3
		plat(5, 6, 6, x)
		part(kills, "Beside", last.CFrame.Position - Vector3.new(2 * x, 0, 0), last.Size, kill)
	end
	pad(5)
	for _ = 1, 5 do plat(4, 5, 5, 0, 4) end
	pad(4)
	for _ = 1, 4 do plat(7, 5, 5) end
	part(obby, "Finish", Vector3.new(0, top - 0.5, z - 6 - 8), Vector3.new(16, 1, 16))
	table.insert(targets, "Obby.Finish")
	return targets, passed
end

local stages, passed = course()
local walked = go(stages)
arrives(walked, 10, "course by its pads")
assert(walked.reached[1] == "on Workspace.Obby.Pads.Pad1" and walked.reached[10] == "on Workspace.Obby.Finish", table.concat(walked.reached, ", "))
assert(table.concat(passed, " ") == "Pad1 Pad2 Pad3 Pad4 Pad5 Pad6 Pad7 Pad8 Pad9", table.concat(passed, " "))
assert(walked.falls == nil and character.jumps >= 36, `{character.jumps} jumps`)
print(`Walk: 10 targets over 36 gaps in {walked.elapsedSeconds} s with {character.jumps} jumps`)

course()
arrives(go({ "Obby.Finish" }), 1, "course to its last part alone")

scene()
part(Workspace, "Start", Vector3.new(0, -0.5, 0), Vector3.new(12, 1, 12))
part(Workspace, "Far", Vector3.new(0, -0.5, -26), Vector3.new(12, 1, 12))
local short = go({ "Far" })
says(short, "Did not reach Workspace.Far: the character got stuck at", "gap of 14 studs")
says(short, "on Workspace.Start", "gap of 14 studs names where it stands")
says(short, "no way on by walking or by a jump (8.7 studs across on the level, 7.2 up)", "gap of 14 studs names the reach")
assert(character.humanoid.Health > 0 and character.feet.Y > -0.1 and clock < 12, "an uncrossable gap is not jumped")
part(Workspace, "Roof", Vector3.new(0, 13.5, 0), Vector3.new(6, 1, 6))
says(go({ "Roof" }), "studs short: no way on", "platform out of reach overhead")
arrives(go({ "Roof" }, { near = 12 }), 1, "platform overhead within --near")
for _, steps in { 1, 4, 8, 12, 20 } do
	for _, x in { 0, 3.4 } do
		scene()
		world.stepsPerPicture = steps
		part(Workspace, "Start", Vector3.new(0, -0.5, 0), Vector3.new(12, 1, 12))
		part(Workspace, "Far", Vector3.new(x, -0.5, -26), Vector3.new(12, 1, 12))
		says(go({ "Far" }), "on Workspace.Start", `gap of 14 studs with {steps} steps a picture`)
		assert(character.feet.Y > -0.1, "stays on the edge")
	end
	scene()
	world.stepsPerPicture = steps
	part(Workspace, "Start", Vector3.new(0, -0.5, 0), Vector3.new(4, 1, 4))
	part(Workspace, "Beam", Vector3.new(0, -0.5, -12), Vector3.new(3, 1, 20))
	part(Workspace, "Side", Vector3.new(9, -0.5, -20.5), Vector3.new(15, 1, 3))
	part(Workspace, "Back", Vector3.new(15, -0.5, -9), Vector3.new(3, 1, 20))
	arrives(go({ "Back" }), 1, `corners of a narrow way with {steps} steps a picture`)
end

scene()
part(Workspace, "Ground", Vector3.new(0, -0.5, 0), Vector3.new(36, 1, 56))
part(Workspace, "Ledge", Vector3.new(0, 4.5, -20), Vector3.new(6, 1, 6))
part(Workspace, "Step", Vector3.new(0, 2.25, -12), Vector3.new(6, 4.5, 4))
part(Workspace, "Fence", Vector3.new(0, 1.5, 10), Vector3.new(40, 3, 1))
part(Workspace, "Door", Vector3.new(0, 4, 20), Vector3.new(5, 8, 1))
local climbed = go({ "Ledge" })
arrives(climbed, 1, "platform above the ground")
assert(climbed.reached[1] == "on Workspace.Ledge" and character.feet.Y > 4.9, climbed.reached[1])
local door = go({ "Door" })
arrives(door, 1, "door behind a fence")
assert(door.reached[1] == "touched Workspace.Door" and character.feet.Z > 18, door.reached[1])
arrives(go({ { 15, 3, -25 }, { -15, 25 } }), 2, "positions in order, the second one on the ground")
assert((character.feet - Vector3.new(-15, 0, 25)).Magnitude < 1.5, tostring(character.feet))
says(go({ { 15, 60, 25 } }), "the floor under it is at Y=0, and `rbx go 15,25` walks to it", "a point high in the air")
local from = clock
says(go({ { 300, 0 } }), "Did not reach 300, 0: there is no ground", "a place beside the map")
assert(clock - from < 1, "nobody walks to where there is no ground")

scene()
part(Workspace, "Ground", Vector3.new(0, -0.5, 0), Vector3.new(120, 1, 120))
part(Workspace, "Lava", Vector3.new(0, 0.05, -20), Vector3.new(40, 0.1, 8), kill)
part(Workspace, "Beyond", Vector3.new(0, 0.5, -40), Vector3.new(4, 1, 4))
arrives(go({ "Beyond" }), 1, "around lava")
Workspace:FindFirstChild("Lava").Size = Vector3.new(120, 0.1, 30)
character.feet, character.goal, character.order = Vector3.new(0, 0, 10), nil, nil
character.pose()
local died = go({ "Beyond" })
says(died, "the character died at", "lava with no way around")
says(died, "touching Workspace.Lava", "the part that killed it")

scene()
part(Workspace, "Start", Vector3.new(0, 2, 0), Vector3.new(8, 1, 8))
part(Workspace, "Next", Vector3.new(0, 4, -14), Vector3.new(8, 1, 8))
part(Workspace, "Lava", Vector3.new(0, 0.6, -15), Vector3.new(60, 1, 60), kill)
character.feet = Vector3.new(0, 2.5, 0)
character.pose()
arrives(go({ "Next" }), 1, "off an edge with lava close under it")

scene()
part(Workspace, "Start", Vector3.new(0, 9, 0), Vector3.new(8, 1, 8))
part(Workspace, "Far", Vector3.new(0, 9, -26), Vector3.new(8, 1, 8))
part(Workspace, "Lava", Vector3.new(0, 0, -15), Vector3.new(60, 1, 60), kill)
character.feet = Vector3.new(0, 9.5, 0)
character.pose()
says(go({ "Far" }), "touching Workspace.Lava; there is no way on by walking or by a jump (8.7 studs", "a gap too wide over lava")

scene()
part(Workspace, "Start", Vector3.new(0, -0.5, 0), Vector3.new(12, 1, 12))
local trick = part(Workspace, "Trick", Vector3.new(0, -0.5, -16), Vector3.new(8, 1, 8))
world.onFrame = function()
	if character.jumps > 0 then
		trick.CanCollide = false
	end
end
local fell = go({ "Start", "Trick" })
says(fell, "the character fell to its death from", "platform that gives way")
says(fell, "jumping from Workspace.Start to Workspace.Trick (", "the jump it fell from")
says(fell, "Reached 1 before it, last on Workspace.Start", "progress before the fall")

scene()
part(Workspace, "Ground", Vector3.new(0, -0.5, 0), Vector3.new(80, 1, 80))
local coins = new("Folder", Workspace, { Name = "Coins" })
for index, height in { 3, 3, 10 } do
	local coin = part(coins, `Coin{index}`, Vector3.new(10 * index, height, 5), Vector3.new(1, 1, 1), function(touched)
		touched:Destroy()
	end)
	coin.CanCollide = false
end
says(go({ "Coins.Coin1", "Coins" }), "Workspace.Coins is not a BasePart or Model", "folder")
assert(#coins.children == 3 and character.feet.X == 0, "a wrong target stops the walk before it starts")
arrives(go({ "Coins.Coin1", "Coins.Coin2", "Coins.Coin3" }), 3, "coins that vanish on touch, the last one overhead")
assert(#coins.children == 0, "every coin was touched")
says(go({ { -30, 3, 0 } }, { timeout = 1 }), "still walking", "time limit")
character.root.Anchored = true
says(go({ { -30, 3, 0 } }), "its HumanoidRootPart is anchored", "anchored character")
character.root.Anchored = false
world.cancelled = function()
	return character.feet.X > 20
end
assert(not pcall(go, { { 30, 3, 0 } }), "a cancelled request stops the walk")
assert(character.order == Vector3.zero, "a cancelled walk leaves the character standing")

scene()
part(Workspace, "Ground", Vector3.new(0, -0.5, 0), Vector3.new(80, 1, 80))
coins = new("Folder", Workspace, { Name = "Coins" })
for index, x in { 25, -9, 12 } do
	part(coins, `Any{index}`, Vector3.new(x, 1, -5), Vector3.new(1, 1, 1)).CanCollide = false
end
character.feet, character.goal, character.order = Vector3.new(20, 0, -5), nil, nil
character.pose()
local nearest = go({ "Coins.Any", "Coins.Any", "Coins.Any" })
arrives(nearest, 3, "three of one name")
assert(
	table.concat(nearest.reached, "; ")
		== "touched Workspace.Coins.Any1, the nearest of 3; touched Workspace.Coins.Any3, the nearest of 3; touched Workspace.Coins.Any2, the nearest of 3",
	table.concat(nearest.reached, "; ")
)
says(go({ "Coins.Any", "Coins.Any", "Coins.Any", "Coins.Any" }), "there are 3, and each was a target before", "more targets than there are of the name")
character.feet, character.goal, character.order = Vector3.new(15, 0, 15), nil, nil
character.pose()
world.onFrame = function()
	if #coins.children == 3 and character.feet.Z < 8 then
		coins:FindFirstChild("Any3"):Destroy()
	end
end
local other = go({ "Coins.Any" })
arrives(other, 1, "one that is gone before the character is there")
assert(other.reached[1] == "touched Workspace.Coins.Any1, the nearest of 2", other.reached[1])

for _, carried in { true, false } do
	for phase = 0, 3 do
		scene()
		part(Workspace, "Start", Vector3.new(0, -0.5, 0), Vector3.new(12, 1, 12))
		local ferry = part(Workspace, "Ferry", Vector3.new(0, -0.5, -17), Vector3.new(8, 1, 8))
		part(Workspace, "Finish", Vector3.new(0, -0.5, -34), Vector3.new(12, 1, 12))
		world.onFrame = function()
			ferry.Position = Vector3.new(10 * math.sin(clock / 2 + phase), -0.5, -17)
			ferry.CFrame = CFrame.new(ferry.Position)
			character.floor = if carried then character.floor else nil
		end
		local crossed = go({ "Finish" })
		arrives(crossed, 1, `moving platform, phase {phase}`)
		assert(crossed.falls == nil and character.jumps == 2, `{character.jumps} jumps over a moving platform`)
	end
end

scene()
part(Workspace, "Ground", Vector3.new(0, -0.5, 0), Vector3.new(60, 1, 60))
for index = 1, 10 do
	part(Workspace, `Stair{index}`, Vector3.new(0, index / 2, -4 - 2 * index), Vector3.new(6, index, 2))
end
part(Workspace, "Upper", Vector3.new(0, 9.5, 3), Vector3.new(30, 1, 28))
part(Workspace, "Landing", Vector3.new(0, 9.5, -28), Vector3.new(6, 1, 6))
arrives(go({ "Landing", "Upper" }), 2, "stairs that start under the floor they lead to")

for _, from in { { 54, 0 }, { 34, 20 }, { 7, -12 }, { 7, 12 }, { 8, 0 }, { -16, 20 }, { -36, 0 }, { 10, -7 }, { 5, -6 }, { 2, 7 } } do
	scene()
	part(Workspace, "Ground", Vector3.new(0, -0.5, 0), Vector3.new(160, 1, 160))
	for index = 1, 3 do
		part(Workspace, `Step{index}`, Vector3.new(14 - 14 * index, 1 + 3 * index, 0), Vector3.new(8, 1, 8))
	end
	character.feet = Vector3.new(from[1], 0, from[2])
	character.pose()
	local up = go({ "Step1", "Step2", "Step3" })
	arrives(up, 3, `floating steps from {from[1]}, {from[2]}`)
	assert(up.falls == nil and character.jumps == 3, `{character.jumps} jumps from {from[1]}, {from[2]}`)
end

scene()
part(Workspace, "Ground", Vector3.new(0, -0.5, 0), Vector3.new(100, 1, 100))
part(Workspace, "Deck", Vector3.new(0, 7.5, 0), Vector3.new(12, 1, 12))
character.feet = Vector3.new(0, 8, 0)
character.pose()
local down = go({ { 0, 0, -20 } }, { speedMultiplier = 0.5 })
arrives(down, 1, "slowly down from a deck")
assert(down.falls == nil, down.falls and down.falls[1])

scene()
part(Workspace, "Start", Vector3.new(0, -0.5, 0), Vector3.new(12, 1, 12))
part(Workspace, "Finish", Vector3.new(0, -0.5, -18), Vector3.new(12, 1, 12))
part(Workspace, "Ceiling", Vector3.new(0, 6, -9), Vector3.new(12, 1, 40))
says(go({ "Finish" }), "no way on by walking or by a jump", "gap under a low ceiling")
assert(character.jumps == 0, "a gap under a low ceiling is not jumped")

scene()
part(Workspace, "Ground", Vector3.new(0, -0.5, 0), Vector3.new(60, 1, 60))
part(Workspace, "Laser", Vector3.new(0, 2, -10), Vector3.new(60, 4, 1), kill)
Workspace:FindFirstChild("Laser").CanCollide = false
table.clear(Workspace:FindFirstChild("Laser").children)
says(go({ { 0, 3, -20 } }), "touching Workspace.Laser", "a killer found by its touch alone")

-- A chest on a patch of sand, whose prompt does not reach to the edge of it.
for reach, near in { [10] = 8, [30] = 40 } do
	scene()
	part(Workspace, "Ground", Vector3.new(0, -0.5, 0), Vector3.new(400, 1, 400))
	local chest = new("Model", Workspace, { Name = "Chest" })
	part(chest, "Sand", Vector3.new(0, 0.15, -40), Vector3.new(14, 0.3, 14))
	local box = part(chest, "Box", Vector3.new(0, 1.8, -40), Vector3.new(4, 3, 3))
	new("ProximityPrompt", box, { Enabled = true, MaxActivationDistance = reach })
	local used = go({ "Chest" }, { near = "own" })
	arrives(used, 1, `a prompt that reaches {reach} studs`)
	local gap = (character.root.Position - box.Position).Magnitude
	assert(gap < reach and gap <= near, `stands {gap} studs from a prompt that reaches {reach}`)
	assert(string.find(used.reached[1], "Workspace.Chest", 1, true), used.reached[1])
end

for name, height in { Figure = 5, Crate = 12 } do
	scene()
	part(Workspace, "Ground", Vector3.new(0, -0.5, 0), Vector3.new(400, 1, 400))
	local loose = part(new("Model", Workspace, { Name = "Loose" }), name, Vector3.new(0, height / 2, -20), Vector3.new(4, height, 4))
	loose.isLoose = true
	local pushed = go({ if name == "Crate" then "Loose.Crate" else "Loose" })
	arrives(pushed, 1, `{name} that slides along when it is pushed`)
	assert(string.find(pushed.reached[1], "touched", 1, true) and loose.CFrame.Z > -32, `{pushed.reached[1]}, pushed to {loose.CFrame.Z}`)
end

-- A garden whose only way in is a gap in its hedge.
local function garden(gap)
	scene()
	part(Workspace, "Ground", Vector3.new(0, -0.5, 0), Vector3.new(120, 1, 120))
	for name, side in { West = -1, East = 1 } do
		part(Workspace, `Hedge{name}`, Vector3.new(side * (30 + gap / 2), 6, -20), Vector3.new(60, 12, 2))
	end
	return part(Workspace, "Bench", Vector3.new(0, 0.5, -40), Vector3.new(6, 1, 2))
end

garden(5)
somebody("Gardener", Vector3.new(0, 0, -10))
local past = go({ "Bench" })
arrives(past, 1, "around somebody in the open")
assert(past.stoodStill == nil, "nobody waits for somebody in the open")

-- Who joins while the character walks is gone around like all the others.
garden(5)
local late, aside = nil, 0
world.onFrame = function()
	aside = math.max(aside, math.abs(character.feet.X))
	if late == nil and character.feet.Z < -2 then
		late = somebody("Late", Vector3.new(0, 0, -11))
		for call in joined do
			for _, one in late.model:GetDescendants() do call(one) end
		end
	end
end
past = go({ "Bench" })
arrives(past, 1, "around somebody who has just joined")
assert(late and aside > 2 and character.jumps == 0 and past.stoodStill == nil, `{aside} studs aside, {character.jumps} jumps`)
assert(next(joined) == nil, "nobody listens for people after the walk")

garden(5)
local guard = somebody("Guard", Vector3.new(0, 0, -20))
local over = go({ "Bench" }, { bounces = 25 })
arrives(over, 1, "over somebody who stays in the only way")
assert(clock < 9 and character.jumps > 0, `{character.jumps} jumps in {clock} s`)

-- Around the garden is a place nearer to the bench, and no way in either.
garden(5)
part(Workspace, "HedgeSouth", Vector3.new(0, 6, -46), Vector3.new(125, 12, 2))
for name, x in { Left = -61, Right = 61 } do
	part(Workspace, `Hedge{name}`, Vector3.new(x, 6, -33), Vector3.new(2, 12, 28))
end
part(Workspace, "Ground", Vector3.new(0, -0.5, 0), Vector3.new(200, 1, 200))
guard = somebody("Guard", Vector3.new(0, 0, -20))
part(Workspace, "Arch", Vector3.new(0, 7, -20), Vector3.new(5, 1, 12))
local stuck = go({ "Bench" }, { bounces = 25 })
says(stuck, "studs short: Workspace.Guard stands in the only way, with no way over it; `--through Workspace.Guard` walks through it", "somebody in the only way")
assert(clock < 20, `told after {clock} s`)

garden(5)
guard = somebody("Guard", Vector3.new(0, 0, -20))
world.onFrame = function()
	if clock > 5 and guard.feet.X < 12 then
		guard.put(guard.feet + Vector3.new(8 * FRAME, 0, if guard.feet.Z < -14 then 0 else 0))
	end
end
Workspace:FindFirstChild("HedgeEast"):Destroy()
part(Workspace, "HedgeEast", Vector3.new(32.5, 6, -20), Vector3.new(60, 12, 2))
local waited = go({ "Bench" })
arrives(waited, 1, "somebody who leaves the only way")
assert(string.find(waited.stoodStill[1], "s for Workspace.Guard at", 1, true), waited.stoodStill[1])

-- Who comes through the only way goes first: the character steps back before them.
garden(5)
guard = somebody("Guard", Vector3.new(0, 0, -34))
local foremost, back = 0, 0
world.onFrame = function()
	local z = character.feet.Z
	foremost = math.min(foremost, z)
	back = math.max(back, z - foremost)
	if guard.feet.Z < 12 then
		guard.put(guard.feet + Vector3.new(0, 0, 8 * FRAME))
	elseif guard.feet.X < 14 then
		guard.put(guard.feet + Vector3.new(8 * FRAME, 0, 0))
	end
end
arrives(go({ "Bench" }), 1, "somebody who comes through the only way")
assert(back > 5, `it went back {back} studs`)

-- Of what shuts a target in, the way goes to its gate, also where that is on the far side.
scene()
part(Workspace, "Ground", Vector3.new(0, -0.5, 0), Vector3.new(300, 1, 300))
part(Workspace, "Statue", Vector3.new(0, 2, -40), Vector3.new(2, 4, 2))
for name, place in { Front = { 0, -30, 21, 1 }, MainGate = { 0, -50, 21, 1 }, LeftWall = { -10, -40, 1, 21 }, RightWall = { 10, -40, 1, 21 } } do
	part(Workspace, name, Vector3.new(place[1], 10, place[2]), Vector3.new(place[3], 20, place[4]))
end
says(go({ "Statue" }), "Workspace.MainGate closes the way", "a target behind a gate")
assert(character.feet.Z < -45, `it stands at {character.feet}`)

garden(5)
part(Workspace, "GardenDoor", Vector3.new(0, 6, -20), Vector3.new(5, 12, 1))
for name, x in { West = -60, East = 60 } do
	part(Workspace, `Wall{name}`, Vector3.new(x, 6, 0), Vector3.new(1, 12, 120))
end
local shut = go({ "Bench" })
says(shut, "Workspace.GardenDoor closes the way", "a closed door")
assert(clock < 20, `told after {clock} s`)

garden(1)
for name, x in { West = -60, East = 60 } do
	part(Workspace, `Wall{name}`, Vector3.new(x, 6, 0), Vector3.new(1, 12, 120))
end
local narrow = go({ "Bench" })
says(narrow, "the gap between Workspace.Hedge", "a gap too narrow")
says(narrow, "is 1.0 studs wide, and the character needs 1.9", "how narrow it is")

scene()
part(Workspace, "Ground", Vector3.new(0, -0.5, 0), Vector3.new(80, 1, 80))
somebody("Seller", Vector3.new(0, 0, -20))
local met = go({ "Seller" }, { near = "own" })
arrives(met, 1, "somebody to talk to")
assert(met.view == "on Workspace.Seller" and math.abs(character.feet.Z + 16) < 1.5, `{met.view} from {character.feet}`)

scene()
part(Workspace, "Shelf", Vector3.new(30, 19.5, 0), Vector3.new(20, 1, 20))
local moved = go({ "Shelf", { 5, 40, 5 } }, { tp = true })
assert(table.concat(moved.reached, ", ") == "teleported to Workspace.Shelf, teleported to 5.0,40.0,5.0", table.concat(moved.reached, ", "))
assert((character.root.Position - Vector3.new(5, 40, 5)).Magnitude < STAND + 0.2, tostring(character.root.Position))

-- What the game shows only to who is near, by the place the server has it at.
scene()
part(Workspace, "Ground", Vector3.new(0, -0.5, 0), Vector3.new(40, 1, 40))
world.onFrame = function()
	if Workspace:FindFirstChild("Hut") == nil and character.root.Position.X > 480 then
		part(Workspace, "Hut", Vector3.new(500, -0.5, 0), Vector3.new(20, 1, 20))
		survey()
	end
end
local absent = go({ "Hut" }, { tp = true })
assert(absent.absent[1] == "Hut", absent.error)
local shown = go({ "Hut" }, { tp = true, whereabouts = { Hut = { { 900, -0.5, 0, 1 }, { 500, -0.5, 0, 1 } } } })
arrives(shown, 1, "what shows only near it")
assert(math.abs(character.root.Position.X - 500) < 1 and clock < 5, `at {character.root.Position} after {clock} s`)
world.onFrame = nil

-- One course walked to its end over what it cannot pass, and looked at in Edit.
scene(120)
new("SpawnLocation", Workspace, { Name = "Spawn", CFrame = CFrame.new(0, -0.5, 0), Position = Vector3.new(0, -0.5, 0), Size = Vector3.new(12, 1, 12), CanCollide = true })
for index, z in { -16, -36, -50, -66, -80 } do
	part(Workspace, `Pad{index}`, Vector3.new(0, -0.5, z), Vector3.new(8, 1, 8))
end
part(Workspace, "KillFloor", Vector3.new(0, 0.1, -50), Vector3.new(8, 0.2, 8), kill)
local diedAt
world.onFrame = function()
	diedAt = if character.humanoid.Health <= 0 then diedAt or clock else nil
	if diedAt and clock - diedAt > 5 then
		players.LocalPlayer.Character:Destroy()
		spawnCharacter()
		character.feet = Vector3.new(0, 0, 0)
		character.pose()
	elseif diedAt and clock - diedAt > 4.5 and players.LocalPlayer.Character:FindFirstChildOfClass("Humanoid") then
		players.LocalPlayer.Character:Destroy()
		players.LocalPlayer.Character = new("Model", Workspace, { Name = "Player" })
	end
end
survey()
local planned = walker.planCourse({ targets = { "Pad1", "Pad2", "Pad3", "Pad4" }, near = 0, speedMultiplier = 1 })
assert(planned.ok and planned.problems == 3, planned.error or `{planned.problems}: {table.concat(planned.planned, "\n")}`)
local function reads(index, start, holds)
	local line = planned.planned[index]
	assert(string.sub(line, 1, #start) == start and string.find(line, holds, 1, true), line)
end
reads(1, "Workspace.Spawn to Workspace.Pad1: a jump of ", "studs across, 76% of what a jump reaches there")
reads(2, "Workspace.Pad1 to Workspace.Pad2: no way: ", "a jump reaches 8.7 across on the level and 7.2 up")
reads(3, "Workspace.Pad2 to Workspace.Pad3: a jump of ", "; touches Workspace.KillFloor")
reads(4, "Workspace.Pad3 to Workspace.Pad4: ", "a jump of ")
local through = go({ "Pad1", "Pad2", "Pad3", "Pad4", "Pad5" })
says(through, "Did not reach 3 of 5 targets, and went on from each one missed:\nWorkspace.Pad2: the character got stuck at", "a gap in the middle")
says(through, "\nWorkspace.Pad3: the character died at", "a deadly pad after it")
says(through, "\nReached 2, last on Workspace.Pad5", "the end of the course")
local garage = new("Model", Workspace, { Name = "Garage" })
part(garage, "Floor", Vector3.new(0, -0.5, 16), Vector3.new(8, 1, 8))
part(garage, "Roof", Vector3.new(0, 14.5, 16), Vector3.new(8, 1, 8))
survey()
local toModel = walker.planCourse({ targets = { "Garage", "Spawn" }, near = 0, speedMultiplier = 1 })
assert(toModel.ok and toModel.planned[2] == "Workspace.Garage to Workspace.Spawn: a jump of 6.8 studs across, 78% of what a jump reaches there", toModel.error or table.concat(toModel.planned, "\n"))
for index, z in { -400, -412 } do
	part(Workspace, `Far{index}`, Vector3.new(0, -0.5, z), Vector3.new(8, 1, 8))
end
survey()
local fromSpawn = walker.planCourse({ targets = { "Spawn", "Pad1" }, near = 0, speedMultiplier = 1 })
assert(#fromSpawn.planned == 1 and string.find(fromSpawn.planned[1], "Workspace.Spawn to Workspace.Pad1: a jump of ", 1, true) == 1, table.concat(fromSpawn.planned, "\n"))
local stretch = walker.planCourse({ targets = { "Far1", "Far2" }, near = 0, speedMultiplier = 1 })
assert(stretch.ok and stretch.problems == 0, stretch.error or table.concat(stretch.planned, "\n"))
assert(stretch.planned[1] == "Workspace.Spawn to Workspace.Far1: not looked at, 400 studs apart", stretch.planned[1])
assert(string.find(stretch.planned[2], "Workspace.Far1 to Workspace.Far2: a jump of ", 1, true) == 1, stretch.planned[2])
Workspace:FindFirstChild("Spawn"):Destroy()
local alone = walker.planCourse({ targets = { "Pad1" }, near = 0, speedMultiplier = 1 })
says(alone, "There is no SpawnLocation to start from; name the part before Workspace.Pad1 too", "nowhere to start")

-- Where the server has what a player cannot see yet: a model with its parts,
-- every one of a name, and why there is none.
new("Folder", Workspace, { Name = "Notes" })
part(Workspace, "Twin", Vector3.new(1, 2, 3), Vector3.one)
part(Workspace, "Twin", Vector3.new(4, 5, 6), Vector3.one)
local where = walker.whereIs({ paths = { "Garage", "Twin", "Notes", "Nothing" } })
local function told(path)
	local spots = {}
	for _, spot in where.places[path] or {} do table.insert(spots, table.concat(spot, " ")) end
	return table.concat(spots, ", ")
end
assert(where.ok and told("Garage") == "0 7 16 2" and told("Twin") == "1 2 3 1, 4 5 6 1", `{told("Garage")}; {told("Twin")}`)
assert(where.places.Notes == nil and where.places.Nothing == nil and where.lacks.Nothing == "no Nothing", "what is nowhere")
where = walker.whereIs({ paths = { "Nothing" } })
assert(where.places == nil and where.lacks.Nothing == "no Nothing", "none of them is there")
assert(walker.whereIs({ paths = { "Twin" } }).lacks == nil, "none is missing")

-- Whom a walk went through it touches again only once the two are apart.
do
	local later, made, ground = {}, {}, {}
	local function body(name, x)
		local part = { Position = Vector3.new(x, 0, 0), Size = Vector3.new(2, 2, 1), CanCollide = true, IsA = function(_, class) return class == "BasePart" end }
		part.IsDescendantOf = function(_, above) return above == ground and not part.gone end
		part.FindFirstAncestorWhichIsA = function() return { Name = name, FindFirstChildOfClass = function() return {} end } end
		part.name = name
		return part
	end
	local root, near, far, leaves = body("Root", 0), body("Ann", 1), body("Bo", 2), body("Cy", 3)
	ground.QueryDescendants = function() return {} end
	ground.DescendantAdded = { Connect = function() return { Disconnect = function() ground.joining = "over" end } end }
	ground.GetPartBoundsInRadius = function() return { near, far, leaves } end
	local now = 0
	local Crowd = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeCrowd.module.luau"), { environment = {
		game = environment.game, workspace = ground, Vector3 = Vector3, OverlapParams = { new = function() return {} end },
		os = { clock = function() return now end },
		task = { spawn = function(call) table.insert(later, coroutine.wrap(call)) end, wait = function(seconds) now += seconds coroutine.yield() end },
		Instance = { new = function()
			local pass = {}
			pass.Destroy = function() table.remove(made, table.find(made, pass)) end
			table.insert(made, pass)
			return pass
		end },
	} })()
	local function held()
		local names = {}
		for _, pass in made do
			table.insert(names, pass.Part1.name)
		end
		return table.concat(names, " ")
	end
	local crowd = Crowd.create({ GetChildren = function() return { root } end }, root, { "characters" })
	crowd.pass()
	crowd.pass()
	crowd.stop()
	assert(held() == "Ann Bo Cy" and ground.joining == "over", `passed through {held()}`)
	far.Position, leaves.gone = Vector3.new(20, 0, 0), true
	later[1]()
	assert(held() == "Ann", `still inside {held()}`)
	now = 21
	later[1]()
	assert(held() == "", `{held()} after all that time`)
	Crowd.create({ GetChildren = function() return { root } end }, root, {}).stop()
	assert(#later == 1, "one that went through nobody has nothing to wait for")
end

-- The prompts a player sees are followed from the start on, and told with the
-- key to press.
do
	local source = string.gsub(fs.readFile("tools/plugin_ws_bridge/BridgeWalk.module.luau"), "\r\n", "\n")
	local from = assert(string.find(source, "\tlocal prompts = {}\n", 1, true))
	local to = assert(string.find(source, "\tlocal function spotOfPrompt(", from, true))
	local told, here = {}, {}
	local function signal(name) return { Connect = function(_, call) told[name] = call end } end
	local now = luau.load(string.sub(source, from, to - 1) .. "return promptsNow", { environment = {
		Players = { LocalPlayer = {} }, workspace = here, nameOf = function(thing) return thing.path end,
		game = { GetService = function() return { PromptShown = signal("shown"), PromptHidden = signal("hidden") } end },
	} })()
	assert(now() == nil, "no prompt in sight")
	local function prompt(name, text, seconds, place)
		return { Name = name, ActionText = text, HoldDuration = seconds, KeyboardKeyCode = { Name = "E" }, Parent = { path = "Workspace.Door" }, IsDescendantOf = function() return place ~= "gone" end }
	end
	local open = prompt("Prompt", "Open", 0)
	told.shown(open)
	told.shown(prompt("Lock", "", 1))
	told.shown(prompt("Old", "Old", 0, "gone"))
	local lines = now()
	table.sort(lines)
	assert(table.concat(lines, "; ") == "hold E 1200: Lock on Workspace.Door; key E: Open on Workspace.Door", table.concat(lines, "; "))
	told.hidden(open)
	assert(#now() == 1, "one that went away")
end
