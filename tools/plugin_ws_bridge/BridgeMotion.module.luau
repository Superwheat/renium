-- Judges how a rig or a camera moves from where it is in each frame, and
-- shows an animation as a row of poses.
local BridgeMotion = {}

local STEP = 1 / 60
local LEVEL = Vector3.new(1, 0, 1)
local LOADING_SECONDS = 8
local MOST_POSED = 240
local MOST_FRAMES = 18000
local MOST_PARTS = 120
local MOST_COMPARED = 240
local HELD = 4
-- In a running game a landing, the blend into a walk or a step of Roblox's own
-- run is over by then.
local PASSING = 0.3
local MOST_MARKERS = 6
-- Who walked could have come this far, in studs, and came no further than that.
local WALKED = 8
local STAYED = 2
local FIGURES = 8
local FIGURE_NAME = "ReniumMotion"
local PART = "ReniumPart"
local HOMES = { "Workspace", "ReplicatedStorage", "ServerStorage", "ServerScriptService", "ReplicatedFirst", "StarterPlayer", "StarterPack", "StarterGui" }
local LIMBS = { "Head", "Torso", "LeftArm", "RightArm", "LeftLeg", "RightLeg" }
local FEET = { LeftFoot = true, RightFoot = true, ["Left Leg"] = true, ["Right Leg"] = true }
-- Which way around X a knee and an elbow bend.
local BENDS = { LeftLowerLeg = -1, RightLowerLeg = -1, LeftLowerArm = 1, RightLowerArm = 1 }

local function during(from: number, to: number): string
	return if to - from < 0.04 then string.format("at %.2f s", from) else string.format("%.2f to %.2f s", from, to)
end

local function lowest(size: Vector3, place: CFrame): (number, Vector3)
	local down, half = place:VectorToObjectSpace(-Vector3.yAxis), size / 2
	local corner = Vector3.new(math.sign(down.X) * half.X, math.sign(down.Y) * half.Y, math.sign(down.Z) * half.Z)
	return (place * corner).Y, corner
end

-- The degrees from one place to another, and around what in radians.
local function turn(from: CFrame, to: CFrame): (number, Vector3)
	local by = from:ToObjectSpace(to)
	local x, y, z = by.XVector, by.YVector, by.ZVector
	local angle = math.acos(math.clamp((x.X + y.Y + z.Z - 1) / 2, -1, 1))
	local axis = Vector3.new(y.Z - z.Y, z.X - x.Z, x.Y - y.X)
	return math.deg(angle), if axis.Magnitude > 1e-6 then axis.Unit * angle else Vector3.zero
end

-- Where each part of a skeleton is when its root is at `root` and each joint
-- turned as `turned` says. `parts` run from the root outward.
function BridgeMotion.pose(parts, root: CFrame, turned)
	local places = { root }
	for index = 2, #parts do
		local part = parts[index]
		local by = turned[index] or CFrame.identity
		places[index] = places[part.from] * part.c0 * (if part.back then by:Inverse() else by) * part.c1:Inverse()
	end
	return places
end

-- One line for the worst of `faults` and the names of the others.
local function tell(say, weight: number, faults, text: string)
	table.sort(faults, function(a, b)
		return a.by > b.by
	end)
	local worst, others = faults[1], {}
	if worst == nil then
		return
	end
	for _, fault in faults do
		if fault.name ~= worst.name and table.find(others, fault.name) == nil then
			table.insert(others, fault.name)
		end
	end
	local more = if #others > 3 then `; {#others} others too` elseif #others > 0 then `; {table.concat(others, ", ")} too` else ""
	say(weight, `{worst.name} {string.gsub(text, "{(%w+)}", worst)}{more}`)
end

local function judgeFeet(rig, frames, say, facts)
	local near = math.max(0.02 * rig.height, 0.1)
	local steps, gone, stands = {}, Vector3.zero, math.huge
	local function height(index: number, frame): (number, Vector3)
		local low, corner = lowest(rig.parts[index].size, frame.places[index])
		return low - (frame.floors[index] or -math.huge), corner
	end
	-- The ones on the ground are those as low as the lowest. They shuffle while
	-- a body starts or stops and one animation blends into the next.
	local supports, speeds, blends, shifted = {}, {}, {}, -math.huge
	for number, frame in frames do
		local before = math.max(number - 6, 1)
		local moved = (frame.places[1].Position - frames[before].places[1].Position) * LEVEL
		speeds[number] = moved.Magnitude / math.max(frame.t - frames[before].t, 0.01)
		local fast = math.max(speeds[number], speeds[before])
		shifted = if before > 1 and fast > 2 and math.abs(speeds[number] - speeds[before]) > 0.4 * fast then frame.t else shifted
		blends[number] = frame.t - shifted < PASSING
		local low = math.huge
		for index, part in rig.parts do
			low = if part.foot then math.min(low, (height(index, frame))) else low
		end
		stands = math.min(stands, low)
		supports[number] = math.min(low + 0.5 * near, near)
	end
	for index, part in rig.parts do
		if not part.foot then
			continue
		end
		for number = 1, #frames - 1 do
			local here, there = frames[number], frames[number + 1]
			local above, corner = height(index, here)
			if not blends[number] and above <= supports[number] and height(index, there) <= supports[number + 1] then
				local moved = (there.places[index] * corner - here.places[index] * corner) * LEVEL
				table.insert(steps, { name = part.name, from = here.t, to = there.t, moved = moved })
				gone += moved
			end
		end
	end
	-- Feet that go one way while they are down carry a body the other way. One
	-- that drags forward does not.
	local pace = Vector3.zero
	if rig.inPlace and rig.paces and gone.Magnitude > 0.05 * rig.height then
		local way, back = gone.Unit, 0
		local spent = 0
		for _, step in steps do
			if step.moved:Dot(way) > 0 then
				back += step.moved:Dot(way)
				spent += step.to - step.from
			end
		end
		pace = way * back / spent
	end
	if pace.Magnitude < 1 then
		pace = Vector3.zero
	else
		local ahead = -frames[1].places[1]:VectorToObjectSpace(pace).Z
		facts.stride = pace.Magnitude
		if ahead > 0.7 * pace.Magnitude then
			say(88, "its feet push forward while they are down, so it walks backward; negate the X angles of the legs")
		end
	end
	local slides, run = {}, nil
	for _, step in steps do
		local by = (step.moved - pace * (step.to - step.from)).Magnitude
		if run == nil or run.name ~= step.name or run.to ~= step.from then
			run = { name = step.name, by = 0 }
			table.insert(slides, run)
		end
		run.to = step.to
		if by > 0.5 * (step.to - step.from) then
			run.by += by
			run.since, run.till = run.since or step.from, step.to
		end
	end
	local far, lasting = {}, {}
	for _, slide in slides do
		if slide.by > math.max(0.15 * rig.height, 0.4) then
			slide.studs, slide.span = string.format("%.1f", slide.by), during(slide.since, slide.till)
			table.insert(far, slide)
			if rig.inPlace or slide.till - slide.since > PASSING then
				table.insert(lasting, slide)
			end
		end
	end
	far = if #far < 3 or #far < #slides / 2 then lasting else far
	tell(say, 70, far, "slides {studs} studs while it is on the ground, {span}")
	if stands > near and stands < math.huge then
		say(76, `never touches the ground, its lowest foot stays {string.format("%.1f", stands)} studs above it`)
	end
end

local function judgeGround(rig, frames, say)
	local sunk, least = {}, math.max(0.07 * rig.height, 0.15)
	for index, part in rig.parts do
		if part.leaf then
			local worst, since = { name = part.name, by = 0 }, nil
			for _, frame in frames do
				local deep = (frame.floors[index] or -math.huge) - lowest(part.size, frame.places[index])
				since = if deep > least and deep < rig.height then since or frame.t else nil
				if since and deep > worst.by and (rig.inPlace or frame.t - since > PASSING) then
					worst.by, worst.span = deep, during(frame.t, frame.t)
				end
			end
			if worst.span then
				worst.studs = string.format("%.1f", worst.by)
				table.insert(sunk, worst)
			end
		end
	end
	tell(say, 80, sunk, "goes {studs} studs into the ground {span}")
end

local function judgeJoints(rig, frames, say, facts)
	local moves, seams, pops, sharp, bent = 0, {}, {}, {}, {}
	for index, part in rig.parts do
		if part.from == nil then
			continue
		end
		local places, angles, rates, spins = {}, {}, {}, {}
		for number, frame in frames do
			places[number] = part.c0:Inverse() * frame.places[part.from]:ToObjectSpace(frame.places[index]) * part.c1
			if number > 1 then
				angles[number - 1], spins[number - 1] = turn(places[number - 1], places[number])
				spins[number - 1] /= frame.t - frames[number - 1].t
				rates[number - 1] = angles[number - 1] / (frame.t - frames[number - 1].t)
				moves += angles[number - 1] + (places[number].Position - places[number - 1].Position).Magnitude * 10
			end
		end
		local bends = BENDS[part.name]
		if bends then
			local worst = { name = part.name, by = 15 }
			for number, place in places do
				local by = -bends * math.deg((place:ToEulerAnglesXYZ()))
				if by > worst.by then
					worst.by, worst.span = by, during(frames[number].t, frames[number].t)
				end
			end
			if worst.span then
				worst.degrees = math.round(worst.by)
				worst.sign = if bends > 0 then "positive" else "negative"
				table.insert(bent, worst)
			end
		end
		local ends = turn(places[#places], places[1])
		if rig.loops and ends > 6 and ends > 2 * math.max(angles[1] or 0, angles[#angles] or 0) then
			table.insert(seams, { name = part.name, by = ends, degrees = math.round(ends) })
		end
		local backs = {}
		for number = 2, #angles - 1 do
			local by, after = angles[number], frames[number + 1].t
			if by > 15 and rates[number] > math.max(900, 4 * rates[number - 1], 4 * rates[number + 1]) then
				table.insert(pops, { name = part.name, by = by, degrees = math.round(by), span = during(after, after) })
			elseif rig.loops and number > HELD and number + HELD <= #spins then
				-- An even speed up to a key and back from it.
				local before, now = spins[number - 1], spins[number]
				local even = (before - spins[number - HELD]).Magnitude < 0.1 * before.Magnitude and (now - spins[number + HELD - 1]).Magnitude < 0.1 * now.Magnitude
				if even and math.min(before.Magnitude, now.Magnitude) > 0.5 and (now - before).Magnitude > 0.7 * (before.Magnitude + now.Magnitude) then
					table.insert(backs, string.format("%.2f", frames[number].t))
				end
			end
		end
		if #backs > 0 then
			table.insert(sharp, { name = part.name, by = #backs, times = table.concat(backs, ", ", 1, math.min(#backs, 4)) })
		end
	end
	if moves < 1 then
		say(95, "nothing in it moves")
	end
	facts.moves = moves >= 1
	tell(say, 86, bent, "bends {degrees} degrees the wrong way {span}; its X angle is {sign} when it bends as a body does")
	tell(say, 82, seams, "jumps {degrees} degrees where the loop starts again; end it with the pose it starts with")
	tell(say, 78, pops, "turns {degrees} degrees within one frame {span}")
	tell(say, 50, sharp, "turns back at full speed at {times} s, which looks mechanical; EasingStyle Cubic slows it down there")
end

local function judgeBody(rig, frames, say)
	local rest, inside = BridgeMotion.pose(rig.parts, CFrame.identity, {}), {}
	local stride = math.max(1, #frames // MOST_COMPARED)
	for index, part in rig.parts do
		for other, body in rig.parts do
			local near = other == index or part.from == other or body.from == index or part.from and rig.parts[part.from].from == other
			local room = body.size * 0.45
			if not part.leaf or near or math.min(room.X, room.Y, room.Z) < 0.2 then
				continue
			end
			local function within(places): boolean
				local at = places[other]:PointToObjectSpace(places[index].Position):Abs()
				return at.X < room.X and at.Y < room.Y and at.Z < room.Z
			end
			if within(rest) then
				continue
			end
			local first, last, count = nil, nil, 0
			for number = 1, #frames, stride do
				if within(frames[number].places) then
					first, last, count = first or frames[number].t, frames[number].t, count + 1
				end
			end
			if first then
				table.insert(inside, { name = part.name, by = count, body = body.name, span = during(first, last) })
			end
		end
	end
	tell(say, 74, inside, "goes through {body}, {span}")
end

-- What is wrong with how a rig moves. `rig.parts` run from the root outward,
-- each with `name`, `size`, the index `from` of the part it hangs on and the
-- places `c0` and `c1` of the joint; `foot` and `leaf` mark the ends. A rig
-- that `loops` ends as it starts, one that `paces` walks on the spot. Every
-- frame has its time `t`, the `places` of the parts and the height of the
-- ground under them in `floors`.
function BridgeMotion.judge(rig, frames, say)
	local facts = {}
	judgeJoints(rig, frames, say, facts)
	if facts.moves or not rig.inPlace then
		judgeFeet(rig, frames, say, facts)
		judgeGround(rig, frames, say)
		judgeBody(rig, frames, say)
	end
	return facts
end

local function isCut(step, last): boolean
	return step.studs > math.max(3, 6 * last.studs) or step.degrees > math.max(20, 6 * last.degrees)
end

-- How many degrees a view that stood still before the frames from `first` to
-- `last` is off once it stands still again soon after them.
local function leftTurned(frames, first: number, last: number, cuts): number
	local function rests(number: number): boolean
		local before, after = frames[number - 1], frames[number + 1]
		return before ~= nil and after ~= nil and turn(before.place, after.place) < 0.1
	end
	if not rests(first - 1) then
		return 0
	end
	for number = last + 1, #frames - 1 do
		if cuts[number] or frames[number].t - frames[last].t > 1 then
			return 0
		elseif rests(number) then
			return (turn(frames[first - 1].place, frames[number].place))
		end
	end
	return 0
end

-- When and how far a camera shakes: it turns back again and again on the same
-- way within moments, as no path and no player moves it. One that a player
-- turns around a runner shifts back where a frame has no turn. Tells `say`
-- where the view does not come back after it.
local function shakes(frames, say)
	local runs, run, ways, since, cuts = {}, nil, {}, {}, {}
	local last = nil
	for number = 2, #frames do
		local here, there = frames[number - 1].place, frames[number].place
		local gone, degrees, spin = there.Position - here.Position, turn(here, there)
		local moved = { studs = gone.Magnitude, degrees = degrees }
		local cut = last and isCut(moved, last)
		last = moved
		if cut then
			run, ways, since = nil, {}, {}
			cuts[number] = true
			continue
		end
		for way, step in { gone.X, gone.Y, gone.Z, spin.X * 20, spin.Y * 20, spin.Z * 20 } do
			if math.abs(step) < 0.02 then
				continue
			elseif step * (ways[way] or 0) < 0 then
				if run == nil or frames[number].t - frames[run.last].t > 0.15 then
					local early = frames[since[way]].t > frames[number].t - 0.15
					run = { first = if early then since[way] else number - 1, backs = {} }
					table.insert(runs, run)
				end
				run.backs[way] = (run.backs[way] or 0) + 1
				if run.backs[way] > 2 then
					run[if way > 3 then "turns" else "shifts"] = true
				end
				run.last = number
			end
			if step * (ways[way] or 0) <= 0 then
				ways[way], since[way] = step, number - 1
			end
		end
	end
	local told = {}
	for _, one in runs do
		local from, to = frames[one.first], frames[one.last]
		local studs, degrees = 0, 0
		for number = one.first, one.last do
			local frame = frames[number]
			local even = from.place:Lerp(to.place, (frame.t - from.t) / (to.t - from.t))
			studs = math.max(studs, (frame.place.Position - even.Position).Magnitude)
			degrees = math.max(degrees, (turn(even, frame.place)))
		end
		local isShake = one.turns or one.shifts and (from.scripted or (turn(from.place, to.place)) < 1)
		if isShake and (studs > 0.05 or degrees > 0.2) then
			table.insert(told, string.format("%.2f to %.2f s, by up to %.1f studs and %.1f degrees", from.t, to.t, studs, degrees))
			local left = leftTurned(frames, one.first, one.last, cuts)
			if left > 2 then
				say(80, string.format("the view stays turned by %.0f degrees after the shake that ends at %.2f s", left, to.t))
			end
		end
	end
	return if #told > 0 then told else nil
end

-- What is wrong with how a scripted camera moves. Every frame has its time
-- `t`, the `place` of the camera, whether it is `scripted` and what it went
-- `through` since the frame before.
function BridgeMotion.camera(frames, say)
	local shots, shot = {}, nil
	for number, frame in frames do
		if not frame.scripted then
			shot = nil
			continue
		end
		local before = frames[number - 1]
		local step = shot and { from = before.t, t = frame.t, studs = (frame.place.Position - before.place.Position).Magnitude, degrees = (turn(before.place, frame.place)), through = frame.through }
		local last = shot and shot[#shot]
		if step and last and isCut(step, last) then
			shot = nil
		end
		if shot == nil then
			shot = { from = frame.t }
			table.insert(shots, shot)
		else
			step.speed = step.studs / (frame.t - step.from)
			table.insert(shot, step)
		end
		shot.to = frame.t
		local tilt = math.deg(math.asin(math.clamp(frame.place.RightVector.Y, -1, 1)))
		if math.abs(tilt) > math.abs(shot.tilt or 4) then
			shot.tilt, shot.tilted = tilt, frame.t
		end
	end
	local spans, holds, hits, since, till = {}, 0, {}, nil, nil
	for _, one in shots do
		table.insert(spans, string.format("%.1f to %.1f s", one.from, one.to))
		local top = 0
		for number, step in one do
			if type(number) == "number" then
				top = math.max(top, step.speed)
			end
		end
		if one.tilt then
			say(55, string.format("the camera is tilted %.0f degrees at %.2f s", math.abs(one.tilt), one.tilted))
		end
		for number, step in ipairs(one) do
			if step.through and table.find(hits, step.through) == nil then
				table.insert(hits, step.through)
				since, till = since or step.t, step.t
			end
			local before, after = one[number - 1], one[number + 1]
			if before and after and step.speed < 0.1 * math.min(before.speed, after.speed) and math.min(before.speed, after.speed) > 1 then
				holds += 1
			end
		end
		for _, edge in { { "starts", 1, 1 }, { "stops", #one, -1 } } do
			local number = edge[2]
			while one[number] and one[number].speed < 0.05 * top do
				number += edge[3]
			end
			local still = math.abs(number - edge[2]) >= 3
			if still and top > 4 and one[number].speed > 0.35 * top then
				say(66, string.format("the camera %s dead at %.2f s, at %.0f studs a second; ease its path in and out", edge[1], one[number].t, one[number].speed))
			end
		end
	end
	if #hits > 0 then
		local others = {}
		for index = 2, math.min(#hits, 4) do
			table.insert(others, (string.gsub(tostring(hits[index]), "%%", "%%%%")))
		end
		local more = if #hits > 4 then ` and {#hits - 4} more` else ""
		say(84, `the camera goes through %s {during(since, since)}{if #hits > 1 then `, then {table.concat(others, ", ")}{more} until {string.format("%.2f", till)} s` else ""}`, hits[1])
	end
	if holds > 5 then
		say(72, `the camera stands still in {holds} single frames of a move, which stutters; set it in RunService:BindToRenderStep`)
	end
	return if #spans > 0 then spans else nil, shakes(frames, say)
end

-- Who the camera `follows` in the frames, when that changed or is `astray`.
local function followings(frames, say)
	local spans = {}
	for _, frame in frames do
		local span = spans[#spans]
		if span == nil or span.follows ~= frame.follows then
			span = { follows = frame.follows, astray = frame.astray, from = frame.t }
			table.insert(spans, span)
		end
		span.to = frame.t
	end
	for index, span in spans do
		local text = `{span.follows} {during(span.from, span.to)}`
		if span.astray then
			say(88, `the camera follows {text}`)
		end
		spans[index] = text
	end
	return if #spans > 1 then spans else nil
end

-- `context`: `find(path)` gives an instance or nil and an error, `pathOf` its
-- path, `move` sets a parent without a Live Sync change, `followed` and
-- `markersOf` are those of BridgeUnits.
function BridgeMotion.create(context)
	local RunService = game:GetService("RunService")
	local Players = game:GetService("Players")
	local ContentProvider = game:GetService("ContentProvider")
	local AnimationClipProvider = game:GetService("AnimationClipProvider")
	local api = {}

	-- The parts and bones of `model` from its root outward, and those that
	-- nothing joins to it.
	function api.skeleton(model)
		local root = model:FindFirstChild("HumanoidRootPart", true) or model:IsA("Model") and model.PrimaryPart or model:FindFirstChildWhichIsA("BasePart", true)
		local links, joints = {}, 0
		local function link(a, b, c0, c1, joint)
			if a and b and a ~= b and a:IsDescendantOf(model) and b:IsDescendantOf(model) then
				links[a], links[b] = links[a] or {}, links[b] or {}
				table.insert(links[a], { to = b, c0 = c0, c1 = c1, joint = joint })
				table.insert(links[b], { to = a, c0 = c1, c1 = c0, joint = joint, back = true })
				joints += if joint then 1 else 0
			end
		end
		for _, object in model:GetDescendants() do
			if object:IsA("JointInstance") then
				link(object.Part0, object.Part1, object.C0, object.C1, if object:IsA("Motor6D") then object else nil)
			elseif object:IsA("AnimationConstraint") then
				local from, to = object.Attachment0, object.Attachment1
				link(from and from.Parent, to and to.Parent, from and from.CFrame, to and to.CFrame, object)
			elseif object:IsA("RigidConstraint") then
				local from, to = object.Attachment0, object.Attachment1
				link(from and from.Parent, to and to.Parent, from and from.CFrame, to and to.CFrame, nil)
			elseif object:IsA("WeldConstraint") and object.Part0 and object.Part1 then
				link(object.Part0, object.Part1, object.Part0.CFrame:ToObjectSpace(object.Part1.CFrame), CFrame.identity, nil)
			elseif object:IsA("Bone") then
				link(object.Parent, object, object.CFrame, CFrame.identity, object)
			end
		end
		local parts, known = {}, {}
		if root then
			parts[1], known[root] = { instance = root, name = root.Name, size = root.Size }, 1
			for index = 1, MOST_PARTS do
				local part = parts[index]
				for _, way in part and links[part.instance] or {} do
					if known[way.to] == nil and #parts < MOST_PARTS then
						table.insert(parts, {
							instance = way.to,
							name = way.to.Name,
							size = if way.to:IsA("BasePart") then way.to.Size else Vector3.zero,
							from = index,
							c0 = way.c0,
							c1 = way.c1,
							joint = way.joint,
							back = way.back,
							leaf = true,
						})
						known[way.to] = #parts
						if way.joint then
							part.leaf = nil
						end
					end
				end
			end
		end
		local rest = if root then BridgeMotion.pose(parts, root.CFrame, {}) else {}
		local bottom, top, footed = math.huge, -math.huge, false
		for index, part in parts do
			local half = (rest[index].XVector * part.size.X):Abs() + (rest[index].YVector * part.size.Y):Abs() + (rest[index].ZVector * part.size.Z):Abs()
			part.low = rest[index].Position.Y - half.Y / 2
			bottom, top = math.min(bottom, part.low), math.max(top, part.low + half.Y)
			footed = footed or FEET[part.name] ~= nil
		end
		for _, part in parts do
			part.foot = if footed then FEET[part.name] else part.leaf and part.joint ~= nil and part.low < bottom + 0.1 * (top - bottom)
		end
		local loose = {}
		for _, part in model:QueryDescendants("BasePart") do
			if known[part] == nil and #parts < MOST_PARTS and not part.Anchored then
				table.insert(loose, part)
			end
		end
		return { parts = parts, joints = joints, height = top - bottom, bottom = bottom, loose = loose, root = root }
	end

	-- The path of `target`, or its name when it stands in no place.
	function api.nameOf(target): string
		return if target.Parent then context.pathOf(target) else target.Name
	end

	-- A list of lines about `target`, and what adds one to it.
	local function linesOf(target)
		local lines, name = {}, target and `{api.nameOf(target)}: ` or ""
		return lines, function(weight, text, other)
			table.insert(lines, { w = weight, t = name .. if other then string.format(text, api.nameOf(other)) else text })
		end
	end

	-- Follows this client's player, and gives where it walked on the spot.
	local function strides()
		local halts, last = {}, nil
		return halts, function(t: number)
			local character = Players.LocalPlayer and Players.LocalPlayer.Character
			local humanoid = character and character:FindFirstChildOfClass("Humanoid")
			local root = humanoid and humanoid.RootPart
			local way = if root and not humanoid.Sit then humanoid.MoveDirection else Vector3.zero
			if way.Magnitude < 0.1 then
				last = nil
			elseif last == nil or ((root.Position - last.at) * LEVEL).Magnitude > STAYED then
				last = { at = root.Position, from = t, to = t }
			else
				last.to = t
				if not last.told and (t - last.from) * humanoid.WalkSpeed > WALKED then
					last.told = true
					local solid = RaycastParams.new()
					solid.RespectCanCollide = true
					solid:AddToFilter(character)
					for _, height in { 0, -1.5 } do
						local ahead = workspace:Raycast(root.Position + Vector3.yAxis * height, way.Unit * 5, solid)
						last.by = last.by or ahead and ahead.Instance
					end
					table.insert(halts, last)
				end
			end
		end
	end

	-- What keeps a rig from moving as it should.
	function api.rigFaults(model)
		local lines, say = linesOf(model)
		local rig = api.skeleton(model)
		if rig.joints == 0 then
			return lines
		end
		local held = {}
		for index, part in rig.parts do
			if index > 1 and part.joint and part.instance:IsA("BasePart") and part.instance.Anchored then
				table.insert(held, part.name)
			end
		end
		if #held > 0 then
			say(83, `{table.concat(held, ", ", 1, math.min(#held, 3))}{if #held > 3 then ` and {#held - 3} more` else ""} {if #held == 1 then "is" else "are"} Anchored, so no animation moves {if #held == 1 then "it" else "them"}; only the root may be`)
		end
		if #rig.loose > 0 then
			say(81, `%s{if #rig.loose > 1 then ` and {#rig.loose - 1} more parts are` else " is"} joined to nothing and will fall off`, rig.loose[1])
		end
		local humanoid = model:FindFirstChildOfClass("Humanoid")
		if humanoid and humanoid.RigType == Enum.HumanoidRigType.R15 then
			local legs = rig.root.Position.Y - rig.root.Size.Y / 2 - rig.bottom
			if math.abs(legs - humanoid.HipHeight) > math.max(0.3, 0.06 * rig.height) then
				say(79, string.format("its HipHeight is %.2f but its feet are %.2f below its root, so it %s; set HipHeight to %.2f", humanoid.HipHeight, legs, if legs > humanoid.HipHeight then "sinks into the ground" else "floats", legs))
			end
		end
		return lines
	end

	-- A plain R15 or R6 character, to show an animation on.
	function api.character(kind: string)
		if kind ~= "R15" and kind ~= "R6" then
			return nil
		end
		local description = Instance.new("HumanoidDescription")
		for _, limb in LIMBS do
			description[`{limb}Color`] = Color3.fromRGB(163, 162, 165)
		end
		local character = Players:CreateHumanoidModelFromDescription(description, Enum.HumanoidRigType[kind])
		character.Name = kind
		return character
	end

	-- An animation as content a track loads, with its clip where it is stored.
	local function contentOf(source: string)
		if string.match(source, "^rbxasset") or string.match(source, "^%d+$") then
			return if tonumber(source) then `rbxassetid://{source}` else source
		end
		local found = context.find(source)
		local named = {}
		for _, home in if found then {} else HOMES do
			for _, class in { "AnimationClip", "Animation" } do
				for _, object in game:GetService(home):QueryDescendants(class) do
					if object.Name == source or string.sub(context.pathOf(object), -#source - 1) == `.{source}` then
						table.insert(named, object)
					end
				end
			end
		end
		if #named > 1 then
			error(`{#named} animations are named {source}; give the path of one, such as {context.pathOf(named[1])}`, 0)
		end
		found = found or named[1]
		if found == nil then
			error(
				if RunService:IsRunning() and RunService:IsClient()
					then `{source} is no animation this player's client has: ServerStorage and ServerScriptService stay on the server. Keep it in ReplicatedStorage, or look at it before Play`
					else `{source} is no animation in this place; --play takes a path such as ServerStorage.Walk, a name or an asset id`,
				0
			)
		elseif found:IsA("Animation") then
			return found.AnimationId
		elseif found:IsA("AnimationClip") then
			return AnimationClipProvider:RegisterAnimationClip(found), found
		end
		error(`{context.pathOf(found)} is a {found.ClassName}; --play takes a KeyframeSequence, a CurveAnimation, an Animation or an asset id`, 0)
	end

	-- Poses that turn nothing because the rig has no such joint.
	local function strangers(clip, rig): { string }
		local known, found = {}, {}
		for _, part in rig.parts do
			if part.joint then
				known[part.name] = rig.parts[part.from].name
				known[`{rig.parts[part.from].name}/{part.name}`] = true
			end
		end
		for _, object in if clip then clip:GetDescendants() else {} do
			local under = object.Parent
			local moves = object:IsA("Pose") and object.Weight > 0 and under:IsA("Pose") and object.CFrame ~= CFrame.identity
			if moves and not known[`{under.Name}/{object.Name}`] and not found[object.Name] then
				local on = known[object.Name]
				found[object.Name] = true
				table.insert(found, if on then `{object.Name} (it hangs on {on}, not on {under.Name})` else object.Name)
			end
		end
		return found
	end

	-- Leaves of a copy only what stands there. Studio outlines what the mouse
	-- is over unless it is locked.
	function api.still(copy)
		for _, object in copy:GetDescendants() do
			if object:IsA("LuaSourceContainer") or object:IsA("Sound") then
				object:Destroy()
			else
				for _, tag in object:GetTags() do
					object:RemoveTag(tag)
				end
				if object:IsA("BasePart") then
					object.Anchored, object.Locked = true, true
				end
			end
		end
	end

	local function copyOf(model)
		local archivable = model.Archivable
		model.Archivable = true
		local copy = model:Clone()
		model.Archivable = archivable
		api.still(copy)
		return copy
	end

	-- Plays `sources` together on a copy of `model` and stands copies of it in
	-- rows in `holder` at `place`, each in the pose of its time, or with `live`
	-- one that goes through them; they turn by `yaw` from a viewer in front.
	function api.strip(model, sources, holder, place: CFrame, yaw: number, aspect: number, live: boolean?)
		local lines, say = linesOf(model)
		local facts, tracks, clips, own, seconds = {}, {}, {}, {}, 0
		local figures, moving, began = if live then 1 else FIGURES, nil, os.clock()
		local copy = copyOf(model)
		copy.Name = FIGURE_NAME
		local ok, problem = pcall(function()
			local controller = copy:FindFirstChildOfClass("Humanoid") or copy:FindFirstChildOfClass("AnimationController")
			if controller == nil then
				say(92, "has no Humanoid and no AnimationController, so no animation plays on it")
				controller = Instance.new("AnimationController")
				controller.Parent = copy
			elseif controller:IsA("Humanoid") then
				controller.DisplayDistanceType = Enum.HumanoidDisplayDistanceType.None
			end
			local animator = controller:FindFirstChildOfClass("Animator") or Instance.new("Animator")
			animator.Parent = controller
			context.move(copy, holder)
			for _, source in sources do
				local content, clip = contentOf(source)
				local animation = Instance.new("Animation")
				animation.AnimationId = content
				local track = animator:LoadAnimation(animation)
				local deadline = os.clock() + LOADING_SECONDS
				while track.Length == 0 and os.clock() < deadline do
					task.wait()
				end
				if track.Length == 0 then
					error(`{source} did not load: Studio's user or this game's owner must own it, and it must be an animation`, 0)
				end
				if clip then
					table.insert(own, clip)
				end
				track:Play(0, 1, 0)
				table.insert(tracks, track)
				table.insert(clips, clip or AnimationClipProvider:GetAnimationClipAsync(content))
				seconds = math.max(seconds, track.Length)
			end
			local rig = api.skeleton(copy)
			if rig.joints == 0 then
				error(`{context.pathOf(model)} has no Motor6D, AnimationConstraint or Bone, so no animation moves it`, 0)
			end
			rig.inPlace, rig.loops, rig.paces = true, true, tracks[1].Looped
			local priorities = {}
			for index, track in tracks do
				rig.loops = rig.loops and track.Looped
				priorities[index] = track.Priority.Name
			end
			local floors = table.create(#rig.parts, rig.bottom)
			-- Only a running game poses its rigs itself, once a frame.
			local running = RunService:IsRunning()
			local step = if running then math.max(STEP, seconds / MOST_POSED) else STEP
			local frames, count = {}, math.max(2, math.ceil(seconds / step))
			for number = 0, count do
				local t = math.min(number * step, seconds - 1e-3)
				for _, track in tracks do
					track.TimePosition = if track.Looped then t % track.Length else math.min(t, track.Length - 1e-3)
				end
				if running then
					RunService.PreSimulation:Wait()
				else
					context.unseen(function()
						animator:StepAnimations(0)
					end)
				end
				local turned = {}
				for index, part in rig.parts do
					turned[index] = if part.joint then part.joint.Transform else nil
				end
				frames[number + 1] = { t = t, turned = turned, floors = floors, places = BridgeMotion.pose(rig.parts, rig.root.CFrame, turned) }
			end
			local strange = {}
			for _, clip in own do
				table.move(strangers(clip, rig), 1, 1e3, #strange + 1, strange)
			end
			if #strange > 0 then
				say(90, `{#strange} of the poses move nothing, because no joint of the rig leads there: {table.concat(strange, ", ", 1, math.min(#strange, 4))}`)
			end
			local judged = BridgeMotion.judge(rig, frames, say)
			facts.seconds = math.round(seconds * 100) / 100
			facts.loops = rig.loops
			facts.priority = table.concat(priorities, ", ")
			local markers = {}
			for _, clip in clips do
				table.move(context.markersOf(clip), 1, 1e3, #markers + 1, markers)
			end
			table.sort(markers, function(a, b)
				return a[2] < b[2]
			end)
			for index, marker in markers do
				markers[index] = string.format("%s %.2f", marker[1], marker[2])
			end
			facts.markers = markers
			if judged.stride then
				local humanoid = model:FindFirstChildOfClass("Humanoid")
				local fast = humanoid and humanoid.WalkSpeed
				facts.stride = string.format("its feet fit a walk of %.1f studs a second", judged.stride)
					.. (if fast then string.format("; at WalkSpeed %g play it with AdjustSpeed(%.2f)", fast, fast / judged.stride) else "")
			end

			local wide, low, high = 0, math.huge, -math.huge
			for _, frame in frames do
				for index, part in rig.parts do
					local at, half = frame.places[index].Position, math.max(part.size.X, part.size.Y, part.size.Z) / 2
					wide = math.max(wide, ((at - rig.root.Position) * LEVEL).Magnitude + half)
					low, high = math.min(low, at.Y - half), math.max(high, at.Y + half)
				end
			end
			low = math.min(low, rig.bottom)
			-- The floor of a row reaches down in front of the row below it.
			local cell, columns, best = Vector3.new(1.6 * wide, 1.05 * (high - low) + 0.5 * wide, 0), 1, 0
			for across = 1, figures do
				local fits = math.min(aspect / (across * cell.X), 1 / (figures // across * cell.Y))
				if figures % across == 0 and fits > best then
					best, columns = fits, across
				end
			end
			for _, object in copy:GetDescendants() do
				if object:IsA("JointInstance") or object:IsA("Constraint") or object:IsA("WeldConstraint") or object:IsA("Animator") then
					object:Destroy()
				end
			end
			for index, part in rig.parts do
				part.instance:SetAttribute(PART, index)
			end
			local shown = Instance.new("Model")
			shown.Name = FIGURE_NAME
			local times, ground = {}, CFrame.new(rig.root.Position * LEVEL + Vector3.yAxis * rig.bottom) * rig.root.CFrame.Rotation
			for number = 0, figures - 1 do
				local frame = frames[1 + math.round(number * (#frames - 1) / (if rig.loops then figures else math.max(figures - 1, 1)))]
				local column, row = number % columns, number // columns
				local floorAt = (rig.bottom - low) - (row + 1) * cell.Y
				local stand = place * CFrame.new(-(column - (columns - 1) / 2) * cell.X, floorAt, 0)
				if column == 0 then
					local floor = Instance.new("Part")
					floor.Anchored, floor.Locked, floor.CanCollide, floor.CanQuery = true, true, false, false
					floor.Size = Vector3.new(columns * cell.X, 0.05, 2 * wide)
					floor.Material, floor.Color = Enum.Material.SmoothPlastic, Color3.fromRGB(90, 95, 100)
					floor.CFrame = place * CFrame.new(0, floorAt - 0.03, 0)
					floor.Parent = shown
				end
				local turned = stand * CFrame.Angles(0, yaw, 0) * ground:Inverse()
				local figure = copy:Clone()
				local twins = {}
				for _, object in figure:GetDescendants() do
					twins[object] = object:GetAttribute(PART)
				end
				local function pose(at)
					for twin, index in twins do
						if twin:IsA("Bone") then
							twin.Transform = at.turned[index]
						else
							twin.CFrame = turned * at.places[index]
						end
					end
				end
				pose(frame)
				if live then
					local whole = seconds + if rig.loops then 0 else 0.5
					moving = RunService.Heartbeat:Connect(function()
						context.unseen(function()
							pose(frames[math.min(1 + (os.clock() - began) % whole // step, #frames)])
						end)
					end)
				end
				figure.Parent = shown
				table.insert(times, string.format("%.2f", frame.t))
			end
			facts.poses = if live then nil else `from the top left at {table.concat(times, ", ")} s`
			local rows = figures // columns
			facts.box = place * CFrame.new(0, -rows * cell.Y / 2, 0)
			facts.size = Vector3.new(columns * cell.X, rows * cell.Y, wide)
			context.move(copy, nil)
			context.move(shown, holder)
			copy = shown
		end)
		local function remove()
			if moving then
				moving:Disconnect()
			end
			context.move(copy, nil)
			copy:Destroy()
		end
		if not ok then
			remove()
			error(problem, 0)
		end
		table.move(api.rigFaults(model), 1, 9, #lines + 1, lines)
		local box, size = facts.box, facts.size
		facts.box, facts.size = nil, nil
		local function restart()
			began = os.clock()
		end
		return { model = copy, box = box, size = size, lines = lines, facts = facts, restart = restart, remove = remove }
	end

	-- Watches a rig, or the camera of a running game, from now on. Returns what
	-- gives the lines and facts, with times counted from `start` seconds after
	-- it began, and what ends it.
	function api.watch(target)
		local rig = if target and target:IsA("Model") then api.skeleton(target) else nil
		if rig and rig.joints == 0 then
			rig = nil
		end
		if rig == nil and not RunService:IsRunning() then
			return nil
		end
		local camera = workspace.CurrentCamera
		local clock, frames, played = 0, {}, {}
		local halts, stride = strides()
		local params = RaycastParams.new()
		params.IgnoreWater = true
		params.RespectCanCollide = rig ~= nil
		params:AddToFilter(rig and target or {})
		local controller = rig and (target:FindFirstChildOfClass("Humanoid") or target:FindFirstChildOfClass("AnimationController"))
		local animator = controller and controller:FindFirstChildOfClass("Animator")
		-- When each marker of a track really comes, at whatever speed it plays.
		local function hear(track, run)
			local found, clip = pcall(AnimationClipProvider.GetAnimationClipAsync, AnimationClipProvider, run.id)
			for _, marker in context.markersOf(if found then clip else nil) do
				if run.heard and not run.heard[marker[1]] then
					run.heard[marker[1]] = track:GetMarkerReachedSignal(marker[1]):Connect(function()
						table.insert(run.reached, { name = marker[1], at = clock })
					end)
				end
			end
		end
		local function look(step: number)
			clock += step
			local t = clock
			if #frames >= MOST_FRAMES or step < 1e-3 then
				return
			end
			if rig then
				local places, floors = {}, {}
				local over = rig.root.Position.Y
				for index, part in rig.parts do
					local instance = part.instance
					places[index] = if instance:IsA("Bone") then instance.TransformedWorldCFrame else instance.CFrame
					if part.foot or part.leaf then
						local at = places[index].Position
						local hit = workspace:Raycast(Vector3.new(at.X, math.max(over, at.Y), at.Z), Vector3.yAxis * -3 * rig.height, params)
						floors[index] = hit and hit.Position.Y
					end
				end
				table.insert(frames, { t = t, places = places, floors = floors })
				for _, track in if animator then animator:GetPlayingAnimationTracks() else {} do
					local run = played[track]
					if run == nil then
						-- Roblox's own script keeps its animations in values by what they
						-- are for.
						local animation = track.Animation
						local holder = animation and animation.Parent
						run = { name = if holder and holder:IsA("StringValue") then holder.Name elseif animation then animation.Name else track.Name, id = animation and animation.AnimationId, from = t, weight = 0, heard = {}, reached = {} }
						played[track] = run
						task.spawn(hear, track, run)
					end
					run.to, run.weight, run.length, run.speed = t, math.max(run.weight, track.WeightCurrent), track.Length, track.Speed
				end
			elseif target == nil then
				stride(t)
				local place, before = camera.CFrame, frames[#frames]
				local scripted, through = camera.CameraType == Enum.CameraType.Scriptable, nil
				local way = if before then place.Position - before.place.Position else Vector3.zero
				if scripted and way.Magnitude > 0.01 and way.Magnitude < 10 then
					local hit = workspace:Raycast(before.place.Position, way, params)
					through = if hit and hit.Instance.Transparency < 0.8 then hit.Instance else nil
				end
				local follows, astray = context.followed(camera)
				table.insert(frames, { t = t, place = place, scripted = scripted, through = through, follows = follows, astray = astray })
			end
		end
		local looking = if rig then RunService.Heartbeat:Connect(look) else RunService.PreAnimation:Connect(look)
		return function(start: number, seconds: number)
			local first = 1
			while frames[first] and frames[first].t < start do
				first += 1
			end
			local kept = {}
			for number = first, #frames do
				local frame = frames[number]
				frame.t -= start
				if frame.t <= seconds then
					table.insert(kept, frame)
				end
			end
			local lines, say = linesOf(target)
			local facts = {}
			if #frames >= MOST_FRAMES and clock - start > frames[#frames].t + 1 then
				facts.judged = `only the first {math.round(frames[#frames].t)} s`
			end
			if #kept >= 5 and rig == nil then
				facts.shots, facts.shake = BridgeMotion.camera(kept, say)
				facts.follows = followings(kept, say)
				for _, halt in halts do
					local began, ended = math.max(halt.from - start, 0), math.min(halt.to - start, seconds)
					if ended - began > 0.5 then
						say(84, `the player walked on the spot {during(began, ended)}{if halt.by then ", against %s" else ""}`, halt.by)
					end
				end
			end
			if #kept < 5 or rig == nil then
				return lines, if next(facts) then facts else nil
			end
			BridgeMotion.judge(rig, kept, say)
			local runs, told, tracks = {}, {}, {}
			for _, run in played do
				run.from, run.to = math.max(run.from - start, 0), math.min(run.to - start, seconds)
				-- One of a single pose has no length either, and one that is lost has
				-- no weight.
				run.lost = run.id ~= nil and run.length == 0 and ContentProvider:GetAssetFetchStatus(run.id) == Enum.AssetFetchStatus.Failure
				if (run.lost or run.weight > 0.05) and run.to > run.from then
					table.insert(runs, run)
				end
			end
			table.sort(runs, function(a, b)
				return if a.from == b.from then a.name < b.name else a.from < b.from
			end)
			for _, run in runs do
				local same = told[run.name]
				if same then
					same.more += 1
					table.move(run.reached, 1, #run.reached, #same.reached + 1, same.reached)
					continue
				end
				told[run.name] = run
				run.more = 0
				if run.lost then
					say(87, `plays {run.name}, whose {run.id} did not load, so it shows nothing: the owner of this game must own the animation`)
				else
					table.insert(tracks, run)
				end
			end
			for index, run in tracks do
				local text = string.format("%s %.2f to %.2f s", run.name, run.from, run.to)
				text ..= if run.speed ~= 1 then string.format(" at speed %.4g", run.speed) else ""
				for number, marker in run.reached do
					text ..= if number <= MOST_MARKERS then string.format(', marker "%s" at %.2f s', marker.name, marker.at - start) else ""
				end
				text ..= if #run.reached > MOST_MARKERS then ` and {#run.reached - MOST_MARKERS} more` else ""
				text ..= if run.weight < 0.95 then string.format(", weight at most %.2f", run.weight) else ""
				tracks[index] = text .. if run.more > 0 then ` (x{run.more + 1})` else ""
			end
			facts.played = tracks
			return lines, facts
		end, function()
			looking:Disconnect()
			for _, run in played do
				for _, connection in run.heard do
					connection:Disconnect()
				end
				run.heard = nil
			end
		end
	end

	return api
end

return BridgeMotion
