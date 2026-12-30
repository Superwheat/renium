local BridgeView = {}

local MARGIN = 1.15
local NEAREST = 2
local EYES = Vector3.new(0, 5, 0)
local LONGEST = 75
-- Farther than this the air of a place hides what is looked at.
local HAZY = 300
local LOWEST_QUALITY_DRAWS = 480
local NO_FOG = 100000
local FARTHEST = 5000
local LOADING_SECONDS = 5
local DRAWING_SECONDS = 5
-- Until shadows and light are those of another graphics level.
local LEVEL_FRAMES = 20
local POINT_STUDS = 6
-- Where a copy of a stored thing stands: beside every map, over the ground.
local SHELF = CFrame.new(20000, 500, 20000)
local MOST_STORED = 36
local LIGHT = {
	Ambient = Color3.fromRGB(150, 150, 150),
	OutdoorAmbient = Color3.fromRGB(150, 150, 150),
	Brightness = 2,
	ClockTime = 14,
	ExposureCompensation = 0,
}
local AROUND = { 25, -25, 60, -60, 0, 120, -120, 155, -155 }
local STANDING = { 15, 35, 60 }
local FLAT = { 40, 65, 15 }
-- Where a row of poses is seen from, mostly beside it, and with what lens.
local STRIP_FROM = Vector3.new(0.85, 0.2, -0.5)
local STRIP_LENS = 30
-- From where `around` shows a thing whose front is -Z, four in a row.
local SIDES = {
	Vector3.new(0, 0.3, -1), Vector3.new(1, 0.3, 0), Vector3.new(0, 0.3, 1), Vector3.new(-1, 0.3, 0),
	Vector3.new(0.6, 1, -0.6), Vector3.new(-0.6, 1, 0.6), Vector3.new(0.6, -1, -0.6), Vector3.new(-0.6, -1, 0.6),
}
local AROUND_LENS = 30
-- The most degrees a camera shows.
local WIDEST = 120
local MOST_AROUND = 6
local MOST_COPIED = 3000
local SAMPLES = {
	Vector3.zero,
	Vector3.new(0, 0.8, 0), Vector3.new(0, -0.7, 0),
	Vector3.new(0.8, 0.3, 0), Vector3.new(-0.8, 0.3, 0),
	Vector3.new(0, 0.3, 0.8), Vector3.new(0, 0.3, -0.8),
}

-- How far from the middle of a box a camera looking along `-out` stands so
-- that all of the box is in the picture, or in the middle of it that has the
-- shape `aspect` and the share `kept` of its height.
function BridgeView.distance(half: Vector3, out: Vector3, fov: number, aspect: number, kept: number?): number
	local up = Vector3.yAxis
	local right = up:Cross(out).Unit
	up = out:Cross(right)
	local tall = math.tan(math.rad(fov) / 2) * (kept or 1)
	local far = NEAREST
	for x = -1, 1, 2 do
		for y = -1, 1, 2 do
			for z = -1, 1, 2 do
				local corner = half * Vector3.new(x, y, z)
				local beside = math.max(math.abs(corner:Dot(up)) / tall, math.abs(corner:Dot(right)) / (tall * aspect))
				far = math.max(far, corner:Dot(out) + MARGIN * beside)
			end
		end
	end
	return far
end

-- A place to look at a box from, in the box's own space (its front is -Z):
-- the first from its front around that nothing stands in front of, nearer with
-- a wider lens in a tight room, else the one that shows the most.
-- `blocker(from, to)` names what is between two points. `inner` and `solid`
-- are the middle and size of what has to be seen of it, all of it by default:
-- effects may reach into the ground. No lens is wider than `widest`.
function BridgeView.choose(size: Vector3, fov: number?, aspect: number, blocker, inner: Vector3?, solid: Vector3?, widest: number?)
	local half = size / 2
	local middle, core = inner or Vector3.zero, (solid or size) / 2
	local heights = if size.Y < 0.25 * math.max(size.X, size.Z) then FLAT else STANDING
	local best
	for _, wanted in if fov then { fov } else { 70, 100 } do
		local lens = math.min(wanted, widest or WIDEST)
		for _, height in heights do
			for _, yaw in AROUND do
				local level = math.cos(math.rad(height))
				local out = Vector3.new(math.sin(math.rad(yaw)) * level, math.sin(math.rad(height)), -math.cos(math.rad(yaw)) * level)
				local position = out * BridgeView.distance(half, out, lens, aspect)
				local seen, hidden = 0, nil
				for _, sample in SAMPLES do
					local by = blocker(middle + core * sample, position)
					seen += if by then 0 else 1
					hidden = hidden or by
				end
				if best == nil or seen > best.seen then
					best = { position = position, fov = lens, seen = seen, hidden = hidden }
				end
				if hidden == nil then
					return best
				end
			end
		end
	end
	return best
end

-- The shape of the picture, and the share it has of the height of the view:
-- `aspect` is cut out of the middle, unless the view is drawn in it as a `whole`.
local function shapeOf(camera, params): (number, number)
	local viewport = camera.ViewportSize
	local drawn = viewport.X / math.max(viewport.Y, 1)
	local shape = params.aspect or drawn
	return shape, if params.whole then 1 else math.min(1, drawn / shape)
end

-- The degrees that a share of the height of a view of `fov` degrees shows.
local function partOf(fov: number, share: number): number
	return if share == 1 then fov else math.deg(2 * math.atan(math.tan(math.rad(fov) / 2) * share))
end

-- Gives the view the lens with which the picture, that has the share `kept` of
-- its height, shows `fov` degrees or the most there are, and says how many. In
-- 64ths of a degree the camera gives it back as it was set.
local function shows(view, fov: number, kept: number): number
	fov = math.min(fov, partOf(WIDEST, kept))
	view.fov = if kept == 1 then fov else math.round(partOf(fov, 1 / kept) * 64) / 64
	return fov
end

local function numbers(value, count: number): boolean
	if type(value) ~= "table" or #value ~= count then
		return false
	end
	for _, number in value do
		if type(number) ~= "number" or number ~= number or math.abs(number) == math.huge then
			return false
		end
	end
	return true
end

-- `context`: `find(path)` gives an instance or nil and an error,
-- `box(target, parts)` the place and size of `parts`, or of its visible parts
-- with what their effects reach and then the middle and size of the parts alone,
-- `isPlace(folder)` whether it is one place, `things(folder)` what it holds one
-- by one, `ground(x, z)` a place on the ground, `element(x, y)` what the
-- interface draws at a point of the screen, `visit`, `sight` and
-- `inside` are of BridgeVisit,
-- `load(target, seconds)` waits for its meshes and says how many are missing,
-- `inTheWay(camera, place, fov)` says what fills most of the picture from too near,
-- `set` writes a property and `move` a parent without a Live Sync change,
-- `level()` is the graphics level that is set, 0 where Studio chooses, and
-- `enlarge(undo, size, level)` draws the view in that size, if any, at that
-- level, or without one at the level set or else `bestLevel`, and tells which
-- device it showed,
-- `effects` is BridgeEffects, `motion` BridgeMotion, and `sounds` follows what
-- plays as BridgeSounds does.
function BridgeView.create(context)
	local RunService = game:GetService("RunService")
	local HttpService = game:GetService("HttpService")
	local views = {}
	local ended = {}

	local function blockerFor(box: CFrame, ...)
		local sight = context.sight({ ... })
		return function(from: Vector3, to: Vector3)
			local start = box * from
			local hit = sight(start, box * to - start)
			return hit and hit.Instance
		end
	end

	-- From where to look at a thing in this box, and at what point of it, in the
	-- space of the box: from outside, or from inside a room that is `visited` or
	-- that nobody sees from outside. `player` is a character to look past.
	local function sideOf(params, camera, thing, player, box: CFrame, size: Vector3, inner: Vector3?, solid: Vector3?)
		local aspect, kept = shapeOf(camera, params)
		local chosen = BridgeView.choose(size, params.fov, aspect, blockerFor(box, thing, player), inner, solid, partOf(WIDEST, kept))
		local covered = 2 * chosen.seen < #SAMPLES
		if thing == nil or not (params.visit or covered) then
			return chosen
		end
		local inside = context.inside(box, size, { player }, params.fov, aspect)
		if inside == nil or not (covered or inside.isRoom) then
			return chosen
		end
		inside.within = true
		inside.hidden = if params.visit then nil else chosen.hidden
		return inside
	end

	-- What stands before all of a box, seen from `from` in its own space. What is
	-- near a point is what the point is on.
	local function hiddenFrom(target, box: CFrame, size: Vector3, from: Vector3)
		local blocker, first = blockerFor(box, target), nil
		for _, corner in { Vector3.zero, Vector3.new(0.4, 0.4, 0.4), Vector3.new(-0.4, 0.4, -0.4), Vector3.new(0.4, 0, -0.4), Vector3.new(-0.4, 0, 0.4) } do
			local to = corner * size
			local short = if target then 0 else math.min(POINT_STUDS / math.max((to - from).Magnitude, 0.01), 1)
			local by = blocker(from, to:Lerp(from, short))
			if by == nil then
				return nil
			end
			first = first or by
		end
		return first
	end

	local function put(undo, object, property: string, value)
		local ok, was = pcall(function()
			return object[property]
		end)
		if ok and was ~= value and pcall(context.set, object, property, value) then
			table.insert(undo, function()
				if object.Parent ~= nil then
					context.set(object, property, was)
				end
			end)
		end
	end

	local function hideInterface(undo)
		local player = game:GetService("Players").LocalPlayer
		if not RunService:IsRunning() or player == nil then
			put(undo, game:GetService("StarterGui"), "ShowDevelopmentGui", false)
			return
		end
		for _, holder in { player:FindFirstChildOfClass("PlayerGui"), game:GetService("CoreGui") } do
			for _, screen in holder:QueryDescendants("ScreenGui") do
				put(undo, screen, "Enabled", false)
			end
		end
	end

	local function clearAir(undo, camera)
		local Lighting = game:GetService("Lighting")
		put(undo, Lighting, "FogEnd", NO_FOG)
		for _, holder in { Lighting, camera } do
			for _, air in holder:GetChildren() do
				if air:IsA("Atmosphere") then
					put(undo, air, "Density", 0)
				end
			end
		end
	end

	local function light(undo, camera)
		local Lighting = game:GetService("Lighting")
		for property, value in LIGHT do
			put(undo, Lighting, property, value)
		end
		for _, holder in { Lighting, camera } do
			for _, effect in holder:GetChildren() do
				if effect:IsA("PostEffect") then
					put(undo, effect, "Enabled", false)
				end
			end
		end
		clearAir(undo, camera)
	end

	-- A copy of `thing` that only stands there, the box of what it shows, and
	-- what each instance of it is a copy of. Effects without a part of their own
	-- get one.
	local function standIn(thing)
		local slot, copy = Instance.new("Model"), thing:Clone()
		if copy == nil then
			return nil
		end
		copy.Parent = slot
		local originals, from = { [copy] = thing }, thing:GetDescendants()
		for index, object in copy:GetDescendants() do
			originals[object] = from[index]
		end
		if slot:FindFirstChildWhichIsA("PVInstance", true) == nil then
			local holder = Instance.new("Part")
			holder.Size, holder.Transparency, holder.CanCollide = Vector3.one, 1, false
			for _, object in if copy:IsA("Folder") then copy:GetChildren() else { copy } do
				object.Parent = holder
			end
			holder.Parent = slot
		end
		context.motion.still(slot)
		local box, size = context.box(if copy:IsA("PVInstance") then copy else slot)
		return if box then { model = slot, copy = copy, originals = originals, box = box, size = size, name = thing.Name } else nil
	end

	-- Shows what is stored outside Workspace for the time of a picture. A place
	-- stands as it is stored; the things of another folder stand side by side in
	-- rows, the tallest first.
	local function shelve(target, view, camera)
		local whole = target:IsA("PVInstance") or context.effects.isOne(target) or context.isPlace(target)
		local things = if whole then { target } else target:GetChildren()
		local slots, room, note = {}, 0, nil
		for index, thing in things do
			if #slots == MOST_STORED then
				note = `only the first {index - 1} of its {#things} things`
				break
			end
			local slot = standIn(thing)
			if slot then
				table.insert(slots, slot)
				room += slot.size.X * slot.size.Y
			end
		end
		if #slots == 0 then
			return nil
		end
		table.sort(slots, function(a, b)
			return a.size.Y > b.size.Y
		end)
		local shelf, names = Instance.new("Model"), {}
		shelf.WorldPivot = SHELF
		local wide, along, bottom = 1.6 * math.sqrt(room), 0, 0
		for index, slot in slots do
			local size = slot.size
			if index == 1 or along + size.X > wide then
				along, bottom = 0, bottom - 1.2 * size.Y
			end
			local place = SHELF * CFrame.new(-along - size.X / 2, bottom + size.Y / 2, 0)
			slot.model:PivotTo(place * slot.box:ToObjectSpace(slot.model:GetPivot()))
			slot.model.Parent = shelf
			along += 1.2 * size.X
			table.insert(names, `{slot.name} {math.round(size.X)}x{math.round(size.Y)}x{math.round(size.Z)}`)
		end
		table.insert(view.undo, function()
			context.move(shelf, nil)
			shelf:Destroy()
		end)
		context.move(shelf, camera)
		if whole then
			view.place, view.copy, view.originals = target, slots[1].copy, slots[1].originals
		end
		if #slots > 1 then
			note = `{if note then `{note}, ` else ""}from the top left, with the studs of each: {table.concat(names, ", ")}`
		end
		return shelf, note
	end

	-- In Play the game keeps its camera: ours is there only from the end of
	-- PreRender to PreAnimation, while the frame is drawn, so neither the
	-- player's controls nor a camera script notices.
	local function lend(view, camera, goal)
		local own, mine
		local function take()
			if mine == nil or camera.CFrame ~= mine then
				own = { camera.CFrame, camera.Focus, camera.FieldOfView }
			end
			camera.CFrame, camera.Focus, camera.FieldOfView = view.goal, CFrame.new(view.look), view.fov
			mine = camera.CFrame
		end
		local function give()
			if mine then
				view.actual = camera.CFrame
				camera.CFrame, camera.Focus, camera.FieldOfView = own[1], own[2], own[3]
				mine = nil
			end
		end
		local function draw()
			view.goal = goal()
			take()
			-- A script of the game that sets the camera after this one.
			task.defer(function()
				if mine then
					take()
				end
			end)
		end
		local name = `ReniumView {HttpService:GenerateGUID(false)}`
		RunService:BindToRenderStep(name, Enum.RenderPriority.Last.Value + 1000, draw)
		local drawing = RunService.RenderStepped:Connect(draw)
		local drawn = RunService.PreAnimation:Connect(give)
		table.insert(view.undo, function()
			RunService:UnbindFromRenderStep(name)
			drawing:Disconnect()
			drawn:Disconnect()
			give()
		end)
	end

	local function hold(view, camera, goal)
		local kind, frame, focus, fov = camera.CameraType, camera.CFrame, camera.Focus, camera.FieldOfView
		table.insert(view.undo, function()
			camera.CameraType = kind
			camera.CFrame = frame
			camera.Focus = focus
			if camera.FieldOfView ~= fov then
				context.set(camera, "FieldOfView", fov)
			end
		end)
		view.goal = goal()
		camera.CameraType = Enum.CameraType.Scriptable
		camera.CFrame = view.goal
		camera.Focus = CFrame.new(view.look)
		if camera.FieldOfView ~= view.fov then
			context.set(camera, "FieldOfView", view.fov)
		end
	end

	local function undo(view)
		local failed
		for index = #view.undo, 1, -1 do
			local ok, reason = pcall(view.undo[index])
			failed = failed or not ok and tostring(reason) or nil
		end
		return failed
	end

	-- Waits for what `shown` is drawn with, and says so where some is not here.
	local function loading(shown): string?
		local left = context.load(shown, LOADING_SECONDS)
		return if left > 0 then `{left} of its meshes and textures are still loading, so take the picture again` else nil
	end

	local function finish(token)
		local view = views[token]
		views[token] = nil
		return undo(view)
	end

	-- The eyes of a player who stands on `path`, or on the `spawn` nearest to
	-- `near`, looking the way it faces, and a word on which spawn that is.
	local function eyesOn(path: string, near: Vector3?): (CFrame, string?)
		local on, problem, note = nil, nil, nil
		if string.lower(path) == "spawn" then
			local spawns = {}
			for _, spawn in workspace:QueryDescendants("SpawnLocation") do
				if spawn.Enabled then
					table.insert(spawns, spawn)
				end
			end
			if near then
				table.sort(spawns, function(a, b)
					return (a.Position - near).Magnitude < (b.Position - near).Magnitude
				end)
			end
			on, problem = spawns[1], "Workspace has no enabled SpawnLocation; --from takes the path of what a player stands on, or X,Z"
			note = if #spawns > 1 then `from {context.pathOf(on)}, {if near then "the nearest" else "the first"} of {#spawns} spawns` else nil
		else
			on, problem = context.find(path)
		end
		if on == nil then
			error(problem, 0)
		end
		local box, size = context.box(on, if on:IsA("BasePart") then { on } else nil)
		if box == nil then
			error(`{context.pathOf(on)} has no visible parts to stand on`, 0)
		end
		return CFrame.new(Vector3.yAxis * size.Y / 2 + EYES) * box, note
	end

	-- X, Z is where the eyes of a player are who stands there.
	local function pointOf(value, option: string): Vector3
		if numbers(value, 2) then
			local ground = context.ground(value[1], value[2])
			return if ground then ground + EYES else error(`there is no ground at {value[1]},{value[2]}{if RunService:IsRunning() then " on this client" else ""}; {option} X,Y,Z takes a point in the air`, 0)
		end
		assert(numbers(value, 3), `{option} takes X,Y,Z, or X,Z for a player's eyes there`)
		return Vector3.new(value[1], value[2], value[3])
	end

	-- Follows for a recording how the target or the camera moves and, if asked,
	-- the sounds, and tells both for the seconds of its video.
	local function watch(view, params, target)
		local from = context.unixMs()
		local function follow(report, stop)
			if report then
				table.insert(view.undo, stop)
			end
			return report
		end
		local motion = if target or params.lookAt == nil then follow(context.motion.watch(target)) else nil
		local sounds = if params.sounds then follow(context.sounds()) else nil
		function view.report(startedUnixMs: number?, seconds: number?)
			local start, said = ((startedUnixMs or from) - from) / 1000, {}
			if motion then
				said.lines, said.motion = motion(start, seconds or math.huge)
			end
			if sounds then
				said.sounds, said.soundsWrong = sounds(start, seconds or math.huge)
			end
			return said
		end
	end

	-- Shows an animation beside every map, as rows of poses or for a recording
	-- as it runs, with the camera in front of it.
	local function showStrip(params, view, camera, target)
		local aspect, kept = shapeOf(camera, params)
		local from = if params.position then target:GetPivot():PointToObjectSpace(pointOf(params.position, "--from")) else STRIP_FROM
		local strip = context.motion.strip(target, params.play, camera, SHELF, math.atan2(from.X, -from.Z), aspect, params.watch)
		table.insert(view.undo, strip.remove)
		view.restart = strip.restart
		local fov = shows(view, params.fov or STRIP_LENS, kept)
		local height = math.asin(from.Unit.Y)
		local out = Vector3.new(0, math.sin(height), -math.cos(height))
		local start = CFrame.lookAt(strip.box * (out * BridgeView.distance(strip.size / 2, out, fov, aspect)), strip.box.Position)
		return function()
			view.look = strip.box.Position
			return start
		end, { ok = true, lookAt = context.motion.nameOf(target), lines = strip.lines, motion = strip.facts, note = loading(strip.model) }
	end

	-- Shows things from all sides beside every map, each side on a copy turned to
	-- the camera and so far away that it fills its share of the picture: one or
	-- two of them in rows of four, more with a row for each.
	local function showAround(params, view, camera, target)
		light(view.undo, camera)
		local things, count = context.things(target), 0
		local last = math.min(#things, params.around + MOST_AROUND - 1)
		local shown = last - params.around + 1
		if shown < 1 then
			error(`{context.pathOf(target)} has {#things} things with visible parts, so none with the number {params.around}`, 0)
		end
		local columns = if shown > 2 then #SIDES else #SIDES / 2
		local lines = shown * #SIDES / columns
		-- With the sun behind the camera no side that it sees is dark.
		local eye = CFrame.lookAt(SHELF.Position, SHELF.Position - game:GetService("Lighting"):GetSunDirection())
		local compass = game:GetService("CoreGui"):FindFirstChild("ViewSelectorScreenGui")
		if compass then
			put(view.undo, compass, "Enabled", false)
		end
		local shape = shapeOf(camera, params)
		local tall = math.tan(math.rad(AROUND_LENS) / 2)
		local shelf, names = Instance.new("Model"), {}
		for index = params.around, last do
			local thing = things[index]
			local size
			if #thing:GetDescendants() > MOST_COPIED then
				error(`{context.pathOf(thing)} has more than {MOST_COPIED} parts and other instances: name a thing in it`, 0)
			end
			for _, side in SIDES do
				local slot = standIn(thing) or error(`{context.pathOf(thing)} cannot be copied`, 0)
				size = slot.size
				for _, part in slot.model:GetDescendants() do
					if part:IsA("BasePart") then
						part.CastShadow = false
					end
				end
				local across, down = (count % columns + 0.5) / columns, (count // columns + 0.5) / lines
				local way = eye:VectorToWorldSpace(Vector3.new((2 * across - 1) * tall * shape, (1 - 2 * down) * tall, -1)).Unit
				local far = BridgeView.distance(size / 2, side.Unit, AROUND_LENS, shape * lines / columns, 1 / lines)
				local from = CFrame.lookAt(SHELF.Position + way * (far - 1), SHELF.Position + way * far, eye.YVector)
				local place = from * CFrame.lookAt(side.Unit, Vector3.zero):Inverse()
				slot.model:PivotTo(place * slot.box:ToObjectSpace(slot.model:GetPivot()))
				slot.model.Parent = shelf
				count += 1
			end
			table.insert(names, `{thing.Name} {math.round(size.X)}x{math.round(size.Y)}x{math.round(size.Z)}`)
		end
		table.insert(view.undo, function()
			context.move(shelf, nil)
			shelf:Destroy()
		end)
		context.move(shelf, camera)
		local notes = {
			`each from the front, the right, behind, the left{if columns == #SIDES then ", " else "; under it from "}above in front, above behind, below in front, below behind`,
		}
		table.insert(notes, loading(shelf))
		if #things > 1 then
			table.insert(notes, `from the top, with the studs of each: {table.concat(names, ", ")}`)
		end
		if #things > shown then
			table.insert(notes, `things {params.around} to {last} of {#things}{if last < #things then `; --around {last + 1} shows the next` else ""}`)
		end
		view.fov, view.look = AROUND_LENS, SHELF.Position + eye.LookVector
		return function()
			return eye
		end, { ok = true, lookAt = context.pathOf(target), note = table.concat(notes, "; ") }
	end

	-- A window in the background draws fewer frames than its game runs.
	local function drawn(frames: number)
		local count, deadline = 0, os.clock() + DRAWING_SECONDS
		local drawing = RunService.RenderStepped:Connect(function()
			count += 1
		end)
		repeat
			RunService.Heartbeat:Wait()
		until count >= frames or os.clock() > deadline
		drawing:Disconnect()
		-- A slow computer gives the picture of what it drew by then.
		if count < math.min(frames, 3) then
			error("Studio draws no 3D view now: show its window, with the view as the active tab, and retry", 0)
		end
	end

	local function show(view, camera, goal)
		if RunService:IsRunning() and RunService:IsClient() then
			lend(view, camera, goal)
		else
			hold(view, camera, goal)
		end
		drawn(view.frames)
		return view.actual or camera.CFrame
	end

	local function prepare(params, view)
		if params.size or params.level then
			view.device = context.enlarge(view.undo, params.size, params.level)
		end
		view.frames = if params.level then LEVEL_FRAMES else 3
		local camera = assert(workspace.CurrentCamera, "No CurrentCamera is available")
		-- In Edit nobody plays with the interface over what is looked at.
		if params.hideUi or params.play or params.around or not RunService:IsRunning() and (params.path or params.lookAt or params.stand) then
			hideInterface(view.undo)
		end
		if params.light then
			light(view.undo, camera)
		end
		if params.path == nil and params.lookAt == nil and params.stand == nil then
			if params.watch then
				watch(view, params, nil)
			end
			if params.hideUi or params.light or params.level then
				drawn(view.frames)
			end
			local near = if params.watch and RunService:IsRunning() then context.inTheWay(camera) else nil
			return { ok = true, note = if near then `the camera: {near}` else nil }
		end
		local target, shown, box, size, inner, solid
		local origin, notes, player = Vector3.zero, {}, nil
		if params.path then
			local problem
			if params.visit then
				target, notes, player = context.visit.bring(params, view.undo, function(thing, character)
					local at, reach, middle, core = context.box(thing)
					return at and at * sideOf(params, camera, thing, character, at, reach, middle, core).position
				end)
			else
				target, problem = context.find(params.path)
			end
			target = target or params.play and context.motion.character(params.path)
			if target == nil then
				error(problem, 0)
			end
			if params.play or params.around then
				local goal, result = (if params.play then showStrip else showAround)(params, view, camera, target)
				show(view, camera, goal)
				return result
			end
			local path = context.pathOf(target)
			local screen = if target:IsA("ScreenGui") then target else target:FindFirstAncestorOfClass("ScreenGui")
			if screen then
				error(`{path} is on a screen, not in the world; \`rbx sc --preview {context.pathOf(screen)}\` shows it`, 0)
			end
			shown = target
			if target ~= workspace and not target:IsDescendantOf(workspace) then
				shown, notes[1] = shelve(target, view, camera)
				origin = SHELF.Position
			end
			if shown then
				box, size, inner, solid = context.box(shown)
			end
			view.effects = if shown then context.effects.of(shown) else {}
			if target:IsA("Terrain") then
				error(`{path} is all of the ground: --look-at X,Z shows it at one place, \`rbx terrain\` draws and judges the whole`, 0)
			elseif box == nil then
				error(`{path} has no visible parts or effects {if RunService:IsRunning() then "on this client " else ""}to look at`, 0)
			end
			table.insert(notes, loading(shown))
		elseif params.lookAt then
			box, size = CFrame.new(pointOf(params.lookAt, "--look-at")), Vector3.one * 12
		end
		local from = if params.position then origin + pointOf(params.position, "--from") else nil
		if params.stand then
			local stand, note = eyesOn(params.stand, box and box.Position)
			from, box = stand.Position, box or stand * CFrame.new(0, 0, -20)
			table.insert(notes, note)
		end
		local offset, toward, fov = nil, Vector3.zero, params.fov or camera.FieldOfView
		if from then
			offset = box:PointToObjectSpace(from)
			local hidden = hiddenFrom(shown, box, if shown then size else Vector3.zero, offset)
			if hidden then
				table.insert(notes, `{context.pathOf(hidden)} hides {if shown then "it" else "that point"} from there`)
			end
		else
			local chosen = sideOf(params, camera, shown, player, box, size, inner, solid)
			fov, offset, toward = chosen.fov, chosen.position, chosen.at or toward
			if chosen.within then
				table.insert(notes, if chosen.hidden then `from inside it, as {context.pathOf(chosen.hidden)} hides it from outside` else "from inside it")
			elseif chosen.hidden then
				table.insert(notes, `{context.pathOf(chosen.hidden)} hides part of it from every side; this is the clearest`)
			end
		end
		local _, kept = shapeOf(camera, params)
		fov = shows(view, fov, kept)
		local away = math.round(offset.Magnitude)
		local clear = params.clear or from == nil and away > HAZY
		if clear then
			local before = #view.undo
			clearAir(view.undo, camera)
			if #view.undo > before then
				table.insert(notes, `without the haze or fog of the place, which hides what is {away} studs away`)
			end
		end
		if away > LOWEST_QUALITY_DRAWS and params.watch then
			table.insert(notes, `a low render quality does not draw what is {away} studs away; \`rbx gfx max\` does`)
		elseif away > LOWEST_QUALITY_DRAWS and not (params.size or params.level) then
			local own = context.level()
			if own > 0 and own < context.bestLevel then
				table.insert(notes, `drawn at graphics level {context.bestLevel}, not at the {own} that is set, as a low one does not draw what is {away} studs away; --level {own} keeps it`)
			end
			context.enlarge(view.undo, nil, context.bestLevel)
			view.frames = LEVEL_FRAMES
		end
		local start = CFrame.lookAt(box * offset, box * toward)
		local pivot = if shown and shown:IsA("PVInstance") and from == nil then shown:GetPivot().Position else nil
		local function goal()
			local moved = if pivot then shown:GetPivot().Position - pivot else Vector3.zero
			view.look = box * toward + moved
			return start + moved
		end
		local actual = show(view, camera, goal)
		local near = context.inTheWay(camera, actual, view.fov)
		if near and shown == nil then
			table.insert(notes, `the camera: {near}`)
		end
		local look, place = actual.LookVector, actual.Position - origin
		if params.watch then
			watch(view, params, target)
		end
		local effect, full = context.effects.tell(view.effects, false)
		if shown ~= target then
			task.wait(full)
		end
		return {
			ok = true,
			lookAt = if target then context.pathOf(target) else nil,
			from = { place.X, place.Y, place.Z },
			at = if origin == Vector3.zero then { view.look.X, view.look.Y, view.look.Z } else nil,
			fov = fov,
			clear = clear or nil,
			held = (actual.Position - view.goal.Position).Magnitude < 1 and look:Dot(view.goal.LookVector) > 0.999,
			note = if #notes > 0 then table.concat(notes, "; ") else nil,
			effect = effect,
		}
	end

	-- What the picture shows at `points`, each its share of the width and height.
	local function shownAt(points, view)
		local camera = workspace.CurrentCamera
		local tall = math.tan(math.rad(view.fov or camera.FieldOfView) / 2)
		local wide = tall * camera.ViewportSize.X / camera.ViewportSize.Y
		local blocker = blockerFor(view.actual or camera.CFrame)
		local names = {}
		for index, point in points do
			local across, down = point[1], point[2]
			local shown = context.element(across, down)
				or blocker(Vector3.zero, Vector3.new((2 * across - 1) * wide, (1 - 2 * down) * tall, -1) * FARTHEST)
			names[index] = if shown then context.pathOf(shown) else "the sky"
		end
		return { ok = true, names = names }
	end

	local api = {}

	function api.cameraCapture(params, _sessionGeneration, leaseId)
		if params.action == "name" then
			return shownAt(params.points, views[params.token] or {})
		elseif params.action == "restore" then
			local view = views[params.token]
			local report = if view then view.report else ended[params.token]
			if view == nil and report == nil then
				return { ok = false, error = "Camera capture token is stale" }
			elseif view and view.leaseId ~= nil and view.leaseId ~= leaseId then
				return { ok = false, error = "Camera capture token belongs to another request" }
			end
			ended[params.token] = nil
			local failed = if view then finish(params.token) else nil
			local said = if report then report(params.startedUnixMs, params.seconds) else {}
			said.ok, said.error = failed == nil, failed
			return said
		elseif params.action == "play" then
			local view = views[params.token]
			if view == nil then
				return { ok = false, error = "Camera capture token is stale" }
			end
			if view.restart then
				view.restart()
			end
			context.effects.play(view.effects, function(...)
				if views[params.token] == view then
					put(view.undo, ...)
				end
			end)
			local at = context.unixMs()
			return { ok = true, actionUnixMs = at, effect = context.effects.tell(view.effects, true) }
		elseif params.action ~= "prepare" then
			return { ok = false, error = "cameraCapture action must be prepare, name, play or restore" }
		end
		local active = 0
		for _ in views do
			active += 1
		end
		if active >= 8 then
			return { ok = false, error = "Too many camera captures are active" }
		end
		local token = HttpService:GenerateGUID(false)
		local view = { undo = {}, effects = {}, leaseId = if params.seconds then nil else leaseId }
		views[token] = view
		if params.watch then
			table.insert(view.undo, context.keepReal())
		end
		local ok, result = pcall(prepare, params, view)
		if not ok then
			finish(token)
			return { ok = false, error = tostring(result) }
		end
		task.delay(params.seconds or LONGEST, function()
			if views[token] then
				ended = { [token] = view.report }
				finish(token)
			end
		end)
		result.token, result.device = token, view.device
		if params.watch and RunService:IsRunning() then
			result.ahead = workspace:GetServerTimeNow() - context.unixMs() / 1000
		end
		if params.watch then
			result.level = context.level()
		end
		return result
	end

	-- The copy of a stored place that a view shows, or with `make` a new one,
	-- what each instance of it is a copy of, and what removes a new one.
	function api.standIn(place, make: boolean?)
		for _, view in views do
			if view.place == place then
				return view.copy, view.originals
			end
		end
		if not make then
			return nil
		end
		local view = { undo = {} }
		shelve(place, view, assert(workspace.CurrentCamera, "No CurrentCamera is available"))
		return view.copy, view.originals, function()
			undo(view)
		end
	end

	function api.release(leaseId: string?): number
		local released = 0
		for token, view in table.clone(views) do
			if leaseId == nil or view.leaseId == leaseId then
				finish(token)
				released += 1
			end
		end
		return released
	end

	return api
end

return BridgeView
