-- Turns a player's view as a hand on the mouse does: it sets off gently, goes
-- on evenly and comes to rest on what it looks at.
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")
local UserInputService = game:GetService("UserInputService")

local BridgeGaze = {}

local STEP_NAME = "ReniumGaze"
local QUICKEST = math.rad(420)
local STEEPEST = math.rad(78)
-- What a turn has to change before its lack says that the game holds the view.
local TOLD_TURN = math.rad(0.25)
local REFUSED_FRAMES = 6
local FIRST_GAIN = 0.004
local GAIN_FRAMES = 4
local DEAF_WAY = 160

local function anglesOf(look: Vector3): (number, number)
	return math.atan2(-look.X, -look.Z), math.asin(math.clamp(look.Y, -1, 1))
end

local function lookOf(yaw: number, pitch: number): Vector3
	return Vector3.new(-math.sin(yaw) * math.cos(pitch), math.sin(pitch), -math.cos(yaw) * math.cos(pitch))
end

local function wrapped(angle: number): number
	return (angle + math.pi) % (2 * math.pi) - math.pi
end

-- How far to go of `gap` in this frame, and how fast that is.
local function eased(gap: number, speed: number, smooth: number, seconds: number): (number, number)
	local rate = 2 / smooth
	local x = rate * seconds
	local decay = 1 / (1 + x + 0.48 * x * x + 0.235 * x * x * x)
	local most = QUICKEST * smooth
	local back = math.clamp(-gap, -most, most)
	local drive = (speed + rate * back) * seconds
	return (back + drive) * decay - back, (speed - rate * drive) * decay
end

-- Whether the camera is Roblox's Follow one, which phones have: it looks again
-- in the next frame where it looked before, unless a finger turned it.
local function turnsBack(camera): boolean
	if camera.CameraType == Enum.CameraType.Scriptable then
		return false
	end
	local player, touch = Players.LocalPlayer, UserInputService.TouchEnabled
	local mode = (if touch then player.DevTouchCameraMode else player.DevComputerCameraMode).Name
	if mode ~= "UserChoice" then
		return mode == "Follow"
	end
	local settings = UserSettings():GetService("UserGameSettings")
	local chosen = (if touch then settings.TouchCameraMovementMode else settings.ComputerCameraMovementMode).Name
	return chosen == "Follow" or touch and chosen == "Default"
end

-- Such a camera forgets where it looked while its type is another one, and
-- goes on from how it finds the view. It is that during the physics of each
-- frame, until the function this returns is called.
local function keepTurns(): () -> ()
	local was = nil
	local camera
	local function giveBack()
		if was and camera.CameraType == Enum.CameraType.Scriptable then
			camera.CameraType = was
		end
		was = nil
	end
	local before = RunService.PreSimulation:Connect(function()
		camera = workspace.CurrentCamera
		if was == nil and turnsBack(camera) then
			was = camera.CameraType
			camera.CameraType = Enum.CameraType.Scriptable
		end
	end)
	local after = RunService.Heartbeat:Connect(giveBack)
	return function()
		before:Disconnect()
		after:Disconnect()
		giveBack()
	end
end

-- Turns the view at once.
function BridgeGaze.turn(camera, look: Vector3)
	local was = if turnsBack(camera) then camera.CameraType else nil
	if was then
		camera.CameraType = Enum.CameraType.Scriptable
	end
	camera.CFrame = CFrame.lookAt(camera.CFrame.Position, camera.CFrame.Position + look)
	RunService.RenderStepped:Wait()
	if was then
		if camera.CameraType == Enum.CameraType.Scriptable then
			camera.CameraType = was
		end
		RunService.RenderStepped:Wait()
	end
	RunService.RenderStepped:Wait()
end

-- Where the view turns around: the head of who is watched from behind, or the
-- eye itself.
function BridgeGaze.pivot(camera): Vector3
	local eye, focus = camera.CFrame.Position, camera.Focus.Position
	local behind = camera.CameraType ~= Enum.CameraType.Scriptable and (focus - eye).Magnitude > 1.5
	return if behind and (focus - eye).Unit:Dot(camera.CFrame.LookVector) > 0.9 then focus else eye
end

function BridgeGaze.isFirstPerson(camera): boolean
	local eye, focus = camera.CFrame.Position, camera.Focus.Position
	return (focus - eye).Magnitude < 1.5
end

-- Where one looks to see all of a thing: somebody in the face.
function BridgeGaze.middleOf(target): Vector3
	if target:IsA("Model") then
		local head = target:FindFirstChildOfClass("Humanoid") and target:FindFirstChild("Head")
		return if head then head.Position else target:GetBoundingBox().Position
	end
	return target.Position
end

-- `hand` moves the mouse where the game turns the camera itself: `take()` says
-- whether it holds it, `turnBy(way)` moves it and `letGo()` gives it back.
function BridgeGaze.create(hand)
	local gaze = {}
	local mode, aim, giveBack = nil, nil, nil
	local smooth = 0.2
	local yawSpeed, pitchSpeed, gap = 0, 0, 0
	local told, refused = nil, 0
	local gain, sent, seen, rest = Vector2.new(FIRST_GAIN, FIRST_GAIN), {}, Vector2.zero, Vector2.zero
	local total, lastYaw, lastPitch = Vector2.zero, nil, nil

	local function choose()
		local camera = workspace.CurrentCamera
		if camera.CameraType ~= Enum.CameraType.Scriptable and mode == nil then
			return "set"
		end
		return if hand.take() then "mouse" else "none"
	end

	-- The camera follows the mouse some frames late, by an amount of its own.
	local function learn(yaw, pitch)
		if lastYaw then
			seen += Vector2.new(-wrapped(yaw - lastYaw), -(pitch - lastPitch))
		end
		lastYaw, lastPitch = yaw, pitch
		table.insert(sent, total)
		local before = if #sent > GAIN_FRAMES then table.remove(sent, 1) else nil
		if before == nil then
			return
		end
		local x = if math.abs(before.X) > 12 then math.clamp(seen.X / before.X, 1e-4, 0.05) else nil
		local y = if math.abs(before.Y) > 12 then math.clamp(seen.Y / before.Y, 1e-4, 0.05) else nil
		gain = gain:Lerp(Vector2.new(x or y or gain.X, y or x or gain.Y), 0.3)
		if before.Magnitude > DEAF_WAY and seen.Magnitude < TOLD_TURN then
			mode = "none"
		end
	end

	local function step(seconds: number)
		local camera = workspace.CurrentCamera
		local yaw, pitch = anglesOf(camera.CFrame.LookVector)
		if told then
			local missed = math.abs(wrapped(told.yaw - yaw)) + math.abs(told.pitch - pitch)
			refused = if missed > 0.6 * told.turned then refused + 1 else 0
			told = nil
			if refused >= REFUSED_FRAMES then
				mode = "held"
			end
		end
		if mode == "mouse" then
			learn(yaw, pitch)
		end
		local toward = if aim then aim(camera) else nil
		if toward == nil or toward.Magnitude < 0.01 then
			yawSpeed, pitchSpeed, gap = 0, 0, 0
			return
		end
		local toYaw, toPitch = anglesOf(toward.Unit)
		toPitch = math.clamp(toPitch, -STEEPEST, STEEPEST)
		local across, along = wrapped(toYaw - yaw), toPitch - pitch
		gap = math.max(math.abs(across) * math.cos(pitch), math.abs(along))
		local turn, tilt
		turn, yawSpeed = eased(across, yawSpeed, smooth, seconds)
		tilt, pitchSpeed = eased(along, pitchSpeed, smooth, seconds)
		if mode == "set" then
			local turned = math.abs(turn) + math.abs(tilt)
			if turned > 1e-5 then
				camera.CFrame = CFrame.lookAlong(camera.CFrame.Position, lookOf(yaw + turn, pitch + tilt))
				told = if turned > TOLD_TURN then { yaw = yaw + turn, pitch = pitch + tilt, turned = turned } else nil
			end
		elseif mode == "mouse" then
			rest += Vector2.new(-turn / gain.X, -tilt / gain.Y)
			local way = Vector2.new(math.round(rest.X), math.round(rest.Y))
			if way ~= Vector2.zero and hand.turnBy(way) then
				rest -= way
				total += way
			end
		end
	end

	-- Turns the view along what `toward(camera)` gives each frame. Every
	-- `calm` seconds or so it does most of what is left.
	function gaze.follow(toward, calm: number)
		aim, smooth = toward, calm
		if giveBack == nil then
			giveBack = keepTurns()
			mode = mode or choose()
			RunService:BindToRenderStep(STEP_NAME, Enum.RenderPriority.Camera.Value - 1, step)
		end
	end

	-- To be asked from time to time: a camera that takes no turn is one the
	-- game moves itself, by the mouse if it holds that.
	function gaze.check()
		if mode == "held" then
			told, refused = nil, 0
			mode = choose()
		end
	end

	-- Whether the view cannot be turned, for the game holds it.
	function gaze.isHeld(): boolean
		return mode == "none"
	end

	-- Waits until the view rests on what it follows, and says whether it does.
	function gaze.settle(seconds: number, wait: () -> ()): boolean
		local deadline, frames = os.clock() + seconds, 0
		repeat
			wait()
			gaze.check()
			frames = if gap < math.rad(0.6) then frames + 1 else 0
		until frames >= 3 or gaze.isHeld() or os.clock() > deadline
		return frames >= 3
	end

	function gaze.stop()
		aim = nil
		if giveBack then
			RunService:UnbindFromRenderStep(STEP_NAME)
			giveBack()
			giveBack = nil
			yawSpeed, pitchSpeed, told, refused = 0, 0, nil, 0
			if mode == "mouse" or mode == "none" then
				hand.letGo()
			end
			mode = nil
		end
	end

	return gaze
end

return BridgeGaze
