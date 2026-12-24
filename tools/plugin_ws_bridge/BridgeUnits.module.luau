-- How a group of units moves while a recording runs: where they stick, fall,
-- stand in walls or in each other, turn to and fro or slide without an animation.
-- The bridge clones this module next to BridgePlayNames.
local RunService = game:GetService("RunService")

local STEP_SECONDS = 0.1
-- Rays and overlaps are asked for each unit about once in this time.
local LOOK_SECONDS = 1
local STILL_SECONDS = 3
local FALL_SECONDS = 1.5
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

-- `read()` gives the units of this moment by a key of their own: models, parts,
-- positions or CFrames. `ignored` are instances that belong to the units.
function BridgeUnits.watch(read, ignored)
	local units, numbers, order = {}, {}, {}
	local faults = {}
	local elapsed, sinceStep, turn = 0, 0, 0
	local most, mostAt, now, came, died = 0, 0, 0, 0, 0
	local crowd = { sum = 0, looks = 0, most = 0, of = 0, at = 0 }
	local solid, overlap = RaycastParams.new(), OverlapParams.new()
	solid.FilterDescendantsInstances, solid.RespectCanCollide = ignored, true
	overlap.FilterDescendantsInstances, overlap.RespectCanCollide = ignored, true

	-- Each unit counts once in a fault, with its worst case.
	local function fault(kind, unit, amount, position, by)
		local cases = faults[kind] or {}
		faults[kind] = cases
		local case = cases[unit]
		if case == nil or amount > case.amount then
			cases[unit] = { amount = amount, at = elapsed, position = position, by = by, times = if case then case.times else 0 }
		end
		cases[unit].times += 1
	end

	local function join(key, thing)
		local isInstance = typeof(thing) == "Instance"
		local model = if isInstance and thing:IsA("Model") then thing else nil
		local name = if isInstance then thing.Name else tostring(key)
		numbers[name] = (numbers[name] or 0) + 1
		local unit = { name = name, number = numbers[name], model = model, walked = 0, seconds = 0, flips = 0, looks = 0, slides = 0 }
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

	local function move(unit, position, seconds)
		local last, humanoid = unit.position, unit.humanoid
		unit.position = position
		if humanoid and humanoid.Health <= 0 then
			died += if unit.dead then 0 else 1
			unit.dead = true
			return
		elseif last == nil or unit.dead or unit.seen < elapsed - 3 * STEP_SECONDS then
			came += 1
			unit.dead, unit.heading, unit.fell, unit.gap = false, nil, nil, nil
			unit.from, unit.fromAt = position, elapsed
			return
		end
		local step = position - last
		local flat = step * FLAT
		if step.Magnitude > 8 and step.Magnitude / seconds > math.max(80, 3 * (if humanoid then humanoid.WalkSpeed else 0)) and step.Y > -flat.Magnitude - 8 then
			fault("jumped", unit, step.Magnitude, last, spot(position))
			unit.from, unit.fromAt, unit.heading, unit.fell = position, elapsed, nil, nil
			return
		end
		unit.seconds += seconds
		unit.walked += flat.Magnitude
		unit.speed = flat.Magnitude / seconds

		unit.flips *= math.exp(-seconds)
		if flat.Magnitude > 0.15 then
			local heading = flat.Unit
			if unit.heading and heading:Dot(unit.heading) < -0.2 then
				unit.flips += 1
				if unit.flips >= 3 then
					fault("shook", unit, unit.flips, position)
				end
			end
			unit.heading = heading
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
		local wants = if humanoid then humanoid.MoveDirection.Magnitude > 0.1 else unit.walked > 4
		if not wants or unit.fell or ((position - unit.from) * FLAT).Magnitude > 2 then
			unit.from, unit.fromAt, unit.by = position, elapsed, nil
		elseif elapsed - unit.fromAt >= STILL_SECONDS then
			if humanoid and unit.by == nil then
				local ahead = workspace:Raycast(position, humanoid.MoveDirection * 5, solid)
					or workspace:Raycast(position - Vector3.new(0, 1.5, 0), humanoid.MoveDirection * 5, solid)
				unit.by = if ahead then ahead.Instance:GetFullName() else ""
			end
			fault(if humanoid then "stuck" else "still", unit, elapsed - unit.fromAt, position, if unit.by ~= "" then unit.by else nil)
		end
	end

	-- What a glance at one unit would show.
	local function look(unit)
		local position, humanoid = unit.position, unit.humanoid
		unit.looks += 1
		for _, part in workspace:GetPartBoundsInRadius(position, 0.05, overlap) do
			if isInside(part, position) then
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
		local floor = workspace:Raycast(position, Vector3.new(0, -unit.height - 20, 0), solid)
		local gap = if floor then position.Y - floor.Position.Y - unit.height else 0
		if unit.gap and math.abs(gap - unit.gap) < 0.3 and math.abs(gap) > 0.6 then
			fault(if gap > 0 then "floats" else "sunk", unit, math.abs(gap), position, floor.Instance:GetFullName())
		end
		unit.gap = gap
		local animator = unit.model:FindFirstChildWhichIsA("Animator", true)
		if RunService:IsClient() and animator and (unit.speed or 0) > 3 then
			unit.slides = if #animator:GetPlayingAnimationTracks() == 0 then unit.slides + 1 else 0
			if unit.slides >= 2 then
				fault("slides", unit, unit.slides, position)
			end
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
		local present = {}
		for key, thing in read() do
			key = if typeof(thing) == "Instance" then thing else key
			local unit = units[key] or join(key, thing)
			move(unit, placeOf(unit, thing), sinceStep)
			unit.seen = elapsed
			if not unit.dead then
				table.insert(present, unit)
			end
		end
		now = #present
		if now > most then
			most, mostAt = now, elapsed
		end
		turn += sinceStep / LOOK_SECONDS
		for index, unit in present do
			local due = (turn + index / now) // 1
			if due ~= unit.turn then
				unit.turn = due
				look(unit)
			end
		end
		if turn // 1 ~= crowd.turn then
			crowd.turn = turn // 1
			lookAtCrowd(present)
		end
		sinceStep = 0
	end

	local function nameOf(unit)
		return if numbers[unit.name] > 1 then `{unit.name} #{unit.number}` else unit.name
	end

	-- One line for a fault: how many, the worst, and the places that have most.
	local function told(kind, says)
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
		local more = if #places > MOST_PLACES then ` and {#places - MOST_PLACES} more places` else ""
		return `{says(count, worst, nameOf(worstUnit))}; at {table.concat(texts, ", ")}{more}`
	end

	function api.lines()
		if #order == 0 then
			return { `no units in {rounded(elapsed)} s` }
		end
		local gone, walked, seconds = 0, 0, 0
		for _, unit in order do
			gone += if not unit.dead and unit.seen < elapsed - 3 * STEP_SECONDS then 1 else 0
			walked += unit.walked
			seconds += unit.seconds
		end
		local head = `{#order} unit{if #order == 1 then "" else "s"} in {rounded(elapsed)} s`
		if #order > 1 then
			head ..= `, {most} at once at {rounded(mostAt)} s, {now} now`
		end
		head ..= if came > #order then `, {came} spawns` else ""
		head ..= if died > 0 then `, {died} died` else ""
		head ..= if gone > 0 then `, {gone} gone{if order[1].humanoid then " without dying" else ""}` else ""
		head ..= `; walked {rounded(walked / #order)} studs each at {rounded(walked / math.max(seconds, 0.1))} studs/s`
		local lines = { head }
		local function all(count)
			return if count == #order then (if count == 1 then "" else `all {count} `) else `{count} of {#order} `
		end
		for _, line in {
			told("fell", function(count, worst, name)
				return `{all(count)}fell, {name} {rounded(worst.amount)} studs at {rounded(worst.at)} s`
			end) or "",
			told("stuck", function(count, worst, name)
				return `{all(count)}walked on the spot for {STILL_SECONDS} s or more, {name} for {rounded(worst.amount)} s until {rounded(worst.at)} s`
			end) or "",
			told("still", function(count, worst, name)
				return `{all(count)}stood still for {STILL_SECONDS} s or more, {name} for {rounded(worst.amount)} s until {rounded(worst.at)} s`
			end) or "",
			told("inside", function(count, worst, name)
				return `{all(count)}stood inside something solid, {name} at {rounded(worst.at)} s`
			end) or "",
			told("shook", function(count, worst, name)
				return `{all(count)}turned back and forth, {name} worst at {rounded(worst.at)} s`
			end) or "",
			told("floats", function(count, worst, name)
				return `{all(count)}floated above the floor, {name} by {rounded(worst.amount)} studs`
			end) or "",
			told("sunk", function(count, worst, name)
				return `{all(count)}stood in the floor, {name} by {rounded(worst.amount)} studs`
			end) or "",
			told("jumped", function(count, worst, name)
				return `{all(count)}changed place at once, {name} by {rounded(worst.amount)} studs at {rounded(worst.at)} s to {worst.by}`
			end) or "",
			told("slides", function(count, _, name)
				return `{all(count)}walked with no animation playing, such as {name}`
			end) or "",
		} do
			if line ~= "" then
				table.insert(lines, line)
			end
		end
		if crowd.looks > 0 and crowd.sum / crowd.looks >= 0.02 then
			table.insert(lines, `{math.round(100 * crowd.sum / crowd.looks)}% stood within 1 stud of another on average, {crowd.most} of {crowd.of} at {rounded(crowd.at)} s`)
		end
		return lines
	end

	return api
end

return BridgeUnits
