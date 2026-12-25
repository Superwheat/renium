-- Vehicles, lifts, ragdolls and what breaks: what is wrong with the way their
-- parts are joined, and how they move while a recording runs. The bridge clones
-- this module next to BridgePlayNames.
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")

local STEP_SECONDS = 0.1
local MOST_STEPS = 6000
local MOST_PARTS = 400
local MOST_LINES = 6
local MOST_STOPS = 4
local FLAT = Vector3.new(1, 0, 1)
-- Classes that act on their first attachment alone; the Align ones when asked to.
local ALONE = { VectorForce = true, LinearVelocity = true, AngularVelocity = true, Torque = true, AlignPosition = true, AlignOrientation = true }
-- Classes that hold their two attachments on one point, or on one line.
local ON_POINT = { HingeConstraint = true, BallSocketConstraint = true, UniversalConstraint = true, RigidConstraint = true }
local ON_LINE = { PrismaticConstraint = true, CylindricalConstraint = true }
-- What hangs between two points of a map as a rope or a bar that shows.
local DRAWN = { RopeConstraint = true, RodConstraint = true, SpringConstraint = true }
local SAME_AXIS = { HingeConstraint = true, RigidConstraint = true, PrismaticConstraint = true }

local BridgeMachines = {}

local function rounded(number, steps)
	return math.round(number * (steps or 10)) / (steps or 10) + 0
end

local function spot(position)
	return `{rounded(position.X)},{rounded(position.Y)},{rounded(position.Z)}`
end

local function degreesBetween(left, right)
	return math.deg(math.acos(math.clamp(left:Dot(right), -1, 1)))
end

-- The degrees from one CFrame to another, 0 where it is only imprecision.
local function turnBetween(from, to)
	local _, angle = from:ToObjectSpace(to):ToAxisAngle()
	return if angle > 0.002 then math.deg(angle) else 0
end

local function partsOf(target)
	local parts = target:QueryDescendants("BasePart")
	if target:IsA("BasePart") then
		table.insert(parts, target)
	end
	return parts
end

local function seatOf(target)
	return if target:IsA("VehicleSeat") then target else target:FindFirstChildWhichIsA("VehicleSeat", true)
end

-- How far a joint's two attachments are from where it holds them.
local function apart(joint)
	local from, to, onLine = joint.Attachment0, joint.Attachment1, ON_LINE[joint.ClassName]
	if from == nil or to == nil or not (onLine or ON_POINT[joint.ClassName]) then
		return 0
	end
	local way = to.WorldPosition - from.WorldPosition
	return (if onLine then way - from.WorldAxis * way:Dot(from.WorldAxis) else way).Magnitude
end

local function rootOf(attachment)
	local part = attachment and attachment:FindFirstAncestorWhichIsA("BasePart")
	return part and part.AssemblyRootPart
end

-- How far a joint turns its second part over when the game runs.
local function twist(joint)
	local axis, other = joint.Attachment0.WorldAxis, joint.Attachment1.WorldAxis
	if SAME_AXIS[joint.ClassName] then
		return degreesBetween(axis, other)
	elseif joint.ClassName == "CylindricalConstraint" then
		local turn = degreesBetween(joint.WorldRotationAxis, other)
		return math.min(turn, 180 - turn)
	end
	return 0
end

-- The most a joint lifts with, and the property that says so.
local function lifting(joint)
	local name = nil
	if ON_LINE[joint.ClassName] and joint.ActuatorType.Name ~= "None" then
		name = `{joint.ActuatorType.Name}MaxForce`
	elseif joint.ClassName == "AlignPosition" and not joint.RigidityEnabled and joint.ForceLimitMode.Name == "Magnitude" then
		name = "MaxForce"
	end
	return if name then joint[name] else math.huge, name
end

local function sharesSpace(part, other)
	local only = OverlapParams.new()
	only.FilterType = Enum.RaycastFilterType.Include
	only.FilterDescendantsInstances = { other }
	return part.CanCollide
		and other.CanCollide
		and part:CanCollideWith(other)
		and #workspace:GetPartBoundsInBox(part.CFrame, part.Size - Vector3.one * 0.1, only) > 0
		and #workspace:GetPartsInPart(part, only) > 0
end

-- Tells what in the way the parts of `target` are joined keeps it from
-- working. `say(weight, element, text, other)` gets each fault, with %s in the
-- text for `other`.
function BridgeMachines.faults(target, say)
	local constraints, seat, joined = target:QueryDescendants("Constraint"), seatOf(target), {}
	-- A character holds the joints of its ragdoll ready while its motors, or
	-- anchors, hold it.
	local model = target:FindFirstAncestorWhichIsA("Model")
	local isCharacter = target:FindFirstChildWhichIsA("Humanoid", true) ~= nil or model and model:FindFirstChildWhichIsA("Humanoid") ~= nil
	if #constraints == 0 and seat == nil or not target:IsDescendantOf(workspace) then
		return
	end
	for _, joint in constraints do
		local class, from, to = joint.ClassName, joint.Attachment0, joint.Attachment1
		local alone = ALONE[class] and (not string.find(class, "^Align") or joint.Mode.Name == "OneAttachment")
		if not joint.Enabled then
			continue
		elseif from == nil or to == nil and not alone then
			say(98, joint, `has no {if from then "Attachment1" else "Attachment0"}, so it does nothing`)
			continue
		end
		local first, second = from:FindFirstAncestorWhichIsA("BasePart"), to and to:FindFirstAncestorWhichIsA("BasePart")
		if first == nil or to and second == nil then
			continue
		end
		local root, other = first.AssemblyRootPart, second and second.AssemblyRootPart
		joined[root] = true
		if other then
			joined[other] = true
		end
		if root.Anchored and (ALONE[class] or other.Anchored) then
			if not isCharacter and not (DRAWN[class] and joint.Visible) then
				say(97, joint, "moves nothing: %s is anchored", first)
			end
			continue
		elseif root == other then
			if not isCharacter then
				say(96, joint, "does nothing: welds fix %s to its other part already", first)
			end
			continue
		end
		if ON_POINT[class] or ON_LINE[class] then
			local gap, turn = apart(joint), twist(joint)
			if gap > 0.3 then
				say(94, joint, `joins two points that are {rounded(gap)} studs apart, so its parts jump together when the game runs`)
			elseif turn > 5 then
				say(93, joint, `turns %s by {math.round(turn)} degrees when the game runs: the Axis of its two attachments differs`, second)
			end
			if sharesSpace(second, first) then
				say(92, second, "is inside %s and both collide, so it rubs or sticks; add a NoCollisionConstraint", first)
			end
		elseif class == "SpringConstraint" and joint.Stiffness == 0 then
			say(91, joint, "has Stiffness 0, so it carries nothing")
		end
		local load = if root.Anchored then second elseif other == nil or other.Anchored then first else nil
		local force, name = lifting(joint)
		local weight = if load then load.AssemblyMass * workspace.Gravity else 0
		if force < weight and (class == "AlignPosition" or math.abs(from.WorldAxis.Y) > 0.7) then
			say(95, joint, `cannot lift %s, which weighs {math.round(weight)}: its {name} is {math.round(force)}; each player on it adds about 2600`, load)
		end
	end
	local body, told = seat and seat.AssemblyRootPart, {}
	for _, part in if body then partsOf(target) else {} do
		local root = part.AssemblyRootPart
		if part.Anchored and root == body then
			say(99, part, "is anchored, so %s stands still until a script unanchors it", target)
			return
		elseif root ~= body and not joined[root] and not root.Anchored and not told[root] then
			told[root] = true
			say(89, part, "is joined to nothing and falls off when the game runs")
		end
	end
end

-- Follows one vehicle, platform, ragdoll or thing that breaks. `step(delta)`
-- runs each frame, `lines()` tells what it did.
function BridgeMachines.watch(target)
	local seat, onServer = seatOf(target), RunService:IsServer()
	local isBody = target:FindFirstChildOfClass("Humanoid") ~= nil
	local body, home, isHeld, parts, joints, homes = nil, nil, false, {}, {}, {}
	local elapsed, sinceStep, sinceRead = 0, 0, 1
	local last, way, upright, push = nil, nil, nil, nil
	local moved, path, turned = Vector3.zero, 0, 0
	local steps, stops, riders, owners, faults, worst = {}, {}, {}, {}, {}, {}
	local pieces = { from = nil, most = 0, at = 0, now = 0, still = nil }
	local frames, stalls, shook = 0, 0, { seconds = 0, first = 0, till = 0, speed = 0 }
	local swings = { { mean = 0, flips = 0, side = 0 }, { mean = 0, flips = 0, side = 0 } }

	BridgeMachines.faults(target, function(weight, element, text, other)
		text = string.gsub(text, "%%s", function()
			return other.Name
		end)
		table.insert(faults, { weight = weight, text = `{element.Name} {text}` })
	end)
	table.sort(faults, function(left, right)
		return left.weight > right.weight
	end)

	-- Of each kind of trouble the worst case is told, with how often it came.
	local function note(kind, amount, text)
		local case = worst[kind] or { amount = -1, count = 0 }
		worst[kind] = case
		case.count += 1
		if amount > case.amount then
			case.amount, case.text = amount, text
		end
	end

	-- What of it moves: the driver's seat, or the heaviest of what is free to.
	local function readParts()
		parts, joints = partsOf(target), {}
		for _, joint in target:QueryDescendants("Constraint") do
			if not ALONE[joint.ClassName] then
				table.insert(joints, joint)
			end
		end
		if path > 1 then
			return
		end
		local best, rank = nil, -1
		for _, part in parts do
			homes[part] = homes[part] or part.CFrame
			local own = part.Mass
				+ (if part == seat then 4e9 else 0)
				+ (if (part.Position - homes[part].Position).Magnitude > 0.5 then 2e9 else 0)
				+ (if part.Anchored then 0 else 1e9)
			if own > rank then
				best, rank = part, own
			end
		end
		if best ~= body then
			body, home, last, moved = best, homes[best], best.Position, Vector3.zero
			isHeld = best.Anchored
			for _, joint in best:GetJoints() do
				for _, root in if joint:IsA("Constraint") then { rootOf(joint.Attachment0), rootOf(joint.Attachment1) } else {} do
					isHeld = isHeld or root.Anchored
				end
			end
			upright = best.CFrame:VectorToObjectSpace(Vector3.yAxis)
			steps, riders = {}, {}
			stops = { { at = 0, seconds = elapsed, place = home } }
		end
	end

	-- Whether `value` swings about its own mean by more than `least`, on and on.
	local function shakes(swing, value, least, delta)
		swing.mean += (value - swing.mean) * math.min(delta / 0.3, 1)
		swing.flips *= math.exp(-delta)
		local off = value - swing.mean
		if math.abs(off) > least and off * swing.side <= 0 then
			swing.side = off
			swing.flips += 1
		end
		return swing.flips > 6
	end

	-- What welds and joints hold together is one piece.
	local function countPieces()
		local holders, count, moving = {}, 0, false
		for _, part in parts do
			local root = part.Parent and part.AssemblyRootPart
			if root and not holders[root] then
				holders[root] = root
				count += 1
				moving = moving or not root.Anchored and root.AssemblyLinearVelocity.Magnitude > 0.5
			end
		end
		local function pieceOf(root)
			while root and holders[root] ~= root do
				root = holders[root]
			end
			return root
		end
		for _, joint in joints do
			local one = joint.Parent and joint.Enabled and pieceOf(rootOf(joint.Attachment0))
			local other = one and pieceOf(rootOf(joint.Attachment1))
			if other and one ~= other then
				holders[one] = other
				count -= 1
			end
		end
		pieces.from, pieces.of = pieces.from or count, pieces.of or #parts
		if count > pieces.most then
			pieces.most, pieces.at = count, elapsed
		end
		pieces.now, pieces.still = count, if moving then nil else pieces.still or elapsed
	end

	local function lookAtDriver(position)
		local driver = seat and seat.Occupant and Players:GetPlayerFromCharacter(seat.Occupant.Parent)
		if onServer and not body.AssemblyRootPart.Anchored then
			local ok, owner = pcall(body.GetNetworkOwner, body)
			local name = if ok and owner then owner.Name else "the server"
			if owners[#owners] ~= name then
				table.insert(owners, name)
			end
			if driver and ok and owner ~= driver then
				note("foreign", 0, `{name} simulates it while {driver.Name} drives, who feels the ping in it: Seat:SetNetworkOwner(player) when a player sits down`)
			end
		end
		if driver == nil or math.abs(seat.ThrottleFloat) < 0.5 then
			push = nil
			return
		end
		push = push or { at = elapsed, position = position }
		if elapsed - push.at > 2 and (position - push.position).Magnitude < 1 then
			note("held", elapsed - push.at, `did not move for {rounded(elapsed - push.at)} s while {driver.Name} held the throttle`)
		end
	end

	local function lookAtRiders(place, speed)
		local only = RaycastParams.new()
		only.FilterType = Enum.RaycastFilterType.Include
		only.FilterDescendantsInstances = { target }
		for _, player in Players:GetPlayers() do
			local humanoid = player.Character and player.Character:FindFirstChildOfClass("Humanoid")
			local root = humanoid and humanoid.RootPart
			if root == nil or player.Character == target or humanoid.Health <= 0 then
				continue
			end
			local rider = riders[player]
			local walks = humanoid.MoveDirection.Magnitude > 0.1 or humanoid.Jump
			local sits = humanoid.SeatPart ~= nil and humanoid.SeatPart:IsDescendantOf(target)
			local reach = humanoid.HipHeight + root.Size.Y / 2 + 1.5
			if sits or workspace:Raycast(root.Position, Vector3.new(0, -reach, 0), only) then
				rider = rider or { stood = 0, sat = 0, slip = 0 }
				riders[player] = rider
				local at = place:PointToObjectSpace(root.Position)
				if sits then
					rider.sat += sinceStep
				else
					rider.slip += if rider.at and not walks then (at - rider.at).Magnitude else 0
					rider.stood += sinceStep
				end
				rider.at = at
			elseif rider and rider.at then
				rider.at = nil
				rider.lost = rider.lost or (if speed > 1 and not walks then elapsed else nil)
			end
		end
	end

	local function look(velocity, place)
		local position, flat = place.Position, velocity * FLAT
		for _, joint in joints do
			local gap = if joint.Enabled then apart(joint) else 0
			if gap > 0.5 then
				note("stretched", gap, `{joint.Name} was pulled {rounded(gap)} studs apart at {rounded(elapsed)} s: its parts are too heavy or too fast for it`)
			end
		end
		if #parts <= MOST_PARTS then
			countPieces()
		end
		lookAtDriver(position)
		lookAtRiders(place, velocity.Magnitude)

		local stop = stops[#stops]
		if velocity.Magnitude > 0.2 then
			if stop then
				stop.seconds = stop.seconds or elapsed - stop.at
			end
		elseif stop == nil or stop.seconds then
			table.insert(stops, { at = elapsed, place = place })
		else
			stop.place = place
		end

		local solid, others = RaycastParams.new(), { target }
		for _, player in Players:GetPlayers() do
			table.insert(others, player.Character)
		end
		solid.FilterDescendantsInstances, solid.RespectCanCollide = others, true
		local floor = workspace:Raycast(position, Vector3.new(0, -1000, 0), solid)
		local facing = if seat then seat.CFrame.LookVector * FLAT else Vector3.zero
		local slip = if flat.Magnitude > 10 and facing.Magnitude > 0.1 then degreesBetween(facing.Unit, flat.Unit) else 0
		if #steps < MOST_STEPS then
			table.insert(steps, {
				at = elapsed, speed = flat.Magnitude, path = path, turned = turned, rise = velocity.Y, place = place,
				height = if floor then position.Y - floor.Position.Y else nil,
				tilt = degreesBetween(place:VectorToWorldSpace(upright), Vector3.yAxis),
				wobble = (body.AssemblyAngularVelocity * FLAT).Magnitude,
				slip = math.min(slip, 180 - slip),
				steers = seat == nil or math.abs(seat.SteerFloat) > 0.05,
				driven = seat ~= nil and math.abs(seat.ThrottleFloat) > 0.05,
			})
		end
	end

	local api = {}

	function api.step(delta)
		elapsed += delta
		sinceStep += delta
		sinceRead += delta
		if sinceRead >= (if path > 1 or #parts > MOST_PARTS then 1 else STEP_SECONDS) then
			readParts()
			sinceRead = 0
		end
		if body == nil then
			return
		elseif not body:IsDescendantOf(workspace) then
			if last.Y < workspace.FallenPartsDestroyHeight + 50 then
				note("fell", 0, `fell out of the world at {rounded(elapsed)} s`)
			end
			return
		end
		local place, anchored = body.CFrame, body.AssemblyRootPart.Anchored
		local velocity, step = body.AssemblyLinearVelocity, place.Position - last
		last = place.Position
		if not anchored and (step - velocity * delta).Magnitude > 3 + 0.15 * velocity.Magnitude then
			note("jumped", step.Magnitude, `jumped {rounded(step.Magnitude)} studs at {rounded(elapsed)} s, to {spot(last)}`)
			moved = Vector3.zero
			return
		end
		moved += step
		if not anchored and velocity.Magnitude > 10 then
			frames += 1
			stalls += if step.Magnitude < 0.1 * delta * velocity.Magnitude then 1 else 0
			local spin = place:VectorToObjectSpace(body.AssemblyAngularVelocity)
			local bounces = shakes(swings[1], velocity.Y, 1.5, delta)
			if shakes(swings[2], spin.X + spin.Z, 0.4, delta) or bounces then
				shook.first = if shook.seconds == 0 then elapsed else shook.first
				shook.seconds += delta
				shook.till, shook.speed = elapsed, velocity.Magnitude
			end
		end
		if sinceStep < STEP_SECONDS then
			return
		end
		local flat = moved * FLAT
		path += flat.Magnitude
		if flat.Magnitude > 0.3 then
			local heading = flat.Unit
			local turn = if way then math.atan2(way:Cross(heading).Y, way:Dot(heading)) else 0
			-- One that goes back the way it came reverses, it does not turn.
			turned += if math.abs(turn) < 1.5 then turn else 0
			way = heading
		end
		look(if anchored then moved / sinceStep else velocity, place)
		moved, sinceStep = Vector3.zero, 0
	end

	local function speedLine(top)
		local rest, start, half, high, brake, stop = nil, nil, nil, nil, nil, nil
		for index, step in steps do
			if step.speed >= 1 then
				half = half or (if step.speed >= 0.5 * top then step else nil)
				if high == nil and step.speed >= 0.9 * top then
					start, high = rest, step
				end
				continue
			end
			rest, half = step, if high then half else nil
			local from = index
			while from > 3 and steps[from - 3].speed > steps[from].speed + 1 do
				from -= 1
			end
			if steps[from].speed > math.max(0.3 * top, if brake then brake.speed else 0) then
				brake, stop = steps[from], step
			end
		end
		local text = `{rounded(elapsed)} s, {math.round(path)} studs, top speed {rounded(top)}`
		if isHeld then
			return text
		elseif start then
			text ..= `; from rest to {math.round(0.5 * top)} in {rounded(half.at - start.at)} s and to {math.round(0.9 * top)} in {rounded(high.at - start.at)} s`
		end
		if brake then
			text ..= `; from {math.round(brake.speed)} to a stop in {rounded(stop.at - brake.at)} s and {math.round(stop.path - brake.path)} studs`
		end
		local let = #steps
		while let > 0 and not steps[let].driven do
			let -= 1
		end
		local driven, now = steps[let], steps[#steps]
		if driven and driven.speed > 0.3 * top and now.speed >= 1 and now.at - driven.at > 1 then
			text ..= `; still at {math.round(now.speed)} studs/s {rounded(now.at - driven.at)} s after the throttle was let go at {math.round(driven.speed)}`
		end
		return text
	end

	-- The tightest circle it drove slowly and near its top speed, each over a
	-- second, and how well it goes straight on when nobody steers.
	local function turnLine(top)
		local slow, fast, straight, unsteered = nil, nil, nil, 0
		for index, step in steps do
			local before, long = steps[index - 10], steps[index - 20]
			unsteered = if step.steers or step.speed < 0.8 * top then 0 else unsteered + 1
			if unsteered >= 30 then
				straight = math.max(straight or 0, math.abs(step.turned - long.turned))
			end
			local angle = if before then math.abs(step.turned - before.turned) else 0
			if angle < 0.15 then
				continue
			end
			local length = step.path - before.path
			local circle = { across = 2 * length / angle, speed = length / (step.at - before.at) }
			if circle.speed >= 0.8 * top then
				fast = if fast and fast.across < circle.across then fast else circle
			elseif circle.speed > 3 then
				slow = if slow and slow.across < circle.across then slow else circle
			end
		end
		local texts = {}
		for _, circle in { slow or false, fast or false } do
			if circle then
				table.insert(texts, `{if #texts == 0 then "tightest circle " else ""}{math.round(circle.across)} studs across at {math.round(circle.speed)} studs/s`)
			end
		end
		if straight then
			local turn = math.deg(straight)
			table.insert(texts, if turn < 0.5 then "goes straight at top speed" else `turns by {rounded(turn)} degrees in 2 s at top speed with no steering`)
		end
		return if #texts > 0 then table.concat(texts, ", ") else nil
	end

	-- How it left the ground, came down and settled.
	local function airLine()
		local heights = {}
		for _, step in steps do
			table.insert(heights, step.height)
		end
		if #heights == 0 then
			return nil
		end
		table.sort(heights)
		local rest, up, highest, rise, sink, hit = heights[math.ceil(#heights / 10)], 0, steps[1], 0, 0, nil
		for index, step in steps do
			local before = steps[index - 1]
			up += if step.height and step.height - rest > 1.5 then STEP_SECONDS else 0
			highest = if (step.height or 0) > (highest.height or 0) then step else highest
			rise, sink = math.max(rise, step.rise), math.max(sink, -step.rise)
			if before and before.rise < -8 and step.rise > 0.4 * before.rise and (hit == nil or before.rise < steps[hit].rise) then
				hit = index - 1
			end
		end
		if up < 0.3 then
			return nil
		end
		local text = `{rounded(up)} s in the air, up to {rounded((highest.height or rest) - rest)} studs at {rounded(highest.at)} s, rising at up to {rounded(rise)} and sinking at up to {rounded(sink)} studs/s`
		if hit then
			local quiet = nil
			for index = hit + 1, #steps do
				local step = steps[index]
				if math.abs(step.rise - steps[index - 1].rise) > 0.5 or step.wobble > 0.15 then
					quiet = nil
				else
					quiet = quiet or step.at
					if step.at - quiet >= 0.3 then
						break
					end
				end
			end
			local ended = if quiet then `settled {rounded(quiet - steps[hit].at)} s later` else "did not settle"
			text ..= `; came down at {rounded(steps[hit].at)} s with {rounded(-steps[hit].rise)} studs/s and {ended}`
		end
		return text
	end

	local function tiltLine()
		local most, slid, side, over = steps[1], steps[1], 0, nil
		for index, step in steps do
			most = if step.tilt > most.tilt then step else most
			slid = if step.slip > slid.slip then step else slid
			side = if step.tilt > 70 and (step.height or 0) < 15 then side + 1 else 0
			over = over or (if side == 10 then steps[index - 9] else nil)
		end
		local texts = {}
		for _, case in {
			if over then { "tipped over", over } elseif most.tilt > 3 then { `leaned by up to {math.round(most.tilt)} degrees`, most } else false,
			if slid.slip > 20 then { `slid sideways by up to {math.round(slid.slip)} degrees`, slid } else false,
		} do
			if case then
				table.insert(texts, `{case[1]} at {rounded(case[2].at)} s and {math.round(case[2].speed)} studs/s`)
			end
		end
		return if #texts > 0 then table.concat(texts, ", ") else nil
	end

	-- What a door, a fan or a limp body did that hardly left its place.
	local function spinLine()
		local away, total, most = 0, 0, 0
		for index, step in steps do
			local before = if index > 1 then steps[index - 1] else { at = 0, place = home }
			local turn = turnBetween(before.place, step.place)
			away = math.max(away, (step.place.Position - home.Position).Magnitude)
			total, most = total + turn, math.max(most, turn / (step.at - before.at))
		end
		local texts = {}
		if path <= 1 and away >= 0.3 then
			table.insert(texts, `moved by up to {rounded(away)} studs`)
		end
		if total >= 3 then
			table.insert(texts, `turned by {math.round(total)} degrees in all, at up to {math.round(most)} degrees/s`)
		end
		return if #texts > 0 then table.concat(texts, ", ") else nil
	end

	-- The places a lift or a platform comes to rest at.
	local function stopLine(vertical)
		local places, texts, off = {}, {}, 0
		for _, stop in stops do
			local seconds, known = stop.seconds or elapsed - stop.at, nil
			for _, place in places do
				known = if (place.at.Position - stop.place.Position).Magnitude < 1.5 then place else known
			end
			if known then
				known.count += 1
				off = math.max(off, (known.at.Position - stop.place.Position).Magnitude)
			elseif seconds >= 0.3 then
				table.insert(places, { at = stop.place, count = 1, seconds = seconds })
			end
		end
		if #places < 2 then
			return nil
		end
		for index = 1, math.min(#places, MOST_STOPS) do
			local place = places[index]
			local where, turn = if vertical then `height {rounded(place.at.Y)}` else spot(place.at.Position), turnBetween(home, place.at)
			texts[index] = `{where}{if turn >= 3 then ` turned by {math.round(turn)} degrees` else ""} for {rounded(place.seconds)} s{if place.count > 1 then ` x{place.count}` else ""}`
		end
		local more = if #places > MOST_STOPS then ` and {#places - MOST_STOPS} more places` else ""
		return `rested at {table.concat(texts, ", ")}{more}{if off > 0.1 then `, up to {rounded(off)} studs beside the first time` else ""}`
	end

	local function riderLine(player, rider)
		local text = if rider.stood == 0
			then `{player.Name} sat in it for {rounded(rider.sat)} s`
			else `{player.Name} stood on it for {rounded(rider.stood)} s, slid {rounded(rider.slip)} studs{if rider.lost then ` and was left behind at {rounded(rider.lost)} s` else ""}`
		if (rider.lost or rider.slip > 2) and body.Anchored and body.AssemblyLinearVelocity.Magnitude < 0.1 then
			text ..= `: {body.Name} is anchored and moved by CFrame, which carries nobody along; move it with a PrismaticConstraint or AlignPosition, or set its AssemblyLinearVelocity to its speed as well`
		end
		return text
	end

	function api.lines()
		local lines = {}
		for index = 1, math.min(#faults, MOST_LINES) do
			lines[index] = faults[index].text
		end
		if #steps == 0 then
			return lines
		end
		local top, low, high, rise = 0, math.huge, -math.huge, 0
		for _, step in steps do
			top, rise = math.max(top, step.speed), math.max(rise, math.abs(step.rise))
			low, high = math.min(low, step.place.Y), math.max(high, step.place.Y)
		end
		local vertical = high - low > 3 and path < 0.2 * (high - low)
		local broke = pieces.most > (pieces.from or 0) and #parts <= pieces.of
		if vertical then
			table.insert(lines, `{rounded(elapsed)} s between height {rounded(low)} and {rounded(high)}, at up to {rounded(rise)} studs/s`)
			table.insert(lines, stopLine(true))
		elseif path > 1 then
			table.insert(lines, speedLine(top))
			table.insert(lines, if isHeld then spinLine() else turnLine(top))
			table.insert(lines, if isHeld then nil else airLine())
			table.insert(lines, if isBody then nil else tiltLine())
			table.insert(lines, if seat then nil else stopLine(false))
		elseif not (broke or worst.held) then
			local spun = spinLine()
			table.insert(lines, if spun then `{rounded(elapsed)} s, {spun}` elseif isBody == body.Anchored then `did not move in {rounded(elapsed)} s{if body.Anchored then `: {body.Name} is anchored` else ""}` else nil)
		end
		if broke then
			local lost = pieces.most - pieces.now
			table.insert(lines, `broke from {pieces.from} into {pieces.most} pieces by {rounded(pieces.at)} s, {if pieces.still then `all at rest at {rounded(pieces.still)} s` else "some still moving"}{if lost > 0 then `, {lost} gone since` else ""}`)
		end
		if shook.seconds > 0.3 then
			table.insert(lines, `shook for {rounded(shook.seconds)} s between {rounded(shook.first)} and {rounded(shook.till)} s, last at {math.round(shook.speed)} studs/s: raise Damping, or bring the weights of the joined parts closer together`)
		end
		for _, kind in { "held", "stretched", "jumped", "foreign", "fell" } do
			local case = worst[kind]
			if case and (kind ~= "foreign" or case.count >= 10) then
				table.insert(lines, if kind == "jumped" and case.count > 1 then `{case.text}, the farthest of {case.count} times` else case.text)
			end
		end
		if not onServer and frames > 60 and stalls > 0.1 * frames then
			table.insert(lines, `stood still in {math.round(100 * stalls / frames)}% of the frames while it was moving, so it stutters here`)
		end
		if #owners > 4 then
			table.insert(lines, `its network owner changed {#owners - 1} times: set it once with SetNetworkOwner`)
		end
		for player, rider in riders do
			table.insert(lines, riderLine(player, rider))
		end
		return lines
	end

	return api
end

return BridgeMachines
