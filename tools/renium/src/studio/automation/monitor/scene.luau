-- What the camera sees, by what drawing it takes. Models and looks are hidden on
-- this client, halves of them first: the draw calls and triangles that a picture
-- lacks then lead to the ones that matter. These and every kind of effect are
-- then hidden one by one, again and again, while a recording runs, in which a
-- label names what each frame is without. Nothing of it replicates.
local Lighting = game:GetService("Lighting")
local Stats = game:GetService("Stats")
local RunService = game:GetService("RunService")
local SETTLE, FRAMES, TURNS, SMALL, LARGE = 4, 5, 4, 0.02, 0.25
local SEARCH_SECONDS, LONGEST = 15, 110
local EFFECTS = { ParticleEmitter = "particles", Fire = "particles", Smoke = "particles", Sparkles = "particles",
	Beam = "beams and trails", Trail = "beams and trails", PointLight = "lights", SpotLight = "lights",
	SurfaceLight = "lights", BillboardGui = "guis in the world", SurfaceGui = "guis in the world",
	Highlight = "highlights", ScreenGui = "guis on the screen", Clouds = "clouds" }

local camera = workspace.CurrentCamera
local started, still, moved = os.clock(), camera.CFrame.Position, 0
local before = {}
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

local function read()
	wait(SETTLE)
	return { Stats.SceneDrawcallCount + Stats.UI2DDrawcallCount + Stats.UI3DDrawcallCount,
		Stats.SceneTriangleCount + Stats.UI2DTriangleCount + Stats.UI3DTriangleCount }
end

local function hide(groups)
	for _, group in ipairs(groups) do
		for _, thing in group.things do
			before[thing] = thing[1][thing[2]]
			thing[1][thing[2]] = thing[3]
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

local whole, baseline, reads = nil, nil, 0

local function lacking()
	local cost = read()
	for index, value in cost do
		cost[index] = math.max(baseline[index] - value, 0)
	end
	return cost
end

local function costOf(groups)
	if reads % 8 == 0 then
		baseline = read()
		whole = whole or baseline
	end
	reads += 1
	hide(groups)
	local cost = lacking()
	show()
	return cost
end

local function shareOf(cost)
	return math.max(cost[1] / math.max(whole[1], 1), cost[2] / math.max(whole[2], 1))
end

local function find(groups, found, cost)
	if #groups == 0 then
		return
	end
	cost = cost or costOf(groups)
	if shareOf(cost) < SMALL or os.clock() - started > SEARCH_SECONDS then
		found.small += #groups
		for index, value in cost do
			found.rest[index] += value
		end
	elseif #groups == 1 then
		groups[1].cost = cost
		table.insert(found.groups, groups[1])
	else
		local middle = #groups // 2
		local first = table.move(groups, 1, middle, 1, {})
		local firstCost, rest = costOf(first), {}
		for index, value in cost do
			rest[index] = math.max(value - firstCost[index], 0)
		end
		find(first, found, firstCost)
		find(table.move(groups, middle + 1, #groups, 1, {}), found, rest)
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
		elseif (EFFECTS[instance.ClassName] or instance:IsA("PostEffect")) and instance.Enabled then
			each(instance, { instance, "Enabled", false })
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
	if own and #groups < 2 then
		table.insert(models.groups, own)
		return
	end
	find(groups, found)
	models.small += found.small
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

local function takeTurns(groups)
	local begun, turn = os.clock(), 0
	repeat
		turn += 1
		baseline = read()
		label(0)
		for index = 1, #groups do
			-- Backwards every second turn, so what grows meanwhile evens out.
			local view = if turn % 2 == 0 then #groups + 1 - index else index
			hide({ groups[view] })
			groups[view].cost, groups[view].view = lacking(), view
			label(view)
			show()
		end
		-- No time counts in a window whose frames Studio leaves out: one turn has the draw calls.
	until drawn < beats * 0.75 or turn >= TURNS and os.clock() - begun >= SECONDS
end

local function counted(cost)
	return `{cost[1]} draw calls, {cost[2]} triangles`
end

local function listed(found)
	byShare(found.groups)
	local lines = {}
	for index, group in found.groups do
		if index <= TOP then
			lines[index] = { name = group.name, view = (group.same or group).view, cost = `{counted(group.cost)} ({#group.things} things)` }
		end
	end
	if found.small > 0 then
		table.insert(lines, { name = `{found.small} smaller ones together`, cost = counted(found.rest) })
	end
	return lines
end

local function measure()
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
	for _, root in { workspace, game:GetService("Players").LocalPlayer.PlayerGui } do
		split(root)
		visit(root, sort)
	end
	visit(Lighting, sort)
	if Lighting.GlobalShadows then
		put(byKind, "shadows", { Lighting, "GlobalShadows", false })
	end
	find(byLook, looks)
	table.move(byKind, 1, #byKind, 1, kinds.groups)
	-- One model can be all there is of a look: the same things are timed once.
	local timed, others, known = table.clone(kinds.groups), {}, {}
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
	takeTurns(table.move(others, 1, math.min(#others, TOP // 2 + 1), #timed + 1, timed))
	reads = 0
	local rest = costOf({ everything })
	return {
		view = `{counted(whole)}; of these terrain, sky and Studio itself {math.max(whole[1] - rest[1], 0)} draw calls and {math.max(whole[2] - rest[2], 0)} triangles`,
		models = listed(models),
		looks = listed(looks),
		kinds = listed(kinds),
		moved = if moved > 0.1 then `The camera moved {math.round(moved * 10) / 10} studs meanwhile, so the frames do not show one view; let the game hold it still` else nil,
	}
end

local cameraType = camera.CameraType
camera.CameraType = Enum.CameraType.Scriptable
local ok, result = pcall(measure)
beat:Disconnect()
show()
camera.CameraType = cameraType
assert(ok, result)
return result
