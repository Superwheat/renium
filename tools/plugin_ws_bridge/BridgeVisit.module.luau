local Players = game:GetService("Players")
local RunService = game:GetService("RunService")

local BridgeWhich = require(script.Parent.BridgeWhich)

local BridgeVisit = {}

local EYES = 5
local HEAD = Vector3.one * 1.5
-- One looks through what is as clear as this.
local CLEAR = 0.8
-- A box lower or narrower than this has no room for a player.
local LOWEST = 6
local NARROWEST = 4
local SPOTS = { -0.38, -0.19, 0, 0.19, 0.38 }
local TURNS = 32
local INDOOR_LENS = 80
-- The share of the directions with a wall in a room, the share of its floor that
-- one sees from one spot in it, and what is too near.
local WALLED = 0.6
local ROOMY = 0.35
local TOO_NEAR = 3
local PATIENCE_SECONDS = 12
-- Until nothing more of a thing shows, and at most once all of it is there.
local CALM_SECONDS = 0.3
local LATE_SECONDS = 1.5
local MOVING_SECONDS = 2.5
-- The thing the server means stands so near to where the server has it.
local SAME_STUDS = 30
local PUT_BACK_STUDS = 8
local FARTHEST_BESIDE = 60
local HIGHEST_STAND = 100

local function along(turn: number): Vector3
	local angle = turn * 2 * math.pi / TURNS
	return Vector3.new(math.sin(angle), 0, -math.cos(angle))
end

-- How far it is in the box from `spot` to its side in the direction `way`.
local function toSide(half: Vector3, spot: Vector3, way: Vector3): number
	local x = if math.abs(way.X) > 1e-6 then (math.sign(way.X) * half.X - spot.X) / way.X else math.huge
	local z = if math.abs(way.Z) > 1e-6 then (math.sign(way.Z) * half.Z - spot.Z) / way.Z else math.huge
	return math.min(x, z)
end

-- What is met first along `way` that one does not look through, without the
-- things in `unseen`.
function BridgeVisit.sight(unseen: { any })
	local params = RaycastParams.new()
	params.IgnoreWater = true
	params:AddToFilter(unseen)
	return function(start: Vector3, way: Vector3): RaycastResult?
		for _ = 1, 20 do
			local hit = workspace:Raycast(start, way, params)
			if hit == nil or hit.Instance.Transparency < CLEAR then
				return hit
			end
			params:AddToFilter(hit.Instance)
		end
		return nil
	end
end

-- Where in an upright box, in its own space, the eyes of a player see most of
-- it, where to they look, and whether it is one room and not a house of
-- several. Nil where nobody can stand in it or it has no walls. `unseen` is not
-- in the way.
function BridgeVisit.inside(box: CFrame, size: Vector3, unseen: { any }, fov: number?, aspect: number)
	if size.Y < LOWEST or math.min(size.X, size.Z) < NARROWEST then
		return nil
	end
	local sight, others = BridgeVisit.sight(unseen), OverlapParams.new()
	others:AddToFilter(unseen)
	local function reach(from: Vector3, way: Vector3): number?
		local hit = sight(from, way)
		return hit and hit.Distance
	end
	local function free(at: Vector3): boolean
		for _, part in workspace:GetPartBoundsInBox(CFrame.new(at), HEAD, others) do
			if part.Transparency < CLEAR then
				return false
			end
		end
		return true
	end
	local half, lens = size / 2, fov or INDOOR_LENS
	local wide = math.atan(math.tan(math.rad(lens) / 2) * aspect)
	local window = math.clamp(math.floor(wide * TURNS / (2 * math.pi)), 1, TURNS // 2 - 1)
	local best
	for _, x in SPOTS do
		for _, z in SPOTS do
			local from = Vector3.new(x * size.X, math.min(EYES + 2, size.Y - 0.5) - half.Y, z * size.Z)
			local drop = reach(box * from, -Vector3.yAxis * (from.Y + half.Y + 1))
			local floor = from - Vector3.yAxis * (drop or 0)
			local eyes = floor + Vector3.yAxis * EYES
			if drop == nil or eyes.Y > half.Y or not free(box * eyes) or reach(box * (floor + Vector3.yAxis / 2), Vector3.yAxis * EYES) then
				continue
			end
			local ways, walls, area = {}, 0, 0
			for turn = 1, TURNS do
				local way = along(turn)
				local most = toSide(half, eyes, way) + 1
				local far = reach(box * eyes, box:VectorToWorldSpace(way) * most)
				ways[turn] = math.min(far or most, most)
				walls += if far then 1 else 0
				area += math.pi / TURNS * ways[turn] ^ 2
			end
			for turn = 1, if walls >= WALLED * TURNS then TURNS else 0 do
				local seen, near, deep = 0, 0, 0
				for beside = turn - window, turn + window do
					local far = ways[(beside - 1) % TURNS + 1]
					seen += far ^ 2
					near += if far < TOO_NEAR then 1 else 0
					deep = math.max(deep, far)
				end
				seen *= math.max(0, 1 - 2 * near / (2 * window + 1))
				if best == nil or seen > best.seen then
					local far = math.max(0.7 * deep, 4)
					local at = floor + along(turn) * far + Vector3.yAxis * math.max(3.5, 0.35 * size.Y * math.min(1, far / size.Y))
					best = { position = eyes, feet = floor, at = at, fov = lens, seen = seen, isRoom = area >= ROOMY * size.X * size.Z }
				end
			end
		end
	end
	return best
end

local function partsOf(thing): { any }
	local parts = thing:QueryDescendants("BasePart")
	if thing:IsA("BasePart") then
		table.insert(parts, thing)
	end
	return parts
end

local function drawnOf(thing): (number, number)
	local parts, drawn = partsOf(thing), 0
	for _, part in parts do
		drawn += if part.Transparency < 1 and part.LocalTransparencyModifier < 1 then 1 else 0
	end
	return #parts, drawn
end

-- `context`: `all(path)` gives the things at a path, or nil and why there are
-- none.
function BridgeVisit.create(context)
	local api = {}

	-- Holds the player where they are put, out of sight, until `undo` puts them
	-- back.
	local function carry(player, undo)
		local model = player.Character
		local humanoid = model and model:FindFirstChildOfClass("Humanoid")
		local root = humanoid and humanoid.RootPart
		if root == nil or humanoid.Health <= 0 then
			return nil, "the player has no living character now, so what the game shows only near them is missing"
		elseif humanoid.SeatPart then
			return nil, `the player sits on {humanoid.SeatPart:GetFullName()} and stayed there, so what the game shows only near them is missing`
		end
		local own, held, taken = model:GetPivot(), root.CFrame, nil
		local rides = root.CFrame:ToObjectSpace(own)
		local leg = model:FindFirstChild("Left Leg")
		local stand = humanoid.HipHeight + root.Size.Y / 2 + (if leg then leg.Size.Y else 0)
		local function place()
			model:PivotTo(held * rides)
			root.AssemblyLinearVelocity, root.AssemblyAngularVelocity = Vector3.zero, Vector3.zero
		end
		local shown = {}
		for _, part in model:QueryDescendants("BasePart, Decal") do
			shown[part] = part.LocalTransparencyModifier
		end
		local hiding = RunService.RenderStepped:Connect(function()
			for part in shown do
				part.LocalTransparencyModifier = 1
			end
		end)
		local holding = RunService.Heartbeat:Connect(function()
			if taken or not root:IsDescendantOf(workspace) then
				return
			elseif (root.Position - held.Position).Magnitude > PUT_BACK_STUDS then
				taken = root.Position
				return
			end
			place()
		end)
		table.insert(undo, function()
			hiding:Disconnect()
			holding:Disconnect()
			for part, before in shown do
				part.LocalTransparencyModifier = before
			end
			if not taken and root:IsDescendantOf(workspace) then
				held = own * rides:Inverse()
				place()
			end
		end)
		local cast = RaycastParams.new()
		cast.FilterDescendantsInstances = { model }
		cast.RespectCanCollide = true
		return {
			model = model,
			-- On the floor below their eyes, if there is one.
			to = function(eyes: Vector3)
				local floor = workspace:Raycast(eyes, -Vector3.yAxis * HIGHEST_STAND, cast)
				local feet = if floor then floor.Position else eyes - Vector3.yAxis * EYES
				held = held.Rotation + feet + Vector3.yAxis * (stand + 0.05)
				if not taken then
					place()
				end
			end,
			taken = function(): Vector3?
				return taken
			end,
		}
	end

	-- Finds the thing at `params.path`, of several the one that is number
	-- `params.visit` by its distance from the player, and in a test brings the
	-- player there until all of it shows. `params.spots` is where the server has
	-- them, each with the number of its parts, and `params.lacks` why it has none.
	-- `eyesFor(thing, model)` is from where the picture will be taken.
	function api.bring(params, undo, eyesFor)
		local notes = {}
		local player = if RunService:IsRunning() then Players.LocalPlayer else nil
		local character = player and player.Character
		local from = if character then character:GetPivot().Position else workspace.CurrentCamera.CFrame.Position
		local function byDistance(list, placeOf)
			local places = {}
			for _, one in list do
				local place = placeOf(one)
				if place then
					table.insert(places, { one = one, place = place, away = (place - from).Magnitude })
				end
			end
			table.sort(places, function(a, b)
				return a.away < b.away
			end)
			return places
		end
		local found, problem = context.all(params.path)
		local list = if params.spots
			then byDistance(params.spots, function(spot)
				return Vector3.new(spot[1], spot[2], spot[3])
			end)
			else byDistance(found or {}, BridgeWhich.placeOf)
		local meant = list[params.visit]
		if meant == nil then
			error(if #list > 0
				then `there {if #list == 1 then "is" else "are"} only {#list} of {params.path}, and this is asked for as number {params.visit}`
				else params.lacks or problem or `{params.path} has nothing to look at`, 0)
		elseif #list > 1 then
			table.insert(notes, `number {params.visit} of {#list} by distance from {if character then "the player" else "the camera"}`)
		end
		if player == nil then
			return meant.one, notes, nil
		end

		local function here()
			if not params.spots then
				return meant.one
			end
			local nearest, distance = nil, SAME_STUDS
			for _, thing in context.all(params.path) or {} do
				local place = BridgeWhich.placeOf(thing)
				local away = if place then (place - meant.place).Magnitude else math.huge
				if away < distance then
					nearest, distance = thing, away
				end
			end
			return nearest
		end
		local parts = if params.spots then meant.one[4] else 0
		local deadline = os.clock() + PATIENCE_SECONDS
		local carried, stays = carry(player, undo)
		table.insert(notes, stays)
		local target, eyes, count = here(), nil, 0
		local function settle()
			local since, still, last = os.clock(), os.clock(), nil
			while true do
				task.wait()
				target = if target and target:IsDescendantOf(workspace) then target else here()
				local now, all = os.clock(), false
				if target then
					local drawn
					count, drawn = drawnOf(target)
					all = count >= parts
					if last ~= drawn then
						last, still = drawn, now
					end
				end
				if target and now - still > (if all then CALM_SECONDS else LATE_SECONDS) or all and now - since > MOVING_SECONDS or now > deadline then
					return
				end
			end
		end
		for _ = 1, if carried then 3 else 0 do
			local place = if target then BridgeWhich.placeOf(target) or meant.place else meant.place
			local sees = if target then eyesFor(target, carried.model) else nil
			local way = if sees then sees - place else Vector3.yAxis * EYES
			local to = place + if way.Magnitude > FARTHEST_BESIDE then way.Unit * FARTHEST_BESIDE else way
			if eyes and (to - eyes).Magnitude < PUT_BACK_STUDS then
				break
			end
			eyes = to
			carried.to(eyes)
			if workspace.StreamingEnabled then
				pcall(player.RequestStreamAroundAsync, player, eyes, math.max(deadline - os.clock(), 1))
				carried.to(eyes)
			end
			settle()
		end
		if target == nil then
			local at = meant.place
			error(string.format("the server has it at %.0f, %.0f, %.0f, and this client does not get it: the game removes or hides it here", at.X, at.Y, at.Z), 0)
		elseif count < parts and carried then
			table.insert(notes, `only {count} of its {parts} parts came to this client`)
		end
		local taken = carried and carried.taken()
		if taken then
			table.insert(notes, string.format("the game moved the player away from there, to %.0f, %.0f, %.0f", taken.X, taken.Y, taken.Z))
		end
		return target, notes, carried and carried.model
	end

	return api
end

return BridgeVisit
