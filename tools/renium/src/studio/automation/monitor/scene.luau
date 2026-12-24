-- What the camera sees, by what drawing it takes: groups of parts, effects and
-- guis are hidden for a few frames on this client, and what a frame lacks then
-- is their cost. Halves are hidden first, so what costs nothing goes quickly.
-- Nothing of it replicates.
local Stats = game:GetService("Stats")
local RunService = game:GetService("RunService")
local SETTLE, SMALL, LARGE = 3, 0.01, 0.25
local EFFECTS = { ParticleEmitter = "particles", Fire = "particles", Smoke = "particles", Sparkles = "particles",
	Beam = "beams and trails", Trail = "beams and trails", PointLight = "lights", SpotLight = "lights",
	SurfaceLight = "lights", BillboardGui = "guis in the world", SurfaceGui = "guis in the world",
	Highlight = "highlights", ScreenGui = "guis on the screen" }

local function read()
	for _ = 0, SETTLE do
		RunService.Heartbeat:Wait()
	end
	return { Stats.SceneDrawcallCount + Stats.UI2DDrawcallCount + Stats.UI3DDrawcallCount,
		Stats.SceneTriangleCount + Stats.UI2DTriangleCount + Stats.UI3DTriangleCount,
		Stats.ShadowsDrawcallCount, Stats.ShadowsTriangleCount }
end

local whole = read()
local baseline, reads = whole, 0

local function shareOf(cost)
	return math.max((cost[1] + cost[3]) / math.max(whole[1] + whole[3], 1), (cost[2] + cost[4]) / math.max(whole[2] + whole[4], 1))
end

-- What the game sets while a thing is hidden stays.
local function costOf(groups)
	reads += 1
	if reads % 8 == 0 then
		baseline = read()
	end
	local before = {}
	for _, group in ipairs(groups) do
		for _, thing in group.things do
			local instance, property, hidden = thing[1], thing[2], thing[3]
			before[thing] = instance[property]
			instance[property] = hidden
		end
	end
	local ok, result = pcall(read)
	for thing, value in before do
		if thing[1][thing[2]] == thing[3] then
			thing[1][thing[2]] = value
		end
	end
	assert(ok, result)
	local cost = {}
	for index, value in result do
		cost[index] = math.max(baseline[index] - value, 0)
	end
	return cost
end

local function find(groups, cost, found)
	cost = cost or costOf(groups)
	if #groups == 0 or shareOf(cost) < SMALL then
		return
	elseif #groups == 1 then
		groups[1].cost, groups[1].share = cost, shareOf(cost)
		found[#found + 1] = groups[1]
		return
	end
	local middle = #groups // 2
	local first = table.move(groups, 1, middle, 1, {})
	local firstCost, rest = costOf(first), {}
	for index, value in cost do
		rest[index] = math.max(value - firstCost[index], 0)
	end
	find(first, firstCost, found)
	find(table.move(groups, middle + 1, #groups, 1, {}), rest, found)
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
		elseif EFFECTS[instance.ClassName] and instance.Enabled then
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

local function listed(found)
	table.sort(found, function(a, b)
		return a.share > b.share
	end)
	local lines = {}
	for index = 1, math.min(#found, TOP) do
		local group = found[index]
		local draws, triangles, shadowDraws, shadowTriangles = table.unpack(group.cost)
		lines[index] = `{group.name}: {draws} draw calls, {triangles} triangles`
			.. (if shadowTriangles > 0 then `, in shadows {shadowDraws} and {shadowTriangles}` else "") .. ` ({#group.things} things)`
	end
	return lines
end

local looks, kinds, materials, everything = {}, {}, {}, {}
local function sort(instance, thing)
	put(everything, "", thing)
	if not instance:IsA("BasePart") then
		put(kinds, EFFECTS[instance.ClassName], thing)
		return
	end
	put(looks, look(instance), thing)
	put(materials, instance.Material.Name, thing)
	if instance.Transparency > 0 then
		put(kinds, "transparent parts", thing)
	end
	if instance.CastShadow then
		put(kinds, "shadows", { instance, "CastShadow", false })
	end
end

-- A model that takes much of the frame says little: its children take its place.
local models = {}
local function split(root)
	local groups, found = {}, {}
	for _, child in root:GetChildren() do
		visit(child, function(_, thing)
			put(groups, child:GetFullName(), thing, child)
		end)
	end
	find(groups, nil, found)
	for _, group in found do
		if group.share > LARGE and #group.source:GetChildren() > 1 and not group.source:FindFirstChildOfClass("Humanoid") then
			split(group.source)
		else
			models[#models + 1] = group
		end
	end
end

local started = os.clock()
local gui = game:GetService("Players").LocalPlayer:FindFirstChildOfClass("PlayerGui")
for _, root in { workspace, gui } do
	split(root)
	visit(root, sort)
end
local result = { models = listed(models) }
for name, groups in { looks = looks, materials = materials, kinds = kinds } do
	local found = {}
	find(groups, nil, found)
	result[name] = listed(found)
end
local all = costOf(everything)
result.view = `{whole[1]} draw calls, {whole[2]} triangles, in shadows {whole[3]} and {whole[4]}; terrain, sky and Studio itself {math.max(whole[1] - all[1], 0)} and {math.max(whole[2] - all[2], 0)}`
result.seconds = math.round((os.clock() - started) * 10) / 10
return result
