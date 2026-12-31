
-- Which changes make lamps draw their shadows again in the time after SINCE ran,
-- or after the event that it returned. Nothing is hidden and the view stays the
-- game's: every frame tells what changed, and by that which sides were due.
local LONGEST_WAIT = 60
-- The sun draws anew what throws a shadow into this much of the view. That counts
-- like all sides of a lamp.
local SUNLIT, SUN = 650, 6
local OWN = { "Range", "Brightness", "Color" }

local function isInView(point, radius, far)
	local at, size = camera.CFrame:PointToObjectSpace(point), camera.ViewportSize
	local up = math.tan(math.rad(camera.FieldOfView) / 2)
	for value, slope in { [math.abs(at.X)] = up * size.X / size.Y, [math.abs(at.Y)] = up } do
		if value + at.Z * slope > radius * math.sqrt(1 + slope * slope) then
			return false
		end
	end
	return at.Z < radius and -at.Z - radius < far
end
local function isShadowInView(box)
	local middle, radius, sun = (box[1] + box[2]) / 2, (box[2] - box[1]).Magnitude / 2, Lighting:GetSunDirection()
	for along = 0, SUNLIT, 32 do
		if isInView(middle - sun * along, radius + 16, SUNLIT) then
			return true
		end
	end
	return false
end

function scene.moment(seconds, step)
	local lamps, homes, keys, ids, names, changes = {}, {}, {}, {}, {}, {}
	local fresh, meshes = {}, {}
	local function idOf(instance)
		local id = keys[instance]
		if not id then
			local thing = around(instance)
			local name = if thing then keyOf(thing) else instance:GetFullName()
			id = ids[name] or #names + 1
			ids[name], keys[instance], names[id] = id, id, name
			changes[id] = changes[id] or {}
		end
		return id
	end
	local function wake(group, id)
		fresh[group] = fresh[group] or {}
		fresh[group][id] = true
	end
	for _, light in workspace:QueryDescendants("Light") do
		lamps[light] = {}
	end
	local poll, stop = watch(function(instance, what)
		if instance:IsA("Light") then
			lamps[instance] = if what == "gone" then nil else lamps[instance] or {}
			return
		elseif not REDRAWS[what] then
			return
		end
		local groups = {}
		if what == "animation" then
			local figure = figureOf(instance)
			if figure then
				groups[1] = figure
			elseif not meshes[instance] then
				meshes[instance] = {}
				for _, mesh in instance.Parent.Parent:QueryDescendants("MeshPart") do
					if mesh:FindFirstChildWhichIsA("Bone", true) then
						table.insert(meshes[instance], mesh)
					end
				end
			end
			groups = meshes[instance] or groups
		else
			local part = if instance:IsA("BasePart") then instance else instance:FindFirstAncestorWhichIsA("BasePart")
			if not part or part:IsA("Terrain") or not part:IsDescendantOf(workspace) then
				return
			end
			local before = homes[part]
			homes[part] = groupOf(part)
			groups = { homes[part], if before ~= homes[part] then before else nil }
		end
		if #groups > 0 then
			local id = idOf(instance)
			changes[id][what] = (changes[id][what] or 0) + 1
			for _, group in groups do
				wake(group, id)
			end
		end
	end)
	findBlocks()
	for _, part in workspace:QueryDescendants("BasePart") do
		homes[part] = if part:IsA("Terrain") then nil else groupOf(part)
	end

	-- Adds which sides are due in this frame, and by which changes.
	local function count(into)
		local function due(causes, sides)
			local list = {}
			for id in causes do
				list[#list + 1] = id
			end
			table.sort(list)
			local set = table.concat(list, " ")
			into.sets[set] = (into.sets[set] or 0) + sides
		end
		local near = {}
		for group, causes in fresh do
			local ok, box = pcall(boxAround, group)
			if ok and box then
				near[#near + 1] = { box, causes }
			end
		end
		for light, last in lamps do
			local place = placeOf(light)
			if not place or not isInView(place.Position, light.Range, math.huge) then
				continue
			end
			local all = if light:IsA("PointLight") then 6 else 1
			into.sides += all
			local isOwn, bySide = last.place ~= nil and last.place ~= place, {}
			last.place = place
			for _, property in OWN do
				isOwn = isOwn or last[property] ~= nil and last[property] ~= light[property]
				last[property] = light[property]
			end
			for _, one in near do
				for _, side in sidesTo(light, place, one[1]) do
					bySide[side] = bySide[side] or {}
					for id in one[2] do
						bySide[side][id] = true
					end
				end
			end
			if isOwn then
				local id = idOf(light)
				changes[id].itself = (changes[id].itself or 0) + 1
				for side = 1, all do
					bySide[side] = bySide[side] or {}
					bySide[side][id] = true
				end
			end
			for _, causes in bySide do
				due(causes, 1)
			end
		end
		if Lighting.GlobalShadows then
			local causes = {}
			into.sides += SUN
			for _, one in near do
				if isShadowInView(one[1]) then
					for id in one[2] do
						causes[id] = true
					end
				end
			end
			if next(causes) then
				due(causes, SUN)
			end
		end
		table.clear(fresh)
	end

	local steps, lasted = {}, 0
	local ok, problem = pcall(function()
		local came = false
		local event = SINCE()
		if typeof(event) == "RBXScriptSignal" then
			event:Once(function()
				came = true
			end)
			local asked = os.clock()
			while not came do
				frame()
				poll()
				count({ sides = 0, sets = {} })
				assert(os.clock() - asked < LONGEST_WAIT, `The event that --since returned did not fire within {LONGEST_WAIT} s`)
			end
		end
		for _, counts in changes do
			table.clear(counts)
		end
		local started = os.clock()
		repeat
			frame()
			poll()
			lasted = os.clock() - started
			local at = lasted // step + 1
			local now = steps[at] or { frames = 0, shadows = 0, sides = 0, sets = {} }
			steps[at] = now
			now.frames += 1
			now.shadows += Stats.ShadowsDrawcallCount
			count(now)
		until lasted >= seconds
	end)
	stop()
	assert(ok, problem)
	local told = {}
	for at = 1, math.ceil(seconds / step) do
		local now = steps[at]
		if now then
			local sets = {}
			for set, sides in now.sets do
				local causes = {}
				for id in string.gmatch(set, "%d+") do
					causes[#causes + 1] = tonumber(id) - 1
				end
				sets[#sets + 1] = { causes, sides / now.frames }
			end
			told[#told + 1] = { from = (at - 1) * step, shadows = now.shadows / now.frames, sides = now.sides / now.frames, sets = sets }
		end
	end
	for id, name in names do
		names[id] = { name, often(changes[id], lasted) }
	end
	return { steps = told, names = names }
end
