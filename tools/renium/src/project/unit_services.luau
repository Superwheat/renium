-- The services and classes a test without Studio finds at work: frames,
-- tweens, players, events between scripts, data stores, sounds and so on.
-- What is not here says that it needs Studio.
local kit = ...
local host, needsStudio, library, HELD = kit.host, kit.needsStudio, kit.library, kit.HELD
local typeof, type, rawType = kit.typeof, kit.type, kit.rawType
local of, methods, getters, setters, after = kit.of, kit.methods, kit.getters, kit.setters, kit.after
local get, put, fire, tell, newNode, newSignal, isA = kit.get, kit.put, kit.fire, kit.tell, kit.newNode, kit.newSignal, kit.isA

local function service(name)
	return of(methods, name), of(getters, name)
end
local function gives(value)
	return function()
		return value
	end
end
local function nothing() end

-- Meshes and pictures that scripts make: a part that few tests load.
local Assets = service("AssetService")
local editables
for _, name in
	{
		"CreateEditableImage",
		"CreateEditableImageAsync",
		"CreateEditableMesh",
		"CreateEditableMeshAsync",
		"CreateMeshPartAsync",
		"CreateDataModelContentAsync",
	}
do
	Assets[name] = function(_, ...)
		editables = editables or host.part("editables")(kit)
		return editables[name](...)
	end
end

function Assets.CreateSurfaceAppearanceAsync(_, content)
	local made = newNode("SurfaceAppearance")
	for name, map in content do
		put(made, `{name}Content`, map)
	end
	return made
end

local Stats, StatsGet = service("Stats")
Stats.GetMemoryUsageMbForTag = gives(0)
function StatsGet.InstanceCount()
	return #game:GetDescendants() + 1
end
local isToldOfDrawing = false
for _, name in
	{
		"FrameTime",
		"RenderCPUFrameTime",
		"RenderGPUFrameTime",
		"SceneDrawcallCount",
		"SceneTriangleCount",
		"ShadowsDrawcallCount",
		"ShadowsTriangleCount",
		"UI2DDrawcallCount",
		"UI2DTriangleCount",
		"UI3DDrawcallCount",
		"UI3DTriangleCount",
	}
do
	StatsGet[name] = function()
		if not isToldOfDrawing then
			isToldOfDrawing = true
			kit.note(`Nothing is drawn offline, so Stats.{name} and the like are 0: measure them in Play`)
		end
		return 0
	end
end

-- The game -------------------------------------------------------------------

local Game, GameGet = service("DataModel")
function Game.GetService(node, name)
	local id = host.service(tostring(name))
	if id == nil then
		error(`'{name}' is not a valid Service name`, 2)
	end
	local found = kit.nodeOf(id)
	found[HELD].isService = true
	local children = node[HELD].children
	if children and not table.find(children, found) then
		table.insert(children, found)
	end
	return found
end
Game.FindService, Game.getService, Game.service = Game.GetService, Game.GetService, Game.GetService
Game.IsLoaded = gives(true)
Game.BindToClose = nothing
function GameGet.Workspace()
	return workspace
end
for name, value in { PlaceId = 0, GameId = 0, CreatorId = 0, PlaceVersion = 0, JobId = "", PrivateServerId = "", PrivateServerOwnerId = 0 } do
	GameGet[name] = gives(value)
end

function GameGet.RunService(node)
	return node:GetService("RunService")
end

local Workspace, WorkspaceGet = service("Workspace")
Workspace.GetServerTimeNow = kit.epoch
WorkspaceGet.DistributedGameTime = kit.now
function WorkspaceGet.Terrain(node)
	local terrain = node:FindFirstChildOfClass("Terrain")
	if terrain == nil then
		terrain = newNode("Terrain")
		terrain.Parent = node
	end
	return terrain
end
function WorkspaceGet.CurrentCamera(node, state)
	if state.camera == nil then
		local camera = node:FindFirstChildOfClass("Camera")
		if camera == nil then
			camera = newNode("Camera")
			camera.Parent = node
		end
		state.camera = camera
		if kit.side ~= "server" then
			put(camera, "CameraType", Enum.CameraType.Custom)
		end
	end
	return state.camera
end
of(setters, "Workspace").CurrentCamera = function(node, value, state)
	local before = WorkspaceGet.CurrentCamera(node, state)
	state.camera = value
	if value and value ~= before then
		value[HELD].values.ViewportSize = before[HELD].values.ViewportSize
		tell(state, "of CurrentCamera")
	end
end

local Registry = service("SharedTableRegistry")
local registered = {}
function Registry.GetSharedTable(_, name)
	registered[name] = registered[name] or SharedTable.new()
	return registered[name]
end
function Registry.SetSharedTable(_, name, value)
	registered[name] = value
end
local userSettings
of(getters, "UserSettings").GameSettings = function()
	userSettings = userSettings or newNode("UserGameSettings")
	return userSettings
end
of(methods, "UserSettings").GetService = function(node)
	return node.GameSettings
end
of(methods, "UserSettings").IsUserFeatureEnabled = gives(false)
of(methods, "DataStoreOptions").SetExperimentalFeatures = nothing

-- Frames ---------------------------------------------------------------------

local Run, RunGet = service("RunService")
local frameSignals, bound = {}, {}
for _, name in { "RenderStepped", "PreRender", "PreAnimation", "Stepped", "PreSimulation", "PostSimulation", "Heartbeat" } do
	local signal = newSignal(name)
	signal.isDirect = true
	signal.onLeft = kit.leaveFrames
	function signal.onJoined()
		if name == "RenderStepped" and kit.side == "server" then
			table.clear(signal.list)
			error("RenderStepped event can only be used from local scripts", 0)
		end
		kit.joinFrames()
	end
	frameSignals[name] = signal
	RunGet[name] = gives(signal)
end
function Run.IsStudio()
	return true
end
Run.IsRunning, Run.IsEdit = gives(true), gives(false)
function Run.IsServer()
	return kit.side ~= "client"
end
Run.IsRunMode = Run.IsServer
function Run.IsClient()
	return kit.side == "client"
end
function Run.BindToRenderStep(_, name, priority, run)
	if kit.side == "server" then
		error("BindToRenderStep can only be called from the client", 2)
	end
	kit.joinFrames()
	table.insert(bound, { name = name, at = if typeof(priority) == "EnumItem" then priority.Value else priority, run = run })
	-- Equal ones stay in the order they came in.
	local index = #bound
	while index > 1 and bound[index - 1].at > bound[index].at do
		bound[index - 1], bound[index] = bound[index], bound[index - 1]
		index -= 1
	end
end
function Run.UnbindFromRenderStep(_, name)
	for index = #bound, 1, -1 do
		if bound[index].name == name then
			table.remove(bound, index)
			kit.leaveFrames()
		end
	end
end
local playing = {}
local moveTweens
local function phase(name, ...)
	fire(frameSignals[name], ...)
	kit.drain()
end
function kit.beforeWaits(passed)
	if kit.side ~= "server" then
		for _, one in table.clone(bound) do
			task.spawn(one.run, passed)
			kit.drain()
		end
		phase("RenderStepped", passed)
		phase("PreRender", passed)
	end
	phase("PreAnimation", passed)
	phase("Stepped", kit.now(), passed)
	phase("PreSimulation", passed)
	phase("PostSimulation", passed)
end
function kit.afterWaits(passed)
	if next(playing) then
		moveTweens(passed)
		kit.drain()
	end
	phase("Heartbeat", passed)
end

-- Tweens ---------------------------------------------------------------------

local function out(ease)
	return function(x)
		return 1 - ease(1 - x)
	end
end
local EASES = {
	Linear = function(x)
		return x
	end,
	Sine = function(x)
		return 1 - math.cos(x * math.pi / 2)
	end,
	Back = function(x)
		return x * x * (2.70158 * x - 1.70158) + 0
	end,
	Exponential = function(x)
		return if x <= 0 then 0 else 2 ^ (10 * (x - 1))
	end,
	Circular = function(x)
		return 1 - math.sqrt(math.max(1 - x * x, 0))
	end,
	Elastic = function(x)
		return if x <= 0 then 0 elseif x >= 1 then 1 else 2 ^ (10 * (x - 1)) * math.cos(6.5 * math.pi * (1 - x))
	end,
	Bounce = out(function(x)
		if x < 1 / 2.75 then
			return 7.5625 * x * x
		elseif x < 2 / 2.75 then
			return 7.5625 * (x - 1.5 / 2.75) ^ 2 + 0.75
		elseif x < 2.5 / 2.75 then
			return 7.5625 * (x - 2.25 / 2.75) ^ 2 + 0.9375
		end
		return 7.5625 * (x - 2.625 / 2.75) ^ 2 + 0.984375
	end),
}
for power, name in { [2] = "Quad", [3] = "Cubic", [4] = "Quart", [5] = "Quint" } do
	EASES[name] = function(x)
		return x ^ power
	end
end
local function eased(x, style, direction)
	x = math.clamp(x, 0, 1)
	local ease, way = EASES[style.Name], direction.Name
	if ease == nil then
		return nil
	elseif way == "In" then
		return ease(x)
	elseif way == "Out" then
		return 1 - ease(1 - x)
	end
	return if x < 0.5 then ease(2 * x) / 2 else 1 - ease(2 - 2 * x) / 2
end
local Tweens = service("TweenService")
function Tweens.GetValue(_, x, style, direction)
	return eased(x, style, direction)
		or error("TweenService:GetValue does not support Enum.EasingStyle.Spring or Enum.EasingStyle.Bezier", 2)
end
local BLENDS = {
	number = function(from, to, share)
		return from + (to - from) * share
	end,
	UDim = function(from, to, share)
		return UDim.new(from.Scale + (to.Scale - from.Scale) * share, from.Offset + (to.Offset - from.Offset) * share)
	end,
}
local function lerped(from, to, share)
	return from:Lerp(to, share)
end
for _, kind in { "Vector3", "Vector2", "UDim2", "Color3", "CFrame" } do
	BLENDS[kind] = lerped
end
local CALLED = { number = "float", CFrame = "CoordinateFrame", boolean = "bool" }
function Tweens.Create(_, target, info, goals)
	if typeof(target) ~= "Instance" then
		error(`Unable to cast {if target == nil then "nil" else typeof(target)} to Object`, 2)
	elseif typeof(info) ~= "TweenInfo" then
		error(`Unable to cast {if type(info) == "number" then "double" else typeof(info)} to TweenInfo`, 2)
	end
	for name, goal in goals do
		local works, value = pcall(function()
			return target[name]
		end)
		if not works or typeof(value) == "Instance" or typeof(value) == "RBXScriptSignal" then
			error(`TweenService:Create no property named '{name}' for object '{target.Name}'`, 2)
		end
		local kind, given = typeof(value), typeof(goal)
		if BLENDS[kind] == nil then
			if kind == "boolean" or kind == "EnumItem" or kind == "Rect" then
				needsStudio(`A tween of {target.ClassName}.{name}`)
			end
			error(`TweenService:Create property named '{name}' on object '{target.Name}' is not a data type that can be tweened`, 2)
		elseif kind ~= given then
			error(
				`TweenService:Create property named '{name}' cannot be tweened due to type mismatch (property is a '{CALLED[kind] or kind}', but given type is '{CALLED[given] or given}')`,
				2
			)
		end
	end
	if eased(0, info.EasingStyle, info.EasingDirection) == nil then
		needsStudio(`A tween with {info.EasingStyle}`)
	end
	local tween = newNode("Tween")
	local state = tween[HELD]
	state.values.Instance, state.values.TweenInfo, state.values.PlaybackState = target, info, Enum.PlaybackState.Begin
	state.goals = table.clone(goals)
	return tween
end
local function enter(tween, name)
	put(tween, "PlaybackState", Enum.PlaybackState[name])
end
local function finish(tween, name)
	local state = tween[HELD]
	state.from = nil
	if playing[tween] then
		playing[tween] = nil
		kit.leaveFrames()
	end
	enter(tween, name)
	tell(state, "Completed", Enum.PlaybackState[name])
end
local Tween = of(methods, "TweenBase")
function Tween.Play(tween)
	local state = tween[HELD]
	if playing[tween] then
		return
	end
	local target = state.values.Instance
	for other in table.clone(playing) do
		if other[HELD].values.Instance == target then
			for name in state.goals do
				if other[HELD].goals[name] ~= nil and playing[other] then
					finish(other, "Cancelled")
				end
			end
		end
	end
	if state.from == nil then
		state.from, state.passed = {}, 0
		for name in state.goals do
			state.from[name] = target[name]
		end
	end
	state.order = kit.count()
	playing[tween] = true
	kit.joinFrames()
	enter(tween, if state.passed < state.values.TweenInfo.DelayTime then "Delayed" else "Playing")
end
function Tween.Pause(tween)
	if playing[tween] then
		playing[tween] = nil
		kit.leaveFrames()
		enter(tween, "Paused")
	end
end
function Tween.Cancel(tween)
	if playing[tween] or tween[HELD].from then
		finish(tween, "Cancelled")
	end
end
function moveTweens(passed)
	local list = {}
	for tween in playing do
		table.insert(list, tween)
	end
	table.sort(list, function(one, other)
		return one[HELD].order < other[HELD].order
	end)
	for _, tween in list do
		local state = tween[HELD]
		local info = state.values.TweenInfo
		state.passed += passed
		local at = state.passed - info.DelayTime
		if not playing[tween] or at < -1e-6 then
			continue
		elseif state.values.PlaybackState.Name == "Delayed" then
			enter(tween, "Playing")
		end
		local once = info.Time * (if info.Reverses then 2 else 1)
		local isDone = info.RepeatCount >= 0 and at >= once * (info.RepeatCount + 1) - 1e-6
		local share = if info.Time <= 0 then 1 else at % once / info.Time
		if isDone then
			share = if info.Reverses then 0 else 1
		elseif share > 1 then
			share = 2 - share
		end
		local eased = eased(share, info.EasingStyle, info.EasingDirection)
		for name, goal in state.goals do
			local from = state.from[name]
			state.values.Instance[name] = if share == 1 then goal else BLENDS[typeof(goal)](from, goal, eased)
		end
		if isDone then
			finish(tween, "Completed")
		end
	end
end
local Debris = service("Debris")
function Debris.AddItem(_, item, seconds)
	task.delay(seconds or 10, function()
		item:Destroy()
	end)
end
Debris.addItem = Debris.AddItem

-- Events between scripts -----------------------------------------------------

local BindableEvent = of(methods, "BindableEvent")
function BindableEvent.Fire(node, ...)
	kit.fireCopies(kit.signalOf(node[HELD], "Event"), false, ...)
end
BindableEvent.fire = BindableEvent.Fire
-- Calls what a script set as `name`, once there is one, with copies of what
-- was given, and hands back copies of what it answers.
local function call(node, name, isRemote, ...)
	local state = node[HELD]
	while not (state.callbacks and state.callbacks[name]) do
		state.callers = state.callers or {}
		table.insert(state.callers, coroutine.running())
		function state.onCallback()
			local callers = state.callers
			state.callers = {}
			for _, thread in callers do
				task.defer(thread)
			end
		end
		coroutine.yield()
	end
	return kit.carry(isRemote, state.callbacks[name](kit.carry(isRemote, ...)))
end
of(methods, "BindableFunction").Invoke = function(node, ...)
	return call(node, "OnInvoke", false, ...)
end
local Remote, RemoteFunction = {}, of(methods, "RemoteFunction")
methods.RemoteEvent, methods.UnreliableRemoteEvent, methods.BaseRemoteEvent = Remote, Remote, Remote
local function sender(node, name)
	return kit.player() or error(`{name} can only be called from the client`, 3)
end
local function receiver(player, name)
	if player == nil then
		error("Argument 1 missing or nil", 3)
	elseif typeof(player) ~= "Instance" or not isA(player, "Player") then
		error(`{name}: player argument must be a Player object`, 3)
	end
end
function Remote.FireServer(node, ...)
	local from = sender(node, "FireServer")
	kit.fireCopies(kit.signalOf(node[HELD], "OnServerEvent"), true, from, ...)
end
function Remote.FireClient(node, player, ...)
	receiver(player, "FireClient")
	kit.fireCopies(kit.signalOf(node[HELD], "OnClientEvent"), true, ...)
end
function Remote.FireAllClients(node, ...)
	kit.fireCopies(kit.signalOf(node[HELD], "OnClientEvent"), true, ...)
end
function RemoteFunction.InvokeServer(node, ...)
	return call(node, "OnServerInvoke", true, sender(node, "InvokeServer"), ...)
end
function RemoteFunction.InvokeClient(node, player, ...)
	receiver(player, "InvokeClient")
	return call(node, "OnClientInvoke", true, ...)
end

-- Players and characters -----------------------------------------------------

local Players, PlayersGet = service("Players")
local joined = {}
-- The parts of an avatar without anything on it: name, size, where it is from
-- the HumanoidRootPart and whether it collides.
local RIG = {
	{ "HumanoidRootPart", 2, 2, 1, 0, 0, 0, true },
	{ "LeftHand", 0.984, 0.316, 1.028, -1.5, -0.85, 0, false },
	{ "RightHand", 0.984, 0.316, 1.028, 1.5, -0.85, 0, false },
	{ "LeftLowerArm", 1.001, 1.118, 1.002, -1.5, -0.224, 0, false },
	{ "RightLowerArm", 1.001, 1.118, 1.002, 1.5, -0.224, 0, false },
	{ "LeftUpperArm", 1.001, 1.242, 1.002, -1.5, 0.369, 0, false },
	{ "RightUpperArm", 1.001, 1.242, 1.002, 1.5, 0.369, 0, false },
	{ "LeftFoot", 1.009, 0.312, 1.001, -0.5, -2.85, 0, false },
	{ "LeftLowerLeg", 0.993, 1.301, 0.973, -0.5, -2.201, 0, false },
	{ "UpperTorso", 1.943, 1.698, 1.004, 0, 0.2, 0, true },
	{ "LeftUpperLeg", 0.993, 1.363, 0.973, -0.5, -1.421, 0, false },
	{ "RightFoot", 1.009, 0.312, 1.001, 0.5, -2.85, 0, false },
	{ "RightLowerLeg", 0.993, 1.301, 0.973, 0.5, -2.201, 0, false },
	{ "LowerTorso", 1.991, 0.401, 1.004, 0, -0.8, 0, true },
	{ "RightUpperLeg", 0.993, 1.363, 0.973, 0.5, -1.421, 0, false },
	{ "Head", 1.159, 1.182, 1.161, 0, 1.586, 0, true },
}
-- What a player and a character have from the properties of StarterPlayer.
local FROM_STARTER = {
	Player = "AutoJumpEnabled CameraMaxZoomDistance CameraMinZoomDistance CameraMode DevCameraOcclusionMode DevComputerCameraMode=DevComputerCameraMovementMode DevComputerMovementMode DevEnableMouseLock=EnableMouseLockOption DevTouchCameraMode=DevTouchCameraMovementMode DevTouchMovementMode HealthDisplayDistance NameDisplayDistance",
	Humanoid = "BreakJointsOnDeath=CharacterBreakJointsOnDeath HealthDisplayDistance JumpHeight=CharacterJumpHeight JumpPower=CharacterJumpPower MaxSlopeAngle=CharacterMaxSlopeAngle NameDisplayDistance UseJumpPower=CharacterUseJumpPower WalkSpeed=CharacterWalkSpeed",
}
local function fromStarter(node)
	local starter = game:GetService("StarterPlayer")
	for name, other in string.gmatch(FROM_STARTER[node.ClassName], "(%a+)=?(%a*)") do
		put(node, name, get(starter, if other == "" then name else other))
	end
end
local function character(player)
	local starter = game:GetService("StarterPlayer")
	local own = starter:FindFirstChild("StarterCharacter")
	local model = if own then own:Clone() else newNode("Model")
	model.Name = player.Name
	local spawn = workspace:FindFirstChildWhichIsA("SpawnLocation", true)
	local at = CFrame.new(0, 3.192, 0)
	if spawn then
		at = spawn.CFrame + Vector3.new(0, spawn.Size.Y / 2 + 3.192, 0)
	end
	if own then
		model:PivotTo(at)
		return model
	end
	for _, one in RIG do
		local part = newNode(if one[1] == "HumanoidRootPart" then "Part" else "MeshPart")
		part.Name = one[1]
		part.Size = Vector3.new(one[2], one[3], one[4])
		part.CFrame = at * CFrame.new(one[5], one[6], one[7])
		part.CanCollide = one[8]
		if one[1] == "HumanoidRootPart" then
			part.Transparency = 1
		end
		part.Parent = model
	end
	local kept = starter:FindFirstChild("StarterHumanoid")
	local humanoid = if kept then kept:Clone() else newNode("Humanoid")
	if not kept then
		fromStarter(humanoid)
	end
	humanoid.Name, humanoid.DisplayName = "Humanoid", player.DisplayName
	humanoid.HipHeight, humanoid.RigType = 2.192, Enum.HumanoidRigType.R15
	humanoid.Parent = model
	newNode("Animator").Parent = humanoid
	model.PrimaryPart = model.HumanoidRootPart
	return model
end
local function copyInto(from, into)
	for _, child in if from then from:GetChildren() else {} do
		local copy = child:Clone()
		if copy then
			copy.Parent = into
		end
	end
end
local Player = of(methods, "Player")
function Player.LoadCharacterAsync(player)
	local old = get(player, "Character")
	if old then
		old:Destroy()
		tell(player[HELD], "CharacterRemoving", old)
	end
	local model = character(player)
	put(player, "Character", model)
	model.Parent = workspace
	copyInto(game:GetService("StarterPlayer"):FindFirstChildOfClass("StarterCharacterScripts"), model)
	if kit.side == "client" then
		put(workspace.CurrentCamera, "CameraSubject", model:FindFirstChildOfClass("Humanoid"))
	end
	tell(player[HELD], "CharacterAdded", model)
end
Player.LoadCharacter = Player.LoadCharacterAsync
function Player.DistanceFromCharacter(player, at)
	local model = get(player, "Character")
	local head = model and model:FindFirstChild("Head")
	return if head then vector.magnitude(head.Position - at) else 0
end
function Player.Kick(player)
	player:Destroy()
end
function Player.GetMouse()
	needsStudio("Player:GetMouse")
end
-- A player who joins, with a character that stands on the first SpawnLocation.
function kit.join()
	local number = #joined + 1
	local player = newNode("Player")
	table.insert(joined, player)
	player.Name = `Player{number}`
	put(player, "DisplayName", player.Name)
	put(player, "UserId", -number)
	put(player, "AccountAge", 0)
	fromStarter(player)
	for _, class in { "PlayerGui", "Backpack", "PlayerScripts", "StarterGear" } do
		if class ~= "PlayerScripts" or kit.side == "client" then
			newNode(class).Parent = player
		end
	end
	copyInto(game:GetService("StarterPack"), player.Backpack)
	if kit.side == "client" then
		copyInto(game:GetService("StarterGui"), player.PlayerGui)
		copyInto(game:GetService("StarterPlayer"):FindFirstChildOfClass("StarterPlayerScripts"), player.PlayerScripts)
	end
	local players = game:GetService("Players")
	player.Parent = players
	tell(players[HELD], "PlayerAdded", player)
	if get(players, "CharacterAutoLoads") ~= false then
		Player.LoadCharacterAsync(player)
	end
	return player
end
-- Those who joined for one test script are gone in the next.
function kit.start()
	for _, player in joined do
		local model = get(player, "Character")
		if model then
			model:Destroy()
		end
		player:Destroy()
	end
	table.clear(joined)
end
-- The player a test runs as, or the first of those that joined.
function kit.player()
	if joined[1] == nil and kit.side == "client" then
		kit.join()
	end
	return joined[1]
end
function kit.playerAt(number)
	kit.player()
	while #joined < number do
		kit.join()
	end
	return joined[number]
end
function PlayersGet.LocalPlayer()
	return if kit.side == "client" then kit.player() else nil
end
PlayersGet.MaxPlayers = gives(12)
PlayersGet.PreferredPlayers = PlayersGet.MaxPlayers
function Players.GetPlayers(node)
	kit.player()
	local found = {}
	for _, child in node:GetChildren() do
		if isA(child, "Player") then
			table.insert(found, child)
		end
	end
	return found
end
Players.getPlayers = Players.GetPlayers
PlayersGet.NumPlayers = function(node)
	return #Players.GetPlayers(node)
end
function Players.GetPlayerByUserId(node, id)
	for _, player in Players.GetPlayers(node) do
		if get(player, "UserId") == id then
			return player
		end
	end
	return nil
end
function Players.GetPlayerFromCharacter(node, model)
	for _, player in Players.GetPlayers(node) do
		if model ~= nil and get(player, "Character") == model then
			return player
		end
	end
	return nil
end
Players.playerFromCharacter = Players.GetPlayerFromCharacter

local Humanoid, HumanoidSet = of(methods, "Humanoid"), of(setters, "Humanoid")
function HumanoidSet.Health(node, value, state)
	local before = get(node, "Health")
	value = math.clamp(value, 0, get(node, "MaxHealth"))
	put(node, "Health", value)
	if value ~= before then
		tell(state, "HealthChanged", value)
		if value <= 0 and not state.isDead and kit.isIn(node, workspace) then
			state.isDead = true
			tell(state, "Died")
		elseif value > 0 and state.isDead then
			-- Who died stays dead.
			task.delay(0, function()
				node.Health = 0
			end)
		end
	end
end
function Humanoid.TakeDamage(node, amount)
	local model = node.Parent
	if model and model:FindFirstChildWhichIsA("ForceField") then
		return
	end
	node.Health = get(node, "Health") - amount
end
Humanoid.takeDamage = Humanoid.TakeDamage
of(getters, "Humanoid").RootPart = function(node)
	return node.Parent and node.Parent:FindFirstChild("HumanoidRootPart")
end
function Humanoid.GetState(node)
	return if node[HELD].isDead then Enum.HumanoidStateType.Dead else Enum.HumanoidStateType.Running
end
function Humanoid.SetStateEnabled(node, item, isOn)
	node[HELD].off = node[HELD].off or {}
	node[HELD].off[item] = not isOn
end
function Humanoid.GetStateEnabled(node, item)
	return not (node[HELD].off and node[HELD].off[item])
end
function Humanoid.UnequipTools(node)
	local player = game:GetService("Players"):GetPlayerFromCharacter(node.Parent)
	for _, child in node.Parent:GetChildren() do
		if isA(child, "Tool") then
			child.Parent = if player then player.Backpack else nil
			tell(child[HELD], "Unequipped")
		end
	end
end
function Humanoid.EquipTool(node, tool)
	Humanoid.UnequipTools(node)
	tool.Parent = node.Parent
	tell(tool[HELD], "Equipped")
end

-- The camera -----------------------------------------------------------------

local Camera, CameraGet = service("Camera")
-- What a server has for a screen, and a camera that is not the current one.
local function isScreen(camera)
	return kit.side ~= "server" and camera == workspace.CurrentCamera
end
function CameraGet.ViewportSize(camera)
	return if isScreen(camera) then Vector2.new(1280, 720) else Vector2.one
end
local function lens(camera)
	local size = camera.ViewportSize
	return get(camera, "CFrame"), size, math.tan(math.rad(get(camera, "FieldOfView")) / 2)
end
function Camera.WorldToViewportPoint(camera, at)
	local frame, size, high = lens(camera)
	local seen = frame:PointToObjectSpace(at)
	local deep = -seen.Z
	local scale = size.Y / 2 / (high * deep)
	local point = Vector3.new(size.X / 2 + seen.X * scale, size.Y / 2 - seen.Y * scale, deep)
	return point, deep > 0 and point.X >= 0 and point.X <= size.X and point.Y >= 0 and point.Y <= size.Y
end
function Camera.ViewportPointToRay(camera, x, y, deep)
	local frame, size, high = lens(camera)
	local way = Vector3.new((x - size.X / 2) / (size.Y / 2) * high, (size.Y / 2 - y) / (size.Y / 2) * high, -1)
	-- It begins where it leaves the near plane.
	deep = (deep or 0) - camera.NearPlaneZ * way.Magnitude
	way = frame:VectorToWorldSpace(way.Unit)
	return Ray.new(frame.Position + way * deep, way)
end
-- How far below the top edge the screen of a ScreenGui starts in a game.
local function inset()
	return if kit.side == "server" then 0 else 58
end
function Camera.WorldToScreenPoint(camera, at)
	local point, isSeen = Camera.WorldToViewportPoint(camera, at)
	return point - Vector3.new(0, inset(), 0), isSeen
end
function Camera.ScreenPointToRay(camera, x, y, deep)
	return Camera.ViewportPointToRay(camera, x, y + inset(), deep)
end
function Camera.GetRenderCFrame(camera)
	return get(camera, "CFrame")
end
function CameraGet.NearPlaneZ(camera)
	return if isScreen(camera) then vector.create(-0.1, 0, 0).x else -0.5
end
function CameraGet.MaxAxisFieldOfView(camera)
	local _, size, high = lens(camera)
	return vector.create(math.deg(2 * math.atan(high * math.max(size.X / size.Y, 1))), 0, 0).x
end
of(methods, "GuiService").GetGuiInset = function()
	return Vector2.new(0, inset()), Vector2.zero
end
of(methods, "GuiService").IsTenFootInterface = gives(false)
local GuiGet = of(getters, "GuiService")
function GuiGet.TopbarInset()
	return if kit.side == "server" then Rect.new(0, 0, 0, 0) else Rect.new(164, 0, 1280, inset())
end
function GuiGet.ViewportDisplaySize()
	return if kit.side == "server" then Enum.DisplaySize.Small else Enum.DisplaySize.Medium
end

-- The time of day ------------------------------------------------------------

local Lighting, LightingGet = service("Lighting")
local function setHours(node, hours, state)
	hours %= 24
	local seconds = math.floor(hours * 3600 + 0.5)
	state.values.ClockTime = hours
	put(node, "TimeOfDay", string.format("%02d:%02d:%02d", seconds // 3600, seconds // 60 % 60, seconds % 60))
	tell(state, "Changed", "ClockTime")
	tell(state, "of ClockTime")
end
local function hoursIn(text)
	local hours, minutes, seconds = string.match(text, "^(%d+):?(%d*):?(%d*)")
	return (tonumber(hours) or 0) + (tonumber(minutes) or 0) / 60 + (tonumber(seconds) or 0) / 3600
end
function LightingGet.ClockTime(node)
	return vector.create(hoursIn(get(node, "TimeOfDay")), 0, 0).x
end
of(setters, "Lighting").ClockTime = setHours
of(setters, "Lighting").TimeOfDay = function(node, text, state)
	setHours(node, hoursIn(text), state)
end
function Lighting.GetMinutesAfterMidnight(node)
	return node.ClockTime * 60
end
function Lighting.SetMinutesAfterMidnight(node, minutes)
	node.ClockTime = minutes / 60
end

-- Input ----------------------------------------------------------------------

local Input = service("UserInputService")
function Input.GetLastInputType()
	return Enum.UserInputType.MouseMovement
end
Input.IsKeyDown, Input.IsMouseButtonPressed, Input.IsGamepadButtonDown = gives(false), gives(false), gives(false)
for _, name in { "GetKeysPressed", "GetMouseButtonsPressed", "GetConnectedGamepads", "GetNavigationGamepads" } do
	Input[name] = function()
		return {}
	end
end
local Actions = service("ContextActionService")
local actions = {}
local function bind(priority, name, run, hasButton, ...)
	actions[name] = {
		inputTypes = { ... },
		priorityLevel = priority,
		createTouchButton = hasButton == true,
		run = run,
	}
end
function Actions.BindAction(_, name, run, hasButton, ...)
	bind(2000, name, run, hasButton, ...)
end
function Actions.BindActionAtPriority(_, name, run, hasButton, priority, ...)
	bind(priority, name, run, hasButton, ...)
end
function Actions.UnbindAction(_, name)
	actions[name] = nil
end
function Actions.UnbindAllActions()
	table.clear(actions)
end
function Actions.GetBoundActionInfo(_, name)
	local action = actions[name]
	if action == nil then
		return {}
	end
	return { inputTypes = table.clone(action.inputTypes), priorityLevel = action.priorityLevel, createTouchButton = action.createTouchButton }
end

service("ContentProvider").GetAssetFetchStatus = gives(Enum.AssetFetchStatus.None)
local Materials = service("MaterialService")
function Materials.GetBaseMaterialOverride(node, material)
	return get(node, `{material.Name}Name`)
end
function Materials.SetBaseMaterialOverride(node, material, name)
	put(node, `{material.Name}Name`, name)
end

-- Sounds and effects ---------------------------------------------------------

local Sound = of(methods, "Sound")
local function sounds(name, isOn)
	return function(node)
		put(node, "Playing", isOn)
		tell(node[HELD], name, get(node, "SoundId"))
	end
end
local start = sounds("Played", true)
function Sound.Play(node)
	put(node, "TimePosition", 0)
	start(node)
end
local stop = sounds("Stopped", false)
function Sound.Stop(node)
	put(node, "TimePosition", 0)
	stop(node)
end
Sound.Pause, Sound.Resume = sounds("Paused", false), sounds("Resumed", true)
Sound.play, Sound.stop, Sound.pause = Sound.Play, Sound.Stop, Sound.Pause
of(getters, "Sound").IsPlaying = function(node)
	return get(node, "Playing")
end
of(getters, "Sound").IsPaused = function(node)
	return not get(node, "Playing")
end
of(getters, "Sound").IsLoaded = function(node)
	return get(node, "SoundId") ~= ""
end
of(getters, "Sound").TimeLength = function(node)
	return if get(node, "SoundId") == "" then 0 else needsStudio("Sound.TimeLength", 4, "TimeLength")
end
for class, names in
	{
		SoundService = { "PlayLocalSound" },
		ParticleEmitter = { "Emit", "Clear" },
		Trail = { "Clear" },
		Beam = { "SetTextureOffset" },
		ContentProvider = { "PreloadAsync", "Preload" },
		StarterGui = { "SetCore", "SetCoreGuiEnabled" },
	}
do
	for _, name in names do
		of(methods, class)[name] = nothing
	end
end

-- Data stores ----------------------------------------------------------------

local Stores, Store = service("DataStoreService"), of(methods, "GlobalDataStore")
local stores = {}
local function checkKey(key)
	if type(key) ~= "string" or key == "" then
		error("Argument 1 missing or nil", 3)
	elseif #key > 50 then
		error("Argument 1 is too long; maximum key length is 50", 3)
	end
end
local function open(class)
	return function(_, name, scope)
		if type(name) ~= "string" or name == "" then
			error("DataStore name can't be empty string", 2)
		end
		local called = `{class}/{name}/{scope or "global"}`
		if stores[called] == nil then
			local store = newNode(class)
			store[HELD].held = {}
			stores[called] = store
		end
		return stores[called]
	end
end
Stores.GetDataStore, Stores.GetOrderedDataStore = open("DataStore"), open("OrderedDataStore")
function Stores.GetGlobalDataStore(node)
	return Stores.GetDataStore(node, "$global")
end
Stores.GetRequestBudgetForRequestType = gives(60)
-- A value goes into the store as JSON, so what is no data is an error there.
local function saved(value)
	local isData = typeof(value) ~= "table" and (type(value) == "string" or type(value) == "number" or type(value) == "boolean")
	if not isData and typeof(value) ~= "table" then
		error(`Cannot store {typeof(value)} in data store. Data stores can only accept valid UTF-8 characters.`, 4)
	end
	local text, problem = host.encode(value)
	return text or error(problem, 0)
end
local function info(entry)
	return setmetatable({
		CreatedTime = entry.created,
		UpdatedTime = entry.updated,
		Version = tostring(entry.version),
		GetUserIds = function()
			return table.clone(entry.users)
		end,
		GetMetadata = function()
			return table.clone(entry.metadata)
		end,
	}, { __type = "Instance" })
end
local function write(store, key, value, users, options)
	local held = store[HELD].held
	if isA(store, "OrderedDataStore") and (type(value) ~= "number" or value % 1 ~= 0) then
		error(`Cannot store {typeof(value)} in OrderedDataStore. Only integers are allowed.`, 3)
	end
	local text = saved(value)
	local at = math.floor(kit.epoch() * 1000)
	local entry = held[key] or { created = at, version = 0 }
	entry.text, entry.updated, entry.version = text, at, entry.version + 1
	entry.users, entry.metadata = users or {}, (if options then options:GetMetadata() else nil) or {}
	held[key] = entry
	return entry
end
function Store.GetAsync(store, key)
	checkKey(key)
	local entry = store[HELD].held[key]
	if entry == nil then
		return nil
	end
	return host.decode(entry.text), info(entry)
end
function Store.SetAsync(store, key, value, users, options)
	checkKey(key)
	if value == nil then
		error("Argument 2 missing or nil", 2)
	end
	return tostring(write(store, key, value, users, options).version)
end
function Store.UpdateAsync(store, key, change)
	checkKey(key)
	local entry = store[HELD].held[key]
	local value, users, metadata = change(if entry then host.decode(entry.text) else nil, if entry then info(entry) else nil)
	if value == nil then
		return nil
	end
	entry = write(store, key, value, users)
	entry.metadata = metadata or {}
	return host.decode(entry.text), info(entry)
end
function Store.IncrementAsync(store, key, by)
	checkKey(key)
	local entry = store[HELD].held[key]
	local value = (if entry then host.decode(entry.text) else 0) + (by or 1)
	return value, info(write(store, key, value))
end
function Store.RemoveAsync(store, key)
	local value, about = Store.GetAsync(store, key)
	store[HELD].held[key] = nil
	return value, about
end
local function pages(list, size)
	local at = 1
	local made = setmetatable({}, {
		__type = "Instance",
		__index = {
			GetCurrentPage = function()
				return table.move(list, at, math.min(at + size - 1, #list), 1, {})
			end,
			AdvanceToNextPageAsync = function()
				if at + size > #list then
					error("No pages to advance to", 2)
				end
				at += size
			end,
		},
	})
	getmetatable(made).__index = setmetatable(getmetatable(made).__index, {
		__index = function(_, key)
			return if key == "IsFinished" then at + size > #list else nil
		end,
	})
	return made
end
of(methods, "OrderedDataStore").GetSortedAsync = function(store, isUp, size, low, high)
	local list = {}
	for key, entry in store[HELD].held do
		local value = tonumber(entry.text)
		if value >= (low or -math.huge) and value <= (high or math.huge) then
			table.insert(list, { key = key, value = value })
		end
	end
	table.sort(list, function(one, other)
		if one.value == other.value then
			return one.key < other.key
		end
		return (one.value < other.value) == isUp
	end)
	return pages(list, size)
end
of(methods, "DataStore").ListKeysAsync = function(store, prefix, size)
	local list = {}
	for key in store[HELD].held do
		if string.sub(key, 1, #(prefix or "")) == (prefix or "") then
			table.insert(list, { KeyName = key })
		end
	end
	table.sort(list, function(one, other)
		return one.KeyName < other.KeyName
	end)
	return pages(list, if size and size > 0 then size else 50)
end

-- Text and bytes -------------------------------------------------------------

local Messages = service("MessagingService")
local topics = {}
local function needsServer()
	if kit.side ~= "server" then
		error("MessagingService can only be executed by game server", 3)
	end
end
function Messages.SubscribeAsync(_, topic, run)
	needsServer()
	topics[topic] = topics[topic] or newSignal("MessagingService")
	return topics[topic]:Connect(run)
end
-- What a server tells all servers it hears itself.
function Messages.PublishAsync(_, topic, message)
	needsServer()
	if topics[topic] then
		fire(topics[topic], { Data = kit.carry(true, message), Sent = kit.epoch() })
	end
end

local Http = service("HttpService")
-- What Renium's side answers, or its error in Roblox's words.
local function answered(value, problem)
	if problem then
		error(problem, 0)
	end
	return value
end
function Http.JSONEncode(_, value)
	return answered(host.encode(value))
end
function Http.JSONDecode(_, text)
	return answered(host.decode(text))
end
function Http.GenerateGUID(_, braces)
	local text = string.gsub("xxxxxxxx-xxxx-4xxx-8xxx-xxxxxxxxxxxx", "x", function()
		return string.format("%X", math.random(0, 15))
	end)
	return if braces == false then text else `\{{text}}`
end
function Http.UrlEncode(_, text)
	return (string.gsub(text, "[^%w%-_%.~]", function(letter)
		return string.format("%%%02X", string.byte(letter))
	end))
end
local Encoding = service("EncodingService")
local function bytes(value)
	if type(value) ~= "buffer" then
		error(`Unable to cast {typeof(value)} to buffer`, 3)
	end
	return buffer.tostring(value)
end
function Encoding.Base64Encode(_, value)
	return buffer.fromstring(host.base64(bytes(value)))
end
function Encoding.Base64Decode(_, value)
	local plain = host.unbase64(bytes(value)) or error("Base64Decode: input is not a base64 string", 2)
	return buffer.fromstring(plain)
end
local function hashed(text, algorithm)
	return host.hash(algorithm.Name, text) or needsStudio(`EncodingService with {algorithm}`, 3)
end
function Encoding.ComputeBufferHash(_, value, algorithm)
	return buffer.fromstring(hashed(bytes(value), algorithm))
end
function Encoding.ComputeStringHash(_, value, algorithm)
	return hashed(value, algorithm)
end
function Encoding.CompressBuffer(_, value, _, level)
	return buffer.fromstring(host.compress(bytes(value), level or 1))
end
function Encoding.DecompressBuffer(_, value)
	return buffer.fromstring(host.decompress(bytes(value)) or error("DecompressBuffer: input is not compressed", 2))
end
function Encoding.GetDecompressedBufferSize(node, value)
	return buffer.len(Encoding.DecompressBuffer(node, value))
end

-- What a test does -----------------------------------------------------------

-- Fires any event, as the engine would.
function kit.fireAny(signal, ...)
	if typeof(signal) ~= "RBXScriptSignal" then
		error(`fire takes an event such as part.Touched, and got {typeof(signal)}`, 2)
	end
	fire(signal, ...)
end
-- Gives an instance members that only a running game has.
function kit.fake(node, members)
	if typeof(node) ~= "Instance" then
		error(`fake takes an instance, and got {typeof(node)}`, 2)
	end
	local state = node[HELD]
	for name, value in members do
		if type(value) ~= "function" and state.values[name] ~= value then
			state.values[name] = value
			tell(state, "Changed", name)
			tell(state, `of {name}`)
		else
			state.values[name] = value
		end
	end
	return node
end
-- The instances of a model file.
function kit.model(file)
	local found = {}
	for index, id in answered(host.model(file)) do
		found[index] = kit.nodeOf(id)
	end
	return table.unpack(found)
end
