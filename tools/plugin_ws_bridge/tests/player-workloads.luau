local fs = require("@lune/fs")
local luau = require("@lune/luau")
local roblox = require("@lune/roblox")

local Vector3, CFrame, Enum = roblox.Vector3, roblox.CFrame, roblox.Enum
local State = Enum.HumanoidStateType
local source = fs.readFile("tools/plugin_ws_bridge/BridgePlayer.module.luau")
local clock, ping, workspace, floor
local isLoaded, loaded, sampled, heartbeat

local function signal()
	local handlers = {}
	return {
		Connect = function(_, handler)
			table.insert(handlers, handler)
		end,
		fire = function(...)
			for _, handler in handlers do
				handler(...)
			end
		end,
	}
end

local Fake = {}
Fake.__index = Fake
local function new(class, parent, name, props)
	local instance = setmetatable({
		ClassName = class,
		Name = name or class,
		children = {},
		attributes = {},
		changed = {},
		ChildAdded = signal(),
		AttributeChanged = signal(),
	}, Fake)
	for key, value in props or {} do
		instance[key] = value
	end
	if parent then
		instance.Parent = parent
		table.insert(parent.children, instance)
		parent.ChildAdded.fire(instance)
	end
	return instance
end
function Fake:IsA(class)
	return self.ClassName == class or class == "ValueBase" and self.ClassName == "IntValue"
end
function Fake:GetChildren()
	return table.clone(self.children)
end
function Fake:FindFirstChild(name)
	for _, child in self.children do
		if child.Name == name then
			return child
		end
	end
	return nil
end
function Fake:FindFirstChildOfClass(class)
	for _, child in self.children do
		if child.ClassName == class then
			return child
		end
	end
	return nil
end
function Fake:IsDescendantOf(ancestor)
	return self.Parent == ancestor
end
function Fake:GetFullName()
	return `Workspace.{self.Name}`
end
function Fake:GetAttributes()
	return table.clone(self.attributes)
end
function Fake:SetAttribute(name, value)
	self.attributes[name] = value
	self.AttributeChanged.fire(name)
	if self.changed[name] then
		self.changed[name].fire()
	end
end
function Fake:GetAttribute(name)
	return self.attributes[name]
end
function Fake:GetAttributeChangedSignal(name)
	self.changed[name] = signal()
	return self.changed[name]
end
function Fake:GetPivot()
	return CFrame.new(self.position or Vector3.zero)
end

local function client()
	clock, ping, heartbeat = 0, 0.004, signal()
	workspace = new("Workspace", nil, nil, { FallenPartsDestroyHeight = -500 })
	function workspace:Raycast()
		return if floor then { Instance = floor } else nil
	end
	floor = new("SpawnLocation", nil, "SpawnLocation", { Duration = 10 })
	local player = new("Player", nil, "Player1", { CharacterAdded = signal(), GetNetworkPing = function() return ping end })
	new("PlayerGui", player)
	local backpack = new("Backpack", player)
	local shown = { replicator = true }
	local gaze = { turn = function(camera, look) camera.CFrame = CFrame.lookAt(camera.CFrame.Position, camera.CFrame.Position + look) end }
	local module = luau.load(source, {
		environment = {
			game = {
				GetService = function()
					return {
						LocalPlayer = player,
						RequestQueueSize = 7,
						InstanceCount = 900,
						Heartbeat = heartbeat,
						FindFirstChildOfClass = function() return shown.replicator end,
					}
				end,
				IsLoaded = function() return isLoaded end,
				Loaded = { Once = function(_, handler) loaded = handler end },
			},
			task = {
				spawn = function(callback) sampled = coroutine.wrap(callback) sampled() end,
				wait = coroutine.yield,
			},
			workspace = workspace,
			os = { clock = function() return clock end },
			Enum = Enum,
			script = { Parent = { BridgeGaze = gaze } },
			require = function(module) return module end,
			Vector3 = Vector3,
			CFrame = CFrame,
			RaycastParams = { new = function() return {} end },
		},
	})()
	local watcher = module.create(function() return shown.cover end, function() return 5000 + clock * 1000 end)
	local function spawn(height)
		local character = new("Model", nil, "Player1", { position = Vector3.new(0, 3, 0) })
		local root = new("Part", character, "HumanoidRootPart", {
			Position = Vector3.new(0, 3, 0),
			Anchored = false,
			AssemblyLinearVelocity = Vector3.zero,
		})
		new("Humanoid", character, "Humanoid", {
			Died = signal(),
			HealthChanged = signal(),
			AncestryChanged = signal(),
			Health = 100,
			MaxHealth = 100,
			RootPart = root,
			FloorMaterial = if height > 0 then Enum.Material.Air else Enum.Material.Plastic,
			GetState = function(self)
				return self.state or if self.FloorMaterial == Enum.Material.Air then State.Freefall else State.Running
			end,
		})
		character.Parent = workspace
		player.Character = character
		player.CharacterAdded.fire(character)
		return character, character:FindFirstChild("Humanoid")
	end
	local function ready(within, events, spawns, frame)
		local waiting
		while clock <= within do
			clock += frame or 1 / 60
			heartbeat.fire(frame or 1 / 60)
			for at, event in events or {} do
				if clock >= at then
					events[at] = nil
					event()
				end
			end
			waiting = watcher.playerState({ spawns = spawns, cover = shown.asked }).waiting
			if waiting == nil then
				return clock, nil
			end
		end
		return clock, waiting
	end
	return { player = player, backpack = backpack, watcher = watcher, spawn = spawn, ready = ready, shown = shown }
end

do
	local game = client()
	local _, humanoid = game.spawn(5)
	local landed = 0.5
	local after = game.ready(10, {
		[0.1] = function()
			new("IntValue", new("Folder", game.player, "leaderstats"), "Coins", { Value = 0 })
			new("ScreenGui", game.player:FindFirstChild("PlayerGui"), "Hud")
		end,
		[landed] = function()
			humanoid.FloorMaterial = Enum.Material.Plastic
		end,
	})
	assert(after - landed < 2 / 60, `a small place waits for nothing but the landing, took {after - landed} s more`)
	for within, waited in { [5] = 0.3, [0.1] = 0.1, [4] = 0.3 } do
		local asked = client()
		if within ~= 4 then
			asked.spawn(0)
		end
		local told
		local answer = coroutine.wrap(function()
			told = asked.watcher.playerState({ within = within })
		end)
		answer()
		while not told do
			clock += 1 / 60
			heartbeat.fire(1 / 60)
			answer()
		end
		assert(clock >= waited and clock < waited + 2 / 60 and (told.waiting == nil) == (within == 5), `answered after {clock} s`)
	end
end

do
	local game = client()
	clock = 2
	loaded()
	sampled()
	clock = 3
	game.spawn(0)
	game.spawn(0)
	clock = 70
	sampled()
	assert(coroutine.status(coroutine.create(sampled)) == "suspended" and not pcall(sampled), "a client that has joined long ago is not watched")
	local joined = game.watcher.playerState({ joined = true }).joined
	assert(joined.attached == 5000 and joined.loaded == 7000 and joined.character == 8000 and joined.loadedBefore == nil)
	assert(joined.assets == 7000 and joined.mostAssets == 7 and joined.instances == 5000)
	isLoaded = true
	assert(client().watcher.playerState({ joined = true }).joined.loadedBefore, "what came before is said to have come before")
	isLoaded = false
end

do
	local game = client()
	game.spawn(0)
	local after = game.ready(10, {
		[0.2] = function()
			new("Folder", game.player, "leaderstats")
		end,
		[0.4] = function()
			new("Tool", game.backpack, "Sword")
		end,
		[0.6] = function()
			game.player:SetAttribute("Loaded", true)
		end,
	})
	assert(after > 0.89 and after < 0.94, `the last arrival decides, got {after}`)
	for index = 1, 5 do
		clock += 0.1
		heartbeat.fire(0.1)
		new("ScreenGui", game.player:FindFirstChild("PlayerGui"), "Notice")
		game.player:SetAttribute("Loaded", index)
		game.spawn(0)
		new("Tool", game.backpack, "Sword")
	end
	assert(game.watcher.playerState({}).waiting == nil, "a notice that comes back and a respawn are nothing new")
end

do
	local game = client()
	game.spawn(0)
	game.shown.cover = "Loading.Back"
	assert(game.ready(10) < 1, "a start with a condition on the screen does not wait for a loading screen")
	game.shown.asked = true
	local after, waiting = game.ready(3)
	assert(after > 3 and waiting == "is behind Loading.Back, which covers the screen; `rbx wait -p 1 'not Loading.Back'` waits for the end of it", waiting)
	after, waiting = game.ready(10, { [4] = function() game.shown.cover = nil end })
	assert(after > 4 and after < 4.3 and waiting == nil, `the screen is clear at 4 s, got {after}`)
end

do
	local game = client()
	game.spawn(0)
	local events = {}
	for index = 1, 110 do
		events[index / 10] = function()
			new("ScreenGui", game.player:FindFirstChild("PlayerGui"), `Row{index}`)
		end
	end
	local _, waiting = game.ready(10, events)
	assert(waiting == "is still being set up (PlayerGui.Row100 just appeared)", waiting)
end

do
	local game = client()
	local after = game.ready(10, {}, false)
	assert(after < 0.35, `a game that spawns nobody by itself is not waited for, took {after}`)
	assert(game.watcher.line() == "Player1 has no character (CharacterAutoLoads is off)", game.watcher.line())
	game = client()
	local _, waiting = game.ready(1)
	assert(waiting == "has no character", "a character that Studio is about to spawn is waited for")
	after = game.ready(10)
	assert(after > 5 and after < 5.1, `a game that takes the character away is not waited for, took {after}`)
	assert(game.watcher.playerState({}).isLate, "the server is asked whether one still comes")
	game.spawn(0).Parent = nil
	game.ready(20)
	assert(not game.watcher.playerState({}).isLate, "a client that takes its character out of the world has it")
	game = client()
	after = game.ready(20, { [9] = function() game.spawn(0) end }, nil, 0.5)
	assert(after > 9, `a slow computer's character is waited for, took {after}`)
	game = client()
	local character, humanoid = game.spawn(5)
	character.position = Vector3.new(0, 50, 0)
	after = game.ready(20, {
		[2] = function() character.position = Vector3.new(0, 20, 0) end,
		[3] = function() humanoid.FloorMaterial = Enum.Material.Plastic end,
	}, nil, 0.8)
	assert(after > 3, `a fall on a slow computer is waited for, took {after}`)
end

do
	local game = client()
	local told, look = {}, nil
	game.watcher.tellTo({
		add = function(_, entry) table.insert(told, entry.message) end,
		beforeAnswers = function(act) look = act end,
	})
	local character, humanoid = game.spawn(5)
	local root = character:FindFirstChild("HumanoidRootPart")
	for _, health in { 100, 60, 80, 0 } do
		humanoid.HealthChanged.fire(health)
	end
	look()
	root.AssemblyLinearVelocity = Vector3.new(0, -60, 0)
	look()
	floor = nil
	look()
	look()
	root.Position = Vector3.new(0, -498, 0)
	humanoid.Died.fire()
	humanoid.Health = 0
	humanoid.AncestryChanged.fire()
	game.spawn(0)
	look()
	local lost = game.watcher.playerState({ within = 10 })
	assert(lost.isFinal and lost.waiting == "fell out of the map and died", "a fall is not waited for again")
	root = game.player.Character:FindFirstChild("HumanoidRootPart")
	root.Position = Vector3.new(1, 2.504, 3)
	humanoid = game.player.Character:FindFirstChild("Humanoid")
	humanoid.AncestryChanged.fire()
	humanoid.Health = 0
	humanoid.AncestryChanged.fire()
	assert(table.concat(told, "|") == "Player1 was hurt: health 60/100"
		.. "|Player1 falls at 0,3,0, and nothing is below"
		.. "|Player1 fell out of the map and died"
		.. "|Player1 died at 1,2.5,3", table.concat(told, "|"))
end

do
	local game = client()
	local character, humanoid = game.spawn(5)
	clock = 1
	for _ = 1, 60 do
		heartbeat.fire(1 / 60)
	end
	local function waiting()
		return game.watcher.playerState({}).waiting
	end
	assert(waiting() == "is in the air")
	humanoid.state = State.Seated
	assert(waiting() == nil, "a seat is no fall")
	humanoid.state = nil
	character:FindFirstChild("HumanoidRootPart").Anchored = true
	assert(waiting() == nil, "a character held by a menu is no fall")
	humanoid.Health = 0
	humanoid.Died.fire()
	assert(waiting() == "is dead" and not game.watcher.playerState({}).died.respawned)
	clock = 7
	game.spawn(0)
	local died = game.watcher.playerState({}).died
	assert(died.name == "Player1" and died.after == 6 and died.respawned, "a death that is over is told")
	local camera = { CameraType = Enum.CameraType.Custom, CFrame = CFrame.new(0, 10, 0) }
	workspace.CurrentCamera = camera
	game.player:SetAttribute("_ReniumFacing", Vector3.new(1, 0, 0))
	assert(camera.CFrame.LookVector.X > 0.9 and camera.CFrame.Position.Y == 10, "the camera turns with who is put somewhere")
	camera.CameraType, camera.CFrame = Enum.CameraType.Scriptable, CFrame.new()
	game.player:SetAttribute("_ReniumFacing", Vector3.new(1, 0, 0))
	assert(camera.CFrame == CFrame.new(), "a camera the game holds stays")
end

do
	local game = client()
	local character = game.spawn(5)
	character.position = Vector3.new(0, 50, 0)
	local falling = {}
	for step = 1, 60 do
		falling[step / 60] = function()
			character.position -= Vector3.new(0, 0.5, 0)
		end
	end
	local after = game.ready(10, falling)
	assert(after > 1.29 and after < 1.34, `a game that moves its characters itself is ready once he hangs still, took {after}`)
end

do
	local game = client()
	local character, humanoid = game.spawn(0)
	new("ForceField", character)
	local stats = new("Folder", game.player, "leaderstats")
	new("IntValue", stats, "Coins", { Value = 0 })
	new("IntValue", stats, "Stage", { Value = 2.504 })
	new("Tool", character, "Sword")
	for index = 1, 7 do
		new("Tool", game.backpack, `Bow{index}`)
	end
	game.player:SetAttribute("Team", "Red")
	game.player:SetAttribute("_internal", 1)
	character:SetAttribute("Armor", 5)
	humanoid.Health = 40
	clock = 1.2
	assert(
		game.watcher.line()
			== "Player1 stands on Workspace.SpawnLocation at 0,3,0; health 40/100; spawn shield for 9 s; leaderstats Coins 0, Stage 2.5; tools Sword (held), Bow1, Bow2, Bow3, Bow4, Bow5 +2; attributes Armor 5, Team Red",
		game.watcher.line()
	)
	floor = nil
	assert(string.find(game.watcher.line(), "Player1 is at 0,3,0;", 1, true), game.watcher.line())
	ping = 0.2421
	assert(string.find(game.watcher.line(), "spawn shield; ping 242 ms; leaderstats", 1, true), game.watcher.line())
	isLoaded = true
	local act = game.watcher.whileHere(function(asked) return asked end)
	assert(act("asked") == "asked")
	game.shown.replicator = nil
	local refused = act("asked")
	assert(not refused.ok and string.find(refused.error, "Player1 has left the game, so nothing runs", 1, true), refused.error)
	assert(game.watcher.playerState({}).waiting == "has left the game" and game.watcher.line() == "Player1 has left the game")
end
