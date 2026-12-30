local BridgeCrowd = require(script.Parent.BridgeCrowd)
local BridgeGaze = require(script.Parent.BridgeGaze)
local BridgeVisit = require(script.Parent.BridgeVisit)
local BridgeWhich = require(script.Parent.BridgeWhich)

local BridgeWalk = {}

local STEP_SECONDS = 1 / 30
local PLAN_SLICE_SECONDS = 0.012
local PATIENCE_SECONDS = 10
-- After that long a walk jumps over somebody who stays in the only way.
local STANDS_SECONDS = 1.5
-- How long to look again for a way where nothing around moves.
local STILL_SECONDS = 2.5
local RESPAWN_SECONDS = 15
-- What a search in Edit may cost: a target nothing leads to is looked for all
-- over the place first.
local PLAN_SECONDS = 4
-- In Edit the way from the spawn to a target this far off is not looked for.
local FAR_FROM_SPAWN = 150
local MAX_STRIKES = 4
local MAX_CELLS = 30000
-- When a search has become long, how far to look around the goal for a way out
-- of it, and how much longer to search where there is none.
local LONG_SEARCH = 3000
local SHUT_CELLS = 2500
local SHUT_IN_CELLS = 9000
-- How much nearer a way has to lead that ends short of the goal to search on
-- from its end.
local FARTHER_STUDS = 30
-- What it costs to wait for somebody who stands in the way.
local WAIT_COST = 40
-- The search for what closes the way goes through things and over gaps, each
-- at the price of a long way around.
local HINDRANCE_CELLS = 8000
local HINDRANCE_COST = 70
local OPENABLE_COST = 10
-- A gap one could almost pass tells more than the wall beside it.
local SQUEEZE_COST = 15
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
-- As far as one looks ahead on a walk.
local SIGHT_STUDS = 10
local REPLAN_SECONDS = 0.4
local WAIT_REPLAN_SECONDS = 2
-- How long a walk goes on straight ahead while it looks for a new way.
local COAST_SECONDS = 0.25
local LONGEST_TRAIL = 200
local STAYS_SECONDS = 0.5
local ORDER_STEP = "ReniumWalk"
-- As far as a prompt is told of that may open what is in the way.
local PROMPT_STUDS = 10
-- How well the view points along the way for the key that walks forward.
local STRAIGHT_AHEAD = math.cos(math.rad(25))
-- What a character is taken to walk at whose game moves it by itself.
local USUAL_SPEED = 16
local DEEPEST_DROP = 60
local AIR_BRAKING = 144
local TOUCH_REACH = 1.6
local MOVE_TO_STOP = 1
-- How far one stands from somebody to talk to them.
local TALKING_STUDS = 4
-- And before something to use it.
local REACHING_STUDS = 2
-- Of how many alike things the server tells the places.
local MOST_PLACES = 500
-- How much further than its edge one walks for the prompt in its middle.
local CLOSING_STUDS = 8
local LONGEST_LINE = 48
-- How wide a gap has to be for a character.
local LEAST_ROOM = 1.7
local COLUMN = 0.2
local HIGHEST = 7000
local JUMP_POWER_SPEED = math.sqrt(2 * 196.2 * 7.2) / 50
-- How far below its feet a Humanoid touches what its middle walks over.
local TOUCH_BELOW = 2
local FOOTPRINT = Vector3.new(1, 0.2, 1)
local SHOULDERS = Vector3.new(1.6, 0.2, 1.6)
local ELBOWS = 2.2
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
		if humanoid.WalkSpeed > 0 then humanoid.WalkSpeed else USUAL_SPEED,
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

local function surroundings(body, root, own, traps, crowd)
	local cast = RaycastParams.new()
	cast.FilterType = Enum.RaycastFilterType.Exclude
	cast.FilterDescendantsInstances = own
	if crowd then
		crowd.leaveOut(cast, own, true)
	end
	cast.RespectCanCollide = true
	cast.CollisionGroup = root.CollisionGroup
	local overlap = OverlapParams.new()
	overlap.FilterType = Enum.RaycastFilterType.Include
	overlap.FilterDescendantsInstances = traps
	local column = Vector3.new(COLUMN, body.top - body.step, COLUMN)
	local front = Vector3.new(ELBOWS, body.top - body.step, COLUMN)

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
	-- Whether both elbows have room along a line.
	function world.scraped(feet, offset)
		local middle = feet + up(body.step + front.Y / 2)
		return workspace:Blockcast(CFrame.lookAlong(middle, offset), front, offset, cast) ~= nil
	end
	-- Whether a character is too wide to pass a place that way.
	function world.narrow(feet, way)
		local room, across = 0, way:Cross(Vector3.yAxis).Unit * 2
		for _, side in { across, -across } do
			local hit = world.blocked(feet, side)
			room += if hit then hit.Distance else 2
		end
		return room < LEAST_ROOM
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

local function boxOf(target)
	if target:IsA("Model") then
		return target:GetBoundingBox()
	end
	return target.CFrame, target.Size
end

-- How far a box reaches from its middle along each axis of the world.
local function halves(frame, size)
	return ((frame.XVector * size.X):Abs() + (frame.YVector * size.Y):Abs() + (frame.ZVector * size.Z):Abs()) / 2
end

-- Whether a thing stands on the floor at `feet` as a statue does, so that who
-- goes there stops before it and does not climb it.
local function standsTall(target, feet)
	local frame, size = boxOf(target)
	local half = halves(frame, size)
	return math.min(half.X, half.Z) < half.Y and frame.Y - half.Y > feet.Y - 2 and frame.Y + half.Y > feet.Y + 2.5
end

local function goalOf(target, body, near, from)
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
	local goal = { passable = solid == false, top = if solid and near == 0 and not standsTall(target, from) then target else nil }
	goal.onto = goal.top ~= nil
	function goal.follow()
		if box then
			box.CFrame, box.Size = target:GetBoundingBox()
		end
	end
	-- A place at the foot of it.
	function goal.foot()
		local part = box or parts[1]
		return part.CFrame.Position - up(math.min(part.Size.Y / 2, body.rise))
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

local function fly(world, body, takeoff, landing, jump, others)
	local feet, velocity, traps, scrapes, tight = takeoff, jump, {}, false, false
	while velocity > 0 or feet.Y > landing.Y - 4 do
		local ahead = flat(landing - feet)
		if ahead.Magnitude > 0.01 then
			local move = ahead.Unit * math.min(body.speed * STEP_SECONDS, ahead.Magnitude)
			scrapes = scrapes or velocity > 0 and world.blocked(feet, move + ahead.Unit * CHEST_DEPTH) ~= nil
			tight = tight or world.scraped(feet - ahead.Unit, move + ahead.Unit)
			if tight and world.narrow(feet + move, ahead.Unit) then
				return nil
			end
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
				-- What stands around the landing itself does not show from within.
				if world.blocked(feet, flat(landing - feet)) then
					return nil
				end
				return traps, scrapes
			elseif jump > 0 or height < takeoff.Y - body.step or ahead.Magnitude <= 0.01 then
				return nil
			else
				feet = Vector3.new(feet.X, height, feet.Z)
				velocity = 0
			end
		end
		-- Nobody jumps over people.
		if others and flat(feet - takeoff).Magnitude > 1 and others.under(feet) then
			return nil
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

-- `others` tells who stands at a place and what it costs to go there. With
-- `throughAll`, the price of going through a thing, it is no way to walk but
-- one that names what closes the others.
local function planRoute(world, body, start, goal, penalties, pause, others, throughAll: ((any) -> number)?)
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
			local hindrance = nil
			local ceiling = world.ceiling(feet - up(body.top - body.step), body.top - body.step)
			if ceiling then
				hindrance = { over = ceiling.Instance, at = feet }
			end
			for _, axis in { Vector3.new(2, 0, 0), Vector3.new(0, 0, 2) } do
				local room, sides = 0, {}
				for _, side in { axis, -axis } do
					local hit = world.blocked(feet, side)
					local free = if hit then hit.Distance else 2
					room += free
					cost += if free < 1 then 2 else 0
					table.insert(sides, if hit then hit.Instance else nil)
				end
				if room < LEAST_ROOM then
					hindrance = hindrance or { between = sides, room = room + COLUMN, at = feet }
				end
			end
			if hindrance and not throughAll then
				cost = math.huge
			end
			local who, manners = nil, 0
			if others then
				who, manners = others.at(feet, body.top)
			end
			cell = { key = key, cost = cost + manners, traps = world.traps(feet, true), who = who, hindrance = hindrance }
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
			spent += LANDING_WEIGHT * cell.cost + trapCost(cell.traps, node.traps, {}) + (if cell.who then WAIT_COST else 0)
			if spent < math.huge and (choices[slot] == nil or spent + risk < choices[slot].rank) then
				choices[slot] = { feet = feet, spent = spent, rank = spent + risk, traps = cell.traps, floor = landing.floor, who = cell.who }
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
					traps, scrapes = fly(world, body, takeoff, node.feet, jump, others)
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

	-- The things that shut the goal in, but for what drops into it from above.
	-- Then a long search only looks at the rest of the place.
	local function shutIn(): { [any]: boolean }?
		local seen, waiting = {}, {}
		local foot = goal.foot()
		for _, direction in DIRECTIONS do
			for _, away in { 0, 2, 4 } do
				local feet = foot + direction * away
				local height = world.floor(feet, body.rise, body.rise)
				if height then
					table.insert(waiting, Vector3.new(feet.X, height, feet.Z))
				end
			end
		end
		local count, walls = 0, {}
		while #waiting > 0 do
			local feet = table.remove(waiting)
			local key = cellKey(feet)
			if seen[key] then
				continue
			end
			seen[key] = true
			count += 1
			if closed[key] or count > SHUT_CELLS or pause() then
				return nil
			end
			for index = 0, 6, 2 do
				local beside, above = feet + DIRECTIONS[index], body.step
				local wall = world.blocked(feet, DIRECTIONS[index])
				if wall then
					if world.blocked(feet + up(body.rise), DIRECTIONS[index]) then
						walls[wall.Instance] = true
						continue
					end
					above = body.rise
				end
				local height = world.floor(beside, above, DEEPEST_DROP)
				if height == nil then
					return nil
				end
				beside = Vector3.new(beside.X, height, beside.Z)
				if cellAt(beside).cost < math.huge then
					table.insert(waiting, beside)
				end
			end
		end
		return if count > 0 then walls else nil
	end

	push({ feet = start, spent = 0, traps = world.traps(start), floor = select(2, world.floor(start, body.step, body.step)) })
	local expanded, everywhere, most, walls = 0, false, if throughAll then HINDRANCE_CELLS else MAX_CELLS, nil
	while expanded < most do
		local node = open.pop()
		if node == nil or pause() then
			everywhere = node == nil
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
		if expanded == LONG_SEARCH and not throughAll then
			walls = shutIn()
			most, everywhere = if walls then SHUT_IN_CELLS else most, walls ~= nil
		end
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
			local hindrance = nil
			if throughAll and (wall or not height) then
				hindrance = if wall then { through = wall.Instance, at = node.feet } else { at = node.feet }
				height, wall = height or node.feet.Y, nil
			end
			local climb = (height or 0) - node.feet.Y
			if height and not wall then
				local feet = beside + up(climb)
				local cell = cellAt(feet)
				local traps = trapCost(cell.traps, node.traps, {})
				local spent = node.spent + direction.Magnitude + math.abs(climb) / 2 + cell.cost + traps
				spent += if cell.who and cell.who ~= node.who then WAIT_COST else 0
				spent += if cell.hindrance and not node.squeezed and throughAll then SQUEEZE_COST else 0
				spent += if not hindrance then 0 elseif hindrance.through then throughAll(hindrance.through) else HINDRANCE_COST
				if spent < math.huge and not closed[cell.key] and spent < (best[cell.key] or math.huge) then
					best[cell.key] = spent
					push({ feet = feet, spent = spent, parent = node, traps = cell.traps, floor = floor, who = cell.who, hindrance = hindrance or cell.hindrance, squeezed = cell.hindrance ~= nil })
				end
				headings[index] = if traps > 0 or cell.cost == math.huge then true else nil
			elseif not wall or not world.blocked(node.feet + up(body.rise), direction) then
				headings[index] = true
			end
		end
		if next(headings) ~= nil and not throughAll then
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

	-- Whether one can go straight from one node to a later one, as freely as
	-- along those between them.
	local function straight(from, first, last): boolean
		local to = route[last]
		local way = flat(to.feet - from.feet)
		if way.Magnitude > LONGEST_LINE or way.Magnitude < 0.01 then
			return false
		end
		local allowed = 0.5
		for index = first, last do
			local cell = cellAt(route[index].feet)
			allowed = math.max(allowed, cell.cost)
			if cell.who then
				return false
			end
		end
		local feet = from.feet
		for along = 1, math.ceil(way.Magnitude) do
			local point = from.feet + way.Unit * math.min(along, way.Magnitude)
			local height = world.floor(Vector3.new(point.X, feet.Y, point.Z), body.step, body.step)
			if height == nil or world.scraped(feet, flat(point - feet)) then
				return false
			end
			feet = Vector3.new(point.X, height, point.Z)
			local cell = cellAt(feet)
			if cell.who or cell.cost > allowed or trapCost(cell.traps, from.traps, to.traps) > 0 then
				return false
			end
		end
		return math.abs(feet.Y - to.feet.Y) < 1
	end
	-- The nodes to walk to one after the other, in as few straight lines as
	-- the way allows.
	local steps, from, index = {}, node, 1
	while index <= #route do
		local far = index
		if not route[index].leap then
			while route[far + 1] and not route[far + 1].leap do
				far += 1
			end
			while far > index and not straight(from, index, far) do
				far = index + (far - index) // 2
			end
			route[far].heading = flat(route[far].feet - from.feet).Unit
		end
		route[far].before = from
		table.insert(steps, route[far])
		from, index = route[far], far + 1
	end
	return route, found, closestGap, everywhere, steps, walls
end

local function spotOf(node)
	return if node.floor then node.floor.CFrame:PointToWorldSpace(node.hold) else node.spot
end

function BridgeWalk.create(context)
	local Players = game:GetService("Players")
	local RunService = game:GetService("RunService")
	local UserInputService = game:GetService("UserInputService")
	local api = {}
	local teleports = 0
	local nameOf = context.pathOf or function(instance)
		return instance:GetFullName()
	end

	-- The prompts a player sees now, followed from the start on: Roblox tells
	-- of each only when it comes and goes.
	local prompts = {}
	if Players.LocalPlayer or not RunService:IsServer() then
		local service = game:GetService("ProximityPromptService")
		service.PromptShown:Connect(function(prompt)
			prompts[prompt] = true
		end)
		service.PromptHidden:Connect(function(prompt)
			prompts[prompt] = nil
		end)
	end
	local function pressOf(prompt): string
		local key = prompt.KeyboardKeyCode.Name
		return if prompt.HoldDuration > 0 then `hold {key} {math.ceil(prompt.HoldDuration * 20 - 0.01) * 50 + 200}` else `key {key}`
	end
	local function promptsNow()
		local lines = {}
		for prompt in prompts do
			if prompt:IsDescendantOf(workspace) then
				table.insert(lines, `{pressOf(prompt)}: {if prompt.ActionText ~= "" then prompt.ActionText else prompt.Name} on {nameOf(prompt.Parent)}`)
			end
		end
		return if #lines > 0 then lines else nil
	end

	local function spotOfPrompt(prompt): Vector3?
		local holder = prompt.Parent
		return if holder:IsA("Attachment") then holder.WorldPosition elseif holder:IsA("PVInstance") then holder:GetPivot().Position else nil
	end

	-- What would open a thing that closes the way at a place, if one sees it
	-- from there.
	local function opener(thing, at): string
		local set = if thing.Parent:IsA("Model") and thing.Parent ~= workspace then thing.Parent else thing
		for _, prompt in set:QueryDescendants("ProximityPrompt[Enabled = true]") do
			local holder, spot = prompt.Parent, spotOfPrompt(prompt)
			local eye = at + up(4)
			local sight = spot and (spot - at).Magnitude < PROMPT_STUDS and workspace:Raycast(eye, spot - eye)
			if spot and (holder:IsDescendantOf(thing) or holder == thing or sight == nil or sight and (sight.Position - spot).Magnitude < 2) then
				return ` (\`{pressOf(prompt)}\` there: {if prompt.ActionText ~= "" then prompt.ActionText else prompt.Name})`
			end
		end
		if thing:FindFirstChildWhichIsA("ClickDetector", true) or set:FindFirstChildWhichIsA("ClickDetector") then
			return " (it has a ClickDetector: `click` it)"
		end
		return ""
	end

	-- The one of the things around a target that a player would take for its
	-- door.
	local function doorOf(walls)
		local door = nil
		for wall in walls do
			if wall ~= workspace.Terrain then
				if opener(wall, wall.Position - up(wall.Size.Y / 2)) ~= "" then
					return wall
				end
				local said = string.lower(`{wall.Name} {wall.Parent.Name}`)
				door = if string.find(said, "door") or string.find(said, "gate") or string.find(said, "entrance") then wall else door
			end
		end
		return door
	end

	-- How far from a target the way to it ends, where nobody said it.
	local function nearOf(target, asked: number?): number
		if asked or typeof(target) ~= "Instance" then
			return asked or 0
		elseif target:FindFirstChildOfClass("Humanoid") then
			return TALKING_STUDS
		end
		return if target:FindFirstChildWhichIsA("ProximityPrompt", true) or target:FindFirstChildWhichIsA("ClickDetector", true) then REACHING_STUDS else 0
	end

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
		return if typeof(target) == "table" then target.path
			elseif typeof(target) == "Vector3" then place(target)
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
				local frame, size = boxOf(target)
				top = frame.Position + up(halves(frame, size).Y)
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
		-- Targets far from the spawn are a stretch in the middle of the course.
		local first = standOn(targets[1])
		local away = flat(first - feet).Magnitude
		if #targets > 1 and (targets[1] == start or away > FAR_FROM_SPAWN) then
			if targets[1] ~= start then
				table.insert(lines, `{from} to {labels[1]}: not looked at, {math.round(away)} studs apart`)
			end
			feet, from = first, labels[1]
			table.remove(targets, 1)
			table.remove(labels, 1)
		end
		for index, target in targets do
			local label = labels[index]
			local goal = goalOf(target, body, nearOf(target, params.near), feet)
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

	-- Where the server has the things at each path, with the number of parts of
	-- each, and why it has none.
	function api.whereIs(params)
		local places, lacks = {}, {}
		for _, path in params.paths do
			local found, problem = context.all(path)
			local spots = {}
			for index = 1, math.min(if found then #found else 0, MOST_PLACES) do
				local at = BridgeWhich.placeOf(found[index])
				if at then
					local parts = #found[index]:QueryDescendants("BasePart") + (if found[index]:IsA("BasePart") then 1 else 0)
					table.insert(spots, { at.X, at.Y, at.Z, parts })
				end
			end
			if #spots > 0 then
				places[path] = spots
			else
				lacks[path] = problem
			end
		end
		return { ok = true, places = if next(places) then places else nil, lacks = if next(lacks) then lacks else nil }
	end

	-- The nearest of these places to the player.
	local function nearestOf(spots): Vector3
		local character = Players.LocalPlayer.Character
		local from, nearest = if character then character:GetPivot().Position else Vector3.zero, nil
		for _, spot in spots do
			local at = Vector3.new(spot[1], spot[2], spot[3])
			nearest = if nearest and (nearest - from).Magnitude <= (at - from).Magnitude then nearest else at
		end
		return nearest
	end

	-- Walks the player's character, by the same orders a thumbstick gives, and
	-- turns its view as a player does. `hand` has the mouse for a camera that
	-- the game turns itself, and `look(target, gaze)`, which rests the view on a
	-- target and says what it sees.
	function api.walkCharacter(params, hand)
		local assertActive = context.guard()
		local player = assert(Players.LocalPlayer, "Walking needs a Play client")
		local startedAt = os.clock()
		local targets, absent, absence = {}, {}, nil
		for index, target in params.targets do
			local found, problem, several = find(target)
			local at = params.whereabouts and params.whereabouts[target]
			if found == nil and at then
				targets[index] = { path = target, at = nearestOf(at) }
			elseif found == nil and not several and params.whereabouts == nil then
				table.insert(absent, target)
				absence = problem
			elseif found == nil and (several or not workspace.StreamingEnabled) then
				return { ok = false, error = problem }
			else
				targets[index] = if several then target else found or target
			end
		end
		if #absent > 0 then
			-- The server may have what this client has not got yet.
			return { ok = false, error = absence, absent = absent }
		end
		local through = {}
		for _, path in params.through or {} do
			local thing, problem = path, nil
			if path ~= "characters" then
				thing, problem = context.resolve(path)
			end
			if thing == nil then
				return { ok = false, error = `--through: {problem}` }
			end
			table.insert(through, thing)
		end

		local model, humanoid, root, walkSpeed, touching, crowd
		local reached, falls, touched, missed, holds = {}, {}, {}, {}, {}
		local lastPosition, attempt, noWay
		local lastTouched, lastTouchedAt = nil, -math.huge
		local sought, metAt = nil, -math.huge
		local trail = {}
		local wanted, gait = nil, 1
		local gaze = BridgeGaze.create(hand)

		-- The order of this frame. At full pace the character walks to a point of
		-- its own accord. A slower pace is a thumbstick's, and Roblox's controls
		-- give their order to stand still before each of it.
		local byKeys, pressed, ownAccord = false, false, false
		local function order()
			local way = if wanted and root then flat(wanted - root.Position) else Vector3.zero
			local goes = way.Magnitude > MOVE_TO_STOP * gait
			if goes and gait == 1 and not byKeys then
				ownAccord = true
				humanoid:MoveTo(wanted)
				return
			elseif ownAccord then
				ownAccord = false
				humanoid:MoveTo(root.Position)
			end
			if not byKeys then
				player:Move(if goes then way.Unit * gait else Vector3.zero, false)
				return
			end
			local look = flat(workspace.CurrentCamera.CFrame.LookVector)
			local forward = goes and gait > 0.3 and look.Magnitude > 0.01 and look.Unit:Dot(way.Unit) > STRAIGHT_AHEAD
			if forward ~= pressed then
				pressed = forward
				hand.key(forward, Enum.KeyCode.W)
			end
		end
		local function walkTowards(point, atPace: number?)
			wanted, gait = point, atPace or 1
		end
		local function stand()
			wanted = nil
		end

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
					table.clear(trail)
					crowd = BridgeCrowd.create(model, root, through)
					touching = humanoid.Touched:Connect(function(part)
						if part:IsDescendantOf(model) then
							return
						elseif sought and (part == sought or part:IsDescendantOf(sought)) then
							metAt = os.clock()
						end
						if touched[part] == nil or part:FindFirstChildOfClass("TouchTransmitter") then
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
		local function leave()
			touching:Disconnect()
			crowd.stop()
		end
		if not enter() then
			return {
				ok = false,
				error = if humanoid and humanoid.Health ~= humanoid.Health
					then "The player's Health is nan, so they neither die nor heal: the game took or gave an amount that is not a number"
					else `The player has no living character with a Humanoid, also after {RESPAWN_SECONDS} s`,
			}
		end

		-- The time the character stood still or went back for something, by what
		-- it was and where.
		local held, waitsFor = nil, nil
		local function hold(by, seconds)
			if held == nil or held.by ~= by or flat(held.at - root.Position).Magnitude > 8 then
				held = { by = by, at = root.Position, seconds = 0 }
				table.insert(holds, held)
			end
			held.seconds += seconds
		end

		local body
		local function feetNow()
			return root.Position - up(body.stand)
		end
		-- Past the point, or with `stops` just so far that the character comes to
		-- a stand over it, however late the next picture is.
		local function walkOver(point, atPace: number?, stops: boolean?)
			local ahead = flat(point - root.Position)
			local past = if stops then MOVE_TO_STOP else 2 * MOVE_TO_STOP
			walkTowards(if ahead.Magnitude > 0.01 then point + ahead.Unit * past else point, atPace)
		end
		local function airborne()
			local state = humanoid:GetState()
			return state == Enum.HumanoidStateType.Freefall or state == Enum.HumanoidStateType.Jumping
		end
		local function frame()
			order()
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
				if #trail == 0 or flat(trail[#trail] - lastPosition).Magnitude > 1 then
					table.insert(trail, lastPosition)
					if #trail > LONGEST_TRAIL then
						table.remove(trail, 1)
					end
				end
			end
			crowd.look()
			crowd.pass()
			gaze.check()
			if waitsFor then
				hold(waitsFor, seconds)
			end
			if os.clock() - startedAt > params.timeout then
				local by = held and held.seconds > 1 and flat(held.at - root.Position).Magnitude < 8 and held.by
				error({ `the character was still walking at {place(lastPosition)} after {params.timeout} s{if by then `, held up by {by}` else ""}; -t gives it longer`, true })
			end
			return seconds
		end

		-- Along the way ahead, and up or down only as far as a player does who
		-- walks. Once the hand rests, a small bend does not move it.
		local ahead, turning = nil, false
		local function lookAlong(points)
			ahead = points
		end
		local function alongTheWay(camera)
			-- One that comes back to life is a model without a Humanoid first.
			if root == nil then
				return nil
			end
			if byKeys and wanted then
				ahead, turning = { root.Position, wanted }, true
			end
			if ahead == nil then
				return nil
			end
			local from, left = root.Position, SIGHT_STUDS
			local spot = from
			for _, point in ahead do
				local way = flat(point - spot)
				if way.Magnitude >= left then
					spot += way.Unit * left
					break
				end
				left -= way.Magnitude
				spot = Vector3.new(point.X, from.Y, point.Z)
			end
			local way, look = flat(spot - from), camera.CFrame.LookVector
			if way.Magnitude < 1 or flat(look).Magnitude < 1e-3 then
				return nil
			end
			local off = math.deg(math.acos(math.clamp(way.Unit:Dot(flat(look).Unit), -1, 1)))
			turning = off > (if turning then 1 else 7)
			local level = if turning then way.Unit else flat(look).Unit
			local low, high = -0.6, -0.12
			if BridgeGaze.isFirstPerson(camera) then
				low, high = -0.25, 0.1
			end
			local pitch = math.clamp(math.asin(math.clamp(look.Y, -1, 1)), low, high)
			return level * math.cos(pitch) + up(math.sin(pitch))
		end

		-- What stands right in front of the character, and else what it touches.
		local function inFront(toward)
			local cast = RaycastParams.new()
			cast.FilterType = Enum.RaycastFilterType.Exclude
			cast.FilterDescendantsInstances = { model }
			cast.RespectCanCollide = true
			cast.CollisionGroup = root.CollisionGroup
			if toward.Magnitude < 0.01 then
				return nil
			end
			for _, height in { body.stand, 0.9 } do
				local size = if height > 1 then Vector3.new(ELBOWS, body.top - body.step, 0.2) else Vector3.new(1, 1, 0.2)
				local middle = if height > 1 then feetNow() + up(body.step + size.Y / 2) else feetNow() + up(height)
				local hit = workspace:Blockcast(CFrame.lookAlong(middle, toward.Unit), size, toward.Unit * 2.5, cast)
				if hit then
					return hit.Instance
				end
			end
			return nil
		end
		-- A thing by its path, and one of the game's characters by its own.
		local function whoIs(part): string
			local owner = part:FindFirstAncestorWhichIsA("Model")
			while owner and owner ~= workspace and owner:FindFirstChildOfClass("Humanoid") == nil do
				owner = owner:FindFirstAncestorWhichIsA("Model")
			end
			return nameOf(if owner and owner ~= workspace then owner else part)
		end
		local function whyStuck(toward): string
			local part = inFront(toward)
			if part then
				return `{whoIs(part)} is in the way at {place(root.Position)}`
			end
			local state = humanoid:GetState()
			local odd = state ~= Enum.HumanoidStateType.Running and state ~= Enum.HumanoidStateType.RunningNoPhysics and state ~= Enum.HumanoidStateType.Landed
			return `blocked at {place(root.Position)}, with nothing solid in front`
				.. (if odd then `, in the state {state.Name}` else "")
		end

		local function walkTo(target, label, isLast, within: number?)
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
			for _, touch in workspace:QueryDescendants("TouchTransmitter") do
				local part = touch.Parent
				local met = part and touched[part]
				local survived = met and os.clock() - met.at > 0.5 and humanoid.Health >= met.health
				if part and not survived and part ~= target and not part:IsDescendantOf(model)
					and (typeof(target) ~= "Instance" or not part:IsDescendantOf(target)) then
					table.insert(traps, part)
				end
			end
			local near = within or nearOf(target, params.near)
			crowd.leave(target)
			sought, metAt = if typeof(target) == "Instance" then target else nil, -math.huge

			body = measure(model, humanoid, root)
			local world = surroundings(body, root, { model }, traps, crowd)
			local below = if typeof(target) == "Vector3" then world.floor(target, body.step, 1000) else nil
			if below and target.Y - below > body.rise + near + 4 then
				error({ string.format("nothing to stand on is there; the floor under it is at Y=%.0f, and `rbx go %g,%g` walks to it", below, target.X, target.Z) })
			end
			local goal = goalOf(target, body, near, root.Position - up(body.stand))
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
				lookAlong({ spotOf(parent), spotOf(node) })
				local airtime
				local before = 0.3
				local nearest, nearestAt = math.huge, since
				while true do
					local there = spotOf(node)
					local short = flat(spotOf(parent) - root.Position)
					local behind = short:Dot(heading)
					-- Past the edge by a little it takes small steps back, where it can.
					local back = behind > -math.max(body.speed * seconds, 0.3) or os.clock() - since > 1
					local steady = short.Magnitude < 1 and back and behind - before < 0.1
					before = behind
					airtime = body.airtime(there.Y - spotOf(parent).Y, node.jump)
					if steady and node.drift and airtime and floorAt(there) then
						local across = there + node.drift * airtime - spotOf(parent)
						local unmoved = (across - node.spot + parent.spot).Magnitude < 0.1
						if unmoved or flat(across - node.run).Magnitude < 0.95 * body.speed * airtime then
							break
						end
					end
					if short.Magnitude < nearest - 0.1 then
						nearest, nearestAt = short.Magnitude, os.clock()
					elseif short.Magnitude >= 1 and os.clock() - nearestAt > 1 then
						return false, whyStuck(short)
					elseif os.clock() - since > PATIENCE_SECONDS then
						return false
					end
					walkTowards(spotOf(parent), if short.Magnitude < 1 then 0.25 else 1)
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
					walkTowards(spotOf(parent) + node.run + heading * 3)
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
				table.clear(trail)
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
					local state = humanoid:GetState()
					landed = landed and state ~= Enum.HumanoidStateType.Climbing
					-- Off an edge the state is still Running for 0.1 s.
					landed = landed and (state ~= Enum.HumanoidStateType.Running or humanoid.FloorMaterial ~= Enum.Material.Air)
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

			-- The way from the feet on, as far as it matters now.
			local function wayAhead(steps, index)
				local points = { feetNow() }
				local length = 0
				while steps[index] and length < SIGHT_STUDS do
					local spot = spotOf(steps[index])
					length += flat(spot - points[#points]).Magnitude
					table.insert(points, spot)
					if steps[index].leap then
						break
					end
					index += 1
				end
				if steps[index] == nil then
					local rest = flat(goal.offset(points[#points]))
					if rest.Magnitude > 0.1 then
						table.insert(points, points[#points] + rest)
					end
				end
				return points
			end

			-- Who came close to who walks: it goes back the way it came until they
			-- are past, turn away or there is a way around them.
			local yielding, yieldedAt = nil, 0
			local function heldUpBy(person, how: string)
				error({
					`the character got stuck at {place(root.Position)}, {string.format("%.1f", lastGap)} studs short: {person.name} {how}`
						.. `; \`--through {person.name}\` walks through it, \`--through characters\` through all of them`,
				})
			end
			-- Returns whether another way is to be looked for, over who stays.
			local jumpedOn = nil
			local function waitFor(person): boolean
				waitsFor = person.name
				local waited = if held and held.by == person.name then held.seconds else 0
				if waited > PATIENCE_SECONDS then
					heldUpBy(person, (if yielding == person then "came towards it" else "stood") .. ` in the only way for {PATIENCE_SECONDS} s`)
				elseif waited > STANDS_SECONDS and crowd.stays(person, STANDS_SECONDS) then
					jumpedOn = person
					crowd.takeAsThing(person)
					return true
				end
				return false
			end
			local function giveWay(person)
				yielding = person
				local since = os.clock()
				repeat
					while #trail > 1 and flat(trail[#trail] - root.Position).Magnitude < 1.5 do
						table.remove(trail)
					end
					local back = trail[#trail]
					local off, away = flat(person.at - root.Position), flat(back - root.Position)
					if away.Magnitude > 0.5 and away:Dot(off) < 0 then
						walkOver(back)
					else
						stand()
					end
					local done = advance()
					-- What it goes back along is no way it came.
					if flat(trail[#trail] - back).Magnitude > 0.1 then
						table.remove(trail)
					end
					if done then
						return true
					end
				until waitFor(person) or not crowd.comes(person, feetNow()) or os.clock() - since > 1.5
				yieldedAt = os.clock()
				return false
			end

			-- Walks along the steps. Returns whether it got there, and else why it
			-- ended: what went wrong at which node, or who is in the way.
			local function follow(steps, found, plannedAt)
				local index, foreseen = 1, {}
				for _, node in steps do
					if node.who then
						foreseen[node.who] = node.who.at
					end
				end
				local anchor, anchoredAt = root.Position, os.clock()
				local nearest, nearestAt = math.huge, os.clock()
				while true do
					local node = steps[index]
					local feet = feetNow()
					if node == nil and not (found and goal.near(feet, 2)) then
						return false
					end
					local isEnd = not found and steps[index + 1] == nil
					local points = wayAhead(steps, index)
					lookAlong(points)
					local person, space = crowd.ahead(points, body.top)
					if person and person == yielding and os.clock() - yieldedAt < 1 and crowd.comes(person, feet) then
						return false, nil, nil, person
					elseif person and space < SIGHT_STUDS then
						-- Another search is worth it once they moved.
						local known = foreseen[person]
						local stays = known and flat(person.at - known).Magnitude < 1.5
						if os.clock() - plannedAt > (if stays then WAIT_REPLAN_SECONDS else REPLAN_SECONDS) then
							return false, nil, nil, person
						end
					end
					local free = if person then math.clamp((space - 0.7) / 3, 0, 1) else 1
					if node and node.leap and free == 1 then
						local landed, problem = leap(node)
						if not landed then
							return false, problem, node
						end
						index += 1
						anchor, anchoredAt = root.Position, os.clock()
						continue
					end
					local toward
					if free < 0.15 then
						toward = Vector3.zero
						stand()
					elseif node then
						toward = flat(spotOf(node) - root.Position)
						walkOver(spotOf(node), free, isEnd)
					else
						toward = flat(goal.offset(feet))
						if toward.Magnitude < 0.01 and goal.onto then
							toward = flat(target.Position - feet)
						end
						walkTowards(root.Position + (if toward.Magnitude > 0.01 then toward.Unit * 4 else toward), free)
						if goal.passable and toward.Magnitude < 1 and not airborne() then
							humanoid:ChangeState(Enum.HumanoidStateType.Jumping)
						end
					end
					local upcoming = steps[index + 1]
					if advance(if upcoming and upcoming.leap then upcoming else nil) then
						return true
					end
					feet = feetNow()
					waitsFor = nil
					if node == nil and near == 0 and not goal.onto and lastGap <= TOUCH_REACH and os.clock() - metAt < 0.2 then
						return true
					end
					if free < 0.15 then
						if waitFor(person) then
							return false, nil, nil, person
						end
						anchor, anchoredAt = root.Position, os.clock()
					elseif flat(root.Position - anchor).Magnitude > math.min(0.5, body.speed / 10) * free then
						anchor, anchoredAt = root.Position, os.clock()
					elseif os.clock() - anchoredAt > 0.4 and not airborne() then
						if node == nil and lastGap <= TOUCH_REACH then
							return true
						end
						local part = inFront(toward)
						if part == nil and not byKeys and UserInputService.KeyboardEnabled then
							-- A game that moves its characters itself listens to the keys.
							byKeys = true
							gaze.follow(alongTheWay, 0.12)
							anchor, anchoredAt = root.Position, os.clock() + 0.5
							continue
						end
						hold(if part then whoIs(part) else "nothing solid", os.clock() - anchoredAt)
						return false, whyStuck(toward), node
					end
					-- What slides along when it is pushed never stops the character.
					if node or lastGap < nearest - 0.1 then
						nearest, nearestAt = lastGap, os.clock()
					elseif lastGap <= TOUCH_REACH and os.clock() - nearestAt > 0.4 and not airborne() then
						return true
					end
					if node and not airborne() then
						local from, to = node.before.spot, spotOf(node)
						local way = flat(to - from)
						local along = if way.Magnitude > 0.01 then math.clamp((feet - from):Dot(way.Unit), 0, way.Magnitude) else 0
						local aside = flat(feet - from - (if along > 0 then way.Unit * along else Vector3.zero)).Magnitude
						if aside > 4 + body.speed / 30 or feet.Y < math.min(from.Y, to.Y) - 4 then
							table.insert(falls, `strayed from the way to {if node.floor then node.floor:GetFullName() else label} at {place(root.Position)}`)
							return false, falls[#falls], node
						end
					end
					while node and not node.leap and (spotOf(node) - feet):Dot(node.heading) < (if isEnd then 0.6 else 0.3) do
						index += 1
						node = steps[index]
					end
				end
			end

			-- What closes the way from here on, as the end of a sentence: the
			-- first thing on the way that goes through the fewest.
			local function closes(feet, door): string?
				if door then
					return `{whoIs(door)} closes the way{opener(door, feet)}, and nothing leads around it`
				end
				local resumeAt = os.clock() + PLAN_SLICE_SECONDS
				local since, prices = os.clock(), {}
				local route, found = planRoute(world, body, feet, goal, {}, function()
					if os.clock() > resumeAt then
						stand()
						frame()
						resumeAt = os.clock() + PLAN_SLICE_SECONDS
					end
					return os.clock() - since > STILL_SECONDS
				end, nil, function(thing)
					prices[thing] = prices[thing] or if opener(thing, thing.Position) ~= "" then OPENABLE_COST else HINDRANCE_COST
					return prices[thing]
				end)
				for _, node in if found then route else {} do
					local hindrance = node.hindrance
					local at = hindrance and place(hindrance.at)
					if hindrance == nil then
						continue
					elseif hindrance.through then
						return `{whoIs(hindrance.through)} closes the way at {at}{opener(hindrance.through, hindrance.at)}, and nothing leads around it`
					elseif hindrance.over then
						return `{whoIs(hindrance.over)} hangs too low over the way at {at}`
					elseif hindrance.between then
						local sides = {}
						for _, side in hindrance.between do
							table.insert(sides, whoIs(side))
						end
						return string.format("the gap between %s at %s is %.1f studs wide, and the character needs %.1f", table.concat(sides, " and "), at, hindrance.room, LEAST_ROOM + COLUMN)
					end
					return nil
				end
				return nil
			end

			-- Whether anything around has moved or changed since the last call.
			local known = nil
			local function stirs(from): boolean
				local now, moved, count = {}, false, 0
				local others = OverlapParams.new()
				others.MaxParts = 400
				crowd.leaveOut(others, { model })
				for _, part in workspace:GetPartBoundsInRadius(from, 2 * SIGHT_STUDS, others) do
					now[part] = part.CFrame
					count += 1
					moved = moved or known ~= nil and (known[part] == nil or known[part] ~= part.CFrame)
				end
				moved = moved or known ~= nil and known.count ~= count
				now.count = count
				known = now
				return moved
			end

			local penalties, strikes, closest = {}, 0, nil
			local waitingSince, stirred, closed = nil, false, nil
			local coasts = false
			while true do
				humanoid.Sit = false
				local done
				if not coasts then
					repeat
						stand()
						done = advance()
					until done or not airborne() or root.Anchored
				end
				if done then
					break
				end
				closest = closest or lastGap
				body = measure(model, humanoid, root)
				if humanoid.WalkSpeed <= 0 and not byKeys and UserInputService.KeyboardEnabled then
					byKeys = true
					gaze.follow(alongTheWay, 0.12)
				end
				local feet = feetNow()
				local height, floor = world.floor(feet, body.step, body.top)
				feet = Vector3.new(feet.X, height or feet.Y, feet.Z)
				feet += if floor then inward(floor, feet, 0) else Vector3.zero
				local standing = { spot = feet, floor = floor, hold = floor and floor.CFrame:PointToObjectSpace(feet) }
				local resumeAt = os.clock() + PLAN_SLICE_SECONDS
				local function plan(to)
					local coastUntil = if coasts then os.clock() + COAST_SECONDS else 0
					return planRoute(world, body, feet, to, penalties, function()
						if os.clock() > resumeAt then
							if not coasts then
								walkTowards(spotOf(standing))
							elseif os.clock() > coastUntil then
								stand()
							end
							frame()
							resumeAt = os.clock() + PLAN_SLICE_SECONDS
						end
					end, crowd.map())
				end
				local _, found, gap, everywhere, steps, walls = plan(goal)
				local door = walls and not found and doorOf(walls)
				if door then
					steps = select(5, plan(goalOf(door, body, 2, feet)))
				end
				local reach = string.format("no way on by walking or by a jump (%.1f studs across on the level, %.1f up)", body.leap(0), body.rise)
				noWay = if found then nil else closed or reach
				local problem, node, person, hopeless = nil, nil, nil, false
				-- Nearer to the target is no better place to wait for who stands in
				-- the only way.
				local shutBy = if jumpedOn and jumpedOn.thingAt and not found then jumpedOn else nil
				if found or not shutBy and (door or gap < lastGap - 1) then
					local farther = not found and (not everywhere or workspace.StreamingEnabled) and lastGap - gap > FARTHER_STUDS
					closed = nil
					done, problem, node, person = follow(steps, found, os.clock())
					if done then
						break
					elseif farther and not problem and not person then
						continue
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
					closest, strikes, waitingSince, stirred, closed = lastGap, 0, nil, false, nil
				end
				coasts = person ~= nil
				if person then
					if crowd.comes(person, feetNow()) then
						if giveWay(person) then
							break
						end
						stand()
					end
				elseif problem == nil then
					-- A new search from here finds nothing new until something moves.
					waitingSince = waitingSince or os.clock()
					feet = feetNow()
					local rest = root.Position
					waitsFor = "a way to open"
					known = nil
					stirs(feet)
					if closed == nil and not found and not shutBy then
						closed = closes(feetNow(), door) or false
					end
					local moved
					repeat
						resumeAt = os.clock() + (if found then 0 else 0.4)
						repeat
							walkTowards(rest)
							done = advance()
						until done or os.clock() > resumeAt
						moved = stirs(feet)
						stirred = stirred or moved
						hopeless = os.clock() - waitingSince >= (if stirred or found then PATIENCE_SECONDS else STILL_SECONDS)
					until done or moved or found or hopeless
					waitsFor = nil
					if done then
						break
					end
				end
				if strikes > MAX_STRIKES or hopeless then
					if shutBy then
						heldUpBy(shutBy, "stands in the only way, with no way over it")
					end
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
								else closed or reach
						),
					})
				end
			end

			noWay = nil
			local floor = floorAt(feetNow())
			local on = floor and typeof(target) == "Instance" and (floor == target or floor:IsDescendantOf(target))
			local manner = if on then "on" elseif typeof(target) ~= "Instance" or lastGap > TOUCH_REACH then "near" else "touched"
			table.insert(reached, `{manner} {label}`)
			walkTowards(root.Position + (if on then inward(floor, root.Position, 1) else Vector3.zero))
			return not on and isLast
		end

		-- Goes on to where the only prompt of a thing shows, if that is a few
		-- steps further than its edge.
		local function closeIn(target, isLast)
			local found = if isLast and params.near == nil and typeof(target) == "Instance" then target:QueryDescendants("ProximityPrompt[Enabled = true]") else {}
			local spot = if #found == 1 then spotOfPrompt(found[1]) else nil
			local reach = if spot then found[1].MaxActivationDistance else 0
			local short = if spot then (spot - root.Position).Magnitude - reach else -math.huge
			if short > -1 and short < CLOSING_STUDS then
				local ok, problem = pcall(walkTo, spot, "", false, 0.7 * reach)
				if ok then
					table.remove(reached)
				elseif type(problem) ~= "table" then
					error(problem, 0)
				end
			end
		end

		-- Where a player would stand for a target, and which way the face is: in a
		-- room, on what is flat, else right in front, on the side that has a floor,
		-- room and sight of it, first of all the one it faces or the player comes
		-- from.
		local function standBy(target): (Vector3, Vector3?)
			local pose, size = boxOf(target)
			local half, middle = halves(pose, size), pose.Position
			local near = nearOf(target, params.near)
			local world = surroundings(body, root, { model }, {}, crowd)
			local isSomebody = near == TALKING_STUDS
			local inside = if near == 0 and pose.UpVector.Y > 0.99 then BridgeVisit.inside(pose, size, { model }, nil, 1) else nil
			if inside and inside.isRoom then
				return pose * inside.feet, flat(pose:VectorToWorldSpace(inside.at - inside.feet)).Unit
			end
			if near == 0 and 2 * half.Y <= math.min(half.X, half.Z) then
				local top = middle + up(half.Y)
				if world.ceiling(top - up(body.top - body.step), body.top - body.step) == nil then
					return top, nil
				end
			end
			local toward = flat(if isSomebody then pose.LookVector else root.Position - middle)
			toward = if toward.Magnitude > 0.1 then toward.Unit else Vector3.zAxis
			local taken, spots = crowd.map().at, {}
			local eyes = OverlapParams.new()
			eyes.RespectCanCollide = true
			eyes.FilterDescendantsInstances = { model }
			for _, needsSight in { true, false } do
				for _, turn in { 0, 30, -30, 60, -60, 90, -90, 120, -120, 150, -150, 180 } do
					local side = CFrame.Angles(0, math.rad(turn), 0):VectorToWorldSpace(toward)
					local away = math.abs(side.X) * half.X + math.abs(side.Z) * half.Z + math.max(near, REACHING_STUDS)
					local spot = middle + side * away
					local height = world.floor(Vector3.new(spot.X, middle.Y - half.Y, spot.Z), body.stand + 1, DEEPEST_DROP)
					if height == nil then
						continue
					end
					spot = Vector3.new(spot.X, height, spot.Z)
					spots[1] = spots[1] or { spot, -side }
					local space = Vector3.new(ELBOWS, body.top - body.step, ELBOWS)
					local seen = workspace:Raycast(spot + up(body.top), middle - spot - up(body.top))
					if
						#workspace:GetPartBoundsInBox(CFrame.new(spot + up(body.step + 0.1 + space.Y / 2)), space, eyes) == 0
						and taken(spot, body.top) == nil
						and (not needsSight or seen == nil or seen.Instance == target or seen.Instance:IsDescendantOf(target) or seen.Instance:IsDescendantOf(model))
					then
						return spot, -side
					end
				end
			end
			if spots[1] then
				return table.unpack(spots[1])
			end
			return middle + up(half.Y), nil
		end

		local function put(target)
			body = measure(model, humanoid, root)
			local spot, face = target, nil
			if workspace.StreamingEnabled then
				local at: Vector3 = if typeof(target) == "Instance" then boxOf(target).Position elseif typeof(target) == "Vector2" then Vector3.new(target.X, root.Position.Y, target.Y) else target
				if workspace:Raycast(at + up(5), up(-DEEPEST_DROP)) == nil then
					pcall(player.RequestStreamAroundAsync, player, at, PATIENCE_SECONDS)
				end
			end
			if typeof(target) == "Instance" then
				spot, face = standBy(target)
			elseif typeof(target) == "Vector2" then
				spot = BridgeWalk.ground(target.X, target.Y) or error({ "there is no ground" })
			end
			local upright = CFrame.lookAlong(spot + up(body.stand + 0.1), face or flat(root.CFrame.LookVector))
			model:PivotTo(upright * root.CFrame:ToObjectSpace(model:GetPivot()))
			root.AssemblyLinearVelocity = Vector3.zero
			local camera = workspace.CurrentCamera
			if face and camera.CameraType ~= Enum.CameraType.Scriptable then
				camera.CFrame = CFrame.lookAlong(camera.CFrame.Position, face - up(0.18))
			end
			return spot, face
		end

		-- A game that lets nobody teleport puts the player back a moment later.
		-- The answer does not wait for that: then it is told with the next one.
		local undone, answered = nil, false
		local function watchStay(from)
			teleports += 1
			local own, here, last = teleports, root, root.Position
			local deadline = os.clock() + STAYS_SECONDS
			task.spawn(function()
				repeat
					RunService.Heartbeat:Wait()
					local at = here.Position
					if teleports ~= own or not here:IsDescendantOf(workspace) then
						return
					elseif flat(at - last).Magnitude > 5 and flat(at - from).Magnitude < 10 then
						undone = `the game put the player back to {place(at)}`
						if answered then
							hand.tell(`{player.Name} did not stay where \`rbx go --tp\` put them: {undone}`)
						end
						return
					end
					last = at
				until os.clock() > deadline
			end)
		end

		-- The rest of a course is worth a look when one hop of it fails: the player
		-- is put on what was missed, once alive again and placed by the game.
		local function goOnFrom(target)
			if humanoid.Health <= 0 or not root:IsDescendantOf(workspace) then
				leave()
				if not enter() then
					error({ "the player did not respawn", true })
				end
				local settled = os.clock() + 0.5
				repeat
					frame()
				until os.clock() > settled
			end
			if type(target) ~= "string" and typeof(target) ~= "table" and (typeof(target) ~= "Instance" or target:IsDescendantOf(workspace)) then
				put(target)
			end
		end

		-- What only the server has comes once this client asks for its place, or
		-- once the character is near it.
		local function reachStreamedOut(target)
			local asked, from, spot = os.clock(), root.Position, nil
			pcall(player.RequestStreamAroundAsync, player, target.at, PATIENCE_SECONDS)
			local found = find(target.path, target.at)
			if params.tp and found == nil then
				put(target.at)
				watchStay(from)
				asked, spot = os.clock(), model:GetPivot()
			end
			while found == nil and os.clock() - asked < STILL_SECONDS do
				frame()
				-- Its floor comes with it.
				if spot and undone == nil then
					model:PivotTo(spot)
					root.AssemblyLinearVelocity = Vector3.zero
				end
				found = find(target.path, target.at)
			end
			if found == nil and not params.tp then
				walkTo(target.at, target.path, false, SIGHT_STUDS)
				table.remove(reached)
				found = find(target.path, target.at)
			end
			return found or error({ `the server has it at {place(target.at)}, and this client does not get it: the game removes or hides it here` })
		end

		-- `frame` has given the order to walk to a point already.
		local comesToRest = false
		RunService:BindToRenderStep(ORDER_STEP, Enum.RenderPriority.Input.Value + 1, function()
			if comesToRest or not ownAccord then
				order()
			end
		end)
		if not params.tp then
			gaze.follow(alongTheWay, 0.32)
		end
		local label, faces, view
		local passed = {}
		local ok, problem = pcall(function()
			for index, named in targets do
				label = labelOf(named)
				local target, several = named, nil
				local function reach()
					if typeof(named) == "table" then
						target = reachStreamedOut(named)
					elseif type(named) == "string" then
						local found, missing
						found, missing, several = find(named, root.Position, passed)
						target = found or error({ if several then `there are {several}, and each was a target before` else missing })
						label = labelOf(target, several)
					end
					if typeof(target) == "Instance" then
						passed[target] = true
					end
					if params.tp then
						local from = root.Position
						local _, face = put(target)
						watchStay(from)
						table.insert(reached, `teleported to {label}`)
						faces = face and index == #targets and target
					else
						faces = walkTo(target, label, index == #targets) and target
						closeIn(target, index == #targets)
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
		leave()
		comesToRest = true
		if root:IsDescendantOf(workspace) then
			humanoid.WalkSpeed = walkSpeed
			if not ok then
				stand()
			end
			if ok and typeof(faces) == "Instance" and faces:IsDescendantOf(workspace) then
				view = hand.look(faces, gaze)
			end
			local restBy = os.clock() + 0.5
			while flat(root.AssemblyLinearVelocity).Magnitude > 0.1 and os.clock() < restBy do
				RunService.Heartbeat:Wait()
			end
		end
		RunService:UnbindFromRenderStep(ORDER_STEP)
		if ownAccord then
			humanoid:MoveTo(root.Position)
		end
		player:Move(Vector3.zero, false)
		if pressed then
			hand.key(false, Enum.KeyCode.W)
		end
		gaze.stop()
		answered = true
		if undone and ok then
			ok, problem = false, { undone }
			table.remove(reached)
		end
		if not ok then
			if type(problem) ~= "table" then
				error(problem, 0)
			end
			table.insert(missed, `{label}: {problem[1]}`)
		end
		local stood, waited = {}, {}
		for _, wait in holds do
			if waited[wait.by] == nil then
				waited[wait.by] = { by = wait.by, at = wait.at, seconds = 0 }
				table.insert(stood, waited[wait.by])
			end
			waited[wait.by].seconds += wait.seconds
		end
		for index = #stood, 1, -1 do
			local wait = stood[index]
			if wait.seconds < 1 then
				table.remove(stood, index)
			else
				stood[index] = `{string.format("%.1f", wait.seconds)} s for {wait.by} at {place(wait.at)}`
			end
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
			view = view,
			prompts = promptsNow(),
			falls = if #falls > 0 then falls else nil,
			stoodStill = if #stood > 0 then stood else nil,
			elapsedSeconds = math.round((os.clock() - startedAt) * 10) / 10,
		}
	end

	return api
end

return BridgeWalk
