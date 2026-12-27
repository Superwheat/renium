local BridgeEffects = {}

-- What is drawn without a part of its own size.
local DRAWN = { "ParticleEmitter", "Beam", "Trail", "Fire", "Smoke", "Sparkles" }
-- Roblox emits no more from one emitter in a second, and a quarter on phones.
local MOST_RATE = 400
-- What `Emit` gives without a number.
local EMITTED = 16
local WAITS = 2
-- Particles that live shorter flicker anyway.
local FLICKERS = 0.4
local MOMENTS = { 0, 0.08, 0.2, 0.4, 0.65, 1 }
-- What stops a look is this wide, and particles this far behind it are seen.
local WALL = 4
local BEHIND = 1.5
-- What falls through a roof is wrong where a room is below it.
local ROOM = { 4, 40 }
-- The share of its particles from which on it is no matter of a corner.
local MANY = 0.3

local function isDrawn(object): boolean
	for _, class in DRAWN do
		if object:IsA(class) then
			return true
		end
	end
	return false
end

-- Whether `target` is one effect, and not a folder that holds several.
function BridgeEffects.isOne(target): boolean
	if target:IsA("Attachment") or isDrawn(target) then
		return true
	end
	for _, child in if target:IsA("Folder") then target:GetChildren() else {} do
		if isDrawn(child) then
			return true
		end
	end
	return false
end

function BridgeEffects.of(target)
	local found = if isDrawn(target) then { target } else {}
	for _, class in DRAWN do
		for _, effect in target:QueryDescendants(class) do
			table.insert(found, effect)
		end
	end
	return found
end

local function most(sequence: NumberSequence): number
	local value = 0
	for _, point in sequence.Keypoints do
		value = math.max(value, point.Value)
	end
	return value
end

local function mean(range: NumberRange): number
	return (range.Min + range.Max) / 2
end

-- The part or attachment something is drawn at: its place and half its size.
local function placeOf(holder)
	if holder and holder:IsA("Attachment") then
		return holder.WorldCFrame, Vector3.zero
	elseif holder and holder:IsA("BasePart") then
		return holder.CFrame, holder.Size / 2
	end
	return nil
end

-- How far from `place` the particles of a middling speed are after `life`, in
-- the directions they take.
local function flights(emitter, place: CFrame, life: number, use)
	local speed, drag = mean(emitter.Speed), emitter.Drag
	local way = if drag > 0 then speed * (1 - 2 ^ (-drag * life)) / (drag * math.log(2)) else speed * life
	local out = Vector3.FromNormalId(emitter.EmissionDirection)
	local side = if math.abs(out.Y) > 0.5 then Vector3.xAxis else Vector3.yAxis
	local spread, falls = emitter.SpreadAngle, emitter.Acceleration * life * life / 2
	for across = -1, 1, if spread.X == 0 then 3 else 0.5 do
		for along = -1, 1, if spread.Y == 0 then 3 else 0.5 do
			local turned = CFrame.fromAxisAngle(side, math.rad(spread.X) * across) * CFrame.fromAxisAngle(side:Cross(out), math.rad(spread.Y) * along) * out
			use(place:VectorToWorldSpace(turned * way) + falls)
		end
	end
end

local function particlesReach(emitter, place: CFrame, half: Vector3, add)
	local wide = most(emitter.Size) / 2
	add(place.Position, half.Magnitude + wide)
	flights(emitter, place, mean(emitter.Lifetime), function(flight)
		add(place.Position + flight, wide)
	end)
end

-- The upright box around what `effects` draw, as its low and high corners.
function BridgeEffects.reach(effects): (Vector3?, Vector3?)
	local low, high
	local function add(point: Vector3, radius: number)
		local around = Vector3.one * radius
		low, high = if low then low:Min(point - around) else point - around, if high then high:Max(point + around) else point + around
	end
	for _, effect in effects do
		if effect:IsA("Beam") or effect:IsA("Trail") then
			local from, to = effect.Attachment0, effect.Attachment1
			if from and to then
				local beam = effect:IsA("Beam")
				add(from.WorldPosition, if beam then effect.Width0 / 2 else 0.5)
				add(to.WorldPosition, if beam then effect.Width1 / 2 else 0.5)
				if beam then
					local start, stop = from.WorldCFrame, to.WorldCFrame
					local first, last = start.Position + start.XVector * effect.CurveSize0, stop.Position - stop.XVector * effect.CurveSize1
					add(start.Position:Lerp(first, 0.75):Lerp(last, 0.375), effect.Width0 / 2)
					add(stop.Position:Lerp(last, 0.75):Lerp(first, 0.375), effect.Width1 / 2)
				end
			end
			continue
		end
		local place, half = placeOf(effect.Parent)
		if place == nil then
			continue
		elseif effect:IsA("ParticleEmitter") then
			particlesReach(effect, place, half, add)
		else
			local size = if effect:IsA("Sparkles") then 4 else effect.Size
			add(place.Position, half.Magnitude + size / 2)
			add(place.Position + Vector3.yAxis * size, size / 2)
		end
	end
	return low, high
end

-- Why nothing of an effect shows, or why it looks cheap. `failure` gives why a
-- texture did not load; one that is `stored` has no part around it yet.
function BridgeEffects.wrong(effect, stored: boolean, failure, say)
	local function nothing(why: string)
		say(68, `draws nothing: {why}`)
	end
	if effect:IsA("Beam") or effect:IsA("Trail") then
		local from, to = effect.Attachment0, effect.Attachment1
		if from == nil or to == nil then
			nothing(`{if from then "Attachment1" elseif to then "Attachment0" else "Attachment0 and Attachment1"} not set`)
		elseif from.WorldPosition == to.WorldPosition then
			nothing("both of its attachments are at the same place")
		end
	elseif placeOf(effect.Parent) == nil and not stored then
		nothing(`its parent is a {effect.Parent.ClassName}, not a part or an attachment`)
	elseif not effect:IsA("ParticleEmitter") then
		return
	else
		local clear, last = 1, effect.Transparency.Keypoints[#effect.Transparency.Keypoints].Value
		for _, point in effect.Transparency.Keypoints do
			clear = math.min(clear, point.Value)
		end
		local size = effect.Size.Keypoints
		if effect.Lifetime.Max <= 0 or most(effect.Size) <= 0 or clear >= 1 then
			nothing(if clear >= 1 then "Transparency is 1 all its life" else "Size or Lifetime is 0")
		elseif effect.Lifetime.Max > FLICKERS and last < 0.5 and size[#size].Value > 0.3 * most(effect.Size) and effect.FlipbookLayout == Enum.ParticleFlipbookLayout.None then
			say(45, "its particles vanish at once when their time is over; end Transparency at 1 or Size at 0")
		end
		if effect.Rate > MOST_RATE then
			say(46, `Rate {effect.Rate}: Roblox emits at most {MOST_RATE} a second from one emitter, 100 on phones`)
		end
	end
	local why = if effect.Texture ~= "" then failure(effect.Texture) else nil
	if why then
		say(67, `texture did not load ({why})`)
	end
end

-- The share of its life for which a particle can be seen.
local function shown(emitter): number
	local last, before = 0, nil
	for _, point in emitter.Transparency.Keypoints do
		if point.Value < 0.7 then
			last = point.Time
		elseif before and before.Value < 0.7 then
			last = before.Time + (point.Time - before.Time) * (0.7 - before.Value) / (point.Value - before.Value)
		end
		before = point
	end
	return last
end

-- What of a flight from `from` comes out again behind a wall or a roof: that,
-- and how far it goes on.
local function passes(from: Vector3, flight: Vector3, rays)
	local hit = workspace:Raycast(from, flight, rays)
	local wall = hit and hit.Instance
	if wall == nil or not wall:IsA("Part") or not wall.Anchored or wall.Transparency > 0.2 then
		return nil
	end
	local sides = { wall.Size.X, wall.Size.Y, wall.Size.Z }
	table.sort(sides)
	local only = RaycastParams.new()
	only.FilterType = Enum.RaycastFilterType.Include
	only:AddToFilter(wall)
	local exit = if sides[2] >= WALL then workspace:Raycast(from + flight, -flight, only) else nil
	local behind = exit and (from + flight - exit.Position).Magnitude or 0
	if behind < BEHIND then
		return nil
	elseif flight.Y < -0.5 * flight.Magnitude then
		local floor = workspace:Raycast(exit.Position - Vector3.yAxis * 0.05, Vector3.yAxis * -ROOM[2], rays)
		if floor == nil or floor.Distance < ROOM[1] then
			return nil
		end
		behind = math.min(behind, floor.Distance)
	end
	return wall, behind
end

-- Tells `say` when much of what an emitter in the world gives out flies through
-- a wall or a roof and shows behind it.
function BridgeEffects.pass(emitter, say)
	local place, half = placeOf(emitter.Parent)
	if place == nil or emitter.LockedToPart then
		return
	end
	local rays = RaycastParams.new()
	rays.IgnoreWater = true
	rays:AddToFilter(emitter.Parent)
	local all, through, wall, furthest = 0, 0, nil, 0
	local step = if math.max(half.X, half.Z) > WALL then 0.4 else 1
	for across = -0.8, 0.8, if step < 1 then step else 9 do
		for along = -0.8, 0.8, if step < 1 then step else 9 do
			local from = if step < 1 then place * Vector3.new(across * half.X, 0, along * half.Z) else place.Position
			local taken = 0
			flights(emitter, place, mean(emitter.Lifetime) * shown(emitter), function(flight)
				taken += 1
				-- From a wide part each spot gives one, straight or to a side.
				if step < 1 and taken ~= 1 + all % 25 and (emitter.SpreadAngle.X ~= 0 or emitter.SpreadAngle.Y ~= 0) then
					return
				end
				all += 1
				local by, behind = passes(from, flight, rays)
				if by then
					through += 1
					wall, furthest = if behind > furthest then by else wall, math.max(furthest, behind)
				end
			end)
		end
	end
	if through >= MANY * all or step < 1 and through >= 2 then
		say(64, `{math.round(100 * through / all)} % of its particles fly through %s and show up to {math.round(furthest)} studs behind it`, wall)
	end
end

local function given(effect, name: string): number?
	return tonumber(effect:GetAttribute(name))
end

-- Whether a script makes it emit: it is off, or its attributes say how much.
local function waits(emitter): boolean
	return given(emitter, "EmitCount") ~= nil or given(emitter, "EmitDuration") ~= nil or not emitter.Enabled or emitter.Rate == 0
end

local function plural(count: number, one: string): string
	return `{count} {one}{if count == 1 then "" else "s"}`
end

-- What `effects` do, in a line: what runs by itself with how much of it there
-- is at a time, and what waits for a script, how long that lasts.
-- Also the seconds until as much as ever of what runs is there.
function BridgeEffects.tell(effects, played: boolean): (string?, number)
	local running, there, full = 0, 0, 0
	local bursts, emitted, lasts, guessed = 0, 0, 0, {}
	for _, effect in effects do
		if not effect:IsA("ParticleEmitter") then
			continue
		elseif waits(effect) then
			local count, during = given(effect, "EmitCount"), given(effect, "EmitDuration")
			bursts += 1
			emitted += if during then during * effect.Rate + (count or 0) else count or EMITTED
			lasts = math.max(lasts, (given(effect, "EmitDelay") or 0) + (during or 0) + effect.Lifetime.Max)
			if count == nil and during == nil then
				table.insert(guessed, effect.Name)
			end
		else
			running += 1
			there += effect.Rate * mean(effect.Lifetime)
			full = math.max(full, effect.Lifetime.Max)
		end
	end
	local said = {}
	if running > 0 then
		table.insert(said, `{plural(running, "emitter")} running, about {plural(math.round(there), "particle")} at a time`)
	end
	if bursts > 0 then
		local gone = string.format("gone after %.1f s", lasts)
		if played then
			table.insert(said, `{plural(bursts, "burst")} of {plural(math.round(emitted), "particle")}, {gone}`)
			if #guessed > 0 then
				table.insert(said, `no EmitCount attribute on {table.concat(guessed, ", ", 1, math.min(#guessed, 4))}, so {EMITTED} each`)
			end
		else
			local moments = {}
			for _, part in MOMENTS do
				table.insert(moments, math.round(part * lasts * 100) * 10)
			end
			table.insert(said, `{plural(bursts, "emitter")} waiting for a script to emit; --frames-ms {table.concat(moments, ",")} shows the burst`)
		end
	end
	return if #said > 0 then table.concat(said, "; ") else nil, math.min(full, WAITS)
end

-- Does what the scripts of a game do with an effect: emits as its EmitCount,
-- EmitDelay and EmitDuration attributes say, and turns on what is off. `put`
-- sets a property for as long as the picture takes.
function BridgeEffects.play(effects, put)
	for _, effect in effects do
		local emitter = effect:IsA("ParticleEmitter")
		if emitter and not waits(effect) or not emitter and effect.Enabled then
			continue
		end
		local count, during = given(effect, "EmitCount"), given(effect, "EmitDuration")
		local function start()
			if emitter and (count or not during) then
				effect:Emit(count or EMITTED)
			end
			if during or not emitter then
				put(effect, "Enabled", true)
			end
			if during then
				task.delay(during, put, effect, "Enabled", false)
			end
		end
		local delay = given(effect, "EmitDelay") or 0
		if delay > 0 then
			task.delay(delay, start)
		else
			start()
		end
	end
end

return BridgeEffects
