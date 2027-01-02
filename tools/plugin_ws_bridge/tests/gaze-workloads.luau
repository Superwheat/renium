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
	local frames = 0
	local function frame()
		clock += FRAME
		frames += 1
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
	return { gaze = gaze, camera = camera, frame = frame, count = function() return frames end, rests = function()
		return next(bound) == nil and #physics.connected + #heartbeat.connected == 0 and camera.CameraType == Enum.CameraType.Custom
	end }
end

local Touch, Computer = Enum.DevTouchCameraMovementMode, Enum.DevComputerCameraMovementMode
for name, case in {
	["a phone"] = { true, Touch.UserChoice, Enum.TouchCameraMovementMode.Default , pictures = 3 },
	["a phone whose player chose Follow"] = { true, Touch.UserChoice, Enum.TouchCameraMovementMode.Follow , pictures = 3 },
	["a phone in a game that wants Follow"] = { true, Touch.Follow, Enum.TouchCameraMovementMode.Classic , pictures = 3 },
	["a phone with the Classic camera"] = { true, Touch.Classic, Enum.TouchCameraMovementMode.Default , pictures = 2 },
	["a computer"] = { false, Computer.UserChoice, Enum.ComputerCameraMovementMode.Default , pictures = 2 },
	["a computer in a game that wants Follow"] = { false, Computer.Follow, Enum.ComputerCameraMovementMode.Default , pictures = 3 },
} do
	local behind = Vector3.new(3, 4, 20)
	local function sees(there)
		return (behind - HEAD).Unit:Dot(there.camera.CFrame.LookVector) > 0.999
	end
	local there = player(table.unpack(case))
	local from = there.count()
	there.gaze.turn(there.camera, behind - HEAD)
	assert(there.count() - from == case.pictures, `{name}: {there.count() - from} pictures until the turn is drawn`)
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

-- `look at` in Play: where the view turns to for a point, a part and an element
-- of a screen or of a sign, and what it says is in its middle then.
do
	local source = string.gsub(fs.readFile("tools/plugin_ws_bridge/BridgeRuntimeApi.module.luau"), "\r\n", "\n")
	local first = assert(source:find("\t\tfunction hand.look(", 1, true))
	local after = assert(source:find("\t\t-- While the game holds the mouse, the engine takes only", first, true))
	local camera = { CameraType = Enum.CameraType.Custom, ViewportPointToRay = function(_, x, y) return { Direction = `ray {x} {y}` } end }
	local firstPerson, held, stopped, turned, depth = false, false, 0, nil, 1
	local aim, under, problem = {}, {}, nil
	local game = {}
	local function thing(name, isGui, parent) return { name = name, Parent = parent, IsA = function() return isGui end, IsDescendantOf = function(_, other) return other == game or other == parent end } end
	local sign = thing("Sign")
	local layer = { Parent = sign }
	local hand = {}
	luau.load(source:sub(first, after - 1), { environment = {
		hand = hand, game = game, workspace = { CurrentCamera = camera }, Enum = Enum, Vector3 = Vector3, LOOK_SECONDS = 2, OVER_THE_HEAD = 0.1, operationGeneration = 7,
		BridgeGaze = { middleOf = function() return Vector3.new(0, 0, -10) end, pivot = function() return Vector3.zero end, isFirstPerson = function() return firstPerson end, create = function()
			local toward
			return { follow = function(call) toward = call end, settle = function(_, wait) turned = toward(camera) wait() end, isHeld = function() return held end, stop = function() stopped += 1 end }
		end },
		RunService = { Heartbeat = { Wait = function() end } }, assertOperationOwnership = function(generation) assert(generation == 7) if problem then error(problem, 0) end end,
		mouseHeld = function() return false end, layerOf = function(one) return one.layer or layer end, canvasOf = function(one) return one end, standsInWorld = function(one) return one == layer end,
		guiPlace = function(_, canvas) assert(canvas == layer) return { X = 40, Y = 30 }, nil, depth end, viewportCutout = function() return { X = 4, Y = 10 } end,
		worldBox = function(one) assert(one == sign) return { Position = Vector3.new(0, 10, 0) } end, viewportCenter = function() return "middle" end,
		aimAtGui = function() return aim end, aimAtWorld = function() return aim end, underPointer = function() return under end, pathOf = function(one) return one.name end,
	} })()
	local button, part = thing("Button", true), thing("Door")
	assert(hand.look(button) == "its middle is on nothing, not on Button" and turned == "ray 36 20", "an element on the screen")
	depth = -1
	aim = { position = "there" }
	assert(hand.look(button) == "on Button" and turned == Vector3.new(0, 9, 0), "one behind the view: its sign, over the head")
	firstPerson = true
	assert(hand.look(part) == "its middle is on nothing, not on Door" and turned == Vector3.new(0, 0, -10), "a part")
	aim.position = "middle"
	assert(hand.look(part) == "on Door")
	aim, under = {}, { part = thing("Wall") }
	assert(hand.look(Vector3.new(3, 0, 0)) == "on Wall" and turned == Vector3.new(3, 0, 0), "a point")
	assert(hand.look(part) == "its middle is on Wall, not on Door")
	held = true
	assert(hand.look(part) == "the game moves the camera itself and takes no mouse now: its middle is on Wall")
	aim = { problem = "Wall is before it", center = "far" }
	assert(hand.look(part) == "Wall is before it", "what stands before it")
	aim, under = {}, { gui = button }
	assert(hand.look(sign) == "on Sign", "a name over it is part of it")
	problem = "stopped"
	local before = stopped
	local ok, told = pcall(hand.look, part)
	assert(not ok and told == "stopped" and stopped == before + 1, "a run that ends gives the camera back")
end
-- A game that puts its camera back itself: that is found out, and the view is
-- turned again once the game lets go of it. A camera that only shakes is no such.
do
	local there = player(false, Computer.UserChoice, Enum.ComputerCameraMovementMode.Default)
	local camera, held, taken = there.camera, true, 0
	local fixed = camera.CFrame
	local function frame()
		there.frame()
		if held then camera.CFrame = fixed end
	end
	local toward = Vector3.new(6, 2, 3)
	local gaze = there.gaze.create({ take = function() taken += 1 return false end, letGo = function() taken -= 1 end })
	local function look() return toward end
	gaze.follow(look, 0.16)
	assert(not gaze.settle(2, frame) and gaze.isHeld() and there.count() < 30 and taken == 1, `given up on after {there.count()} frames`)
	gaze.stop()
	held = false
	gaze.follow(look, 0.16)
	gaze.follow(look, 0.16)
	assert(gaze.settle(2, frame) and toward.Unit:Dot(camera.CFrame.LookVector) > 0.999, "turned once the game lets go")
	local shakes = 1
	for _ = 1, 120 do
		frame()
		shakes = -shakes
		camera.CFrame = CFrame.lookAlong(camera.CFrame.Position, camera.CFrame.LookVector + Vector3.new(shakes * 2e-4, 0, 0))
		gaze.check()
	end
	assert(not gaze.isHeld(), "a camera that shakes a little")
	gaze.stop()
	assert(there.rests() and taken == 0, "nothing stays connected")

	local Gaze = there.gaze
	local function seen(away, kind)
		return { CameraType = kind, Focus = CFrame.new(HEAD), CFrame = CFrame.lookAlong(HEAD + Vector3.new(0, 0, away), Vector3.new(0, 0, -1)) }
	end
	local Custom, Scriptable = Enum.CameraType.Custom, Enum.CameraType.Scriptable
	assert(Gaze.isFirstPerson(seen(0.5, Custom)) and not Gaze.isFirstPerson(seen(12, Custom)), "whose eyes it is seen through")
	assert(Gaze.pivot(seen(12, Custom)) == HEAD and Gaze.pivot(seen(0.5, Custom)) ~= HEAD and Gaze.pivot(seen(12, Scriptable)) ~= HEAD, "what the view turns around")
end
