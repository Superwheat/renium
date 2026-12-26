local BridgeWalk = {}

local STEP_SECONDS = 1 / 30
local PLAN_SLICE_SECONDS = 0.012
local PATIENCE_SECONDS = 10
local RESPAWN_SECONDS = 15
-- What a search in Edit may cost: a target nothing leads to is looked for all
-- over the place first.
local PLAN_SECONDS = 4
local MAX_STRIKES = 4
local MAX_CELLS = 30000
local HEURISTIC_WEIGHT = 1.5
local NEAR_TRAP_COST = 30
local TRAP_COST = 180
local JUMP_COST = 4
local RISKY_JUMP_COST = 150
local SCRAPING_JUMP_COST = 40
local CHEST_DEPTH = 1.25
local BESIDE_COST = 20
local LANDING_WEIGHT = 4
local MAX_JUMP_RANGE = 24
local DEEPEST_DROP = 60
local AIR_BRAKING = 144
local TOUCH_REACH = 1.6
local MOVE_TO_STOP = 1
local HIGHEST = 7000
local JUMP_POWER_SPEED = math.sqrt(2 * 196.2 * 7.2) / 50
-- How far below its feet a Humanoid touches what its middle walks over.
local TOUCH_BELOW = 2
local FOOTPRINT = Vector3.new(1, 0.2, 1)
local SHOULDERS = Vector3.new(1.6, 0.2, 1.6)
-- No script runs in Edit, so what hurts there is told by its name, its tags or
-- the folder it is in.
local DEADLY = { "kill", "lava", "spike", "hazard", "danger", "death", "deadly", "laser", "damage", "hurt", "acid" }

local DIRECTIONS = {}
for index = 0, 7 do
	local angle = index * math.pi / 4
	DIRECTIONS[index] = Vector3.new(math.round(math.cos(angle)), 0, math.round(math.sin(angle)))
end

local function up(height)
	return Vector3.new(0, height, 0)
end

local function flat(vector)
	return Vector3.new(vector.X, 0, vector.Z)
end

local function place(position)
	return string.format("%.1f,%.1f,%.1f", position.X, position.Y, position.Z)
end

-- The ground at X, Z: the highest of the terrain and its water, else of what
-- a player stands on.
function BridgeWalk.ground(x: number, z: number): Vector3?
	local cast = RaycastParams.new()
	cast.FilterType = Enum.RaycastFilterType.Include
	cast.FilterDescendantsInstances = { workspace.Terrain }
	local from, down = Vector3.new(x, HIGHEST, z), up(-2 * HIGHEST)
	local hit = workspace:Raycast(from, down, cast)
	if hit == nil then
		cast = RaycastParams.new()
		cast.RespectCanCollide = true
		hit = workspace:Raycast(from, down, cast)
	end
	return hit and hit.Position
end

local function priorityQueue()
	local buckets, lowest, count = {}, math.huge, 0
	local queue = {}
	function queue.push(cost, item)
		local slot = cost // 1
		buckets[slot] = buckets[slot] or {}
		table.insert(buckets[slot], item)
		lowest = math.min(lowest, slot)
		count += 1
	end
	function queue.pop()
		if count == 0 then
			return nil
		end
		while buckets[lowest] == nil or #buckets[lowest] == 0 do
			lowest += 1
		end
		count -= 1
		return table.remove(buckets[lowest])
	end
	return queue
end

-- `hips` is how high its root's lower side is, `above` how far its head
-- reaches over the middle of the root.
local function bodyOf(hips, rootHeight, above, speed, usesPower, power, height)
	local gravity = math.max(workspace.Gravity, 1)
	local jump = if usesPower then power * JUMP_POWER_SPEED else math.sqrt(2 * gravity * height)
	local stand = hips + rootHeight / 2
	local body = {
		stand = stand,
		step = hips * 0.75,
		top = stand + above,
		speed = speed,
		gravity = gravity,
		jump = jump,
		rise = jump * jump / (2 * gravity),
	}
	function body.airtime(climb, velocity)
		local inside = velocity * velocity - 2 * gravity * climb
		return if inside < 0 then nil else (velocity + math.sqrt(inside)) / gravity
	end
	function body.leap(climb)
		return speed * (body.airtime(climb, jump) or 0)
	end
	return body
end

local function measure(model, humanoid, root)
	local head = model:FindFirstChild("Head")
	local leg = model:FindFirstChild("Left Leg")
	local jumps = humanoid:GetStateEnabled(Enum.HumanoidStateType.Jumping)
	return bodyOf(
		math.max(humanoid.HipHeight + (if leg then leg.Size.Y else 0), 0.5),
		root.Size.Y,
		if head then head.Position.Y + head.Size.Y / 2 - root.Position.Y else root.Size.Y / 2,
		humanoid.WalkSpeed,
		humanoid.UseJumpPower,
		if jumps then humanoid.JumpPower else 0,
		if jumps then humanoid.JumpHeight else 0
	)
end

-- What a player of this place will walk with, from its settings.
local function starterBody()
	local starter = game:GetService("StarterPlayer")
	local own = starter:FindFirstChild("StarterCharacter")
	local humanoid = own and own:FindFirstChildOfClass("Humanoid")
	if humanoid and humanoid.RootPart then
		return measure(own, humanoid, humanoid.RootPart)
	end
	return bodyOf(2, 2, 2.2, starter.CharacterWalkSpeed, starter.CharacterUseJumpPower, starter.CharacterJumpPower, starter.CharacterJumpHeight)
end

local function surroundings(body, root, characters, traps)
	local cast = RaycastParams.new()
	cast.FilterType = Enum.RaycastFilterType.Exclude
	cast.FilterDescendantsInstances = characters
	cast.RespectCanCollide = true
	cast.CollisionGroup = root.CollisionGroup
	local overlap = OverlapParams.new()
	overlap.FilterType = Enum.RaycastFilterType.Include
	overlap.FilterDescendantsInstances = traps
	local column = Vector3.new(0.2, body.top - body.step, 0.2)

	local function trapsWithin(feet, width, below)
		local size = Vector3.new(width, body.top + 0.4 + below, width)
		return workspace:GetPartBoundsInBox(CFrame.new(feet + up((body.top - below) / 2)), size, overlap)
	end

	local world = {}
	function world.floor(feet, above, below)
		local origin = feet + up(above + FOOTPRINT.Y / 2)
		local hit = workspace:Blockcast(CFrame.new(origin), FOOTPRINT, up(-above - below), cast)
		if hit then
			return feet.Y + above - hit.Distance, hit.Instance
		end
		return nil
	end
	function world.supported(feet)
		return workspace:Raycast(feet + up(body.step), up(-body.step - 1), cast) ~= nil
	end
	function world.blocked(feet, offset)
		return workspace:Blockcast(CFrame.new(feet + up(body.step + column.Y / 2)), column, offset, cast)
	end
	function world.ceiling(feet, climb)
		return workspace:Blockcast(CFrame.new(feet + up(body.top - SHOULDERS.Y / 2)), SHOULDERS, up(climb), cast)
	end
	-- With `walks` also those that lie under an edge, close enough to touch.
	function world.traps(feet, walks)
		local costs = {}
		local found = if #traps > 0 then trapsWithin(feet, 4, if walks then TOUCH_BELOW else 0) else {}
		if walks and #found > 0 then
			found = trapsWithin(feet, 4, 0)
			for index = 0, 6, 2 do
				if not world.supported(feet + DIRECTIONS[index] / 2) then
					found = trapsWithin(feet, 4, TOUCH_BELOW)
				end
			end
		end
		for _, trap in found do
			costs[trap] = NEAR_TRAP_COST
		end
		for _, trap in if #found > 0 then trapsWithin(feet, 2.4, 0) else {} do
			costs[trap] = TRAP_COST
		end
		return costs
	end
	return world
end

local function trapCost(traps, known, alsoKnown)
	local total = 0
	for trap, cost in traps do
		total += math.max(0, cost - math.max(known[trap] or 0, alsoKnown[trap] or 0))
	end
	return total
end

local function nearestWithin(part, point, inset)
	local half = (part.Size / 2 - Vector3.new(inset, inset, inset)):Max(Vector3.zero)
	return part.CFrame:PointToWorldSpace(part.CFrame:PointToObjectSpace(point):Max(-half):Min(half))
end

local function inward(floor, position, inset)
	local shift = flat(nearestWithin(floor, position, inset) - position)
	return if shift.Magnitude < 3 then shift else Vector3.zero
end

local function nearestOffset(parts, feet, height)
	local nearest = nil
	for _, part in parts do
		local point, offset = feet + up(height / 2), nil
		for _ = 1, 3 do
			local surface = nearestWithin(part, point, 0)
			point = Vector3.new(feet.X, math.clamp(surface.Y, feet.Y, feet.Y + height), feet.Z)
			offset = surface - point
		end
		if nearest == nil or offset.Magnitude < nearest.Magnitude then
			nearest = offset
		end
	end
	return nearest
end

local function goalOf(target, body, near)
	local parts, box
	if typeof(target) == "Vector3" then
		parts = { { CFrame = CFrame.new(target), Size = up(6) } }
	elseif typeof(target) == "Vector2" then
		parts = { { CFrame = CFrame.new(target.X, 0, target.Y), Size = up(2 * HIGHEST) } }
	elseif target:IsA("BasePart") then
		parts = { target }
	else
		parts, box = {}, {}
		for _, descendant in target:GetDescendants() do
			if descendant:IsA("BasePart") then
				table.insert(parts, descendant)
			end
		end
	end
	local solid = if box == nil and typeof(target) == "Instance" then target.CanCollide else nil
	local goal = { passable = solid == false, top = if solid and near == 0 then target else nil }
	goal.onto = goal.top ~= nil
	function goal.follow()
		if box then
			box.CFrame, box.Size = target:GetBoundingBox()
		end
	end
	function goal.distance(feet)
		return nearestOffset(if box then { box } else parts, feet, body.top - 0.5).Magnitude
	end
	function goal.offset(feet)
		local offset = if box then nearestOffset({ box }, feet, body.top - 0.5) else nil
		return if offset and (offset.Magnitude > 2 * TOUCH_REACH or #parts == 0)
			then offset
			else nearestOffset(parts, feet, body.top - 0.5)
	end
	function goal.near(feet, slack)
		local offset = goal.offset(feet)
		local overhead = if goal.passable then body.rise * 0.9 else 0.2
		return offset.Magnitude <= near + slack
			or flat(offset).Magnitude <= TOUCH_REACH + slack and offset.Y < overhead + slack and offset.Y > -0.2 - slack
	end
	goal.follow()
	return goal
end

local function fly(world, body, takeoff, landing, jump)
	local feet, velocity, traps, scrapes = takeoff, jump, {}, false
	while velocity > 0 or feet.Y > landing.Y - 4 do
		local ahead = flat(landing - feet)
		if ahead.Magnitude > 0.01 then
			local move = ahead.Unit * math.min(body.speed * STEP_SECONDS, ahead.Magnitude)
			scrapes = scrapes or velocity > 0 and world.blocked(feet, move + ahead.Unit * CHEST_DEPTH) ~= nil
			if not world.blocked(feet, move) then
				feet += move
			elseif velocity <= 0 then
				return nil
			end
		end
		local climb = velocity * STEP_SECONDS - body.gravity * STEP_SECONDS * STEP_SECONDS / 2
		velocity -= body.gravity * STEP_SECONDS
		if climb > 0 then
			if world.ceiling(feet, climb) then
				velocity = -body.gravity * STEP_SECONDS
			else
				feet += up(climb)
			end
		else
			local height = world.floor(feet, math.min(body.step, 0.3 - climb), -climb)
			if height == nil then
				feet += up(climb)
			elseif math.abs(height - landing.Y) < 1 and flat(landing - feet).Magnitude < 1 then
				return traps, scrapes
			elseif jump > 0 or height < takeoff.Y - body.step or ahead.Magnitude <= 0.01 then
				return nil
			else
				feet = Vector3.new(feet.X, height, feet.Z)
				velocity = 0
			end
		end
		for trap, cost in world.traps(feet) do
			traps[trap] = math.max(cost, traps[trap] or 0)
		end
	end
	return nil
end

local function cellKey(feet)
	return math.round(feet.X) + 2 ^ 17 + (math.round(feet.Z) + 2 ^ 17) * 2 ^ 18 + (feet.Y // 2 + 2 ^ 16) * 2 ^ 36
end

local function planRoute(world, body, start, goal, penalties, pause)
	local open = priorityQueue()
	local cells, closed, best, landings, ring = {}, {}, {}, {}, {}
	local closest, closestGap = nil, math.huge

	local range = math.min(math.ceil(body.speed * (body.airtime(-6, body.jump) :: number)) + 1, MAX_JUMP_RANGE)
	for x = -range, range do
		for z = -range, range do
			local offset, angle = Vector3.new(x, 0, z), math.atan2(z, x)
			if offset.Magnitude > 0 and offset.Magnitude <= range then
				table.insert(ring, {
					offset = offset,
					distance = offset.Magnitude,
					heading = math.round(angle * 4 / math.pi) % 8,
					slot = math.round(angle * 12 / math.pi) % 24,
				})
			end
		end
	end

	local function cellAt(feet)
		local key = cellKey(feet)
		local cell = cells[key]
		if cell == nil then
			local cost = (penalties[key] or 0) + (if world.supported(feet) then 0 else 2)
			if world.ceiling(feet - up(body.top - body.step), body.top - body.step) then
				cost = math.huge
			end
			for _, axis in { Vector3.new(2, 0, 0), Vector3.new(0, 0, 2) } do
				local room = 0
				for _, side in { axis, -axis } do
					local hit = world.blocked(feet, side)
					local free = if hit then hit.Distance else 2
					room += free
					cost += if free < 1 then 2 else 0
				end
				if room < 1.7 then
					cost = math.huge
				end
			end
			cell = { key = key, cost = cost, traps = world.traps(feet, true) }
			cells[key] = cell
		end
		return cell
	end

	local function push(node)
		if node.spot == nil then
			node.spot = node.feet + (if node.floor then inward(node.floor, node.feet, -0.25) else Vector3.zero)
			node.hold = node.floor and node.floor.CFrame:PointToObjectSpace(node.spot)
		end
		open.push(node.spent + HEURISTIC_WEIGHT * goal.distance(node.feet), node)
	end

	local function pushLeaps(node, headings)
		local choices, level = {}, math.round(node.feet.Y * 10)
		landings[level] = landings[level] or {}
		for _, leap in ring do
			if not headings[leap.heading] then
				continue
			end
			local key = cellKey(node.feet + leap.offset)
			local landing = landings[level][key]
			if landing == nil then
				local height, floor = world.floor(node.feet + leap.offset, math.max(body.rise, body.step), DEEPEST_DROP)
				landing = { height = height or math.huge, floor = floor }
				landings[level][key] = landing
			end
			local climb = landing.height - node.feet.Y
			local airtime = body.airtime(climb, body.jump)
			if airtime == nil or leap.distance > body.speed * airtime + 1.5 then
				continue
			end
			local slot = leap.slot + (landing.height // 3) * 24
			local spent = leap.distance + math.max(-climb, 0)
			local risk = if leap.distance > 0.95 * body.speed * airtime then RISKY_JUMP_COST else 0
			if choices[slot] and choices[slot].rank <= spent + risk then
				continue
			end
			local feet = node.feet + leap.offset + up(climb)
			local cell = cellAt(feet)
			spent += LANDING_WEIGHT * cell.cost + trapCost(cell.traps, node.traps, {})
			if spent < math.huge and (choices[slot] == nil or spent + risk < choices[slot].rank) then
				choices[slot] = { feet = feet, spent = spent, rank = spent + risk, traps = cell.traps, floor = landing.floor }
			end
		end
		for _, choice in choices do
			choice.spent += node.spent + JUMP_COST
			choice.parent = node
			choice.leap = true
			push(choice)
		end
	end

	local function flies(node)
		local parent = node.parent
		local heading = flat(node.feet - parent.feet).Unit
		local edge = parent.feet
		for distance = 0, 1.25, 0.25 do
			local spot = parent.feet + heading * distance
			if not world.supported(spot) then
				if next(world.traps(spot, true)) then
					edge = parent.feet + heading * math.max(distance - 0.5, 0)
				elseif distance > 0 then
					edge = spot + heading * 0.25
				end
				break
			elseif world.blocked(parent.feet, heading * (distance + 1)) or trapCost(world.traps(spot), parent.traps, {}) > 0 then
				break
			end
			edge = spot
		end
		local climb = node.feet.Y - parent.feet.Y
		local cheapest = math.huge
		for _, jump in if climb < -body.step then { 0, body.jump } else { body.jump } do
			local safe = 0.95 * body.speed * (body.airtime(climb, jump) or 0)
			for _, takeoff in { edge, parent.feet } do
				local traps, scrapes
				if cheapest > 0 then
					traps, scrapes = fly(world, body, takeoff, node.feet, jump)
				end
				if traps then
					local risk = (if flat(node.feet - takeoff).Magnitude > safe then RISKY_JUMP_COST else 0)
						+ (if scrapes then SCRAPING_JUMP_COST else 0)
					local cost = risk + trapCost(traps, parent.traps, node.traps)
					if cost < cheapest then
						cheapest = cost
						node.run, node.jump, node.passes = takeoff - parent.spot, jump, traps
					end
				end
			end
		end
		node.spent += cheapest
		node.flown = true
		if cheapest > 0 and cheapest < math.huge then
			push(node)
		end
		return cheapest == 0
	end

	push({ feet = start, spent = 0, traps = world.traps(start), floor = select(2, world.floor(start, body.step, body.step)) })
	local expanded, everywhere = 0, false
	while expanded < MAX_CELLS do
		local node = open.pop()
		everywhere = node == nil
		if everywhere or pause() then
			break
		end
		if node.headings then
			pushLeaps(node.from, node.headings)
			continue
		elseif node.beside then
			closest = node
			break
		end
		local key = cellKey(node.feet)
		if closed[key] or node.leap and not node.flown and not flies(node) then
			continue
		end
		closed[key] = true
		expanded += 1
		local gap = goal.offset(node.feet).Magnitude
		if gap < closestGap then
			closest, closestGap = node, gap
		end
		if goal.near(node.feet, 0) then
			if goal.top == nil or goal.top == node.floor then
				closest = node
				break
			end
			node.beside = true
			open.push(node.spent + BESIDE_COST, node)
		end
		local headings = {}
		for index, direction in DIRECTIONS do
			local beside = node.feet + direction
			local height, floor = world.floor(beside, body.step, body.step)
			local wall = world.blocked(node.feet, direction)
			local climb = (height or 0) - node.feet.Y
			if height and not wall then
				local feet = beside + up(climb)
				local cell = cellAt(feet)
				local traps = trapCost(cell.traps, node.traps, {})
				local spent = node.spent + direction.Magnitude + math.abs(climb) / 2 + cell.cost + traps
				if spent < math.huge and not closed[cell.key] and spent < (best[cell.key] or math.huge) then
					best[cell.key] = spent
					push({ feet = feet, spent = spent, parent = node, traps = cell.traps, floor = floor })
				end
				headings[index] = if traps > 0 or cell.cost == math.huge then true else nil
			elseif not wall or not world.blocked(node.feet + up(body.rise), direction) then
				headings[index] = true
			end
		end
		if next(headings) ~= nil then
			for _, from in { node, node.parent } do
				if not from.leapt then
					from.leapt = true
					open.push(from.spent + JUMP_COST + HEURISTIC_WEIGHT * goal.distance(from.feet), { from = from, headings = headings })
				end
			end
		end
	end

	local found = goal.near(closest.feet, 0)
	goal.onto = goal.top ~= nil and closest.floor == goal.top
	local route = {}
	local node = closest
	while node.parent do
		node.heading = flat(node.feet - node.parent.feet).Unit
		table.insert(route, 1, node)
		node = node.parent
	end
	return route, found, closestGap, everywhere
end

local function spotOf(node)
	return if node.floor then node.floor.CFrame:PointToWorldSpace(node.hold) else node.spot
end

function BridgeWalk.create(context)
	local Players = game:GetService("Players")
	local RunService = game:GetService("RunService")
	local api = {}

	-- Of several at one path the nearest to `from` not in `passed`, and their
	-- number.
	local function find(target, from, passed)
		if type(target) == "table" then
			return if #target == 2 then Vector2.new(target[1], target[2]) else Vector3.new(target[1], target[2], target[3])
		end
		local instance, problem, several = context.resolve(target, from, passed)
		if instance and not instance:IsA("BasePart") and not instance:IsA("Model") then
			return nil, `{instance:GetFullName()} is not a BasePart or Model`
		end
		return instance, problem, several
	end

	local function labelOf(target, several)
		return if typeof(target) == "Vector3" then place(target)
			elseif typeof(target) == "Vector2" then `{target.X}, {target.Y}`
			elseif type(target) == "string" then target
			elseif several then `{context.pathOf(target)}, the nearest of {several}`
			else target:GetFullName()
	end

	local function deadly(part)
		local names = { part.Name, part.Parent.Name, table.unpack(part:GetTags()) }
		local said = string.lower(table.concat(names, " "))
		for _, word in DEADLY do
			if string.find(said, word, 1, true) then
				return true
			end
		end
		return false
	end

	-- Looks for the way over a course in Edit, where nobody can walk it: for
	-- each target the tightest jump against what the character can do, and what
	-- stands in the way.
	function api.planCourse(params)
		local assertActive = context.guard()
		local body = starterBody()
		body.speed *= params.speedMultiplier
		local traps = {}
		for _, part in workspace:QueryDescendants("BasePart") do
			if deadly(part) then
				table.insert(traps, part)
			end
		end
		local world = surroundings(body, { CollisionGroup = "Default" }, {}, traps)
		local function standOn(target)
			local top = target
			if typeof(target) == "Vector2" then
				return BridgeWalk.ground(target.X, target.Y) or error(`There is no ground at {labelOf(target)}`, 0)
			elseif typeof(target) == "Instance" then
				local frame, size
				if target:IsA("Model") then
					frame, size = target:GetBoundingBox()
				else
					frame, size = target.CFrame, target.Size
				end
				top = frame.Position + up((math.abs(frame.XVector.Y) * size.X + math.abs(frame.YVector.Y) * size.Y + math.abs(frame.ZVector.Y) * size.Z) / 2)
			end
			return Vector3.new(top.X, world.floor(top, 1, DEEPEST_DROP) or top.Y, top.Z)
		end

		local start = workspace:QueryDescendants("SpawnLocation")[1]
		local targets, labels, passed = {}, {}, {}
		local last = start and start.Position
		for index, target in params.targets do
			local found, problem, several = find(target, last, passed)
			if found == nil then
				return { ok = false, error = problem }
			end
			targets[index], labels[index] = found, labelOf(found, several)
			if typeof(found) == "Instance" then
				passed[found], last = true, found:GetPivot().Position
			end
		end
		local from = if start then labelOf(start) else table.remove(labels, 1)
		start = start or table.remove(targets, 1)
		if #targets == 0 then
			return { ok = false, error = `There is no SpawnLocation to start from; name the part before {from} too` }
		end
		local feet = standOn(start)
		local lines, failed = {}, 0
		for index, target in targets do
			local label = labels[index]
			local goal = goalOf(target, body, params.near)
			local startedAt, resumeAt = os.clock(), os.clock() + PLAN_SLICE_SECONDS
			local route, found, gap, everywhere = planRoute(world, body, feet, goal, {}, function()
				if os.clock() > resumeAt then
					task.wait()
					assertActive()
					resumeAt = os.clock() + PLAN_SLICE_SECONDS
				end
				return os.clock() - startedAt > PLAN_SECONDS
			end)
			local tightest, share, jumps, beside = nil, 0, 0, {}
			for _, node in route do
				for _, along in { node.traps, node.passes or {} } do
					for trap, cost in along do
						beside[trap] = math.max(cost, beside[trap] or 0)
					end
				end
				if node.leap and node.jump > 0 then
					local across, climb = flat(node.feet - node.parent.spot - node.run).Magnitude, node.feet.Y - node.parent.feet.Y
					jumps += 1
					if across / body.leap(climb) >= share then
						share = across / body.leap(climb)
						local rise = if math.abs(climb) < 0.1 then "" else string.format(" and %.1f %s", math.abs(climb), if climb < 0 then "down" else "up")
						tightest = string.format("%.1f studs across%s, %d%% of what a jump reaches there", across, rise, math.round(100 * share))
					end
				end
			end
			local said = if jumps == 0 then "no jump" elseif jumps == 1 then `a jump of {tightest}` else `{jumps} jumps, the tightest {tightest}`
			local at = if #route > 0 then route[#route].feet else feet
			if not found then
				failed += 1
				local rest = goal.offset(at)
				said = string.format(
					"%s: %.1f studs short at %s, with %.1f across and %.1f up to go; a jump reaches %.1f across on the level and %.1f up",
					if everywhere then "no way" else `no way found in {math.round(os.clock() - startedAt)} s, name a target between`,
					gap, place(at), flat(rest).Magnitude, math.max(rest.Y, 0), body.leap(0), body.rise
				)
			end
			for trap, cost in beside do
				failed += if found and cost == TRAP_COST then 1 else 0
				said ..= `; {if cost == TRAP_COST then "touches" else "passes within a stud of"} {trap:GetFullName()}`
			end
			table.insert(lines, `{from} to {label}: {said}`)
			feet, from = if found then at else standOn(target), label
		end
		return { ok = true, planned = lines, problems = failed }
	end

	function api.walkCharacter(params)
		local assertActive = context.guard()
		local player = assert(Players.LocalPlayer, "Walking needs a Play client")
		local startedAt = os.clock()
		local near = params.near
		local targets = {}
		for index, target in params.targets do
			local found, problem, several = find(target)
			if found == nil and (several or not workspace.StreamingEnabled) then
				return { ok = false, error = problem }
			end
			targets[index] = if several then target else found or target
		end

		local model, humanoid, root, walkSpeed, touching
		local reached, falls, touched, missed = {}, {}, {}, {}
		local lastPosition, attempt, noWay
		local lastTouched, lastTouchedAt = nil, -math.huge
		local function enter()
			local since = os.clock()
			repeat
				model = player.Character
				humanoid = model and model:FindFirstChildOfClass("Humanoid")
				root = humanoid and humanoid.RootPart
				if root and humanoid.Health > 0 and root:IsDescendantOf(workspace) then
					walkSpeed = humanoid.WalkSpeed
					humanoid.WalkSpeed = walkSpeed * params.speedMultiplier
					lastPosition, attempt = root.Position, nil
					table.clear(touched)
					touching = humanoid.Touched:Connect(function(part)
						if part:IsDescendantOf(model) then
							return
						elseif touched[part] == nil or part:FindFirstChildOfClass("TouchTransmitter") then
							lastTouched, lastTouchedAt = part:GetFullName(), os.clock()
						end
						touched[part] = touched[part] or { at = os.clock(), health = humanoid.Health }
					end)
					return true
				end
				RunService.Heartbeat:Wait()
				assertActive()
			until os.clock() - since > RESPAWN_SECONDS or humanoid and humanoid.Health ~= humanoid.Health
			return false
		end
		if not enter() then
			return {
				ok = false,
				error = if humanoid and humanoid.Health ~= humanoid.Health
					then "The player's Health is nan, so they neither die nor heal: the game took or gave an amount that is not a number"
					else `The player has no living character with a Humanoid, also after {RESPAWN_SECONDS} s`,
			}
		end

		local body
		local function feetNow()
			return root.Position - up(body.stand)
		end
		local function walkOver(point)
			local ahead = flat(point - root.Position)
			humanoid:MoveTo(if ahead.Magnitude > 0.01 then point + ahead.Unit * 2 * MOVE_TO_STOP else point)
		end
		local function airborne()
			local state = humanoid:GetState()
			return state == Enum.HumanoidStateType.Freefall or state == Enum.HumanoidStateType.Jumping
		end
		local function frame()
			local seconds = RunService.Heartbeat:Wait()
			assertActive()
			if humanoid.Health <= 0 or not root:IsDescendantOf(workspace) then
				local fell = root.Position.Y < lastPosition.Y - body.top
				error({
					`the character {if fell then "fell to its death from" else "died at"} {place(lastPosition)}`
						.. (if attempt then ` {attempt}` else "")
						.. (if os.clock() - lastTouchedAt < 1 then `, touching {lastTouched}` else "")
						.. (if noWay then `; there is {noWay}` else ""),
				})
			end
			if not airborne() then
				lastPosition = root.Position
			end
			if os.clock() - startedAt > params.timeout then
				error({ `the character was still walking at {place(lastPosition)} after {params.timeout} s; -t gives it longer`, true })
			end
			return seconds
		end

		local function walkTo(target, label)
			if typeof(target) == "Vector2" and BridgeWalk.ground(target.X, target.Y) == nil then
				local asked = os.clock()
				if workspace.StreamingEnabled then
					player:RequestStreamAroundAsync(Vector3.new(target.X, root.Position.Y, target.Y), PATIENCE_SECONDS)
				end
				if BridgeWalk.ground(target.X, target.Y) == nil and os.clock() - asked < PATIENCE_SECONDS then
					error({ "there is no ground" })
				end
			end
			local traps = {}
			for _, descendant in workspace:GetDescendants() do
				local part = if descendant.ClassName == "TouchTransmitter" then descendant.Parent else nil
				local touch = part and touched[part]
				local survived = touch and os.clock() - touch.at > 0.5 and humanoid.Health >= touch.health
				if part and not survived and part ~= target and not part:IsDescendantOf(model)
					and (typeof(target) ~= "Instance" or not part:IsDescendantOf(target)) then
					table.insert(traps, part)
				end
			end
			local characters = {}
			for _, other in Players:GetPlayers() do
				table.insert(characters, other.Character)
			end

			body = measure(model, humanoid, root)
			local world = surroundings(body, root, characters, traps)
			local below = if typeof(target) == "Vector3" then world.floor(target, body.step, 1000) else nil
			if below and target.Y - below > body.rise + near + 4 then
				error({ string.format("nothing to stand on is there; the floor under it is at Y=%.0f, and `rbx go %g,%g` walks to it", below, target.X, target.Z) })
			end
			local goal = goalOf(target, body, near)
			local lastGap = math.huge
			local seconds = STEP_SECONDS

			local function floorAt(feet)
				return select(2, world.floor(feet, body.step, body.step))
			end
			local function floorName(feet)
				local floor = floorAt(feet)
				return if floor then floor:GetFullName() else "nothing"
			end
			local function advance(watched)
				local before = watched and spotOf(watched)
				seconds = frame()
				if watched then
					watched.drift = (spotOf(watched) - before) / seconds
				end
				if typeof(target) == "Instance" and not target:IsDescendantOf(workspace) then
					if lastGap > 3 then
						error({ `it was removed while the character was {string.format("%.1f", lastGap)} studs away`, false, true })
					end
					return true
				end
				goal.follow()
				lastGap = goal.offset(feetNow()).Magnitude
				return lastGap <= math.max(near, 0.3)
					and (goal.passable or not airborne())
					and (not goal.onto or floorAt(feetNow()) == target)
			end

			local function leap(node)
				local parent, heading = node.parent, node.heading
				local since, done = os.clock(), false
				local airtime
				local before = 0.3
				while true do
					local there = spotOf(node)
					local short = flat(spotOf(parent) - root.Position)
					local behind = short:Dot(heading)
					local steady = short.Magnitude < 1 and behind > -body.speed * seconds and behind - before < 0.1
					before = behind
					airtime = body.airtime(there.Y - spotOf(parent).Y, node.jump)
					if steady and node.drift and airtime and floorAt(there) then
						local across = there + node.drift * airtime - spotOf(parent)
						local unmoved = (across - node.spot + parent.spot).Magnitude < 0.1
						if unmoved or flat(across - node.run).Magnitude < 0.95 * body.speed * airtime then
							break
						end
					end
					if os.clock() - since > PATIENCE_SECONDS then
						return false
					end
					humanoid:MoveTo(spotOf(parent))
					done = advance(node)
					if done then
						return true
					end
				end
				since = os.clock()
				while
					(spotOf(parent) + node.run - feetNow()):Dot(heading) > body.speed * seconds / 2
					and floorAt(feetNow() + heading * body.speed * seconds)
				do
					humanoid:MoveTo(spotOf(parent) + node.run + heading * 3)
					done = advance(node)
					if done then
						return true
					elseif airborne() or os.clock() - since > 0.2 and root.AssemblyLinearVelocity:Dot(heading) < body.speed / 10 then
						break
					end
				end
				if node.jump > 0 and airborne() then
					table.insert(falls, `slipped off {floorName(spotOf(parent))} at {place(root.Position)}`)
					return false, falls[#falls]
				end
				attempt = string.format(
					"%s from %s to %s (%.1f studs across, %.1f %s)",
					if node.jump > 0 then "jumping" else "dropping",
					if parent.floor then parent.floor:GetFullName() else "nothing",
					node.floor:GetFullName(),
					flat(node.feet - parent.feet).Magnitude,
					math.abs(node.feet.Y - parent.feet.Y),
					if node.feet.Y < parent.feet.Y then "down" else "up"
				)
				local inset = inward(node.floor, spotOf(node), 1)
				inset = if inset:Dot(heading) < 0 then Vector3.zero else inset
				if node.jump > 0 then
					humanoid:ChangeState(Enum.HumanoidStateType.Jumping)
				end
				since = os.clock()
				repeat
					local left = math.max(0, since + airtime - os.clock())
					local aim = spotOf(node) + inset + node.drift * left
					local pace = flat(root.AssemblyLinearVelocity - node.drift).Magnitude
					if node.jump == 0 and not airborne() then
						aim += heading * 3
					elseif flat(aim - root.Position).Magnitude < pace * math.min(left, seconds + pace / (2 * AIR_BRAKING)) then
						aim = root.Position
					end
					walkOver(aim)
					done = advance()
					local landed = not airborne() and (node.jump > 0 or feetNow().Y < spotOf(parent).Y - 1)
					landed = landed and humanoid:GetState() ~= Enum.HumanoidStateType.Climbing
				until done or os.clock() - since > 0.15 and landed or os.clock() - since > 3 and not airborne()
				local miss = spotOf(node) - feetNow()
				local problem = if done or flat(miss).Magnitude < 3 and math.abs(miss.Y) < 1.5
					then nil
					else `missed {attempt}, landed at {place(root.Position)}`
				attempt = nil
				if problem then
					table.insert(falls, problem)
				end
				return problem == nil, problem
			end

			local function follow(route, found)
				local index = 1
				local anchor, anchoredAt = root.Position, os.clock()
				local nearest, nearestAt = math.huge, os.clock()
				while true do
					local node = route[index]
					local feet = feetNow()
					if node == nil and not (found and goal.near(feet, 2)) then
						return false
					elseif node and node.leap then
						local landed, problem = leap(node)
						if not landed then
							return false, problem, node
						end
						index += 1
						anchor, anchoredAt = root.Position, os.clock()
						continue
					elseif node then
						local turn = index
						while route[turn + 1] and not route[turn + 1].leap and route[turn + 1].heading:Dot(node.heading) > 0.99 do
							turn += 1
						end
						walkOver(spotOf(route[turn]))
					else
						local toward = flat(goal.offset(feet))
						if toward.Magnitude < 0.01 and goal.onto then
							toward = flat(target.Position - feet)
						end
						humanoid:MoveTo(feet + (if toward.Magnitude > 0.01 then toward.Unit * 4 else toward))
						if goal.passable and toward.Magnitude < 1 and not airborne() then
							humanoid:ChangeState(Enum.HumanoidStateType.Jumping)
						end
					end
					local upcoming = route[index + 1]
					if advance(if upcoming and upcoming.leap then upcoming else nil) then
						return true
					end
					feet = feetNow()
					if flat(root.Position - anchor).Magnitude > math.min(0.5, body.speed / 10) then
						anchor, anchoredAt = root.Position, os.clock()
					elseif os.clock() - anchoredAt > 0.4 and not airborne() then
						return node == nil and lastGap <= TOUCH_REACH, `blocked at {place(root.Position)}`, node
					end
					-- What slides along when it is pushed never stops the character.
					if node or lastGap < nearest - 0.1 then
						nearest, nearestAt = lastGap, os.clock()
					elseif lastGap <= TOUCH_REACH and os.clock() - nearestAt > 0.4 and not airborne() then
						return true
					end
					if node and not airborne() and (spotOf(node) - feet).Magnitude > 4 + body.speed / 30 then
						table.insert(falls, `strayed from the way to {node.floor:GetFullName()} at {place(root.Position)}`)
						return false, falls[#falls], node
					end
					while node and not node.leap and (spotOf(node) - feet):Dot(node.heading) < 0.3 do
						index += 1
						node = route[index]
					end
				end
			end

			local penalties, strikes, closest, waitingSince = {}, 0, nil, nil
			while true do
				humanoid.Sit = false
				local done
				repeat
					humanoid:MoveTo(root.Position)
					done = advance()
				until done or not airborne() or root.Anchored
				if done then
					break
				end
				closest = closest or lastGap
				body = measure(model, humanoid, root)
				local feet = feetNow()
				local height, floor = world.floor(feet, body.step, body.top)
				feet = Vector3.new(feet.X, height or feet.Y, feet.Z)
				feet += if floor then inward(floor, feet, 0) else Vector3.zero
				local standing = { spot = feet, floor = floor, hold = floor and floor.CFrame:PointToObjectSpace(feet) }
				local resumeAt = os.clock() + PLAN_SLICE_SECONDS
				local route, found, gap = planRoute(world, body, feet, goal, penalties, function()
					if os.clock() > resumeAt then
						humanoid:MoveTo(spotOf(standing))
						frame()
						resumeAt = os.clock() + PLAN_SLICE_SECONDS
					end
				end)
				local reach = string.format("no way on by walking or by a jump (%.1f studs across on the level, %.1f up)", body.leap(0), body.rise)
				noWay = if found then nil else reach
				local problem, node, hopeless = nil, nil, false
				if found or gap < lastGap - 1 then
					done, problem, node = follow(route, found)
					if done then
						break
					end
				end
				if problem then
					strikes += 1
					if node then
						local key = cellKey(node.feet)
						penalties[key] = (penalties[key] or 0) + 30
					end
				end
				if lastGap < closest - 2 then
					closest, strikes, waitingSince = lastGap, 0, nil
				elseif problem == nil then
					waitingSince = waitingSince or os.clock()
					hopeless = os.clock() - waitingSince >= PATIENCE_SECONDS
					resumeAt = os.clock() + 0.5
					repeat
						humanoid:MoveTo(spotOf(standing))
						advance()
					until os.clock() > resumeAt
				end
				if strikes > MAX_STRIKES or hopeless then
					error({
						string.format(
							"the character got stuck at %s on %s, %.1f studs short: %s",
							place(root.Position),
							floorName(feetNow()),
							lastGap,
							if root.Anchored
								then "its HumanoidRootPart is anchored"
								elseif humanoid.WalkSpeed <= 0 then "its WalkSpeed is 0"
								elseif problem then `{problem}, after {strikes} tries`
								else reach
						),
					})
				end
			end

			noWay = nil
			local floor = floorAt(feetNow())
			local on = floor and typeof(target) == "Instance" and (floor == target or floor:IsDescendantOf(target))
			local manner = if on then "on" elseif typeof(target) ~= "Instance" or lastGap > TOUCH_REACH then "near" else "touched"
			table.insert(reached, `{manner} {label}`)
			humanoid:MoveTo(root.Position + (if on then inward(floor, root.Position, 1) else Vector3.zero))
		end

		local function put(target)
			local position = target
			if typeof(target) == "Instance" then
				local box = target
				if target:IsA("Model") then
					box = {}
					box.CFrame, box.Size = target:GetBoundingBox()
				end
				position = root.Position + nearestOffset({ box }, root.Position, 0)
			elseif typeof(target) == "Vector2" then
				position = BridgeWalk.ground(target.X, target.Y) or error({ "there is no ground" })
			end
			model:PivotTo(CFrame.new(position + up(4)))
		end

		-- The rest of a course is worth a look when one hop of it fails: the player
		-- is put on what was missed, once alive again and placed by the game.
		local function goOnFrom(target)
			if humanoid.Health <= 0 or not root:IsDescendantOf(workspace) then
				touching:Disconnect()
				if not enter() then
					error({ "the player did not respawn", true })
				end
				local settled = os.clock() + 0.5
				repeat
					frame()
				until os.clock() > settled
			end
			if type(target) ~= "string" and (typeof(target) ~= "Instance" or target:IsDescendantOf(workspace)) then
				put(target)
			end
		end

		local label
		local passed = {}
		local ok, problem = pcall(function()
			for index, named in targets do
				label = labelOf(named)
				local target, several = named, nil
				local function reach()
					if type(named) == "string" then
						local found, missing
						found, missing, several = find(named, root.Position, passed)
						target = found or error({ if several then `there are {several}, and each was a target before` else missing })
						label = labelOf(target, several)
					end
					if typeof(target) == "Instance" then
						passed[target] = true
					end
					if params.tp then
						put(target)
						table.insert(reached, `teleported to {label}`)
					else
						walkTo(target, label)
					end
				end
				local arrived, miss = pcall(reach)
				-- Where any of several will do, one that is gone makes room for the next.
				while several and not arrived and type(miss) == "table" and miss[3] do
					arrived, miss = pcall(reach)
				end
				if not arrived then
					-- What a target was missed for, whether the walk ends with it and
					-- whether it was removed.
					if type(miss) ~= "table" or miss[2] or index == #targets then
						error(miss, 0)
					end
					table.insert(missed, `{label}: {miss[1]}`)
					goOnFrom(target)
				end
			end
		end)
		touching:Disconnect()
		if root:IsDescendantOf(workspace) then
			humanoid.WalkSpeed = walkSpeed
			if not ok then
				humanoid:MoveTo(root.Position)
			end
			local restBy = os.clock() + 0.5
			while flat(root.AssemblyLinearVelocity).Magnitude > 0.1 and os.clock() < restBy do
				RunService.Heartbeat:Wait()
			end
		end
		if not ok then
			if type(problem) ~= "table" then
				error(problem, 0)
			end
			table.insert(missed, `{label}: {problem[1]}`)
		end
		if #missed > 0 then
			local last = if #reached > 0 then `Reached {#reached}{if #missed == 1 and not ok then " before it" else ""}, last {reached[#reached]}` else nil
			return {
				ok = false,
				error = if #missed == 1 and not ok
					then `Did not reach {missed[1]}{if last then `. {last}` else ""}`
					else `Did not reach {#missed} of {#targets} targets, and went on from each one missed:\n{table.concat(missed, "\n")}\n{last or "Reached none"}`,
			}
		end
		return {
			ok = true,
			reached = reached,
			falls = if #falls > 0 then falls else nil,
			elapsedSeconds = math.round((os.clock() - startedAt) * 10) / 10,
		}
	end

	return api
end

return BridgeWalk
