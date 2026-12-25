-- What the camera sees, by what drawing it takes. Models and looks are hidden on
-- this client, halves of them first: the draw calls and triangles that a picture
-- lacks then lead to the ones that matter. These and every kind of effect are
-- then hidden one by one, again and again, while a recording runs, in which a
-- label names what each frame is without. Nothing of it replicates.
local Lighting = game:GetService("Lighting")
local Stats = game:GetService("Stats")
local RunService = game:GetService("RunService")
local SETTLE, FRAMES, TURNS, SMALL, LARGE = 4, 5, 4, 0.02, 0.25
-- Without a graphics card nothing is timed, and a frame can take a second.
local SHADED, LOTS, SEARCH_SECONDS, LONGEST = 8, 16, 15, 110
if not TIMED then
	SHADED, LOTS, SEARCH_SECONDS = 4, 4, 60
end
-- What these made stays in view after they are off: until Clear, or for so many
-- seconds where there is none.
local LASTING, LONGEST_FILL = { ParticleEmitter = 0, Trail = 0, Sparkles = 2.5, Fire = 4, Smoke = 6 }, 5
local EFFECTS = { ParticleEmitter = "particles", Fire = "particles", Smoke = "particles", Sparkles = "particles",
	Beam = "beams and trails", Trail = "beams and trails", PointLight = "lights", SpotLight = "lights",
	SurfaceLight = "lights", BillboardGui = "guis in the world", SurfaceGui = "guis in the world",
	Highlight = "highlights", ScreenGui = "guis on the screen", Clouds = "clouds" }

local camera = workspace.CurrentCamera
local started, still, moved = os.clock(), camera.CFrame.Position, 0
local before = {}
-- Lasting effects are off while the rest is looked at, each with its own cost.
local off, fill = {}, 0
local drawn, beats = 0, 0
local beat = RunService.Heartbeat:Connect(function()
	beats += 1
end)

local function wait(frames)
	for _ = 1, frames do
		RunService.PreRender:Wait()
	end
	drawn += frames
	if os.clock() - started > LONGEST then
		error(`this view takes more than {LONGEST} s to go through at its frame rate; look at less of it`, 0)
	end
	moved = math.max(moved, (camera.CFrame.Position - still).Magnitude)
end

local function waitFor(seconds)
	local from = os.clock()
	while os.clock() - from < seconds do
		wait(1)
	end
end

local function count()
	wait(1)
	return { Stats.SceneDrawcallCount + Stats.UI2DDrawcallCount + Stats.UI3DDrawcallCount,
		Stats.SceneTriangleCount + Stats.UI2DTriangleCount + Stats.UI3DTriangleCount }
end

-- A change is drawn in the second or third frame, and Studio takes more calls at
-- first for many parts that changed: a count is right once it stands still.
local function read()
	wait(1)
	local last, now = nil, count()
	for _ = 1, 8 do
		last, now = now, count()
		if math.abs(now[1] - last[1]) <= now[1] * 0.02 + 1 and math.abs(now[2] - last[2]) <= now[2] * 0.02 then
			break
		end
	end
	return now
end

-- Each frame draws the shadows of only some lights anew.
local function shadows()
	local counts = { 0, 0 }
	wait(SETTLE)
	for _ = 1, SHADED do
		wait(1)
		counts[1] += Stats.ShadowsDrawcallCount / SHADED
		counts[2] += Stats.ShadowsTriangleCount / SHADED
	end
	return counts
end

local function putOut(effect)
	effect.Enabled = false
	if LASTING[effect.ClassName] == 0 then
		effect:Clear()
	end
end

local function hide(groups)
	for _, group in ipairs(groups) do
		for _, thing in group.things do
			if off[thing[1]] then
				putOut(thing[1])
			else
				before[thing] = thing[1][thing[2]]
				thing[1][thing[2]] = thing[3]
			end
		end
	end
end

-- What the game sets while a thing is hidden stays.
local function show()
	for thing, value in before do
		if thing[1][thing[2]] == thing[3] then
			thing[1][thing[2]] = value
		end
	end
	table.clear(before)
end

local function relight(slowToo)
	for effect in off do
		if slowToo or LASTING[effect.ClassName] == 0 then
			effect.Enabled = true
		end
	end
end

local whole, baseline, reads = nil, nil, 0
local searchUntil = 0

local function less(from, now)
	return { math.max(from[1] - now[1], 0), math.max(from[2] - now[2], 0) }
end

local function costOf(groups)
	if reads % 8 == 0 then
		baseline = read()
	end
	reads += 1
	hide(groups)
	local cost = less(baseline, read())
	show()
	for _, group in ipairs(groups) do
		for _, thing in group.things do
			local own = off[thing[1]]
			if own then
				cost[1] += own[1]
				cost[2] += own[2]
			end
		end
	end
	return cost
end

local function shareOf(cost)
	return math.max(cost[1] / math.max(whole[1], 1), cost[2] / math.max(whole[2], 1))
end

local function find(groups, found, cost, guessed)
	if #groups == 0 then
		return
	end
	cost = cost or costOf(groups)
	local small = shareOf(cost) < SMALL
	if small or os.clock() > searchUntil then
		found.small += #groups
		found.late = found.late or not small
		for index, value in cost do
			found.rest[index] += value
		end
	elseif #groups == 1 then
		groups[1].cost = if guessed then costOf(groups) else cost
		table.insert(found.groups, groups[1])
	else
		local middle = #groups // 2
		local first = table.move(groups, 1, middle, 1, {})
		local firstCost = costOf(first)
		find(first, found, firstCost)
		find(table.move(groups, middle + 1, #groups, 1, {}), found, less(cost, firstCost), true)
	end
end

local function put(groups, name, thing, source)
	local group = groups[name]
	if not group then
		group = { name = name, things = {}, source = source }
		groups[name] = group
		groups[#groups + 1] = group
	end
	group.things[#group.things + 1] = thing
end

local function visit(root, each)
	local all = root:QueryDescendants("Instance")
	all[#all + 1] = root
	for _, instance in all do
		if instance:IsA("BasePart") and not instance:IsA("Terrain") then
			if instance.Transparency < 1 and instance.LocalTransparencyModifier < 1 then
				each(instance, { instance, "LocalTransparencyModifier", 1 })
			end
		elseif (EFFECTS[instance.ClassName] or instance:IsA("PostEffect")) and (instance.Enabled or off[instance]) then
			each(instance, { instance, "Enabled", false })
		end
	end
end

-- Puts the lasting effects out in small lots, which counts what each one costs.
-- Those that take seconds to go share the cost of their kind.
local function putOutLasting()
	local classes = {}
	visit(workspace, function(effect)
		if LASTING[effect.ClassName] then
			put(classes, effect.ClassName, effect)
		end
	end)
	for _, class in ipairs(classes) do
		local size = math.ceil(#class.things / if LASTING[class.name] == 0 then LOTS else 1)
		for first = 1, #class.things, size do
			local lot, cost = table.move(class.things, first, math.min(first + size - 1, #class.things), 1, {}), nil
			for _, effect in lot do
				off[effect] = { 0, 0 }
				putOut(effect)
				if LASTING[class.name] == 0 then
					fill = math.clamp(if class.name == "Trail" then effect.Lifetime else effect.Lifetime.Max, fill, LONGEST_FILL)
				end
			end
			waitFor(LASTING[class.name])
			local now = read()
			cost, baseline = less(baseline, now), now
			for _, effect in lot do
				off[effect] = { cost[1] / #lot, cost[2] / #lot }
			end
		end
	end
end

local function look(part)
	local surface = part:FindFirstChildOfClass("SurfaceAppearance")
	local mesh = if part:IsA("MeshPart") then part.MeshId elseif part:IsA("Part") then part.Shape.Name else part.ClassName
	local texture = if surface then surface.ColorMapContent.Uri or "" elseif part:IsA("MeshPart") then part.TextureID else ""
	return `{mesh} {part.Material.Name}{if texture == "" then "" else " " .. texture}`
end

local function results()
	return { groups = {}, small = 0, rest = { 0, 0 } }
end

-- A model that takes much of the frame says little: its children take its place,
-- unless they all have one name.
local models = results()
local function split(root, own)
	local groups, found = {}, results()
	for _, child in root:GetChildren() do
		visit(child, function(_, thing)
			put(groups, child:GetFullName(), thing, child)
		end)
	end
	if own and (#groups < 2 or os.clock() > searchUntil) then
		table.insert(models.groups, own)
		return
	end
	find(groups, found)
	models.small += found.small
	models.late = models.late or found.late
	for index, value in found.rest do
		models.rest[index] += value
	end
	for _, group in found.groups do
		if shareOf(group.cost) > LARGE and not group.source:FindFirstChildOfClass("Humanoid") then
			split(group.source, group)
		else
			table.insert(models.groups, group)
		end
	end
end

local function byShare(groups)
	table.sort(groups, function(a, b)
		return shareOf(a.cost) > shareOf(b.cost)
	end)
end

local function label(view)
	for _ = 1, FRAMES do
		wait(1)
		debug.profilebegin(`renium:{view}`)
		debug.profileend()
	end
end

-- Particles and trails take their lifetime to come back. So the kinds with such
-- effects have one turn and the others the next, each after a look at what is left.
local function takeTurns(kinds, others)
	local steady, lasting, views = {}, { {}, {} }, 0
	for side, groups in { kinds, others } do
		for _, group in groups do
			views += 1
			group.view = views
			local turns = steady
			for _, thing in group.things do
				turns = if off[thing[1]] then lasting[side] else turns
			end
			table.insert(turns, group)
		end
	end
	local function without(group)
		hide({ group })
		wait(SETTLE)
		label(group.view)
		show()
	end
	local begun, turn = os.clock(), 0
	-- No time counts in a window whose frames Studio leaves out.
	while TIMED and drawn >= beats * 0.75 and (turn < TURNS or os.clock() - begun < SECONDS) do
		turn += 1
		relight(false)
		waitFor(fill)
		wait(SETTLE)
		label(0)
		for index = 1, #steady do
			-- Backwards every second turn, so what grows meanwhile evens out.
			without(steady[if turn % 2 == 0 then #steady + 1 - index else index])
		end
		for _, group in lasting[turn % 2 + 1] do
			wait(SETTLE)
			label(0)
			without(group)
		end
	end
end

local function counted(cost)
	return `{math.round(cost[1])} draw calls, {math.round(cost[2])} triangles`
end

local function listed(found)
	byShare(found.groups)
	local lines = {}
	for index, group in found.groups do
		if index <= TOP then
			local untimed = ""
			for _, thing in group.things do
				untimed = if TIMED and (LASTING[thing[1].ClassName] or 0) > 0 then "; Fire, Smoke and Sparkles are not timed" else untimed
			end
			lines[index] = { name = group.name, view = (group.same or group).view, cost = `{counted(group.cost)} ({#group.things} things{untimed})` }
		end
	end
	if found.small > 0 then
		local which = if found.late then "more, for which the time was too short," else "smaller ones"
		table.insert(lines, { name = `{found.small} {which} together`, cost = counted(found.rest) })
	end
	return lines
end

local function measure()
	whole = read()
	baseline = whole
	local shaded = shadows()
	local everything, kinds, looks = { things = {} }, results(), results()
	local byKind, byLook = {}, {}
	local function sort(instance, thing)
		table.insert(everything.things, thing)
		if instance:IsA("PostEffect") then
			put(byKind, instance:GetFullName(), thing)
		elseif not instance:IsA("BasePart") then
			put(byKind, EFFECTS[instance.ClassName], thing)
		else
			put(byLook, look(instance), thing)
			if instance.Transparency > 0 then
				put(byKind, "transparent parts", thing)
			end
		end
	end
	local roots = { workspace, game:GetService("Players").LocalPlayer.PlayerGui }
	for _, root in roots do
		visit(root, sort)
	end
	visit(Lighting, sort)
	if Lighting.GlobalShadows then
		put(byKind, "shadows", { Lighting, "GlobalShadows", false })
	end
	for _, group in ipairs(byKind) do
		if group.name == "lights" or group.name == "shadows" then
			hide({ group })
			group.cost = less(shaded, shadows())
			show()
		end
	end
	-- No count below has shadows in it, and without them a frame is drawn sooner.
	if not TIMED then
		Lighting.GlobalShadows = false
		for _, light in if byKind.lights then byKind.lights.things else {} do
			off[light[1]] = { 0, 0 }
			putOut(light[1])
		end
	end
	putOutLasting()
	for index, group in ipairs(byKind) do
		group.cost = group.cost or costOf({ group })
		kinds.groups[index] = group
	end
	local left = started + SEARCH_SECONDS - os.clock()
	searchUntil = os.clock() + left / 2
	for _, root in roots do
		split(root)
	end
	searchUntil = started + SEARCH_SECONDS
	find(byLook, looks)
	-- One model can be all there is of a look: the same things are timed once.
	local others, known = {}, {}
	for _, found in { kinds, models, looks } do
		for _, group in found.groups do
			local first = group.things[1][1]
			if known[first] and #known[first].things == #group.things then
				group.same = known[first]
			else
				known[first] = group
				if found ~= kinds then
					table.insert(others, group)
				end
			end
		end
	end
	byShare(others)
	reads = 0
	local rest = costOf({ everything })
	takeTurns(kinds.groups, table.move(others, 1, math.min(#others, TOP // 2 + 1), 1, {}))
	return {
		view = `{counted(whole)}; of these terrain, sky and Studio itself {counted(less(whole, rest))}. Shadows take {counted(shaded)} more`,
		models = listed(models),
		looks = listed(looks),
		kinds = listed(kinds),
		moved = if moved > 0.1 then `The camera moved {math.round(moved * 10) / 10} studs meanwhile, so the frames do not show one view; let the game hold it still` else nil,
	}
end

local cameraType, sun = camera.CameraType, Lighting.GlobalShadows
camera.CameraType = Enum.CameraType.Scriptable
local ok, result = pcall(measure)
beat:Disconnect()
show()
relight(true)
Lighting.GlobalShadows = sun
camera.CameraType = cameraType
assert(ok, result)
return result
