-- What a rig and a camera are told about how they move.
local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local Vector3, CFrame = roblox.Vector3, roblox.CFrame
local function signal()
	local connected = {}
	return {
		Connect = function(_, call)
			connected[call] = true
			return { Disconnect = function()
				connected[call] = nil
			end }
		end,
		fire = function(...)
			for call in connected do
				call(...)
			end
		end,
		connected = connected,
	}
end
local services = {
	Workspace = {},
	Players = {},
	AnimationClipProvider = { GetAnimationClipAsync = function() end },
	RunService = { PreAnimation = signal(), IsRunning = function()
		return true
	end },
}
services.Workspace.CurrentCamera = { CFrame = CFrame.new(), CameraType = "Custom" }
function services.GetService(_, name)
	return services[name]
end
local Motion = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeMotion.module.luau"), {
	debugName = "BridgeMotion",
	environment = { Vector3 = Vector3, CFrame = CFrame, Enum = roblox.Enum, RaycastParams = { new = function()
		return { AddToFilter = function() end }
	end }, game = services, workspace = services.Workspace, task = require("@lune/task") },
})()

local function part(name, size, from, at, joint)
	return { name = name, size = size, from = from, c0 = at, c1 = joint and CFrame.new(joint), foot = name:find("Foot") ~= nil, leaf = name:find("Foot") ~= nil or name:find("Hand") ~= nil }
end
local up = Vector3.new(0, 1, 0)
local PARTS = {
	part("HumanoidRootPart", Vector3.new(2, 2, 1)),
	part("LeftUpperLeg", Vector3.new(1, 1, 1), 1, CFrame.new(-0.5, -1, 0), up / 2),
	part("LeftLowerLeg", Vector3.new(1, 1, 1), 2, CFrame.new(0, -0.5, 0), up / 2),
	part("LeftFoot", Vector3.new(1, 0, 1), 3, CFrame.new(0, -0.5, 0), Vector3.zero),
	part("RightUpperLeg", Vector3.new(1, 1, 1), 1, CFrame.new(0.5, -1, 0), up / 2),
	part("RightLowerLeg", Vector3.new(1, 1, 1), 5, CFrame.new(0, -0.5, 0), up / 2),
	part("RightFoot", Vector3.new(1, 0, 1), 6, CFrame.new(0, -0.5, 0), Vector3.zero),
	part("RightUpperArm", Vector3.new(0.4, 1, 0.4), 1, CFrame.new(1.5, 1, 0), up / 2),
	part("RightWrist", Vector3.new(0.4, 0.1, 0.4), 8, CFrame.new(0, -0.5, 0), up / 20),
	part("RightHand", Vector3.new(0.4, 0.4, 0.4), 9, CFrame.new(0, -0.05, 0), up / 5),
}
local ROOT = CFrame.new(0, 3, 0)

-- `poses(t)` gives the X angle of a part by its index, or a CFrame.
local function told(poses, options)
	options = options or {}
	local rig = { parts = PARTS, height = 5, inPlace = not options.world, loops = options.loops, paces = options.loops or options.paces }
	local frames, lines = {}, {}
	for number = 0, 60 do
		local t, turned = number / 60, {}
		for index, by in poses(t) do
			turned[index] = if type(by) == "number" then CFrame.Angles(math.rad(by), 0, 0) else by
		end
		local root = if options.world then options.world(t) else ROOT
		frames[number + 1] = { t = t, places = Motion.pose(PARTS, root, turned), floors = table.create(#PARTS, options.floor or 0) }
	end
	local facts = Motion.judge(rig, frames, function(weight, text)
		table.insert(lines, { weight, text })
	end)
	table.sort(lines, function(a, b)
		return a[1] > b[1]
	end)
	for index, line in lines do
		lines[index] = line[2]
	end
	return table.concat(lines, " | "), facts
end

local function holds(name, text, ...)
	for _, wanted in { ... } do
		assert(text:find(wanted, 1, true), `{name}: no "{wanted}" in "{text}"`)
	end
end
local function clean(name, text)
	assert(text == "", `{name}: {text}`)
end

local function swing(t, phase)
	return 30 * math.cos(2 * math.pi * (t + phase))
end
-- The foot goes back while it is down and is lifted on its way forward.
local function walk(sign)
	return function(t)
		local function knee(phase)
			return -50 * math.max(0, math.sin(2 * math.pi * (t + phase + 0.5)))
		end
		local left, right = sign * swing(t, 0), sign * swing(t, 0.5)
		return { [2] = left, [3] = knee(0), [4] = -left - knee(0), [5] = right, [6] = knee(0.5), [7] = -right - knee(0.5) }
	end
end
local still = function()
	return {}
end

do
	local text, facts = told(walk(1), { loops = true })
	assert(facts.stride and facts.stride > 3 and facts.stride < 12, `a walk has a pace: {facts.stride}`)
	assert(not text:find("backward"), text)
	holds("legs that swing the wrong way", (told(walk(-1), { loops = true })), "walks backward")
	holds("nothing moves", (told(still)), "nothing in it moves")
	clean("a body that stands still in a running game says no more than that", (string.gsub((told(still, { world = function()
		return ROOT
	end })), "nothing in it moves", "")))
	holds("a knee bent forward", (told(function(t)
		return { [3] = 60 * t }
	end)), "LeftLowerLeg bends 60 degrees the wrong way at 1.00 s", "negative")
	holds("a loop that does not close", (told(function(t)
		return { [10] = 40 * t }
	end, { loops = true })), "RightHand jumps 40 degrees where the loop starts again")
	holds("a turn within one frame", (told(function(t)
		return { [10] = if t > 0.5 then 80 else 0 }
	end)), "RightHand turns 80 degrees within one frame at 0.52 s")
	clean("a walk with something on it that ends elsewhere", (told(function(t)
		local turned = walk(1)(t)
		turned[8] = 40 * t
		return turned
	end, { paces = true })))
	holds("a linear swing", (told(function(t)
		return { [10] = 60 * math.abs(1 - 4 * math.abs(t - 0.5)) }
	end, { loops = true })), "RightHand turns back at full speed at 0.25", "EasingStyle Cubic")
	holds("a hand in the body", (told(function(t)
		return { [8] = CFrame.new(-1.5 * math.sin(math.pi * t), 0, 0) }
	end)), "RightHand goes through HumanoidRootPart")
	holds("a crouch without knees", (told(function(t)
		return { [2] = CFrame.new(0, -0.5 * math.sin(math.pi * t), 0) }
	end)), "LeftFoot goes 0.5 studs into the ground at 0.50 s")
	holds("a rig that hangs in the air", (told(function(t)
		return { [10] = swing(t, 0) }
	end, { floor = -1 })), "its lowest foot stays 1.0 studs above it")
	holds("feet that slide in the world", (told(function(t)
		return { [10] = swing(t, 0) }
	end, { world = function(t)
		return ROOT * CFrame.new(0, 0, -4 * t)
	end })), "LeftFoot slides 4.0 studs while it is on the ground, 0.00 to 1.00 s; RightFoot too")
	clean("a landing in a running game", (told(function(t)
		return { [10] = swing(t, 0) }
	end, { world = function(t)
		local after = math.max(t - 0.5, 0)
		return ROOT * CFrame.new(0, if after > 0 and after < 0.15 then -0.5 else 0, -20 * math.min(after, 0.15))
	end })))
	clean("feet that shuffle once a body has stopped", (told(function(t)
		local shuffles = CFrame.new(0, 0, -8 * math.clamp(t - 0.5, 0, 0.2))
		return { [2] = shuffles, [5] = shuffles }
	end, { world = function(t)
		return ROOT * CFrame.new(0, if t < 0.35 then 0.5 else 0, -10 * math.min(t, 0.5))
	end })))
end

local function filmed(path, played)
	local frames, lines = {}, {}
	for number = 0, 120 do
		local t = number / 60
		local place, through = path(t, number)
		frames[number + 1] = { t = t, place = place, scripted = not played, through = through }
	end
	local shots, shake = Motion.camera(frames, function(_, text, other)
		table.insert(lines, if other then text:format(other) else text)
	end)
	return table.concat(lines, " | "), shots, shake
end
do
	local function eased(t)
		return t * t * (3 - 2 * t)
	end
	local function dragged(t, along)
		local right, left = along(math.clamp((t - 0.4) / 0.4, 0, 1)), along(math.clamp((t - 1.1) / 0.4, 0, 1))
		return CFrame.new(0, 5, -16 * t) * CFrame.Angles(0, 2.5 * left - 1.7 * right, 0) * CFrame.Angles(-0.3 - 0.2 * left, 0, 0)
			* CFrame.new(0, 0, 13)
	end
	local text, shots, shake = filmed(function(t)
		return CFrame.new(20 * eased(math.min(t, 1)), 5, if t > 1.5 then 300 else 0)
	end)
	clean("a smooth move and a cut", text)
	assert(#shots == 2 and shots[2] == "1.5 to 2.0 s" and shake == nil, table.concat(shots, ", "))
	for name, row in {
		["a shake in two axes"] = { function(t)
			local by = if t > 0.5 and t < 0.8 then 0.8 - t else 0
			return CFrame.new(5 * t, 2 * by * math.sin(75 * t), 0) * CFrame.Angles(0, 0, 0.2 * by * math.sin(60 * t))
		end, "0.5%d to 0.%d+ s, by up to 0.%d studs and %d.%d degrees" },
		["smooth noise"] = { function(t)
			local by = math.max(0, 0.4 - math.abs(t - 1))
			return CFrame.new(by * math.sin(40 * t), by * math.cos(47 * t), 0)
		end, "0.6%d to 1.%d+ s, by up to 0.%d studs" },
		["two cuts of a camera that drives on"] = { function(t)
			local drive = CFrame.new(4 * t, 0.5 * t, 6 * t) * CFrame.Angles(0.1 * t, 0.2 * t, 0)
			return if t > 0.5 and t < 1.2 then CFrame.new(-600, -40, -300) * CFrame.Angles(-1, -2, 0) * drive else drive
		end },
		["a camera thrown between two places"] = { function(t, number)
			return CFrame.new(if t > 1 and number % 2 == 0 then 40 else 0, 5, 0)
		end, "1.0%d to 2.00 s, by up to %d+.%d studs" },
		["a look around and back"] = { function(t)
			return CFrame.Angles(0, 0.5 * math.sin(4 * t), 0) + Vector3.new(0, 0.1 * math.sin(12 * t), 0)
		end },
		["a player who runs and drags the view one way, then the other"] = { function(t)
			return dragged(t, eased)
		end },
		["a drag that some frames see nothing of"] = { function(t)
			return dragged(t, function(way)
				return math.round(way * 12) / 12
			end)
		end },
	} do
		local told = select(3, filmed(row[1], name:find("drag")))
		assert(if row[2] then told and #told == 1 and told[1]:find(row[2]) else told == nil, `{name}: {table.concat(told or {}, " | ")}`)
	end
	holds("a move without easing", (filmed(function(t)
		return CFrame.new(20 * math.clamp(t - 0.5, 0, 1), 5, 0)
	end)), "starts dead at 0.52 s, at 20 studs a second", "stops dead at 1.50 s")
	holds("a camera moved every second frame", (filmed(function(_, number)
		return CFrame.new(0.3 * (number // 2 + number % 2 * 0.02), 5, 0)
	end)), "stands still in 5", "BindToRenderStep")
	local function hit(stays)
		return (filmed(function(t)
			local by = if t > 0.5 and t < 0.9 then 0.9 - t else 0
			return CFrame.Angles(0.15 * by * math.sin(60 * t) + (if t > 0.5 then stays * math.min(t - 0.5, 0.2) else 0), 0, 0)
		end))
	end
	clean("a hit after which the view comes back", hit(0))
	holds("a hit that leaves the view turned", hit(0.6), "the view stays turned by 7 degrees after the shake that ends at 0.")
	holds("a wall and a tilt", (filmed(function(t, number)
		return CFrame.new(20 * eased(t / 2), 5, 0) * CFrame.Angles(0, 0, math.rad(20 * t)), if number == 60 then "Workspace.Wall" else nil
	end)), "the camera goes through Workspace.Wall at 1.00 s", "tilted 40 degrees at 2.00 s")
	holds("a hedge", (filmed(function(t, number)
		return CFrame.new(20 * eased(t / 2), 5, 0), if number % 12 == 0 and number > 0 then `Bush{math.min(number // 12, 6)}` else nil
	end)), "the camera goes through Bush1 at 0.20 s, then Bush2, Bush3, Bush4 and 2 more until 1.20 s")
	assert(select(2, filmed(function()
		return CFrame.new()
	end)) ~= nil, "a still shot is a shot")
end
do
	local follows = "Ann"
	local report, stop = Motion.create({ followed = function()
		return follows, follows ~= "Ann"
	end }).watch(nil)
	local steps, frame = services.RunService.PreAnimation, services.Workspace.CurrentCamera
	for number = 1, 60 do
		follows = if number > 48 then "nothing" else "Ann"
		frame.CFrame = CFrame.new(0, if number > 30 and number < 40 then 0.2 * (-1) ^ number else 0, 0)
		steps.fire(1 / 60)
	end
	stop()
	assert(next(steps.connected) == nil, "a watch ends whole")
	local lines, facts = report(0.4, 5)
	assert(#lines == 1 and lines[1].t == "the camera follows nothing 0.42 to 0.60 s", lines[1] and lines[1].t)
	assert(table.concat(facts.follows, " | ") == "Ann 0.02 to 0.40 s | nothing 0.42 to 0.60 s", table.concat(facts.follows, " | "))
	local said = facts.shake and table.concat(facts.shake, " | ")
	assert(said == "0.10 to 0.27 s, by up to 0.2 studs and 0.0 degrees", said)
end
do
	local root = { Position = Vector3.zero }
	local humanoid = { RootPart = root, MoveDirection = Vector3.xAxis, WalkSpeed = 16, Sit = false }
	services.Players = { LocalPlayer = { Character = { FindFirstChildOfClass = function()
		return humanoid
	end } } }
	local steps, wall = services.RunService.PreAnimation, { Instance = { Name = "Wall" } }
	local before = services.Workspace.Raycast
	services.Workspace.Raycast = function(_, from)
		return if from.X > 9 then wall else nil
	end
	local report, stop = Motion.create({ followed = function()
		return "Ann", false
	end, pathOf = function(part)
		return part
	end }).watch(nil)
	for number = 1, 240 do
		-- Ten studs of way, two seconds before a wall, then on again.
		root.Position = Vector3.new(if number <= 60 then number / 6 elseif number <= 180 then 10 else (number - 120) / 6, 0, 0)
		steps.fire(1 / 60)
	end
	stop()
	services.Workspace.Raycast, services.Players = before, nil
	local lines = report(0, 5)
	assert(#lines == 1 and string.find(lines[1].t, "^the player walked on the spot 0.%d+ to 3.%d+ s, against Wall$"), lines[1] and lines[1].t)
end
do
	local KINDS = { Motor6D = "JointInstance", Part = "BasePart" }
	local function add(class, parent, name, values)
		local made = values or {}
		made.ClassName, made.Name, made.Parent, made.inside = class, name or class, parent, {}
		local function first(field, value)
			for _, one in made:GetDescendants() do
				if one[field] == value then
					return one
				end
			end
			return nil
		end
		function made:GetDescendants()
			return self.inside
		end
		function made:QueryDescendants()
			return {}
		end
		function made:IsDescendantOf()
			return true
		end
		function made:IsA(kind)
			return kind == class or kind == KINDS[class]
		end
		function made:FindFirstChild(wanted)
			return first("Name", wanted)
		end
		function made:FindFirstChildOfClass(wanted)
			return first("ClassName", wanted)
		end
		local above = parent
		while above do
			table.insert(above.inside, made)
			above = above.Parent
		end
		return made
	end
	local rig = add("Model", nil, "Bot")
	local function limb(name)
		return add("Part", rig, name, { Size = Vector3.one, CFrame = CFrame.new(), Position = Vector3.zero })
	end
	local tracks
	add("Motor6D", rig, "Waist", { Part0 = limb("HumanoidRootPart"), Part1 = limb("Body"), C0 = CFrame.new(), C1 = CFrame.new() })
	add("Animator", add("AnimationController", rig), nil, { GetPlayingAnimationTracks = function()
		return tracks
	end })
	local function track(holder, name, id, length, weight)
		local animation = add("Animation", holder, name, { AnimationId = id })
		return { Animation = animation, Length = length, WeightCurrent = weight, Speed = 1 }
	end
	tracks = {
		track(add("StringValue", nil, "idle"), "Animation1", "rbxassetid://1", 2, 1),
		track(add("StringValue", nil, "mood"), "Animation1", "rbxassetid://2", 0, 1),
		track(nil, "Slash", "rbxassetid://3", 0, 0),
	}
	services.Workspace.Raycast = function() end
	services.RunService.Heartbeat = signal()
	services.ContentProvider = { GetAssetFetchStatus = function(_, id)
		return roblox.Enum.AssetFetchStatus[if id == "rbxassetid://2" then "Success" else "Failure"]
	end }
	local report, stop = Motion.create({ markersOf = function()
		return {}
	end }).watch(rig)
	for _ = 1, 10 do
		services.RunService.Heartbeat.fire(1 / 60)
	end
	stop()
	local lines, facts = report(0, 5)
	local wrong = {}
	for _, line in lines do
		table.insert(wrong, line.t)
	end
	holds("one that did not load", table.concat(wrong, " | "), "plays Slash, whose rbxassetid://3 did not load")
	assert(#wrong == 2, `a pose that loaded is no fault: {table.concat(wrong, " | ")}`)
	local hit, heard = signal(), nil
	tracks = { track(nil, "Swing", "rbxassetid://4", 1, 1) }
	tracks[1].GetMarkerReachedSignal = function(_, marker)
		heard = marker
		return hit
	end
	report, stop = Motion.create({ markersOf = function()
		return { { "Hit", 0.05 } }
	end }).watch(rig)
	for frame = 1, 10 do
		services.RunService.Heartbeat.fire(1 / 60)
		if frame == 6 then hit.fire() end
	end
	stop()
	local _, swing = report(0, 5)
	assert(heard == "Hit" and swing.played[1] == 'Swing 0.02 to 0.17 s, marker "Hit" at 0.10 s', swing.played[1])
	assert(next(hit.connected) == nil, "the marker is heard no longer")
	assert(table.concat(facts.played, " | ") == "idle 0.02 to 0.17 s | mood 0.02 to 0.17 s", table.concat(facts.played, " | "))
end

-- What keeps a rig from moving as it should, of a rig made for it.
do
	local Thing = {}
	Thing.__index = Thing
	local function new(class, parent, more)
		local one = setmetatable(more or {}, Thing)
		one.ClassName, one.Name, one.Parent, one.children = class, one.Name or class, parent, {}
		if parent then table.insert(parent.children, one) end
		return one
	end
	function Thing:IsA(class)
		return self.ClassName == class or self.ClassName == "Part" and class == "BasePart" or self.ClassName == "Motor6D" and class == "JointInstance"
	end
	function Thing:GetDescendants()
		local found = {}
		for _, child in self.children do
			table.insert(found, child)
			table.move(child:GetDescendants(), 1, 1e3, #found + 1, found)
		end
		return found
	end
	function Thing:IsDescendantOf(above) return table.find(above:GetDescendants(), self) ~= nil end
	function Thing:QueryDescendants(class)
		local found = {}
		for _, one in self:GetDescendants() do
			if one:IsA(class) then table.insert(found, one) end
		end
		return found
	end
	function Thing:FindFirstChild(name)
		for _, one in self:GetDescendants() do
			if one.Name == name then return one end
		end
		return nil
	end
	function Thing:FindFirstChildOfClass(class) return self:QueryDescendants(class)[1] end
	Thing.FindFirstChildWhichIsA = Thing.FindFirstChildOfClass
	local function part(name, parent, y)
		return new("Part", parent, { Name = name, Size = Vector3.new(1, 1, 1), Anchored = false, CFrame = CFrame.new(0, y, 0), Position = Vector3.new(0, y, 0) })
	end
	local function rig(legs)
		local model, parts = new("Model", nil, { Name = "Guard" }), {}
		for index, name in { "HumanoidRootPart", "LeftUpperLeg", "LeftFoot", "RightFoot" } do
			parts[name] = part(name, model, 10 - index)
		end
		for name, above in { LeftUpperLeg = "HumanoidRootPart", LeftFoot = "LeftUpperLeg", RightFoot = "LeftUpperLeg" } do
			new("Motor6D", parts[name], { Name = name, Part0 = parts[above], Part1 = parts[name], C0 = CFrame.new(0, -1, 0), C1 = CFrame.new() })
		end
		new("Humanoid", model, { RigType = roblox.Enum.HumanoidRigType.R15, HipHeight = legs })
		return model, parts
	end
	local motion = Motion.create({ pathOf = function(one) return one.Name end })
	local function faults(model)
		local lines = {}
		for _, line in motion.rigFaults(model) do table.insert(lines, line.t) end
		return table.concat(lines, " | ")
	end
	-- The root is 1 stud high, and its feet end 2 studs below it.
	clean("a rig that is right", faults((rig(2))))
	holds("a rig that hangs", faults((rig(3))), "Guard: its HipHeight is 3.00 but its feet are 2.00 below its root, so it floats; set HipHeight to 2.00")
	holds("a rig that sinks", faults((rig(1))), "so it sinks into the ground; set HipHeight to 2.00")
	local model, parts = rig(2)
	parts.HumanoidRootPart.Anchored = true
	clean("a root that is held", faults(model))
	parts.LeftFoot.Anchored = true
	assert(faults(model) == "Guard: LeftFoot is Anchored, so no animation moves it; only the root may be", faults(model))
	for _, one in parts do one.Anchored = true end
	holds("all of it held", faults(model), " are Anchored, so no animation moves them; only the root may be")
	model, parts = rig(2)
	part("Hat", model, 9)
	holds("a part that nothing holds", faults(model), "Hat is joined to nothing and will fall off")
	part("Bag", model, 9)
	holds("two of them", faults(model), "Hat and 1 more parts are joined to nothing and will fall off")
	local crate = new("Model", nil, { Name = "Crate" })
	part("Side", crate, 1)
	part("Lid", crate, 2)
	clean("what is no rig", faults(crate))
end
