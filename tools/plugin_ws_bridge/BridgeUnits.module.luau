-- How a group of units moves while a recording runs: where they stick, fall,
-- stand in walls or in each other, jerk, or slide without an animation. Also
-- who a camera follows and which markers an animation has.
-- The bridge clones this module next to BridgePlayNames.
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")

local STEP_SECONDS = 0.1
-- Rays and overlaps are asked for each unit about once in this time.
local LOOK_SECONDS = 1
local STILL_SECONDS = 3
local FALL_SECONDS = 1.5
-- A walk that began this long ago has its animation by now.
local STRIDE_SECONDS = 0.5
local FALL_SPEED = 100
local MOST_PLACES = 3
local PLACE_STUDS = 10
local FLAT = Vector3.new(1, 0, 1)
local SIDES = { Vector3.xAxis, -Vector3.xAxis, Vector3.yAxis, -Vector3.yAxis, Vector3.zAxis, -Vector3.zAxis }

local BridgeUnits = {}

local function rounded(number, steps)
	return math.round(number * (steps or 10)) / (steps or 10)
end

local function spot(position)
	return `{rounded(position.X)},{rounded(position.Y)},{rounded(position.Z)}`
end

-- The distance from the middle of a character's root to its soles.
function BridgeUnits.standing(model, humanoid, root)
	local leg = model:FindFirstChild("Left Leg")
	return math.max(humanoid.HipHeight + (if leg then leg.Size.Y else 0), 0.5) + root.Size.Y / 2
end

-- Who a client's camera follows, and whether that is nobody to watch: nothing
-- at all, or somebody else who was removed, died or falls.
function BridgeUnits.followed(camera): (string, boolean)
	local subject = camera.CameraSubject
	if Players.LocalPlayer == nil then
		return "nobody: only a client has a camera", false
	elseif camera.CameraType == Enum.CameraType.Scriptable then
		return "a script", false
	elseif subject == nil then
		return "nothing", true
	end
	local humanoid = if subject:IsA("Humanoid") then subject else nil
	local name = (humanoid and humanoid.Parent or subject).Name
	if name == Players.LocalPlayer.Name then
		return name, false
	end
	local root = humanoid and humanoid.RootPart
	local state = if not subject:IsDescendantOf(workspace) then "removed"
		elseif humanoid and humanoid.Health <= 0 then "dead"
		elseif root and root.AssemblyLinearVelocity.Y < -FALL_SPEED then "falling"
		else nil
	return if state then `{name} ({state})` else name, state ~= nil
end

-- The markers of an animation as pairs of name and time, in their order.
function BridgeUnits.markersOf(clip)
	local markers = {}
	for _, object in if clip then clip:GetDescendants() else {} do
		if object:IsA("KeyframeMarker") then
			table.insert(markers, { object.Name, object.Parent.Time })
		elseif object:IsA("MarkerCurve") then
			for _, marker in object:GetMarkers() do
				table.insert(markers, { object.Name, marker.Time })
			end
		end
	end
	table.sort(markers, function(a, b)
		return a[2] < b[2]
	end)
	return markers
end

-- Whether the point is in the part itself: from there every ray leaves it
-- unseen, and one from above meets it first.
local function isInside(part, point)
	if part.ClassName == "Part" and part.Shape == Enum.PartType.Block then
		return true
	end
	local only = RaycastParams.new()
	only.FilterType = Enum.RaycastFilterType.Include
	only.FilterDescendantsInstances = { part }
	local reach = part.Size.Magnitude
	for _, side in SIDES do
		if workspace:Raycast(point, side * reach, only) then
			return false
		end
	end
	return workspace:Raycast(point + Vector3.yAxis * reach, -Vector3.yAxis * reach, only) ~= nil
end

local function isBody(part)
	local model = part:FindFirstAncestorWhichIsA("Model")
	return model ~= nil and model:FindFirstChildOfClass("Humanoid") ~= nil
end

-- `read()` gives the units of this moment by a key of their own: models, parts,
-- positions or CFrames.
function BridgeUnits.watch(read)
	local units, numbers, order = {}, {}, {}
	local faults = {}
	local elapsed, sinceStep, steps = 0, 0, 0
	local most, mostAt, now, came, died, lay = 0, 0, 0, 0, 0, 0
	local crowd = { sum = 0, looks = 0, most = 0, of = 0, at = 0, nextLook = 0 }
	local overlap = OverlapParams.new()
	overlap.RespectCanCollide = true

	-- Each unit counts once in a fault, with its worst case.
	local function fault(kind, unit, amount, position, by)
		local cases = faults[kind] or {}
		faults[kind] = cases
		local case = cases[unit]
		if case == nil or amount > case.amount then
			cases[unit] = { amount = amount, at = elapsed, position = position, by = by }
		end
	end

	local function join(key, thing)
		local isInstance = typeof(thing) == "Instance"
		local model = if isInstance and thing:IsA("Model") then thing else nil
		local name = if isInstance then thing.Name elseif type(key) == "number" then `#{key}` else tostring(key)
		numbers[name] = (numbers[name] or 0) + 1
		local unit = { name = name, number = numbers[name], model = model, own = if isInstance then thing else nil, walked = 0, seconds = 0, flips = 0, stops = 0, nextLook = elapsed + #order % 10 * STEP_SECONDS }
		units[key] = unit
		table.insert(order, unit)
		return unit
	end

	local function placeOf(unit, thing)
		if typeof(thing) == "Vector3" then
			return thing
		elseif typeof(thing) == "CFrame" then
			return thing.Position
		elseif unit.model == nil then
			return thing.Position
		end
		local humanoid = unit.humanoid
		if humanoid == nil or humanoid.Parent ~= unit.model then
			humanoid = unit.model:FindFirstChildOfClass("Humanoid")
			unit.humanoid = humanoid
		end
		unit.root = humanoid and humanoid.RootPart or unit.model.PrimaryPart
		return if unit.root then unit.root.Position else unit.model:GetPivot().Position
	end

	-- What the unit bumps into and stands on: anything it collides with but itself.
	local function solidFor(unit)
		if unit.solid == nil then
			unit.solid = RaycastParams.new()
			unit.solid.FilterDescendantsInstances, unit.solid.RespectCanCollide = { unit.own }, true
		end
		if unit.root then
			unit.solid.CollisionGroup = unit.root.CollisionGroup
		end
		return unit.solid
	end

	-- A Humanoid that `MoveTo` sends has no MoveDirection on the server.
	local function wayToGo(humanoid, position)
		local toPart, goal = humanoid.WalkToPart, humanoid.WalkToPoint
		if humanoid.MoveDirection.Magnitude > 0.1 then
			return humanoid.MoveDirection
		elseif toPart then
			goal = toPart.CFrame * goal
		elseif goal == Vector3.zero then
			return nil
		end
		local way = (goal - position) * FLAT
		return if way.Magnitude > 2.5 then way.Unit else nil
	end

	local function move(unit, position, seconds)
		local last, humanoid = unit.position, unit.humanoid
		unit.position = position
		if humanoid and humanoid.Health <= 0 then
			if last == nil then
				lay += 1
			elseif not unit.dead then
				died += 1
			end
			unit.dead = true
			return
		elseif last == nil or unit.dead or unit.step < steps - 3 then
			came += 1
			unit.dead, unit.heading, unit.fell, unit.gap, unit.velocity = false, nil, nil, nil, nil
			unit.from, unit.fromAt = position, elapsed
			return
		end
		local step = position - last
		local flat = step * FLAT
		-- One that goes this fast already did not jump, though a client sees it
		-- move unevenly, and a fall most of all.
		local likely = if unit.velocity then unit.velocity * seconds else step
		local off = (step - likely) * (if unit.fell and step.Y < 0 then FLAT else Vector3.one)
		if off.Magnitude > 8 + likely.Magnitude / 2 and step.Magnitude / seconds > math.max(80, 3 * (if humanoid then humanoid.WalkSpeed else 0)) then
			fault("jumped", unit, step.Magnitude, last, `to {spot(position)}`)
			unit.from, unit.fromAt, unit.heading, unit.fell, unit.velocity = position, elapsed, nil, nil, nil
			return
		end
		unit.velocity = step / seconds
		unit.speed = flat.Magnitude / seconds
		unit.walked += flat.Magnitude
		unit.seconds += if unit.speed > 0.5 then seconds else 0

		unit.flips *= math.exp(-seconds)
		if flat.Magnitude > 0.15 then
			local heading = flat.Unit
			if unit.heading and heading:Dot(unit.heading) < -0.2 then
				unit.flips += 1
				if unit.flips >= 3 then
					fault("shook", unit, unit.flips, position, unit.on)
				end
			end
			unit.heading = heading
		end

		-- A stop so short that it is no rest.
		unit.stops *= math.exp(-seconds / 3)
		if unit.speed > 4 then
			if unit.halted and elapsed - unit.halted < 0.7 then
				unit.stops += 1
				if unit.stops >= 3 then
					fault("jerked", unit, unit.stops, position, unit.on)
				end
			end
			unit.halted, unit.strides = nil, unit.strides or elapsed + STRIDE_SECONDS
		elseif unit.strides and unit.speed < 1 then
			unit.halted, unit.strides = elapsed, nil
		end

		if step.Y / seconds < -25 then
			unit.fell = unit.fell or { at = elapsed, position = last }
			if elapsed - unit.fell.at >= FALL_SECONDS then
				fault("fell", unit, unit.fell.position.Y - position.Y, unit.fell.position)
			end
		else
			unit.fell = nil
		end

		-- Only a Humanoid tells whether it is meant to walk.
		local way = if humanoid then wayToGo(humanoid, position) else nil
		local wants = if humanoid then way ~= nil else unit.walked > 4
		if not wants or unit.fell or ((position - unit.from) * FLAT).Magnitude > 2 then
			unit.from, unit.fromAt, unit.by = position, elapsed, nil
		elseif elapsed - unit.fromAt >= STILL_SECONDS then
			if humanoid and unit.by == nil then
				local ahead = workspace:Raycast(position, way * 5, solidFor(unit))
					or workspace:Raycast(position - Vector3.new(0, 1.5, 0), way * 5, solidFor(unit))
				unit.by = if ahead then ahead.Instance:GetFullName() else ""
			end
			fault(if humanoid then "stuck" else "still", unit, elapsed - unit.fromAt, position, if unit.by ~= "" then unit.by else nil)
		end
	end

	-- What a glance at one unit would show.
	local function look(unit)
		local position, humanoid = unit.position, unit.humanoid
		for _, part in workspace:GetPartBoundsInRadius(position, 0.05, overlap) do
			if not isBody(part) and part ~= unit.own and not (unit.own and part:IsDescendantOf(unit.own)) and isInside(part, position) then
				fault("inside", unit, 1, position, part:GetFullName())
				break
			end
		end
		if unit.model == nil or unit.root == nil then
			return
		elseif unit.height == nil then
			local box, size = unit.model:GetBoundingBox()
			unit.height = if humanoid then BridgeUnits.standing(unit.model, humanoid, unit.root) else position.Y - box.Position.Y + size.Y / 2
		end
		-- What holds the unit up can be another one, or an edge beside its middle.
		local floors = solidFor(unit)
		local down = Vector3.new(0, -unit.height - 20, 0)
		local floor = workspace:Raycast(position, down, floors)
		local gap = if floor then position.Y - floor.Position.Y - unit.height else 0
		unit.on = if floor then floor.Instance:GetFullName() else nil
		if gap > 0.6 then
			local edge = workspace:Spherecast(position, 1, down, floors)
			gap = math.min(gap, if edge then position.Y - edge.Position.Y - unit.height else gap)
		end
		if floor and isBody(floor.Instance) then
			if math.abs(gap) < 1 then
				fault("climbed", unit, 1, position, unit.on)
			end
		elseif unit.gap and math.abs(gap - unit.gap) < 0.3 and math.abs(gap) > 0.6 then
			fault(if gap > 0 then "floats" else "sunk", unit, math.abs(gap), position, unit.on)
		end
		unit.gap = gap
	end

	-- Only a client plays the animations of what others move.
	local function lookAtStride(unit)
		unit.strides = elapsed + LOOK_SECONDS
		local animator = unit.model and unit.model:FindFirstChildWhichIsA("Animator", true)
		if animator and unit.fell == nil and #animator:GetPlayingAnimationTracks() == 0 then
			fault("slides", unit, 1, unit.position)
		end
	end

	local function lookAtCrowd(present)
		local cells, count, inOthers = {}, 0, 0
		for _, unit in present do
			local position = unit.position
			local cell = position.X // 1 * 1e6 + position.Z // 1
			count += 1
			for x = -1, 1 do
				for z = -1, 1 do
					for _, other in cells[cell + x * 1e6 + z] or {} do
						local gap = other.position - position
						if (gap * FLAT).Magnitude < 1 and math.abs(gap.Y) < 3 then
							unit.crowded, other.crowded = elapsed, elapsed
						end
					end
				end
			end
			cells[cell] = cells[cell] or {}
			table.insert(cells[cell], unit)
		end
		for _, unit in present do
			inOthers += if unit.crowded == elapsed then 1 else 0
		end
		if count > 1 then
			crowd.sum += inOthers / count
			crowd.looks += 1
			if inOthers > crowd.most then
				crowd.most, crowd.of, crowd.at = inOthers, count, elapsed
			end
		end
	end

	local api = {}

	function api.step(delta)
		elapsed += delta
		sinceStep += delta
		if sinceStep < STEP_SECONDS then
			return
		end
		steps += 1
		local present = {}
		for key, thing in read() do
			key = if typeof(thing) == "Instance" then thing else key
			local unit = units[key] or join(key, thing)
			move(unit, placeOf(unit, thing), sinceStep)
			unit.step = steps
			if not unit.dead then
				table.insert(present, unit)
			end
		end
		now = #present
		if now > most then
			most, mostAt = now, elapsed
		end
		for _, unit in present do
			if elapsed >= unit.nextLook then
				unit.nextLook = elapsed + LOOK_SECONDS
				look(unit)
			end
			if unit.strides and elapsed >= unit.strides and RunService:IsClient() then
				lookAtStride(unit)
			end
		end
		if elapsed >= crowd.nextLook then
			crowd.nextLook = elapsed + LOOK_SECONDS
			lookAtCrowd(present)
		end
		sinceStep = 0
	end

	local function nameOf(unit)
		return if numbers[unit.name] > 1 then `{unit.name} #{unit.number}` else unit.name
	end

	-- One line for a fault: how many, the worst, and the places that have most.
	local function told(kind, what, measure)
		local cases = faults[kind]
		if cases == nil then
			return nil
		end
		local count, worst, worstUnit, places = 0, nil, nil, {}
		for unit, case in cases do
			count += 1
			if worst == nil or case.amount > worst.amount then
				worst, worstUnit = case, unit
			end
			local place = nil
			for _, known in places do
				if (known.position - case.position).Magnitude < PLACE_STUDS then
					place = known
				end
			end
			if place then
				place.count += 1
			else
				table.insert(places, { position = case.position, count = 1, by = case.by })
			end
		end
		table.sort(places, function(left, right)
			return left.count > right.count
		end)
		local texts = {}
		for index, place in places do
			if index <= MOST_PLACES then
				table.insert(texts, `{spot(place.position)}{if place.by then ` ({place.by})` else ""}{if place.count > 1 then ` x{place.count}` else ""}`)
			end
		end
		local more = if #places > MOST_PLACES then ` and {#places - MOST_PLACES} more` else ""
		local text = what
		if #order > 1 then
			text = `{if count == #order then "all" else count} of {#order} {what}`
			text ..= if measure and count > 1 then `, most {nameOf(worstUnit)}` else `, {nameOf(worstUnit)}`
		end
		text ..= string.format(measure or "", tostring(rounded(worst.amount)), tostring(rounded(worst.at)))
		return `{text}; at {table.concat(texts, ", ")}{more}`
	end

	function api.lines()
		if #order == 0 then
			return if steps == 0 then {} else { `no units in {rounded(elapsed)} s` }
		end
		local gone, walked, seconds = 0, 0, 0
		for _, unit in order do
			gone += if not unit.dead and unit.step < steps - 3 then 1 else 0
			walked += unit.walked
			seconds += unit.seconds
		end
		local head = `walked {rounded(walked / #order)} studs`
		if #order > 1 then
			head = `{#order} units in {rounded(elapsed)} s, {most} at once at {rounded(mostAt)} s, {now} now; each {head}`
		else
			head ..= ` in {rounded(elapsed)} s`
		end
		head ..= if seconds > 0 then `, at {rounded(walked / seconds)} studs/s while moving` else ""
		head ..= if came > #order - lay then `, {came} spawns` else ""
		head ..= if died > 0 then `, {died} died` else ""
		head ..= if lay > 0 then `, {lay} dead from the start` else ""
		head ..= if gone > 0 then `, {gone} gone{if order[1].humanoid then " without dying" else ""}` else ""
		local lines = { head }
		for _, entry in {
			{ "fell", "fell", " %s studs at %s s" },
			{ "stuck", `walked on the spot for {STILL_SECONDS} s or more`, " for %s s until %s s" },
			{ "still", `stood still for {STILL_SECONDS} s or more`, " for %s s until %s s" },
			{ "inside", "stood inside something solid" },
			{ "climbed", "stood on top of others" },
			{ "shook", "turned back and forth", "" },
			{ "jerked", "stopped for a moment again and again on the way", "" },
			{ "floats", "floated above the floor", " by %s studs" },
			{ "sunk", "stood in the floor", " by %s studs" },
			{ "jumped", "changed place at once", " by %s studs at %s s" },
			{ "slides", "walked with no animation playing" },
		} do
			table.insert(lines, told(entry[1], entry[2], entry[3]))
		end
		if crowd.looks > 0 and crowd.sum / crowd.looks >= 0.02 then
			table.insert(lines, `{math.round(100 * crowd.sum / crowd.looks)}% stood within 1 stud of another on average, {crowd.most} of {crowd.of} at {rounded(crowd.at)} s`)
		end
		return lines
	end

	return api
end

return BridgeUnits
