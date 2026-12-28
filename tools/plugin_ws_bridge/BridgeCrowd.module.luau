-- The other characters around one that walks: where they stand, how wide they
-- are and where they go. A walk plans around them and never through them, for
-- a player can't push them away. Who stays in the only way becomes a thing like
-- any other for it, to be jumped on.
local PhysicsService = game:GetService("PhysicsService")

local BridgeCrowd = {}

local GRID = 8
-- How far ahead a character that moves is taken to go on its way.
local FORESEEN_SECONDS = 0.5
-- Half as wide as the character that walks, and what it keeps free beside it.
local HALF_WIDTH = 0.9
local MANNERS = 1.6
local BESIDE_COST = 8
local PASS_REACH = 9
local NEAR_STUDS = 30
-- Who is farther away than that will be elsewhere when a walk gets there.
local FAR_STUDS = 150
local FLAT = Vector3.new(1, 0, 1)

local function gridKey(x, z)
	return (x // GRID) * 1e5 + z // GRID
end

-- `model` is who walks. `through` names what it walks through, or is
-- `characters` for all the others.
function BridgeCrowd.create(model, root, through)
	local crowd = {}
	local people, order = {}, {}
	local solids = {}
	local collides = {}
	local passes = {}
	local lookedAt = 0

	local function isThrough(instance): boolean
		for _, thing in through do
			if thing == "characters" or instance == thing or instance:IsDescendantOf(thing) then
				return true
			end
		end
		return false
	end

	local function meets(group: string): boolean
		if collides[group] == nil then
			local known, answer = pcall(PhysicsService.CollisionGroupsAreCollidable, PhysicsService, root.CollisionGroup, group)
			collides[group] = not known or answer
		end
		return collides[group]
	end

	local function measure(person)
		local width, low, high = 0, math.huge, -math.huge
		local middle = person.root.Position
		for _, part in person.model:GetDescendants() do
			if part:IsA("BasePart") and part.CanCollide and meets(part.CollisionGroup) then
				local off = part.Position - middle
				width = math.max(width, (off * FLAT).Magnitude + math.max(part.Size.X, part.Size.Z) / 2)
				low, high = math.min(low, off.Y - part.Size.Y / 2), math.max(high, off.Y + part.Size.Y / 2)
			end
		end
		-- One with nothing solid is nobody in the way.
		person.reach = if width > 0 then width + HALF_WIDTH else 0
		-- Its legs collide with nothing, and nobody walks under it all the same.
		person.low, person.high = low - person.humanoid.HipHeight - 1, high
	end

	local function meet(humanoid)
		local body = humanoid.Parent
		if body == nil or body == model or people[body] or not body:IsA("Model") or isThrough(body) then
			return
		end
		people[body] = { model = body, humanoid = humanoid, name = body:GetFullName(), velocity = Vector3.zero, seenAt = 0, nextLook = 0 }
		table.insert(order, people[body])
		for solid in solids do
			solid:AddToFilter(body)
		end
	end

	local function filter(params, own)
		local left = table.clone(own)
		for _, person in order do
			if person.thingAt == nil then
				table.insert(left, person.model)
			end
		end
		for _, thing in through do
			if thing ~= "characters" then
				table.insert(left, thing)
			end
		end
		params.FilterDescendantsInstances = left
	end

	for _, humanoid in workspace:QueryDescendants("Humanoid") do
		meet(humanoid)
	end
	local joining = workspace.DescendantAdded:Connect(function(instance)
		if instance:IsA("Humanoid") then
			meet(instance)
		end
	end)

	-- Leaves every character out of `params` beside `own`, for as long as the
	-- walk lasts also those that come later.
	function crowd.leaveOut(params, own, lasts: boolean?)
		filter(params, own)
		if lasts then
			solids[params] = own
		end
	end

	local function setThing(person, at)
		person.thingAt = at
		for solid, own in solids do
			filter(solid, own)
		end
	end
	function crowd.takeAsThing(person)
		setThing(person, person.at)
	end

	-- Whether `person` is still there to be met. Who is dead lies as any other
	-- thing would.
	local function isHere(person): boolean
		local body = person.root
		if body == nil or body.Parent == nil then
			person.root = person.humanoid.RootPart
			body = person.root
			person.at, person.reach = nil, nil
		end
		return body ~= nil and person.humanoid.Health > 0 and person.model:IsDescendantOf(workspace)
	end

	-- Those far away get a look now and then, so that a horde costs nothing.
	function crowd.look()
		local now = os.clock()
		if now <= lookedAt then
			return
		end
		lookedAt = now
		local here = root.Position
		for index = #order, 1, -1 do
			local person = order[index]
			if now < person.nextLook then
				continue
			elseif isHere(person) then
				local at = person.root.Position
				local away, seconds = (at - here).Magnitude, now - person.seenAt
				local velocity = if person.at then (at - person.at) / seconds else Vector3.zero
				person.velocity = person.velocity:Lerp(velocity, math.min(1, seconds / 0.15))
				person.at, person.seenAt = at, now
				person.isNear = away < NEAR_STUDS
				person.nextLook = now + math.clamp((away - NEAR_STUDS) / 100, 0, 1)
				if person.reach == nil and away < FAR_STUDS then
					measure(person)
				end
				if person.restsAt == nil or (at - person.restsAt).Magnitude > 1.5 then
					person.restsAt, person.restsSince = at, now
				end
				if person.thingAt and (at - person.thingAt).Magnitude > 1.5 then
					setThing(person, nil)
				end
			else
				person.at, person.nextLook = nil, now + 0.2
				if not person.model:IsDescendantOf(workspace) then
					people[person.model] = nil
					table.remove(order, index)
				end
			end
		end
	end

	-- Whether somebody has been at one place for so long, however they jostle.
	function crowd.stays(person, seconds: number): boolean
		return person.at ~= nil and os.clock() - person.restsSince > seconds
	end

	function crowd.leave(target)
		local person = people[target]
		if person then
			person.isTarget = true
		end
	end

	local function counts(person): boolean
		return person.at ~= nil and person.reach ~= nil and person.reach > 0 and person.thingAt == nil
	end

	-- What a search asks about each place.
	function crowd.map()
		local map, cells = {}, {}
		for _, person in order do
			if counts(person) and not person.isTarget then
				local ahead = person.at + person.velocity * FLAT * FORESEEN_SECONDS
				local wide = person.reach + MANNERS
				local low, high = person.at:Min(ahead), person.at:Max(ahead)
				for x = (low.X - wide) // GRID, (high.X + wide) // GRID do
					for z = (low.Z - wide) // GRID, (high.Z + wide) // GRID do
						local key = x * 1e5 + z
						cells[key] = cells[key] or {}
						table.insert(cells[key], { person = person, at = person.at, ahead = ahead })
					end
				end
			end
		end
		-- Who stands there, and else what it costs to go so close to somebody.
		function map.at(feet: Vector3, top: number): (any, number)
			local who, cost = nil, 0
			for _, entry in cells[gridKey(feet.X, feet.Z)] or {} do
				local person, at = entry.person, entry.at
				if feet.Y > at.Y + person.high or feet.Y + top < at.Y + person.low then
					continue
				end
				local gap = math.min(((feet - at) * FLAT).Magnitude, ((feet - entry.ahead) * FLAT).Magnitude) - person.reach
				if gap < 0 then
					who = person
				elseif gap < MANNERS then
					cost = math.max(cost, BESIDE_COST * (1 - gap / MANNERS))
				end
			end
			return who, cost
		end
		-- Whose head a jump goes over there.
		function map.under(feet: Vector3)
			for _, entry in cells[gridKey(feet.X, feet.Z)] or {} do
				local person, at = entry.person, entry.at
				if ((feet - at) * FLAT).Magnitude < person.reach and feet.Y > at.Y + person.low - 3 and feet.Y < at.Y + person.high + 9 then
					return person
				end
			end
			return nil
		end
		return map
	end

	-- The first one in the way along `points`, which begin at the feet, and how
	-- far it is until the two would touch.
	function crowd.ahead(points: { Vector3 }, top: number): (any, number)
		local first, least = nil, math.huge
		for _, person in order do
			if not person.isNear or not counts(person) or person.isTarget then
				continue
			end
			local along = 0
			for index = 1, #points - 1 do
				local from, way = points[index], (points[index + 1] - points[index]) * FLAT
				local length = way.Magnitude
				if along >= least then
					break
				elseif length > 0.01 and from.Y < person.at.Y + person.high and from.Y + top > person.at.Y + person.low then
					local off = (person.at - from) * FLAT
					local beside = off:Dot(way.Unit)
					local aside = (off - way.Unit * beside).Magnitude
					if aside < person.reach then
						local contact = beside - math.sqrt(person.reach * person.reach - aside * aside)
						local behind = beside < 0 and index == 1
						if contact < length and not behind and along + math.max(contact, 0) < least and beside + person.reach > 0 then
							first, least = person, along + math.max(contact, 0)
						end
					end
				end
				along += length
			end
		end
		return first, least
	end

	-- Whether somebody comes so close that who stands there is pushed.
	function crowd.comes(person, feet: Vector3): boolean
		local way = (feet - person.at) * FLAT
		return way.Magnitude < person.reach + 2.5 and person.velocity:Dot(way) > 0.5 * way.Magnitude
	end

	-- What `through` names lets this character pass, on this client alone, as
	-- long as it is near.
	function crowd.pass()
		if #through == 0 then
			return
		end
		local near = OverlapParams.new()
		near.RespectCanCollide = true
		near.FilterDescendantsInstances = { model }
		local own = {}
		for _, part in model:GetChildren() do
			if part:IsA("BasePart") and part.CanCollide then
				table.insert(own, part)
			end
		end
		for _, part in workspace:GetPartBoundsInRadius(root.Position, PASS_REACH, near) do
			local body = part:FindFirstAncestorWhichIsA("Model")
			local isBody = body ~= nil and body:FindFirstChildOfClass("Humanoid") ~= nil
			local named = isThrough(part) and (isBody or not table.find(through, "characters"))
			if not named and not (isBody and table.find(through, "characters")) then
				continue
			end
			passes[part] = passes[part] or {}
			for _, limb in own do
				if passes[part][limb] == nil then
					local pass = Instance.new("NoCollisionConstraint")
					pass.Name, pass.Part0, pass.Part1 = "ReniumPass", limb, part
					pass.Archivable = false
					pass.Parent = limb
					passes[part][limb] = pass
				end
			end
		end
	end

	-- Who still stands in somebody keeps passing until the two are apart.
	function crowd.stop()
		joining:Disconnect()
		if next(passes) == nil then
			return
		end
		task.spawn(function()
			local deadline = os.clock() + 20
			while next(passes) and os.clock() < deadline and root:IsDescendantOf(workspace) do
				for part, held in passes do
					if not part:IsDescendantOf(workspace) or (part.Position - root.Position).Magnitude > part.Size.Magnitude / 2 + 3 then
						for _, pass in held do
							pass:Destroy()
						end
						passes[part] = nil
					end
				end
				task.wait(0.2)
			end
			for _, held in passes do
				for _, pass in held do
					pass:Destroy()
				end
			end
		end)
	end

	crowd.look()
	return crowd
end

return BridgeCrowd
