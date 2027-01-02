local BridgeGaze = require(script.Parent.BridgeGaze)

local BridgePlayer = {}

local QUIET_SECONDS = 0.3
local LOOK_SECONDS = 0.25
local SPAWN_SECONDS = 5
local JOIN_SECONDS = 60
local LONGEST_FRAME = 0.15
local FLOOR_REACH = Vector3.new(0, -20, 0)
local MAX_ENTRIES = 6
local MAX_TEXT = 24
local SLOW_PING = 0.08
local IN_THE_AIR = "is in the air"
local FELL = "fell out of the map and died"
local FALL_SPEED = -20
local NO_CHARACTER = "has no character"

local OFF_THE_FLOOR_ON_PURPOSE = {
	Swimming = true,
	Climbing = true,
	Seated = true,
	PlatformStanding = true,
	StrafingNoPhysics = true,
	Physics = true,
	Flying = true,
}

local function short(value): string
	if type(value) == "number" then
		return tostring(math.round(value * 100) / 100 + 0)
	end
	local text = tostring(value)
	return if #text > MAX_TEXT then string.sub(text, 1, MAX_TEXT) .. "..." else text
end

local function at(position): string
	return `{short(position.X)},{short(position.Y)},{short(position.Z)}`
end

local function listed(label, entries): string?
	if #entries == 0 then
		return nil
	end
	local shown = table.concat(entries, ", ", 1, math.min(#entries, MAX_ENTRIES))
	return `{label} {shown}{if #entries > MAX_ENTRIES then ` +{#entries - MAX_ENTRIES}` else ""}`
end

local function unready(character): string?
	local humanoid = character:FindFirstChildOfClass("Humanoid")
	if humanoid == nil then
		return nil
	end
	local root = humanoid.RootPart
	if humanoid.Health <= 0 then
		return "is dead"
	elseif root == nil then
		return "has no HumanoidRootPart"
	elseif
		humanoid.FloorMaterial == Enum.Material.Air
		and not root.Anchored
		and not OFF_THE_FLOOR_ON_PURPOSE[humanoid:GetState().Name]
	then
		return IN_THE_AIR
	end
	return nil
end

-- What a play client's player has got so far, watched from the client's first
-- frame: by the time a start asks, the quiet moment that says he is complete
-- has usually passed. A name counts once, so a respawn or a notice that comes
-- and goes does not keep a start waiting. `played` counts LONGEST_FRAME for a
-- frame at most: on a computer with too much to do, 5 s are only a few frames of
-- the game, and the character comes later. `coveredBy` names a loading screen.
-- `now` tells the time outside of the test, in Unix milliseconds.
function BridgePlayer.create(coveredBy: () -> string?, now: () -> number)
	local Players = game:GetService("Players")
	local player
	local seen = {}
	local played = 0
	local latest, latestAt = "", played
	local shieldedAt = 0
	local restsAt, restsSince = Vector3.zero, 0
	local spawns = true
	local died = nil
	local cover, lookedAt = nil, -LOOK_SECONDS
	local rootPart = nil
	local function tell(_what: string, _message: string) end

	-- When this client got what a player waits for.
	local joined = { attached = now(), loadedBefore = game:IsLoaded() or nil, mostAssets = 0 }
	game.Loaded:Once(function()
		joined.loaded = now()
	end)
	task.spawn(function()
		local ContentProvider, Stats = game:GetService("ContentProvider"), game:GetService("Stats")
		local instances = 0
		while now() - joined.attached < JOIN_SECONDS * 1000 do
			local queued, count = ContentProvider.RequestQueueSize, Stats.InstanceCount
			if queued > 0 then
				joined.assets, joined.mostAssets = now(), math.max(joined.mostAssets, queued)
			end
			if count > instances * 1.01 then
				joined.instances, instances = now(), count
			end
			task.wait(0.1)
		end
	end)

	game:GetService("RunService").Heartbeat:Connect(function(passed)
		played += math.min(passed, LONGEST_FRAME)
	end)

	local function arrived(name)
		if not seen[name] then
			seen[name] = true
			latest, latestAt = name, played
		end
	end

	local function watch(container, label, onChild)
		local function added(child)
			onChild(child, `{label}{child.Name}`)
		end
		container.ChildAdded:Connect(added)
		for _, child in container:GetChildren() do
			added(child)
		end
		container.AttributeChanged:Connect(function(name)
			arrived(`{label}attribute {name}`)
		end)
	end

	local function characterAdded(character)
		arrived("the character")
		joined.character = joined.character or now()
		if died then
			died.respawned = true
		end
		watch(character, "the character's ", function(child, name)
			if child:IsA("Tool") then
				arrived(name)
			elseif child:IsA("ForceField") then
				shieldedAt = os.clock()
			elseif child.Name == "HumanoidRootPart" then
				rootPart = child
			elseif child:IsA("Humanoid") then
				local health, isDead = child.Health, false
				child.HealthChanged:Connect(function(left)
					if left < health and left > 0 then
						tell("hurt", `was hurt: health {short(left)}/{short(child.MaxHealth)}`)
					end
					health = left
				end)
				local function dies()
					if isDead then
						return
					end
					isDead = true
					local height = if rootPart then rootPart.Position.Y else math.huge
					local fell = height < workspace.FallenPartsDestroyHeight + 10
					died = { name = player.Name, at = os.clock(), fell = fell }
					tell("died", if fell
						then FELL
						else `died{if rootPart then ` at {at(rootPart.Position)}` else ""}`)
				end
				child.Died:Connect(dies)
				-- Died does not come for one that the game destroys at once.
				child.AncestryChanged:Connect(function()
					if child.Health <= 0 then
						dies()
					end
				end)
			end
		end)
	end

	local function follow()
		player = Players.LocalPlayer
		watch(player, "", function(child, name)
			arrived(name)
			if not child:IsA("PlayerScripts") then
				watch(child, `{name}.`, function(_, inner)
					arrived(inner)
				end)
			end
		end)
		player.CharacterAdded:Connect(characterAdded)
		player:GetAttributeChangedSignal("_ReniumFacing"):Connect(function()
			local facing, camera = player:GetAttribute("_ReniumFacing"), workspace.CurrentCamera
			if facing and camera.CameraType == Enum.CameraType.Custom then
				BridgeGaze.turn(camera, facing - Vector3.yAxis * 0.25)
			end
		end)
		if player.Character then
			characterAdded(player.Character)
		end
	end
	if Players.LocalPlayer then
		follow()
	else
		Players:GetPropertyChangedSignal("LocalPlayer"):Once(follow)
	end

	-- A kick leaves the player and the screen as they were on the client.
	local function hasLeft()
		return player ~= nil
			and game:IsLoaded()
			and game:GetService("NetworkClient"):FindFirstChildOfClass("ClientReplicator") == nil
	end

	local function present()
		local character = player and player.Character
		return if character and character:IsDescendantOf(workspace) then character else nil
	end

	local api = {}

	-- Tells what befalls the player while no command looks at him.
	function api.tellTo(news)
		function tell(what, message)
			news.add("player", { key = what, message = `{player.Name} {message}` })
		end
		local fell = false
		news.beforeAnswers(function()
			local character = present()
			local falls = false
			if
				rootPart
				and character
				and rootPart.Parent == character
				and not rootPart.Anchored
				and rootPart.AssemblyLinearVelocity.Y < FALL_SPEED
			then
				local cast = RaycastParams.new()
				cast.FilterDescendantsInstances = { character }
				cast.RespectCanCollide = true
				falls = workspace:Raycast(rootPart.Position, Vector3.yAxis * -5000, cast) == nil
			end
			if falls and not fell then
				tell("falls", `falls at {at(rootPart.Position)}, and nothing is below`)
			end
			fell = falls
		end)
	end

	-- `act` for as long as the player is in the game.
	function api.whileHere(act)
		return function(params)
			if hasLeft() then
				return {
					ok = false,
					error = `{player.Name} has left the game, so nothing runs on this client any more; the console says why (a kick), and \`rbx play -r\` starts again`,
				}
			end
			return act(params)
		end
	end

	local function stateNow(params)
		if hasLeft() then
			return { ok = true, waiting = "has left the game", isFinal = true }
		end
		if params.spawns ~= nil then
			spawns = params.spawns
		end
		local quiet = played - latestAt
		local character = present()
		local waiting, isLate = nil, false
		if character then
			waiting = unready(character)
			local position = character:GetPivot().Position
			if (position - restsAt).Magnitude > 0.05 then
				restsAt, restsSince = position, played
			elseif played - restsSince >= QUIET_SECONDS and waiting == IN_THE_AIR then
				-- A game with its own movement, or one that holds him up there.
				waiting = nil
			end
		elseif quiet < (if spawns then SPAWN_SECONDS else QUIET_SECONDS) then
			waiting = NO_CHARACTER
		else
			-- Only the server knows whether his first one still comes.
			isLate = spawns and not seen["the character"]
		end
		if waiting == nil and quiet < QUIET_SECONDS then
			waiting = `is still being set up ({latest} just appeared)`
		end
		-- Where he fell once he falls again.
		local isFinal = waiting ~= nil and died ~= nil and died.fell
		if isFinal then
			waiting = FELL
		end
		local humanoid = character and character:FindFirstChildOfClass("Humanoid")
		local state = {
			ok = true,
			waiting = waiting,
			isFinal = isFinal,
			isLate = isLate,
			joined = if params.joined then joined else nil,
			died = if died
				then {
					name = died.name,
					after = os.clock() - died.at,
					respawned = died.respawned or humanoid ~= nil and humanoid.Health > 0,
				}
				else nil,
		}
		if waiting == nil and params.cover then
			if os.clock() - lookedAt >= LOOK_SECONDS then
				cover, lookedAt = coveredBy(), os.clock()
			end
			if cover then
				state.waiting = `is behind {cover}, which covers the screen; \`rbx wait -p 1 'not {cover}'\` waits for the end of it`
				state.isCovered = true
			end
		end
		return state
	end

	-- Answers in the frame that ends the wait, or after `within` seconds, and at
	-- once when only the server can say whether a character comes at all.
	local function goesOn(params, state)
		local asksBack = params.spawns == nil and state.waiting == NO_CHARACTER and played - latestAt >= QUIET_SECONDS
		return state.waiting and not state.isFinal and not asksBack
	end
	function api.playerState(params)
		local asked, state = os.clock(), stateNow(params)
		while goesOn(params, state) and os.clock() - asked < (params.within or 0) do
			task.wait()
			state = stateNow(params)
		end
		return state
	end

	function api.line(): string?
		if player == nil then
			return nil
		elseif hasLeft() then
			return `{player.Name} has left the game`
		end
		local character = present()
		local parts = {}
		local tools = {}
		local attributes = player:GetAttributes()
		if character then
			local humanoid = character:FindFirstChildOfClass("Humanoid")
			local root = (humanoid and humanoid.RootPart) or character.PrimaryPart
			local position = character:GetPivot().Position
			local cast = RaycastParams.new()
			cast.FilterDescendantsInstances = { character }
			cast.RespectCanCollide = true
			local hit = workspace:Raycast(if root then root.Position else position, FLOOR_REACH, cast)
			local floor = if hit then hit.Instance else nil
			local state = unready(character)
				or (if floor then `stands on {floor:GetFullName()}` else "is")
			parts[1] = `{state} at {at(position)}`
			if humanoid and humanoid.Health < humanoid.MaxHealth then
				table.insert(parts, `health {short(humanoid.Health)}/{short(humanoid.MaxHealth)}`)
			end
			if character:FindFirstChildOfClass("ForceField") then
				local left = if floor and floor:IsA("SpawnLocation")
					then floor.Duration - (os.clock() - shieldedAt)
					else 0
				table.insert(parts, if left > 0 then `spawn shield for {math.ceil(left)} s` else "spawn shield")
			end
			for _, child in character:GetChildren() do
				if child:IsA("Tool") then
					table.insert(tools, `{child.Name} (held)`)
				end
			end
			for name, value in character:GetAttributes() do
				attributes[name] = value
			end
		else
			parts[1] = if spawns then "has no character" else "has no character (CharacterAutoLoads is off)"
		end

		local ping = player:GetNetworkPing()
		if ping >= SLOW_PING then
			table.insert(parts, `ping {math.round(ping * 1000)} ms`)
		end

		local stats = {}
		local leaderstats = player:FindFirstChild("leaderstats")
		for _, stat in if leaderstats then leaderstats:GetChildren() else {} do
			if stat:IsA("ValueBase") then
				table.insert(stats, `{stat.Name} {short(stat.Value)}`)
			end
		end
		local backpack = player:FindFirstChildOfClass("Backpack")
		for _, tool in if backpack then backpack:GetChildren() else {} do
			table.insert(tools, tool.Name)
		end
		local named = {}
		for name, value in attributes do
			if not string.match(name, "^_") and not string.match(name, "^RBX") then
				table.insert(named, `{name} {short(value)}`)
			end
		end
		table.sort(named)
		for _, part in { listed("leaderstats", stats) or "", listed("tools", tools) or "", listed("attributes", named) or "" } do
			if part ~= "" then
				table.insert(parts, part)
			end
		end
		return `{player.Name} {table.concat(parts, "; ")}`
	end

	return api
end

return BridgePlayer
