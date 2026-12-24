local BridgeView = {}

local MARGIN = 1.15
local NEAREST = 2
local LONGEST = 75
local AROUND = { 25, -25, 60, -60, 0, 120, -120, 155, -155 }
local STANDING = { 15, 35, 60 }
local FLAT = { 40, 65, 15 }
local SAMPLES = {
	Vector3.zero,
	Vector3.new(0, 0.8, 0), Vector3.new(0, -0.7, 0),
	Vector3.new(0.8, 0.3, 0), Vector3.new(-0.8, 0.3, 0),
	Vector3.new(0, 0.3, 0.8), Vector3.new(0, 0.3, -0.8),
}

-- How far from the middle of a box a camera looking along `-out` stands so
-- that all of the box is in the picture.
function BridgeView.distance(half: Vector3, out: Vector3, fov: number, aspect: number): number
	local up = Vector3.yAxis
	local right = up:Cross(out).Unit
	up = out:Cross(right)
	local tall = math.tan(math.rad(fov) / 2)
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
-- effects may reach into the ground.
function BridgeView.choose(size: Vector3, fov: number?, aspect: number, blocker, inner: Vector3?, solid: Vector3?)
	local half = size / 2
	local middle, core = inner or Vector3.zero, (solid or size) / 2
	local heights = if size.Y < 0.25 * math.max(size.X, size.Z) then FLAT else STANDING
	local best
	for _, lens in if fov then { fov } else { 70, 100 } do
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

-- `context`: `find(path)` gives an instance or nil and an error, `box(target)`
-- the place and size of its visible parts with their effects and then the
-- middle and size of the parts alone, `set` writes a property without a Live
-- Sync change.
function BridgeView.create(context)
	local RunService = game:GetService("RunService")
	local HttpService = game:GetService("HttpService")
	local views = {}

	local function blockerFor(target, box: CFrame)
		local params = RaycastParams.new()
		params.IgnoreWater = true
		if target then
			params:AddToFilter(target)
		end
		return function(from: Vector3, to: Vector3)
			local start = box * from
			local way = box * to - start
			for _ = 1, 20 do
				local hit = workspace:Raycast(start, way, params)
				if hit == nil then
					return nil
				elseif hit.Instance.Transparency < 0.8 then
					return hit.Instance
				end
				params:AddToFilter(hit.Instance)
			end
			return nil
		end
	end

	local function hideInterface(undo)
		local function hide(object, property)
			local ok, was = pcall(function()
				return object[property]
			end)
			if ok and was == true and pcall(context.set, object, property, false) then
				table.insert(undo, function()
					if object.Parent ~= nil then
						context.set(object, property, true)
					end
				end)
			end
		end
		local player = game:GetService("Players").LocalPlayer
		if not RunService:IsRunning() or player == nil then
			hide(game:GetService("StarterGui"), "ShowDevelopmentGui")
			return
		end
		for _, holder in { player:FindFirstChildOfClass("PlayerGui"), game:GetService("CoreGui") } do
			for _, screen in holder:GetChildren() do
				if screen:IsA("ScreenGui") then
					hide(screen, "Enabled")
				end
			end
		end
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

	local function finish(token)
		local view = views[token]
		views[token] = nil
		local failed
		for index = #view.undo, 1, -1 do
			local ok, reason = pcall(view.undo[index])
			failed = failed or not ok and tostring(reason) or nil
		end
		return failed
	end

	local function prepare(params, view)
		local camera = assert(workspace.CurrentCamera, "No CurrentCamera is available")
		if params.hideUi then
			hideInterface(view.undo)
		end
		if params.path == nil and params.lookAt == nil then
			RunService.Heartbeat:Wait()
			RunService.Heartbeat:Wait()
			return { ok = true }
		end
		assert(params.lookAt == nil or numbers(params.lookAt, 3), "--look-at takes a path or X,Y,Z")
		assert(params.position == nil or numbers(params.position, 3), "--from takes X,Y,Z")
		local target, box, size, inner, solid
		if params.path then
			local problem
			target, problem = context.find(params.path)
			assert(target, problem)
			box, size, inner, solid = context.box(target)
			assert(box, `{context.pathOf(target)} has no visible parts {if RunService:IsRunning() then "on this client " else ""}to look at`)
		else
			box, size = CFrame.new(params.lookAt[1], params.lookAt[2], params.lookAt[3]), Vector3.one * 12
		end
		local viewport = camera.ViewportSize
		local offset, note
		if params.position then
			view.fov = params.fov or camera.FieldOfView
			offset = box:PointToObjectSpace(Vector3.new(params.position[1], params.position[2], params.position[3]))
		else
			local chosen = BridgeView.choose(size, params.fov, viewport.X / math.max(viewport.Y, 1), blockerFor(target, box), inner, solid)
			view.fov, offset = chosen.fov, chosen.position
			if chosen.hidden then
				note = `{context.pathOf(chosen.hidden)} hides part of it from every side; this is the clearest`
			end
		end
		local start = CFrame.lookAt(box * offset, box.Position)
		local pivot = if target and target:IsA("PVInstance") and params.position == nil then target:GetPivot().Position else nil
		local function goal()
			local moved = if pivot then target:GetPivot().Position - pivot else Vector3.zero
			view.look = box.Position + moved
			return start + moved
		end
		if RunService:IsRunning() and RunService:IsClient() then
			lend(view, camera, goal)
		else
			hold(view, camera, goal)
		end
		for _ = 1, 3 do
			RunService.Heartbeat:Wait()
		end
		local actual = view.actual or camera.CFrame
		local look = actual.LookVector
		return {
			ok = true,
			lookAt = if target then context.pathOf(target) else nil,
			from = { actual.X, actual.Y, actual.Z },
			fov = view.fov,
			held = (actual.Position - view.goal.Position).Magnitude < 1 and look:Dot(view.goal.LookVector) > 0.999,
			note = note,
		}
	end

	local api = {}

	function api.cameraCapture(params, _sessionGeneration, leaseId)
		if params.action == "restore" then
			local view = views[params.token]
			if view == nil then
				return { ok = false, error = "Camera capture token is stale" }
			elseif view.leaseId ~= nil and view.leaseId ~= leaseId then
				return { ok = false, error = "Camera capture token belongs to another request" }
			end
			local failed = finish(params.token)
			return { ok = failed == nil, error = failed }
		elseif params.action ~= "prepare" then
			return { ok = false, error = "cameraCapture action must be prepare or restore" }
		end
		local active = 0
		for _ in views do
			active += 1
		end
		if active >= 8 then
			return { ok = false, error = "Too many camera captures are active" }
		end
		local token = HttpService:GenerateGUID(false)
		local view = { undo = {}, leaseId = if params.seconds then nil else leaseId }
		views[token] = view
		local ok, result = pcall(prepare, params, view)
		if not ok then
			finish(token)
			return { ok = false, error = tostring(result) }
		end
		task.delay(params.seconds or LONGEST, function()
			if views[token] then
				finish(token)
			end
		end)
		result.token = token
		return result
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
