local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local Vector3, Enum = roblox.Vector3, roblox.Enum
-- Lune's own turns the wrong way when it looks back.
local CFrame = {
	new = function(at) return { Position = at } end,
	lookAlong = function(at, look) return { Position = at, LookVector = look.Unit } end,
	lookAt = function(at, there) return { Position = at, LookVector = (there - at).Unit } end,
}
local FRAME = 1 / 60
local HEAD = Vector3.new(0, 4.5, 0)

-- A player whose camera is Roblox's own. In the Follow mode it goes back to
-- where it was unless a finger turned it or its type was another one meanwhile.
-- Neither the mode nor the player's own choice can be changed from a client.
local function player(touch, dev, chosen)
	local clock, bound = 0, {}
	local localPlayer = table.freeze({ DevTouchCameraMode = dev, DevComputerCameraMode = dev })
	local camera = { CameraType = Enum.CameraType.Custom, Focus = CFrame.new(HEAD), CFrame = CFrame.lookAlong(Vector3.new(0, 4.5, 12), Vector3.new(0, 0, -1)) }
	local last = nil
	local function event()
		local connected = {}
		return {
			fire = function()
				for _, callback in table.clone(connected) do
					callback()
				end
				last = if camera.CameraType == Enum.CameraType.Custom then last else nil
			end,
			Connect = function(_, callback)
				table.insert(connected, callback)
				return { Disconnect = function() table.remove(connected, assert(table.find(connected, callback))) end }
			end,
			connected = connected,
		}
	end
	local physics, heartbeat = event(), event()
	local function follows()
		local mode = if touch then localPlayer.DevTouchCameraMode else localPlayer.DevComputerCameraMode
		if mode.Name == "UserChoice" then
			return chosen.Name == "Follow" or touch and chosen.Name == "Default"
		end
		return mode.Name == "Follow"
	end
	local function frame()
		clock += FRAME
		for _, action in table.clone(bound) do
			action(FRAME)
		end
		if camera.CameraType ~= Enum.CameraType.Custom then
			last = nil
			return FRAME
		end
		local look = camera.CFrame.LookVector
		if last and follows() then
			local flat = Vector3.new(last.X, 0, last.Z).Unit
			look = (flat * math.sqrt(1 - look.Y ^ 2) + Vector3.new(0, look.Y, 0)).Unit
		end
		last = look
		camera.CFrame = CFrame.lookAlong(HEAD - look * 12, look)
		physics.fire()
		heartbeat.fire()
		return FRAME
	end
	local services = {
		Players = { LocalPlayer = localPlayer },
		UserInputService = { TouchEnabled = touch },
		RunService = {
			RenderStepped = { Wait = frame },
			PreSimulation = physics,
			Heartbeat = heartbeat,
			BindToRenderStep = function(_, name, _, action) bound[name] = action end,
			UnbindFromRenderStep = function(_, name) bound[name] = nil end,
		},
	}
	local gaze = luau.load(fs.readFile("tools/plugin_ws_bridge/BridgeGaze.module.luau"), {
		environment = {
			game = { GetService = function(_, name) return services[name] end },
			UserSettings = function()
				return { GetService = function() return { TouchCameraMovementMode = chosen, ComputerCameraMovementMode = chosen } end }
			end,
			workspace = { CurrentCamera = camera },
			os = { clock = function() return clock end },
			Enum = Enum,
			Vector3 = Vector3,
			Vector2 = roblox.Vector2,
			CFrame = CFrame,
		},
	})()
	frame()
	return { gaze = gaze, camera = camera, frame = frame, rests = function()
		return next(bound) == nil and #physics.connected + #heartbeat.connected == 0 and camera.CameraType == Enum.CameraType.Custom
	end }
end

local Touch, Computer = Enum.DevTouchCameraMovementMode, Enum.DevComputerCameraMovementMode
for name, case in {
	["a phone"] = { true, Touch.UserChoice, Enum.TouchCameraMovementMode.Default },
	["a phone whose player chose Follow"] = { true, Touch.UserChoice, Enum.TouchCameraMovementMode.Follow },
	["a phone in a game that wants Follow"] = { true, Touch.Follow, Enum.TouchCameraMovementMode.Classic },
	["a phone with the Classic camera"] = { true, Touch.Classic, Enum.TouchCameraMovementMode.Default },
	["a computer"] = { false, Computer.UserChoice, Enum.ComputerCameraMovementMode.Default },
	["a computer in a game that wants Follow"] = { false, Computer.Follow, Enum.ComputerCameraMovementMode.Default },
} do
	local behind = Vector3.new(3, 4, 20)
	local function sees(there)
		return (behind - HEAD).Unit:Dot(there.camera.CFrame.LookVector) > 0.999
	end
	local there = player(table.unpack(case))
	there.gaze.turn(there.camera, behind - HEAD)
	for _ = 1, 30 do
		there.frame()
	end
	assert(sees(there) and there.rests(), `{name} turns at once to what is behind`)

	there = player(table.unpack(case))
	local gaze = there.gaze.create({ take = function() return false end })
	gaze.follow(function(camera)
		return behind - there.gaze.pivot(camera)
	end, 0.16)
	assert(gaze.settle(2, there.frame), `{name} comes to rest on what is behind`)
	gaze.stop()
	gaze.stop()
	for _ = 1, 30 do
		there.frame()
	end
	assert(sees(there) and there.rests(), `{name} still looks there afterwards`)
end

-- A game that turns its camera by the mouse, some frames late and as much as it
-- likes: the hand finds out how much, and gives up on one that heeds nothing.
for name, case in { ["a quick camera"] = { 0.012, 2 }, ["a slow one"] = { 0.0015, 3 }, ["a camera of its own"] = { 0, 1 } } do
	local heeds, late = table.unpack(case)
	local there = player(false, Computer.UserChoice, Enum.ComputerCameraMovementMode.Default)
	local camera, ways, frames, given = there.camera, {}, 0, 0
	camera.CameraType = Enum.CameraType.Scriptable
	local yaw, pitch = 0, 0
	local hand = {
		take = function() return true end,
		letGo = function() given += 1 end,
		turnBy = function(way) ways[frames + late] = (ways[frames + late] or roblox.Vector2.zero) + way return true end,
	}
	local function frame()
		frames += 1
		there.frame()
		local way = ways[frames]
		if way then
			yaw -= way.X * heeds
			pitch -= way.Y * heeds
			camera.CFrame = CFrame.lookAlong(camera.CFrame.Position, Vector3.new(-math.sin(yaw) * math.cos(pitch), math.sin(pitch), -math.cos(yaw) * math.cos(pitch)))
		end
	end
	local toward = Vector3.new(6, 2, 3)
	local gaze = there.gaze.create(hand)
	gaze.follow(function() return toward end, 0.16)
	local rests = gaze.settle(4, frame)
	if heeds > 0 then
		assert(rests and toward.Unit:Dot(camera.CFrame.LookVector) > 0.999, `{name} comes to rest on it`)
	else
		assert(not rests and gaze.isHeld() and frames < 60, `{name} is given up on, after {frames} frames`)
	end
	gaze.stop()
	assert(given == 1, `{name}: the mouse is given back`)
end
print("The view turns and stays with each of Roblox's cameras")

-- Somebody is looked at in the face, a model in its middle and a part where it is.
do
	local middleOf = player(true, Touch.UserChoice, Enum.TouchCameraMovementMode.Default).gaze.middleOf
	local function model(more)
		return {
			IsA = function(_, class) return class == "Model" end,
			FindFirstChildOfClass = function(_, class) return if class == "Humanoid" then more.humanoid else nil end,
			FindFirstChild = function(_, name) return if name == "Head" then more.head else nil end,
			GetBoundingBox = function() return CFrame.new(Vector3.new(1, 2, 3)), Vector3.one end,
		}
	end
	local head = { Position = Vector3.new(0, 9, 0) }
	assert(middleOf(model({ humanoid = {}, head = head })) == head.Position, "the face of somebody")
	assert(middleOf(model({ head = head })) == Vector3.new(1, 2, 3), "a model whose part is called Head")
	assert(middleOf(model({ humanoid = {} })) == Vector3.new(1, 2, 3), "somebody without a head")
	assert(middleOf({ IsA = function() return false end, Position = Vector3.new(7, 8, 9) }) == Vector3.new(7, 8, 9), "a part")
end
