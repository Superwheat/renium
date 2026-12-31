-- What each thing on this client takes of a frame, by what the frames are
-- shorter without it. One thing after the other is hidden for some frames, which
-- are compared with those right before and after, when all is there: so no
-- recording is needed, whose own work would count. Between two answers all is as
-- the game has it, and nothing of it replicates.
local Lighting = game:GetService("Lighting")
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")
local Stats = game:GetService("Stats")
-- A change is drawn in the second or third frame, and the engine puts parts that
-- changed together again: of many it does so many a frame.
local SETTLE, SETTLED_A_FRAME, FRAMES, SHORT, ALONE = 4, 500, 8, 1, 40
-- So many are compared with the same frames before and after them.
local TOGETHER = 8
-- How long the lamps are looked at to see whether they rest.
local RESTED = 15
-- So many lots of what fades are counted, and so long is waited until it is back.
local LOTS, LONGEST_FILL = 16, 5
-- Without a graphics card nothing is timed, and a frame can take a second. What
-- is drawn is the same in each frame.
if not TIMED then
	SETTLE, FRAMES, SHORT, ALONE, RESTED, LOTS = 2, 1, 1, 4, 4, 4
end
-- What hides a thing at once and brings it back at once. Particles that are only
-- faded or switched off are drawn on, and those of the old effects can only be
-- switched off, so they are waited for.
local EVERYTHING = "BasePart, Decal, ParticleEmitter, Beam, Trail, Fire, Smoke, Sparkles, Light, LayerCollector, Highlight, Clouds, PostEffect"
local FADED = { ParticleEmitter = "Size", Trail = "WidthScale" }
local SLOW, FADES = { Fire = true, Smoke = true, Sparkles = true }, 150
local KINDS = { Decal = "decals and textures", Texture = "decals and textures", ParticleEmitter = "particles", Fire = "particles",
	Smoke = "particles", Sparkles = "particles", Beam = "beams and trails", Trail = "beams and trails", PointLight = "lights",
	SpotLight = "lights", SurfaceLight = "lights", BillboardGui = "guis in the world", SurfaceGui = "guis in the world",
	Highlight = "highlights", ScreenGui = "guis on the screen", Clouds = "clouds" }

-- Everything that can be measured, by its number.
local nodes = {}
local hidden = {}
local camera, moved = workspace.CurrentCamera, 0
local view = camera.CFrame

-- When the scripts of a frame begin, and what its simulation and scripts took.
-- Between them the frame waits for the display.
local began, stepped, worked = 0, 0, 0
-- On a Mac a frame waits for the display while it is drawn, which would count.
-- This asks Renium's helper in Studio to leave that out for the next second.
local FREES_DISPLAY = 5e15 + 8e12 + 1e6
local function frame()
	local _ = os.date("!*t", FREES_DISPLAY)
	RunService.PreRender:Wait()
	stepped = os.clock() - began
	moved = math.max(moved, (camera.CFrame.Position - view.Position).Magnitude)
end
local function frames(count)
	for _ = 1, count do
		frame()
	end
end

local COUNTERS = { "SceneDrawcallCount", "UI2DDrawcallCount", "UI3DDrawcallCount", "SceneTriangleCount", "UI2DTriangleCount", "UI3DTriangleCount", "ShadowsDrawcallCount" }
local function middle(values)
	table.sort(values)
	return (values[(#values + 1) // 2] + values[#values // 2 + 1]) / 2
end
-- What a frame takes and draws now.
local function look(count)
	local cpu, gpu, draws, triangles, shadows = {}, {}, {}, {}, 0
	for index = 1, count do
		frame()
		cpu[index], gpu[index] = (Stats.RenderCPUFrameTime + stepped + worked) * 1000, Stats.RenderGPUFrameTime * 1000
		draws[index] = Stats.SceneDrawcallCount + Stats.UI2DDrawcallCount + Stats.UI3DDrawcallCount
		triangles[index] = Stats.SceneTriangleCount + Stats.UI2DTriangleCount + Stats.UI3DTriangleCount
		-- Each frame draws the shadows of only some lights anew.
		shadows += Stats.ShadowsDrawcallCount / count
	end
	return { middle(cpu), middle(gpu), middle(draws), middle(triangles), shadows }
end

-- How many things it hid, or as many as their old effects take to fade.
local function hide(numbers)
	local count = 0
	for _, number in numbers do
		for _, thing in nodes[number].things do
			local instance, property = thing[1], thing[2]
			if hidden[thing] == nil and instance[property] ~= thing[3] then
				hidden[thing] = instance[property]
				instance[property] = thing[3]
				count = if SLOW[instance.ClassName] then math.max(count, FADES * SETTLED_A_FRAME) else count + 1
			end
		end
	end
	return count
end
-- What the game sets while a thing is hidden stays.
local function bring(things)
	for _, thing in things do
		local value = hidden[thing]
		if value ~= nil and thing[1][thing[2]] == thing[3] then
			thing[1][thing[2]] = value
		end
		hidden[thing] = nil
	end
end
local function show()
	local things = {}
	for thing in hidden do
		things[#things + 1] = thing
	end
	bring(things)
end
local function settle(count)
	frames(math.min(SETTLE + count // SETTLED_A_FRAME, FADES))
end

-- Without a graphics card a frame with lamps and shadows takes several times as
-- long. So they are off where only draw calls and triangles are asked for, also
-- between two answers of a look that begins DARK. Particles and trails are off all
-- through that: there are more of them in one frame than in the next.
local dimmed = {}

-- What hides an instance and all in it. A gui is hidden as a whole.
local function add(things, instance)
	if instance:IsA("GuiObject") then
		if instance.Visible then
			things[#things + 1] = { instance, "Visible", false }
		end
	elseif instance:IsA("BasePart") then
		if not instance:IsA("Terrain") and instance.Transparency < 1 and instance.LocalTransparencyModifier < 1 then
			things[#things + 1] = { instance, "LocalTransparencyModifier", 1 }
		end
	elseif instance:IsA("Decal") then
		if instance.Transparency < 1 and instance.LocalTransparencyModifier < 1 then
			things[#things + 1] = { instance, "LocalTransparencyModifier", 1 }
		end
	elseif KINDS[instance.ClassName] or instance:IsA("PostEffect") then
		if instance.Enabled or dimmed[instance] then
			local size = FADED[instance.ClassName]
			things[#things + 1] = if size then { instance, size, NumberSequence.new(0) } else { instance, "Enabled", false }
		end
	end
end
local function thingsIn(instance)
	local things = {}
	add(things, instance)
	if not instance:IsA("GuiBase2d") then
		for _, inner in instance:QueryDescendants(EVERYTHING) do
			add(things, inner)
		end
	end
	return things
end

local function dim()
	local properties = { [Lighting] = "GlobalShadows" }
	for _, light in workspace:QueryDescendants("Light") do
		properties[light] = "Enabled"
	end
	for instance, property in properties do
		if instance[property] then
			instance[property] = false
			dimmed[instance] = property
		end
	end
end
local function undim(lampsOnly)
	for instance, property in dimmed do
		if not (lampsOnly and FADED[instance.ClassName]) then
			instance[property] = true
			dimmed[instance] = nil
		end
	end
end

-- What faded takes no time but still counts as drawn. So what it draws is counted
-- once, by how much is missing when it is cleared.
local drawn = {}
local function countFaded(things, waits)
	local faded, fill = {}, 0
	for _, thing in things do
		local effect = thing[1]
		if FADED[effect.ClassName] then
			faded[#faded + 1] = { effect, "Enabled", false }
			fill = math.max(fill, if effect:IsA("Trail") then effect.Lifetime else effect.Lifetime.Max)
		end
	end
	if #faded == 0 then
		return
	end
	if not TIMED then
		dim()
	end
	settle(0)
	local before, size = look(1), math.ceil(#faded / LOTS)
	for first = 1, #faded, size do
		local lot = table.move(faded, first, math.min(first + size - 1, #faded), 1, {})
		for _, thing in lot do
			hidden[thing] = true
			thing[1].Enabled = false
			thing[1]:Clear()
		end
		settle(#lot)
		local now = look(1)
		for _, thing in lot do
			drawn[thing[1]] = { math.max(before[3] - now[3], 0) / #lot, math.max(before[4] - now[4], 0) / #lot }
		end
		before = now
	end
	if DARK then
		for _, thing in faded do
			hidden[thing], dimmed[thing[1]] = nil, "Enabled"
		end
	else
		bring(faded)
		undim()
	end
	local from = os.clock()
	while waits and os.clock() - from < math.min(fill, LONGEST_FILL) do
		frame()
	end
end

-- What is drawn, with the effects that are off meanwhile.
local function withFaded(amounts)
	for instance in dimmed do
		for what, count in drawn[instance] or {} do
			amounts[2 + what] += count
		end
	end
	return amounts
end

local function put(name, instance, things)
	local node = { name = name, instances = { instance }, things = things }
	nodes[#nodes + 1] = node
	node.number = #nodes
	return node
end

-- Siblings of one name are one thing, and so are loose parts whose names only
-- count on.
local function childrenOf(node)
	local byName, found = {}, {}
	for _, instance in node.instances do
		for _, child in instance:GetChildren() do
			local things = thingsIn(child)
			if #things == 0 then
				continue
			end
			local key = if child:IsA("BasePart") then `{string.gsub(child.Name, "%d+$", "")}*` else child.Name
			local known = byName[key]
			if known then
				table.move(things, 1, #things, #known.things + 1, known.things)
				known.instances[#known.instances + 1] = child
				known.name = if known.last == child.Name then known.name else `{node.name}.{key}`
			else
				known = put(`{node.name}.{child.Name}`, child, things)
				known.last = child.Name
				byName[key] = known
				found[#found + 1] = known
			end
		end
	end
	if #found == 1 and #found[1].things == #node.things then
		return childrenOf(found[1])
	end
	return found
end

-- Whether a thing only holds others: it is looked at one by one, however little
-- it takes. What else has parts of its own is so where it takes much.
local function holds(node)
	for _, instance in node.instances do
		if instance:FindFirstChildOfClass("Humanoid") then
			return false
		elseif not instance:IsA("BasePart") and not instance:IsA("GuiBase2d")
			and (not instance:IsA("Model") or instance:FindFirstChildOfClass("Model") or instance:FindFirstChildOfClass("Folder")) then
			return true
		end
	end
	return false
end
local function told(list)
	local lines = {}
	for index, node in list do
		lines[index] = { number = node.number, name = node.name, things = #node.things, holds = holds(node) }
	end
	return lines
end

local function lookOf(part)
	local surface = part:FindFirstChildOfClass("SurfaceAppearance")
	local mesh = if part:IsA("MeshPart") then part.MeshId elseif part:IsA("Part") then part.Shape.Name else part.ClassName
	local texture = if surface then surface.ColorMapContent.Uri or "" elseif part:IsA("MeshPart") then part.TextureID else ""
	return `{mesh} {part.Material.Name}{if texture == "" then "" else " " .. texture}`
end

local function find(path)
	local at = game
	for index, name in path.names do
		local left, found = path.numbers[index] or 1, nil
		for _, child in at:GetChildren() do
			if child.Name == name or at == game and child.ClassName == name then
				left -= 1
				if left == 0 then
					found = child
					break
				end
			end
		end
		if not found and name == "PlayerGui" then
			found = Players.LocalPlayer.PlayerGui
		end
		assert(found, `{path.text} is not on this client: {at:GetFullName()} has no {name}{if path.numbers[index] then `[{path.numbers[index]}]` else ""}`)
		at = found
	end
	return at
end

local scene = {}
-- The last look at everything without shadows, which serves so many looks.
local unshaded, served, SERVES = nil, 0, 16

-- What can be measured: the things of the paths, or all there is, with what the
-- frames take as the game runs by itself.
function scene.list(paths)
	local things, looks, kinds = {}, {}, {}
	for _, path in paths do
		local instance = find(path)
		local inside = thingsIn(instance)
		assert(#inside > 0, `{path.text} shows nothing on this client`)
		things[#things + 1] = put(path.text, instance, inside)
	end
	if #paths == 0 then
		local byKind, byLook = {}, {}
		local function sort(list, name, instance, thing)
			local known = list[name]
			if known then
				table.insert(known.things, thing)
			else
				list[name] = put(name, instance, { thing })
			end
		end
		for _, root in { workspace, Players.LocalPlayer.PlayerGui, Lighting } do
			local inside = thingsIn(root)
			if #inside > 0 and root ~= Lighting then
				things[#things + 1] = put(root.Name, root, inside)
			end
			for _, thing in inside do
				local instance = thing[1]
				if not instance:IsA("BasePart") then
					sort(byKind, KINDS[instance.ClassName] or instance:GetFullName(), instance, thing)
					continue
				end
				sort(byLook, lookOf(instance), instance, thing)
				if instance.Transparency > 0 then
					sort(byKind, "transparent parts", instance, thing)
				end
			end
		end
		if Lighting.GlobalShadows or dimmed[Lighting] then
			sort(byKind, "shadows of the sun", Lighting, { Lighting, "GlobalShadows", false })
		end
		for _, lights in { byKind.lights } do
			for _, thing in lights.things do
				if thing[1].Shadows then
					sort(byKind, "shadows of lights", thing[1], { thing[1], "Shadows", false })
				end
			end
		end
		for list, into in { [byLook] = looks, [byKind] = kinds } do
			for _, node in list do
				into[#into + 1] = node
			end
		end
	end
	local all = {}
	for _, node in if #paths == 0 then kinds else things do
		table.move(node.things, 1, #node.things, #all + 1, all)
	end
	countFaded(all, #paths > 0)
	settle(0)
	local now = withFaded(look(FRAMES))
	local list = told(things)
	-- What holds all there is is always opened.
	for index, node in if #paths == 0 then things else {} do
		list[index].inner = told(childrenOf(node))
	end
	return { things = list, looks = told(looks), kinds = told(kinds), now = now }
end

function scene.open(number)
	return { things = told(childrenOf(nodes[number])) }
end

function scene.light()
	undim()
	return {}
end

-- What a frame takes less without each of these. Some follow each other at once
-- and are compared with the frames before and after all of them, short looks only
-- with those before the first. Lamps draw their shadows anew after anything near
-- them was hidden, so that comes before the first look too.
function scene.without(sets, short)
	local count, dark = if short then SHORT else FRAMES, short and not TIMED
	local less, sums = {}, { 0, 0, 0, 0, 0 }
	local before, from, first = 0, nil, 1
	if dark then
		dim()
		served += #sets
	else
		undim(true)
	end
	if dark and unshaded and served <= SERVES then
		from = unshaded
	else
		before = if dark then 0 else hide(sets[1])
		show()
		settle(before)
		from = look(if short then 2 * SHORT else FRAMES)
		if dark then
			unshaded, served = from, #sets
		end
	end
	for index, set in sets do
		local changed = hide(set)
		settle(math.max(changed, before))
		less[index] = look(count)
		show()
		before = changed
		if index < #sets and (short or index % TOGETHER ~= 0) then
			continue
		end
		local to = from
		if TIMED and not short then
			settle(before)
			to, before = look(count), 0
		end
		for at = first, index do
			local passed = (at - first + 1) / (index - first + 2)
			for what, value in less[at] do
				local whole = from[what] + (to[what] - from[what]) * passed
				less[at][what] = whole - value
				sums[what] += whole / #sets
			end
			for _, number in sets[at] do
				for _, thing in nodes[number].things do
					for what, count in drawn[thing[1]] or {} do
						less[at][2 + what] += count
					end
				end
			end
		end
		from, first = to, index + 1
	end
	withFaded(sums)
	if not dark then
		undim()
	end
	return { less = less, whole = sums, moved = moved }
end

-- What can make others cost more by changing.
local CHANGING = { "BasePart", "Decal", "Light", "ParticleEmitter", "Beam", "Trail", "DataModelMesh", "SurfaceAppearance", "Bone",
	"GuiBase2d", "UIBase", "PostEffect", "Atmosphere", "Clouds", "Sky", "Lighting" }
-- What Studio tells beside the property that was set.
local DERIVED = { Position = true, Orientation = true, Rotation = true, BrickColor = true, WorldCFrame = true, WorldPosition = true, WorldOrientation = true,
	AssemblyCenterOfMass = true, CenterOfMass = true, AssemblyMass = true, Mass = true, ExtentsCFrame = true, ExtentsSize = true, ContentText = true,
	TextBounds = true, TextFits = true, AbsolutePosition = true, AbsoluteSize = true, AbsoluteRotation = true, AbsoluteContentSize = true,
	AbsoluteCanvasSize = true, AbsoluteWindowSize = true }
-- What of a part, or of what gives it its look, is drawn anew when it changes.
local REDRAWS = {}
for name in string.gmatch("new gone animation CFrame Size Color Color3 Transparency LocalTransparencyModifier Material MaterialVariant Reflectance CastShadow Shape MeshId MeshContent TextureID TextureContent Texture ColorMapContent MeshType Offset Scale VertexColor Face OffsetStudsU OffsetStudsV StudsPerTileU StudsPerTileV Transform", "%S+") do
	REDRAWS[name] = true
end
-- The engine draws the parts whose middles are in one such block together. When
-- one of them changes, also one that nobody sees, each side of a lamp whose range
-- reaches the box around all of them draws its shadows anew. A larger part, a mesh
-- with bones and a Model with a Humanoid are each drawn by themselves.
local BLOCK, LARGE = Vector3.new(128, 64, 128), Vector3.new(192, 96, 192)
-- Lamps draw their shadows anew for some more frames after a change, and those of
-- figures in every frame.
local RESTS_AT_MOST = 400
local changing, stills = {}, {}

local function keepStill(model)
	local humanoid = Instance.new("Humanoid")
	humanoid.EvaluateStateMachine, humanoid.RequiresNeck, humanoid.BreakJointsOnDeath = false, false, false
	humanoid.DisplayDistanceType = Enum.HumanoidDisplayDistanceType.None
	humanoid.Parent = model
	stills[model] = humanoid
end
local function letGo(model)
	if stills[model] then
		stills[model]:Destroy()
		stills[model] = nil
	end
end
-- The Model with a Humanoid that an instance is in.
local function figureOf(instance)
	while instance and instance ~= workspace do
		if instance:IsA("Model") and instance:FindFirstChildOfClass("Humanoid") then
			return instance
		end
		instance = instance.Parent
	end
	return nil
end
local boxes = {}
local function boxOf(part)
	local at, half = part.CFrame, part.Size / 2
	local reach = at.XVector:Abs() * half.X + at.YVector:Abs() * half.Y + at.ZVector:Abs() * half.Z
	return { at.Position - reach, at.Position + reach }
end
-- What the engine draws a part with: a block by its name, or an instance.
local function groupOf(part)
	local figure, size = figureOf(part), part.Size
	if figure or size.X > LARGE.X or size.Y > LARGE.Y or size.Z > LARGE.Z or part:FindFirstChildWhichIsA("Bone", true) then
		return figure or part
	end
	local at = part.Position
	local group = `{at.X // BLOCK.X} {at.Y // BLOCK.Y} {at.Z // BLOCK.Z}`
	local box, all = boxOf(part), boxes[group]
	boxes[group] = if all then { all[1]:Min(box[1]), all[2]:Max(box[2]) } else box
	return group
end
local function boxAround(group)
	if type(group) == "string" then
		return boxes[group]
	elseif group:IsA("Model") then
		local at, size = group:GetBoundingBox()
		return boxOf({ CFrame = at, Size = size })
	end
	return boxOf(group)
end
local function findBlocks()
	table.clear(boxes)
	for _, part in workspace:QueryDescendants("BasePart") do
		if not part:IsA("Terrain") then
			groupOf(part)
		end
	end
end
-- Where a lamp that draws shadows is.
local function placeOf(light)
	local at = light.Parent
	return if not light.Enabled or not light.Shadows or light.Brightness <= 0 then nil
		elseif at:IsA("Attachment") then at.WorldCFrame
		elseif at:IsA("BasePart") then at.CFrame
		else nil
end
-- The sides of a lamp that a box reaches, by their numbers.
local AXES = { "X", "Y", "Z" }
local function sidesTo(light, place, box)
	local low, high, sides = box[1] - place.Position, box[2] - place.Position, {}
	if Vector3.zero:Max(low):Min(high).Magnitude > light.Range then
		return sides
	elseif not light:IsA("PointLight") then
		local way = place:VectorToWorldSpace(Vector3.FromNormalId(light.Face))
		local along = (low * way):Max(high * way)
		return if along.X + along.Y + along.Z > 0 then { 1 } else sides
	end
	for index, axis in AXES do
		local one, two = AXES[index % 3 + 1], AXES[(index + 1) % 3 + 1]
		local beside = math.max(low[one], -high[one], low[two], -high[two], 0)
		if high[axis] > beside then
			sides[#sides + 1] = index
		end
		if -low[axis] > beside then
			sides[#sides + 1] = index + 3
		end
	end
	return sides
end
-- The lamps that these reach, those of one name together, or nil.
local NAMED = 5
local function lampsNear(things)
	local counts, names, groups = {}, {}, {}
	for _, thing in things do
		if thing[1]:IsA("BasePart") then
			groups[groupOf(thing[1])] = true
		end
	end
	for _, light in workspace:QueryDescendants("Light") do
		local place = placeOf(light)
		for group in if place then groups else {} do
			if #sidesTo(light, place, boxAround(group)) > 0 then
				local name = light:GetFullName()
				if not counts[name] then
					names[#names + 1] = name
				end
				counts[name] = (counts[name] or 0) + 1
				break
			end
		end
	end
	local more = #names - NAMED
	for index, name in names do
		names[index] = if counts[name] > 1 then `{counts[name]} {name}` else name
	end
	return if #names == 0 then nil else table.concat(names, ", ", 1, math.min(#names, NAMED)) .. if more > 0 then ` and {more} more` else ""
end

-- The outermost thing around an instance that does more than hold others.
local function around(instance)
	local holders = {}
	while instance and instance ~= workspace and instance ~= Lighting and not instance:IsA("PlayerGui") do
		table.insert(holders, 1, instance)
		instance = instance.Parent
	end
	if instance then
		for index, holder in holders do
			if index == #holders or not holds({ instances = { holder } }) then
				return holder
			end
		end
	end
	return instance
end
local function keyOf(thing)
	return if thing.Parent and thing.Parent ~= game then `{thing.Parent:GetFullName()}.{(string.gsub(thing.Name, "%d+$", ""))}` else thing.Name
end

-- Notes what changes from now on, by what of it, until `stop`. What tells nobody
-- that it moves is looked at by `poll`, in every frame.
local function watch(note)
	local wanted = {}
	local function matters(instance)
		local known = wanted[instance.ClassName]
		if known == nil then
			known = false
			for _, class in CHANGING do
				known = known or instance:IsA(class)
			end
			wanted[instance.ClassName] = known
		end
		return known
	end
	local places, animators = {}, workspace:QueryDescendants("Animator")
	for _, part in workspace:QueryDescendants("BasePart") do
		if not part.Anchored then
			places[part] = part.CFrame
		end
	end
	local connections = {
		game.ItemChanged:Connect(function(instance, property)
			if typeof(instance) == "Instance" and not DERIVED[property]
				and not (property == "CFrame" and places[instance]) and matters(instance) then
				note(instance, property)
			end
		end),
		game.DescendantAdded:Connect(function(instance)
			if matters(instance) then
				note(instance, "new")
			end
		end),
		game.DescendantRemoving:Connect(function(instance)
			if matters(instance) then
				note(instance, "gone")
			end
		end),
	}
	local function poll()
		for part, place in places do
			local now = part.CFrame
			if now ~= place then
				places[part] = now
				note(part, "CFrame")
			end
		end
		for _, animator in animators do
			if #animator:GetPlayingAnimationTracks() > 0 then
				note(animator, "animation")
			end
		end
	end
	local function stop()
		for _, connection in connections do
			connection:Disconnect()
		end
	end
	return poll, stop
end
-- What changed most often, and how often.
local function often(changes, lasted)
	local whats = {}
	for what, times in changes do
		whats[#whats + 1] = { what, times }
	end
	table.sort(whats, function(a, b)
		return a[2] > b[2]
	end)
	for index, what in whats do
		whats[index] = `{what[1]} {math.ceil(what[2] / lasted)}`
	end
	return `{table.concat(whats, ", ", 1, math.min(#whats, 3))} a second`
end

-- What changes by itself, how often, and what a frame takes with all of it.
function scene.changes(seconds)
	local found, keys = {}, {}
	local poll, stop = watch(function(instance, what)
		local key = keys[instance]
		if what == "gone" then
			return
		elseif not key then
			local thing = around(instance)
			if not thing then
				return
			end
			key = keyOf(thing)
			keys[instance] = key
			local entry = found[key] or { things = {}, changes = {} }
			found[key], entry.things[thing] = entry, true
		end
		local entry = found[key]
		entry.changes[what] = (entry.changes[what] or 0) + 1
		entry.wakes = entry.wakes or REDRAWS[what] and instance:IsA("BasePart") and not figureOf(instance)
	end)
	findBlocks()
	local started = os.clock()
	repeat
		frame()
		poll()
	until os.clock() - started > seconds
	stop()
	local lasted, things, others = os.clock() - started, {}, {}
	for key, entry in found do
		local inside, instances = {}, {}
		local beside = often(entry.changes, lasted)
		for thing in entry.things do
			instances[#instances + 1] = thing
			for _, one in if thing == workspace or thing == Lighting then {} else thingsIn(thing) do
				inside[#inside + 1] = one
			end
		end
		if #inside == 0 and not entry.changes.new then
			others[#others + 1] = `{key}: {beside}`
			continue
		end
		local node = put(if #instances == 1 then instances[1]:GetFullName() else key, instances[1], inside)
		changing[key] = node
		node.models = {}
		if entry.wakes then
			local lamps, loose = lampsNear(inside), false
			for _, instance in instances do
				if instance:IsA("Model") then
					node.models[#node.models + 1] = instance
				else
					loose = true
				end
			end
			if lamps then
				beside ..= `; makes these lamps draw their shadows again: {lamps}{if loose then "; also in `still`, for it is in no Model of its own" else ""}`
			end
		end
		things[#things + 1] = { number = node.number, name = node.name, things = math.max(#instances, 1), holds = false, beside = beside }
	end
	settle(0)
	return { things = things, others = others, now = look(ALONE) }
end

local function rest()
	local before = math.huge
	for _ = 1, RESTS_AT_MOST // RESTED do
		local drawn = 0
		for _ = 1, RESTED do
			frame()
			drawn += Stats.ShadowsDrawcallCount / RESTED
		end
		if drawn >= before * 0.95 - 1 then
			return
		end
		before = drawn
	end
end
-- What a frame takes more when only each of these changes, and all else that
-- changes is hidden.
function scene.alone(sets)
	local shown = {}
	local connection = workspace.DescendantAdded:Connect(function(instance)
		local thing = around(instance)
		local node = thing and changing[keyOf(thing)]
		if node then
			local from = #node.things
			add(node.things, instance)
			local new = node.things[from + 1]
			if new and not shown[node.number] then
				hidden[new] = new[1][new[2]]
				new[1][new[2]] = new[3]
				if thing:IsA("Model") and not stills[thing] and not figureOf(thing) then
					keepStill(thing)
				end
			end
		end
	end)
	local all = {}
	for _, node in changing do
		all[#all + 1] = node.number
		for _, model in node.models do
			keepStill(model)
		end
	end
	local more, sums = {}, { 0, 0, 0, 0, 0 }
	local ok, problem = pcall(function()
		settle(hide(all))
		rest()
		local from = look(ALONE)
		for index, set in sets do
			for _, number in set do
				shown[number] = true
				bring(nodes[number].things)
				for _, model in nodes[number].models do
					letGo(model)
				end
			end
			settle(0)
			local with = look(ALONE)
			table.clear(shown)
			hide(set)
			for _, number in set do
				for _, model in nodes[number].models do
					keepStill(model)
				end
			end
			rest()
			local to = look(ALONE)
			more[index] = {}
			for what, value in with do
				local still = (from[what] + to[what]) / 2
				more[index][what] = value - still
				sums[what] += still / #sets
			end
			from = to
		end
	end)
	connection:Disconnect()
	assert(ok, problem)
	return { less = more, whole = sums, moved = moved }
end

-- The lamps come back by themselves when nobody asks on.
local LEFT, answers = 30, 0
local function waitDark()
	local last = answers
	task.delay(LEFT, function()
		if answers == last then
			undim()
		end
	end)
end

-- The view stands still while an answer is on its way, whatever the game does,
-- unless a moment of the game itself is looked at.
local function answer(action, ...)
	answers += 1
	local cameraType, started = camera.CameraType, os.clock()
	local isHeld = action ~= "moment"
	if isHeld then
		camera.CameraType, camera.CFrame = Enum.CameraType.Scriptable, view
	end
	RunService:BindToRenderStep("ReniumScene", -math.huge, function()
		began = os.clock()
	end)
	local animates = 0
	local first = RunService.PreAnimation:Connect(function()
		animates = os.clock()
	end)
	-- What the game runs in the same step comes before this.
	local last = RunService.Heartbeat:Connect(function()
		task.defer(function()
			worked = os.clock() - animates
		end)
	end)
	local results = table.pack(pcall(scene[action], ...))
	first:Disconnect()
	last:Disconnect()
	RunService:UnbindFromRenderStep("ReniumScene")
	show()
	if DARK then
		waitDark()
	else
		undim()
	end
	for model in table.clone(stills) do
		letGo(model)
	end
	if isHeld then
		camera.CameraType = cameraType
	end
	assert(results[1], results[2])
	results[2].seconds = os.clock() - started
	return results[2]
end

local asked = Instance.new("BindableFunction")
asked.OnInvoke = answer
shared.reniumScene = asked
if DARK then
	dim()
	waitDark()
end
