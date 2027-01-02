-- The names a chunk may use without declaring them. In Play the bridge clones
-- this module next to its runners, so it runs in the game's own Luau: `require`
-- gives the running game's modules, and a recording outlives the chunk.
local AnimationClipProvider = game:GetService("AnimationClipProvider")
local HttpService = game:GetService("HttpService")
local Players = game:GetService("Players")
local RunService = game:GetService("RunService")

local BridgeMachines = require(script.Parent.BridgeMachines)
local BridgeUnits = require(script.Parent.BridgeUnits)

local SPAWN_SECONDS = 5
local REST_SECONDS = 0.2
local AT_ONCE = 0.005
local ACT_SECONDS = 30
local LOG_LINES = 200
local SINGLE_LINES = 12
local ALIKE_LINES = 30
local TEXT_LENGTH = 120
local NEXT_TO = 4
local AWAY = 8
local STORE_PAGES = 5
local STORE_COUNT = 10
local AUTOSAVE_MINUTES = 10
local MOST_MACHINES = 3
local MOST_MORE_PLAYERS = 100
local WALK_SECONDS = 3
local WALK_STUDS = 20
local FAR = Vector3.new(0, 0, 20000)
local STREAM_SECONDS = 15
-- What a press is of a thing that is no remote.
local PRESSES = { ProximityPrompt = "Triggered", ClickDetector = "MouseClick", GuiButton = "Activated", Tool = "Activated" }
local LIMP = { Dead = true, Physics = true, Ragdoll = true, FallingDown = true }
local onServer = RunService:IsServer()
local inPlay = RunService:IsRunning()
local steps = {}
local moduleNames = {}

local function rounded(number)
	return math.round(number * 100) / 100
end

-- The players and their numbers, by number. Studio gives each player of a local
-- test a number of its own, and others are numbered by name.
local function numberedPlayers()
	local list, numbers = Players:GetPlayers(), {}
	table.sort(list, function(left, right)
		return string.lower(left.Name) < string.lower(right.Name)
	end)
	for index, player in list do
		numbers[player] = if player.UserId < 0 then -player.UserId else index
	end
	table.sort(list, function(left, right)
		return numbers[left] < numbers[right]
	end)
	return list, numbers
end

-- The player `me` is: the client's own, and on the server the one named `mine`
-- or the first.
local function mePlayer(mine)
	return if mine then Players:FindFirstChild(mine) else Players.LocalPlayer or numberedPlayers()[1]
end

local function person(mine, ...)
	local who = if select("#", ...) > 0 then (...) else mePlayer(mine)
	if typeof(who) ~= "Instance" then
		error(`a player is needed, not {if who == nil then "nil" else `a {typeof(who)}`}`, 0)
	end
	return who
end

local function alive(who)
	local model = if who:IsA("Player") then who.Character else who
	local humanoid = model and model:FindFirstChildOfClass("Humanoid")
	local root = humanoid and humanoid.RootPart
	if root and humanoid.Health > 0 and model:IsDescendantOf(workspace) then
		return model, humanoid, root
	end
	return nil
end

-- Damage of 0/0 leaves a Humanoid that neither dies nor heals.
local function hasNanHealth(who)
	local model = if who:IsA("Player") then who.Character else who
	local humanoid = model and model:FindFirstChildOfClass("Humanoid")
	return humanoid ~= nil and humanoid.Health ~= humanoid.Health
end

local function whyNotAlive(who, waited)
	if hasNanHealth(who) then
		return `the Health of {who.Name} is nan, so they neither die nor heal: the game took or gave an amount that is not a number`
	end
	if not who:IsA("Player") then
		return `{who:GetFullName()} has no living Humanoid`
	elseif who.Parent == nil then
		return `{who.Name} has left the game`
	end
	local spawns = if Players.CharacterAutoLoads
		then `RespawnTime is {rounded(Players.RespawnTime)}`
		else "CharacterAutoLoads is off, so one comes only when the game calls LoadCharacter"
	local model = who.Character
	local humanoid = model and model:FindFirstChildOfClass("Humanoid")
	if model == nil then
		return `{who.Name} has no character, also after {waited} s; {spawns}`
	elseif humanoid and humanoid.Health <= 0 then
		return `{who.Name} is dead and did not respawn within {waited} s; {spawns}`
	elseif not model:IsDescendantOf(workspace) then
		return `{who.Name}'s character is not in Workspace but in {if model.Parent then model.Parent:GetFullName() else "nil"}`
	end
	return if humanoid
		then `{who.Name}'s character has no HumanoidRootPart; one that falls below Y {workspace.FallenPartsDestroyHeight} loses it`
		else `{who.Name}'s character has no Humanoid`
end

local function living(who)
	local model, humanoid, root = alive(who)
	if model then
		return model, humanoid, root
	end
	local waited = 0
	if who:IsA("Player") then
		waited = if Players.CharacterAutoLoads
			then math.clamp(Players.RespawnTime + 2, SPAWN_SECONDS, 2 * SPAWN_SECONDS)
			else SPAWN_SECONDS
		local started = os.clock()
		repeat
			task.wait()
			if alive(who) then
				-- Roblox puts a new character on its spawn just after it appears.
				task.wait(REST_SECONDS)
				model, humanoid, root = alive(who)
			end
		until model or who.Parent == nil or hasNanHealth(who) or os.clock() - started >= waited
	end
	if model == nil then
		error(whyNotAlive(who, waited), 0)
	end
	return model, humanoid, root
end

-- A chunk is handed a living character first. After that it gets what the
-- player has, so one that kills the character sees it dead and the next one come.
local BODY = { char = 1, hum = 2, root = 3 }
local function bodyStep(part: number, met, mine)
	return function(...)
		local who = person(mine, ...)
		if met[who] then
			local model = if who:IsA("Player") then who.Character else who
			local humanoid = model and model:FindFirstChildOfClass("Humanoid")
			local now = select(part, model, humanoid, humanoid and humanoid.RootPart)
			if now then
				return now
			end
		end
		local found = select(part, living(who))
		met[who] = true
		return found
	end
end

-- With `reach` also what lies that far beside the point, as an edge does that
-- somebody stands on.
local function floorUnder(point, depth, filterType, instances, reach)
	local cast = RaycastParams.new()
	cast.FilterType = filterType
	cast.FilterDescendantsInstances = instances
	cast.RespectCanCollide = true
	local down = Vector3.new(0, -depth, 0)
	return if reach then workspace:Spherecast(point, reach, down, cast) else workspace:Raycast(point, down, cast)
end

local function placeFor(where, root, height, bodies)
	local kind = typeof(where)
	local point, look = nil, root.CFrame.LookVector
	if kind == "Vector3" then
		point = where
	elseif kind == "CFrame" then
		point, look = where.Position, where.LookVector
	elseif kind ~= "Instance" then
		error(`stand(who, where): where is an instance, a position, a CFrame or a player, not {kind}`, 0)
	elseif where:IsA("Player") or where:FindFirstChildOfClass("Humanoid") then
		local _, _, other = living(where)
		point = (other.CFrame * CFrame.new(0, 0, -NEXT_TO)).Position
		look = other.Position - point
	elseif where:IsA("Attachment") then
		point = where.WorldPosition
	elseif where:IsA("BasePart") or where:IsA("Model") then
		local box, size
		if where:IsA("Model") then
			box, size = where:GetBoundingBox()
		else
			box, size = where.CFrame, where.Size
		end
		local half = (
			math.abs(box.RightVector.Y) * size.X
			+ math.abs(box.UpVector.Y) * size.Y
			+ math.abs(box.LookVector.Y) * size.Z
		) / 2
		point = box.Position
		local top = floorUnder(
			point + Vector3.new(0, half + 0.1, 0),
			2 * half + 0.2,
			Enum.RaycastFilterType.Include,
			{ where }
		)
		if top then
			return top.Position + Vector3.new(0, height, 0), look
		end
	else
		error(`{where:GetFullName()} is a {where.ClassName}, which has no place to stand on; name a part or model in it`, 0)
	end
	local floor = floorUnder(point + Vector3.yAxis, height + 1, Enum.RaycastFilterType.Exclude, bodies)
	local lift = if floor then math.max(floor.Position.Y + height - point.Y, 0) else 0
	return point + Vector3.new(0, lift, 0), look
end

function steps.stand(who, where)
	who = person(nil, who)
	local model, humanoid, root = living(who)
	local seat = humanoid.SeatPart
	if seat then
		-- The client of somebody who has just sat down keeps them seated.
		local weld = if onServer then seat:FindFirstChild("SeatWeld") else nil
		if weld then
			weld:Destroy()
		else
			humanoid.Sit = false
		end
		steps.till(function()
			return humanoid.SeatPart == nil
		end, 1)
	end
	local height = BridgeUnits.standing(model, humanoid, root)
	local bodies = { model }
	for _, player in Players:GetPlayers() do
		table.insert(bodies, player.Character)
	end
	local point, look = placeFor(where, root, height, bodies)
	local spot = CFrame.new(point)
	if math.abs(look.X) + math.abs(look.Z) > 0.01 then
		spot = CFrame.lookAt(point, point + Vector3.new(look.X, 0, look.Z))
	end
	if onServer and workspace.StreamingEnabled and who:IsA("Player") then
		pcall(who.RequestStreamAroundAsync, who, point, SPAWN_SECONDS)
	end

	local target = if typeof(where) == "Instance" and where:IsA("PVInstance") then where else nil
	local report = { touched = if target then false else nil }
	local touching = humanoid.Touched:Connect(function(part)
		if target and (part == target or part:IsDescendantOf(target)) then
			report.touched = true
		end
	end)
	model:PivotTo(spot * root.CFrame:ToObjectSpace(model:GetPivot()))
	root.AssemblyLinearVelocity = Vector3.zero
	root.AssemblyAngularVelocity = Vector3.zero
	if who:IsA("Player") then
		-- BridgePlayer on that client turns the camera too.
		who:SetAttribute("_ReniumFacing", spot.LookVector)
	end

	local started, seconds = os.clock(), 0
	local last, stillFor, awaySince = point, 0, nil
	local goneAfter = nil
	repeat
		local frame = RunService.Heartbeat:Wait()
		seconds = os.clock() - started
		if target and goneAfter == nil and not target:IsDescendantOf(workspace) then
			goneAfter = seconds
		end
		if humanoid.Health <= 0 then
			report.died = `after {rounded(seconds)} s`
			break
		elseif not model:IsDescendantOf(workspace) then
			report.moved = `the game removed this character after {rounded(seconds)} s`
			break
		end
		local shift = root.Position - point
		local isAway = Vector3.new(shift.X, math.max(shift.Y, 0), shift.Z).Magnitude > AWAY
		awaySince = if isAway then awaySince or seconds else nil
		stillFor = if (root.Position - last).Magnitude < 0.05 then stillFor + frame else 0
		last = root.Position
	until seconds >= 2 or (seconds >= 0.5 and stillFor >= REST_SECONDS)
	touching:Disconnect()
	if who:IsA("Player") then
		who:SetAttribute("_ReniumFacing", nil)
	end

	local under = floorUnder(root.Position, height + 1, Enum.RaycastFilterType.Exclude, bodies)
		or floorUnder(root.Position, height + 1, Enum.RaycastFilterType.Exclude, bodies, 1)
	report.on = if under then under.Instance else "nothing"
	report.at = root.Position
	if awaySince then
		report.moved = `by the game after {rounded(awaySince)} s`
	elseif under == nil and stillFor == 0 and report.died == nil then
		report.falling = if target and target:IsA("BasePart") and not target.CanCollide
			then `{target.Name} has CanCollide off and there is no floor under it`
			else "there is no floor under this place"
	end
	if goneAfter then
		report.gone = `{target.Name} was removed after {rounded(goneAfter)} s`
	end
	if root.Anchored then
		report.anchored = true
	end
	return report, seconds
end

-- `stand` for a chunk that may not return what it reports: `tell` gets what
-- happened to the character or to the thing meanwhile.
local function standAndTell(tell)
	return function(who, where)
		local report, seconds = steps.stand(who, where)
		local happened = if report.died then { "the character died ", report.died }
			elseif report.gone then { "", report.gone }
			elseif report.moved then { "the character was moved ", report.moved }
			elseif report.falling then { "the character falls: ", report.falling }
			else nil
		if happened then
			local place = if typeof(where) == "Instance" then where.Name else tostring(where)
			local took = `{rounded(seconds)} s`
			local ending = if string.sub(happened[2], -#took) == took then "" else `; it took {took}`
			tell(`on {place}: {happened[1]}{happened[2]}{ending}`, happened[2])
		end
		return report
	end
end

-- Takes the own character so far away that the client lets go of a thing, and
-- back again. Nothing here holds the thing meanwhile: what Luau holds would
-- come back as the same instance.
function steps.restream(thing)
	if onServer then
		error("restream plays the client that walks away: rbx lc 'return restream(workspace.Chest)'", 0)
	elseif typeof(thing) ~= "Instance" or not thing:IsDescendantOf(workspace) then
		error("restream(thing): thing is a part or model in Workspace", 0)
	elseif not workspace.StreamingEnabled then
		error("nothing streams in this place: Workspace.StreamingEnabled is off", 0)
	end
	local names, title = {}, thing.Name
	while thing ~= workspace do
		if thing:IsA("Model") and string.find(thing.ModelStreamingMode.Name, "Persistent", 1, true) then
			error(`{thing.Name} never leaves a client: its ModelStreamingMode is {thing.ModelStreamingMode.Name}`, 0)
		end
		table.insert(names, 1, thing.Name)
		thing = thing.Parent
	end
	-- Of a model only the parts leave, unless it is atomic.
	local function isHere(): boolean
		local found = workspace
		for _, name in names do
			found = found and found:FindFirstChild(name)
		end
		return found ~= nil and (found:IsA("BasePart") or found:FindFirstChildWhichIsA("BasePart", true) ~= nil)
	end
	if not isHere() then
		error(`{title} has no part, and only parts stream`, 0)
	end
	local _, _, root = living(Players.LocalPlayer)
	local home = root.CFrame
	local function stayAt(place, isDone)
		local started = os.clock()
		repeat
			root.CFrame, root.AssemblyLinearVelocity = place, Vector3.zero
			RunService.Heartbeat:Wait()
		until isDone() or os.clock() - started > STREAM_SECONDS
		return isDone(), rounded(os.clock() - started)
	end
	local isGone, away = stayAt(home + FAR, function()
		return not isHere()
	end)
	local isBack, back = stayAt(home, isHere)
	if not isGone then
		error(
			`{title} did not leave this client within {STREAM_SECONDS} s. A client lets go of what is far away when Workspace.StreamOutBehavior is Opportunistic as Play starts: rbx play -x, rbx l --edit 'workspace.StreamOutBehavior = Enum.StreamOutBehavior.Opportunistic', rbx play -s`,
			0
		)
	end
	return { gone = `after {away} s`, back = if isBack then `after {back} s` else `not within {STREAM_SECONDS} s` }
end

-- A player's character without what drives, arms or shields it.
local function bodyOf(who)
	local model = living(who)
	model.Archivable = true
	local copy = model:Clone()
	for _, item in copy:GetDescendants() do
		if item:IsA("LuaSourceContainer") or item:IsA("ForceField") or item:IsA("Tool") then
			item:Destroy()
		end
	end
	local humanoid = copy:FindFirstChildOfClass("Humanoid")
	humanoid.Health = humanoid.MaxHealth
	return copy
end

-- A copy of a player's character to hit: nothing shields, heals or moves it.
function steps.dummy(who, where)
	if not onServer then
		error("dummy() stands only on the server, where every client sees it: rbx l --server 'return dummy(me)'", 0)
	end
	local copy = bodyOf(who)
	copy.Name = "Dummy"
	copy.Parent = workspace
	steps.stand(copy, where or who)
	return copy
end

local function snapshot(value, depth)
	if type(value) ~= "table" or depth == 0 then
		return value
	end
	local copy = {}
	for key, item in value do
		copy[key] = snapshot(item, depth - 1)
	end
	return copy
end

local function difference(before, after)
	if type(before) ~= "table" or type(after) ~= "table" then
		return before ~= after, before, after
	end
	local differs, was, is = false, {}, {}
	for _, side in { before, after } do
		for key in side do
			local changed, old, new = difference(before[key], after[key])
			if changed then
				differs, was[key], is[key] = true, old, new
			end
		end
	end
	return differs, was, is
end

local function read(what, within)
	if type(what) == "function" and not within then
		return what()
	elseif typeof(what) == "table" then
		local values = {}
		for key, item in what do
			values[key] = if type(item) == "function" then item() else read(item, true)
		end
		return values
	elseif typeof(what) == "Instance" and (not within or what:IsA("ValueBase")) then
		return what.Value
	end
	return what
end

local function holdsPlainValues(values)
	for _, item in values do
		if type(item) == "number" or type(item) == "string" or type(item) == "boolean" then
			return true
		end
	end
	return false
end

local function needsFunction(value, what)
	if type(value) ~= "function" then
		error(`{what}, not {if value == nil then "nil" else `a {typeof(value)}`}`, 0)
	end
end

function steps.change(what, act, seconds)
	if typeof(what) ~= "table" and not (typeof(what) == "Instance" and what:IsA("ValueBase")) then
		needsFunction(what, "change(what, act): what is a function that reads the value, such as function() return hum(me).Health end")
	end
	needsFunction(act, "change(what, act): act is a function")
	seconds = seconds or 5
	local function look()
		local ok, value = pcall(read, what)
		return if ok then snapshot(value, 6) else `error: {value}`
	end
	local before = look()
	local last, changedAt = before, nil
	local started, actedAt, result = os.clock(), nil, nil
	task.spawn(function()
		result = table.pack(pcall(act))
		actedAt = os.clock()
	end)
	while true do
		local value = look()
		local now = os.clock()
		if difference(last, value) then
			last, changedAt = value, now
		end
		if actedAt == nil and now - started >= seconds + ACT_SECONDS then
			break
		elseif actedAt and (now - actedAt >= seconds or (changedAt and now - changedAt >= REST_SECONDS)) then
			break
		end
		task.wait()
	end
	local differs, was, is = difference(before, last)
	local report = {}
	if differs then
		report.before, report.after, report.seconds = was, is, rounded(changedAt - started)
		if os.clock() - changedAt < REST_SECONDS then
			report.note = "still changing"
		end
	else
		report.before = if type(before) == "table" then nil else before
		report.after = before
		report.note = if changedAt
			then `changed and was back after {rounded(changedAt - started)} s`
			else `unchanged for {seconds} s`
		if changedAt == nil and typeof(what) == "table" and holdsPlainValues(what) then
			report.note ..= "; a plain value in a table of your own is read once, so give it as a function"
		end
	end
	if result == nil then
		report.act = "still running"
	elseif not result[1] then
		report.act = `error: {result[2]}`
	elseif result[2] ~= nil then
		report.act = result[2]
	end
	return report
end

function steps.till(condition, seconds)
	needsFunction(condition, "till(condition): condition is a function, such as function() return Round.over end")
	seconds = seconds or 10
	local started = os.clock()
	while true do
		local ok, value = pcall(condition)
		if ok and value then
			return value, rounded(os.clock() - started)
		elseif os.clock() - started >= seconds then
			return false, `not within {seconds} s; it is {value}`
		end
		task.wait()
	end
end

-- What a chunk's own thread connects ends with the chunk's runner, so the
-- recorder connects on a thread of this module.
local host = coroutine.create(function(job)
	while true do
		job = coroutine.yield(pcall(job))
	end
end)

local function hosted(job)
	local _, ok, problem = coroutine.resume(host, job)
	if not ok then
		error(problem, 0)
	end
end

local crowd = nil

-- The work of `count` more players until crowd(0) or the end of Play. On the
-- server a character walks about for each, moved by the client of `who` as real
-- ones are by theirs. `act` runs for each `perSecond` times a second: on a
-- client it sends what that client would, on the server it calls the game.
function steps.crowd(who, count, act, perSecond)
	if type(count) ~= "number" or count % 1 ~= 0 or count < 0 or count > MOST_MORE_PLAYERS then
		error(`crowd(count, act, perSecond): count is how many more players there are, 0 to {MOST_MORE_PLAYERS}; 0 ends it`, 0)
	elseif act ~= nil then
		needsFunction(act, "crowd(count, act, perSecond): act is a function of the number of the player and its character")
	elseif count > 0 and not onServer then
		error("on a client crowd(count, act, perSecond) needs act, which sends what a player sends; characters come with it on the server", 0)
	end
	for _, model in if crowd then crowd.models else {} do
		model:Destroy()
	end
	perSecond = perSecond or 1
	local now = { models = {} }
	crowd = now
	if count == 0 then
		return "no more players than there are"
	end
	local body, home, height, reach
	local function spot(around, within)
		local bodies = table.clone(now.models)
		for _, player in Players:GetPlayers() do
			table.insert(bodies, player.Character)
		end
		local place = around + Vector3.new(math.random(-within, within), 10, math.random(-within, within))
		local floor = floorUnder(place, 30, Enum.RaycastFilterType.Exclude, bodies)
		return if floor then floor.Position + Vector3.yAxis * height else nil
	end
	local function walker(index)
		local model, humanoid, root = nil, nil, nil
		if now.models[index] then
			model, humanoid, root = alive(now.models[index])
		end
		if model == nil then
			if now.models[index] then
				now.models[index]:Destroy()
			end
			model = body:Clone()
			model.Name = `Crowd{index}`
			model:PivotTo(CFrame.new(spot(home, reach) or home))
			model.Parent = workspace
			now.models[index] = model
			model, humanoid, root = alive(model)
			if root:CanSetNetworkOwnership() then
				root:SetNetworkOwner(who)
			end
		end
		local to = spot(root.Position, WALK_STUDS)
		if to then
			humanoid:MoveTo(to)
		end
	end
	if onServer then
		local _, humanoid, root = living(who)
		body, home, height = bodyOf(who), root.Position, BridgeUnits.standing(who.Character, humanoid, root)
		reach = math.ceil(4 * math.sqrt(count))
		for index = 1, count do
			walker(index)
		end
	end
	if act then
		act(1, now.models[1])
	end
	hosted(function()
		if onServer then
			task.spawn(function()
				local index = 0
				while crowd == now do
					index = index % count + 1
					walker(index)
					task.wait(WALK_SECONDS / count)
				end
			end)
		end
		if act then
			task.spawn(function()
				local index, due = 0, 0
				while crowd == now do
					due += task.wait() * count * perSecond
					while due >= 1 do
						index, due = index % count + 1, due - 1
						task.spawn(act, index, now.models[index])
					end
				end
			end)
		end
	end)
	return {
		players = count,
		characters = if onServer then `{count} in Workspace, Crowd1 to Crowd{count}` else nil,
		calls = if act then `{rounded(count * perSecond)} a second{if onServer then "" else `, all from {Players.LocalPlayer.Name}`}` else nil,
		missing = `Players:GetPlayers() still gives {#Players:GetPlayers()}: loops over players, their data and what goes out to each client cost no more than before`,
	}
end

local recording = nil

-- A recording's connections end with it.
local function on(signal, handler)
	local connection = signal:Connect(handler)
	table.insert(recording.undo, function()
		connection:Disconnect()
	end)
end

local function isNew(object)
	local fresh = not recording.followed[object]
	recording.followed[object] = true
	return fresh
end

local function shown(value)
	local kind = typeof(value)
	local text = if kind == "Instance"
		then value.Name
		elseif kind == "string" then `"{value}"`
		elseif kind == "number" then tostring(rounded(value))
		elseif kind == "buffer" then `a buffer of {buffer.len(value)} bytes`
		else tostring(value)
	if kind == "table" then
		local ok, json = pcall(HttpService.JSONEncode, HttpService, value)
		text = if ok then json else "a table"
	end
	return if #text > TEXT_LENGTH then `{string.sub(text, 1, TEXT_LENGTH)}...` else text
end

local function list(...)
	local parts = table.pack(...)
	for index = 1, parts.n do
		parts[index] = shown(parts[index])
	end
	return table.concat(parts, ", ")
end

local function note(subject, text)
	local entry = { at = os.clock() - recording.started, subject = subject, text = text }
	table.insert(recording.entries, entry)
	recording.latest[subject] = entry
	return entry
end

local function noteChange(subject, from, to, about)
	local latest = recording.latest[subject]
	local rises = type(from) == "number" and type(to) == "number" and to > from
	local now = os.clock() - recording.started
	-- Healing and a running counter are one line, each hit is its own.
	local pause = if not string.find(subject, " health$") then 0.1 elseif rises then 1.5 else 0
	if latest and latest.to == from and latest.rises == rises and type(to) == "number" and now - latest.till < pause then
		latest.to, latest.till, latest.count = to, now, latest.count + 1
		return
	end
	local entry = note(subject, about)
	entry.from, entry.to, entry.rises, entry.till, entry.count = from, to, rises, now, 1
	return entry
end

local function watchUnits(subject, find)
	local group = BridgeUnits.watch(find)
	table.insert(recording.groups, { subject = subject, isWhole = true, lines = group.lines })
	return group.step
end

local function isRig(object)
	return object:IsA("Model")
		and (object:FindFirstChildOfClass("Humanoid") or object:FindFirstChildOfClass("AnimationController")) ~= nil
end

local function isUnit(object)
	return isRig(object) and Players:GetPlayerFromCharacter(object) == nil
end

-- The units in a folder, also those that come while it is recorded.
local function followUnits(object, subject)
	local units, step = {}, nil
	local function met(item)
		local model = item.Parent
		if (item:IsA("Humanoid") or item:IsA("AnimationController")) and model ~= object and isUnit(model) and not table.find(units, model) then
			table.insert(units, model)
			if step == nil then
				step = watchUnits(subject, function()
					return units
				end)
				on(RunService.Heartbeat, step)
			end
		end
	end
	for _, class in { "Humanoid", "AnimationController" } do
		for _, item in object:QueryDescendants(class) do
			met(item)
		end
	end
	on(object.DescendantAdded, met)
	on(object.DescendantRemoving, function(item)
		local at = item:IsA("Model") and table.find(units, item)
		if at then
			table.remove(units, at)
		end
	end)
end

local function isPlace(value)
	return typeof(value) == "Vector3" or typeof(value) == "CFrame" or (typeof(value) == "Instance" and value:IsA("PVInstance"))
end

-- A function is read every frame. The places it gives are units; of anything
-- else each change is a line.
local function sample(subject, readIt)
	local last, step, source = {}, nil, {}
	local function values()
		local ok, value = pcall(readIt)
		return if not ok then { [subject] = `error: {value}` }
			elseif typeof(value) == "table" then value
			else { [subject] = value }
	end
	local function see(key, value)
		local name = if key == subject then subject else `{subject} {if typeof(key) == "Instance" then key.Name else tostring(key)}`
		local now = os.clock() - recording.started
		local seen = recording.seen[name]
		if seen == nil then
			seen = { first = value, lines = 0, low = value, lowAt = now, high = value, highAt = now, sum = 0, count = 0 }
			recording.seen[name] = seen
			table.insert(recording.sampled, name)
		elseif last[key] ~= value then
			local entry = noteChange(name, last[key], value)
			if entry then
				entry.source = source
				seen.lines += 1
			end
		end
		seen.last = value
		if type(value) == "number" and type(seen.low) == "number" then
			seen.sum += value
			seen.count += 1
			if value < seen.low then
				seen.low, seen.lowAt = value, now
			elseif value > seen.high then
				seen.high, seen.highAt = value, now
			end
		end
	end
	on(RunService.Heartbeat, function(delta)
		if step then
			step(delta)
			return
		end
		local seen = values()
		if isPlace(select(2, next(seen))) then
			step = watchUnits(subject, function()
				local places = values()
				return if isPlace(select(2, next(places))) then places else {}
			end)
			return
		end
		for key, value in seen do
			see(key, value)
		end
		for key in last do
			if seen[key] == nil then
				see(key, nil)
			end
		end
		last = table.clone(seen)
	end)
end

-- The animations somebody plays and when their markers really come. What the
-- Animate script of a character plays stays untold.
local function watchTracks(controller, subject)
	local own = recording
	local animator = controller:WaitForChild("Animator", SPAWN_SECONDS)
	if animator == nil or recording ~= own then
		return
	end
	local began, reached = {}, {}
	local function hear(track, name)
		local found, clip = pcall(AnimationClipProvider.GetAnimationClipAsync, AnimationClipProvider, track.Animation.AnimationId)
		if not found or recording ~= own then
			return
		end
		local markers = BridgeUnits.markersOf(clip)
		for _, marker in markers do
			local called = marker[1]
			if reached[track][called] == nil then
				reached[track][called] = false
				on(track:GetMarkerReachedSignal(called), function()
					reached[track][called] = true
					note(subject, `{name} marker "{called}" {rounded(os.clock() - began[track])} s after it began, {rounded(track.TimePosition)} s into the clip`)
				end)
			end
		end
		on(track.Stopped, function()
			for _, marker in markers do
				if not reached[track][marker[1]] then
					note(subject, `{name} stopped before its marker "{marker[1]}" at {rounded(marker[2])} s of the clip`)
					break
				end
			end
		end)
	end
	on(animator.AnimationPlayed, function(track)
		local animation, animate = track.Animation, controller.Parent:FindFirstChild("Animate")
		for _, usual in if animate then animate:QueryDescendants("Animation") else {} do
			if usual.AnimationId == animation.AnimationId then
				return
			end
		end
		-- What another computer plays comes without the name.
		local name = if animation.Name ~= "Animation" then animation.Name else animation.AnimationId
		began[track] = os.clock()
		local entry = note(subject, `plays {name}`)
		if reached[track] then
			for called in reached[track] do
				reached[track][called] = false
			end
		else
			reached[track] = {}
			task.spawn(hear, track, name)
		end
		-- The game sets the speed after it plays the track.
		task.defer(function()
			entry.text ..= if track.Speed ~= 1 then ` at speed {rounded(track.Speed)}` else ""
		end)
	end)
end

local function watchHumanoid(humanoid, subject)
	if not isNew(humanoid) then
		return
	end
	task.spawn(watchTracks, humanoid, subject)
	local last, dead = humanoid.Health, false
	-- Roblox's own Health script goes on healing a dead one, in vain.
	on(humanoid.HealthChanged, function(health)
		if not dead then
			noteChange(`{subject} health`, last, health)
		end
		last = health
	end)
	on(humanoid.Died, function()
		dead = true
		note(subject, "died")
	end)
end

local function watch(object, subject)
	if not isNew(object) then
		return
	end
	local values = object:GetAttributes()
	on(object.AttributeChanged, function(name)
		if name == "_ReniumFacing" then
			return
		end
		local value = object:GetAttribute(name)
		noteChange(`{subject}@{name}`, values[name], value)
		values[name] = value
	end)
	local humanoid = object:FindFirstChildOfClass("Humanoid")
	local fired = if object:IsA("BindableEvent")
		then object.Event
		elseif not (object:IsA("RemoteEvent") or object:IsA("UnreliableRemoteEvent")) then nil
		elseif onServer then object.OnServerEvent
		else object.OnClientEvent
	for class, event in PRESSES do
		if object:IsA(class) then
			on(object[event], function()
				note(subject, "pressed")
			end)
		end
	end
	if fired then
		on(fired, function(...)
			note(subject, `({list(...)})`).atOnce = 1
		end)
	elseif object:IsA("ValueBase") then
		local last = object.Value
		on(object.Changed, function(value)
			noteChange(subject, last, value)
			last = value
		end)
	elseif humanoid then
		watchHumanoid(humanoid, subject)
	elseif not object:IsA("Player") then
		local controller = object:FindFirstChildOfClass("AnimationController")
		if controller then
			task.spawn(watchTracks, controller, subject)
		end
		followUnits(object, subject)
		local children = object:GetChildren()
		for _, child in children do
			if child:IsA("ValueBase") then
				watch(child, `{subject} {child.Name}`)
			end
		end
		local count = #children
		local function changed(by)
			return function(child)
				if by > 0 and not onServer and child:IsA("Model") then
					-- A client gets the parts of a model after the model.
					task.wait(REST_SECONDS)
				end
				if isUnit(child) then
					return
				end
				count += by
				noteChange(`{subject} children`, count - by, count, ` ({if by > 0 then "+" else "-"}{child.Name})`)
			end
		end
		on(object.ChildAdded, changed(1))
		on(object.ChildRemoved, changed(-1))
	end
end

-- Each new thing of the name is measured by itself, a character each time it
-- goes limp, and the last few are told.
local function watchMachine(subject, isWhole, find)
	local machines, target, humanoid, moves = {}, nil, nil, false
	table.insert(recording.groups, { subject = subject, isWhole = isWhole, lines = function()
		local lines = {}
		for _, machine in machines do
			for _, line in machine.lines() do
				table.insert(lines, line)
			end
		end
		return lines
	end })
	return function(delta)
		local found, moved = find(), moves
		if found ~= target then
			target, moved = found, false
			humanoid = found and found:FindFirstChildOfClass("Humanoid")
		end
		moves = found ~= nil and (humanoid == nil or humanoid.PlatformStand or LIMP[humanoid:GetState().Name] ~= nil)
		if moves and not moved then
			table.insert(machines, BridgeMachines.watch(found))
			if #machines > MOST_MACHINES then
				table.remove(machines, 1)
			end
		end
		if moves then
			machines[#machines].step(delta)
		end
	end
end

-- What moves as one: a part or a model, and of a folder or the workspace each
-- model with joints of its own that is no unit, or all of a folder of parts.
local function machinesIn(object)
	local isWorkspace, machines = object == workspace, {}
	if object:IsA("PVInstance") and not isWorkspace then
		return { object }
	end
	local function find(folder)
		for _, child in folder:GetChildren() do
			if child:IsA("Folder") then
				find(child)
			elseif child:IsA("Model") and not isRig(child) and #child:QueryDescendants("Constraint") > 0 then
				table.insert(machines, child)
			end
		end
	end
	find(object)
	local isOne = #machines == 0
		and not isWorkspace
		and object:FindFirstChildWhichIsA("BasePart", true)
		and not object:FindFirstChildWhichIsA("Humanoid", true)
	return if isOne then { object } else machines
end

local function follow(object)
	object = if object:IsA("Humanoid") then object.Parent else object
	if recording.followed[object] then
		return
	end
	local subject, own = object.Name, recording
	local isCamera = object:IsA("Camera")
	if (isCamera or object == Players.LocalPlayer) and isNew("camera") then
		sample("the camera follows", function()
			return (BridgeUnits.followed(workspace.CurrentCamera))
		end)
	end
	if isCamera then
		return
	end
	watch(object, subject)
	if object:IsA("Player") then
		local function spawned(character)
			local humanoid = character:WaitForChild("Humanoid", SPAWN_SECONDS)
			if humanoid and recording == own then
				watchHumanoid(humanoid, subject)
			end
		end
		if object.Character then
			task.spawn(spawned, object.Character)
		end
		on(RunService.Heartbeat, watchUnits(subject, function()
			return { object.Character }
		end))
		on(object.CharacterAdded, function(character)
			note(subject, "spawned")
			spawned(character)
		end)
		local stats = object:FindFirstChild("leaderstats")
		if stats then
			watch(stats, subject)
		end
	elseif object.Parent then
		local parent = object.Parent
		if isRig(object) then
			on(RunService.Heartbeat, watchUnits(subject, function()
				return { object }
			end))
		end
		local named = {}
		for _, machine in machinesIn(object) do
			local isWhole, name = machine == object, machine.Name
			named[name] = (named[name] or 0) + 1
			local number = if named[name] > 1 then `[{named[name]}]` else ""
			on(RunService.Heartbeat, watchMachine(if isWhole then subject else `{subject}.{name}{number}`, isWhole, function()
				return if isWhole then object else machine
			end))
		end
		local function replace(child)
			if object == nil and child and child.Name == subject then
				object = child
				note(subject, "came back")
				watch(child, subject)
			end
		end
		on(parent.ChildAdded, replace)
		on(parent.ChildRemoved, function(child)
			if child == object then
				note(subject, "removed")
				object = nil
				replace(parent:FindFirstChild(subject))
			end
		end)
	end
end

local function spyable(module, name)
	local subject = if moduleNames[module] then `{moduleNames[module]}.{name}` else name
	if type(module[name]) ~= "function" then
		error(`{subject} is not a function but {module[name]}`, 0)
	elseif table.isfrozen(module) then
		error(`{subject} cannot be recorded: its table is frozen`, 0)
	end
	return subject
end

local function spy(module, name)
	local subject = spyable(module, name)
	if recording.calls[subject] then
		return
	end
	local original, own = module[name], rawget(module, name)
	recording.calls[subject] = 0
	rawset(module, name, function(...)
		local active = recording
		local entry = nil
		if active and active.calls[subject] then
			active.calls[subject] += 1
			entry = note(subject, `({if (...) == module then list(select(2, ...)) else list(...)})`)
			entry.open = true
		end
		local results = table.pack(original(...))
		if entry then
			entry.open = false
			entry.text ..= if results.n > 0 then ` -> {list(table.unpack(results, 1, results.n))}` else ""
		end
		return table.unpack(results, 1, results.n)
	end)
	table.insert(recording.undo, function()
		rawset(module, name, own)
	end)
end

local function firstOf(names)
	local more = if #names > SINGLE_LINES then ` and {#names - SINGLE_LINES} more` else ""
	return table.concat(names, ", ", 1, math.min(#names, SINGLE_LINES)) .. more
end

-- A value that changed on and on is one line, as are many alike changes of
-- one function's values.
local function sampledLines(lines)
	local unchanged = {}
	for _, name in recording.sampled do
		local seen = recording.seen[name]
		if seen.lines == 0 and seen.first == seen.last then
			table.insert(unchanged, `{name} {shown(seen.last)}`)
		elseif seen.lines > SINGLE_LINES and seen.count > 0 then
			table.insert(
				lines,
				`{name} {shown(seen.first)} -> {shown(seen.last)}, lowest {shown(seen.low)} at {rounded(seen.lowAt)} s, highest {shown(seen.high)} at {rounded(seen.highAt)} s, {shown(seen.sum / seen.count)} on average`
			)
		end
	end
	if #unchanged > 0 then
		table.insert(lines, `unchanged: {firstOf(unchanged)}`)
	end
end

local function shownEntries()
	local entries, alike, counts = {}, {}, {}
	local function isRange(entry)
		local seen = entry.source and recording.seen[entry.subject]
		return seen and seen.lines > SINGLE_LINES and seen.count > 0
	end
	for _, entry in recording.entries do
		if entry.source and not isRange(entry) then
			counts[entry.source] = (counts[entry.source] or 0) + 1
		end
	end
	-- The same event more than once in a moment is one line.
	local function isRepeated(entry): boolean
		for index = #entries, 1, -1 do
			local before = entries[index]
			if entry.at - before.at > AT_ONCE then
				break
			elseif before.atOnce and before.subject == entry.subject and before.text == entry.text then
				before.atOnce += 1
				return true
			end
		end
		entry.atOnce = 1
		return false
	end
	for _, entry in recording.entries do
		if isRange(entry) or entry.atOnce and isRepeated(entry) then
			continue
		elseif (counts[entry.source] or 0) > ALIKE_LINES then
			local text = `{shown(entry.from)} -> {shown(entry.to)}`
			local first = alike[text]
			if first then
				first.times += 1
				first.till = entry.at
				continue
			end
			entry = table.clone(entry)
			entry.times, alike[text] = 1, entry
		end
		table.insert(entries, entry)
	end
	return entries
end

local function recordedLines()
	recording.isRead = true
	local entries, lines, still = shownEntries(), {}, {}
	for _, group in recording.groups do
		for _, line in group.lines() do
			if group.isWhole or not string.find(line, "^did not move") then
				table.insert(lines, `{group.subject}: {line}`)
			else
				table.insert(still, group.subject)
			end
		end
	end
	if #still > 0 then
		table.insert(lines, `did not move: {firstOf(still)}`)
	end
	sampledLines(lines)
	local first = math.max(#entries - LOG_LINES + 1, 1)
	if first > 1 then
		table.insert(lines, `... {first - 1} earlier lines`)
	end
	for index = first, #entries do
		local entry = entries[index]
		local at = `{rounded(entry.at)} s`
		if entry.count and entry.count > 1 then
			at = `{rounded(entry.at)} to {rounded(entry.till)} s`
		end
		local text = entry.text or ""
		if entry.count then
			text = `{shown(entry.from)} -> {shown(entry.to)}{if entry.count > 1 then ` in {entry.count} steps` else text}`
		end
		if entry.times and entry.times > 1 then
			text ..= ` and {entry.times - 1} more alike until {rounded(entry.till)} s`
		end
		if entry.atOnce and entry.atOnce > 1 then
			text ..= ` {entry.atOnce} times at once, as from a handler connected {entry.atOnce} times`
		end
		table.insert(lines, `{at} {entry.subject} {text}{if entry.open then " (did not return)" else ""}`)
	end
	for subject, count in recording.calls do
		if count == 0 then
			table.insert(lines, `{subject}: 0 calls (code that kept the function in a local before is not seen)`)
		end
	end
	if #lines == 0 then
		lines[1] = `nothing happened in {rounded(os.clock() - recording.started)} s`
	end
	return lines
end

function steps.rec(...)
	local things = table.pack(...)
	if things.n == 0 then
		return if recording then recordedLines() else "nothing is recorded yet: rec(thing, ...) starts it"
	end
	-- Nothing starts before all of it can be recorded.
	local starts, module, label = {}, nil, nil
	for index = 1, things.n do
		local thing = things[index]
		if typeof(thing) == "table" then
			module = thing
			if type(things[index + 1]) ~= "string" then
				for name, member in table.clone(module) do
					if type(member) == "function" and type(name) == "string" then
						spyable(module, name)
						table.insert(starts, { spy, module, name })
					end
				end
			end
		elseif type(thing) == "string" and module and (type(things[index + 1]) ~= "function" or type(module[thing]) == "function") then
			spyable(module, thing)
			table.insert(starts, { spy, module, thing })
		elseif type(thing) == "function" then
			table.insert(starts, { sample, label or "value", thing })
			module, label = nil, nil
		elseif type(thing) == "string" and type(things[index + 1]) == "function" then
			label = thing
		elseif type(thing) == "string" then
			error(`rec takes "{thing}" only after the module that has this function: rec(Module, "{thing}"); rec(me) records all of a player, and rec("{thing}", function() return ... end) any value`, 0)
		elseif typeof(thing) ~= "Instance" then
			error(`rec takes instances, players, modules and functions that read a value; its argument {index} is {thing}`, 0)
		elseif thing:IsA("RemoteFunction") or thing:IsA("BindableFunction") then
			error(`nothing can listen in on the {thing.ClassName} {thing.Name}; record the module function it calls: rec(Module, "Fn")`, 0)
		else
			table.insert(starts, { follow, thing })
		end
	end
	hosted(function()
		if recording == nil or recording.isRead then
			for _, undo in if recording then recording.undo else {} do
				undo()
			end
			recording = {
				started = os.clock(), entries = {}, latest = {}, calls = {}, followed = {}, undo = {},
				groups = {}, sampled = {}, seen = {},
			}
		end
		for _, start in starts do
			start[1](start[2], start[3])
		end
	end)
	return nil
end

-- What no honest client sends in place of `good`; `nil` stands for itself.
local function oddFor(good)
	local kind = typeof(good)
	local odd = { "nil", 0 / 0, math.huge, -1, "", string.rep("x", 5000), true, {}, workspace, Vector3.zero }
	local more = if kind == "number" then { -good, good + 0.5, good + 1e9, tostring(good) }
		elseif kind == "string" then { `{good} `, string.upper(good), "__index", "..", { good } }
		elseif kind == "Vector3" then { good * (0 / 0), good + Vector3.one * 1e6, -good }
		elseif kind == "CFrame" then { good * CFrame.new(0 / 0, 0, 0), good + Vector3.one * 1e6 }
		elseif kind == "buffer" then { buffer.create(0), buffer.create(buffer.len(good)), buffer.create(buffer.len(good) + 1) }
		elseif kind == "Instance" then { Players.LocalPlayer, Players.LocalPlayer.Character, game }
		elseif kind == "table" then { { good }, { [1] = good, [3] = "gap" } }
		else {}
	return table.move(more, 1, #more, #odd + 1, odd)
end

local FLOOD = 50

function steps.fuzz(remote, ...)
	if onServer then
		error("fuzz plays the client that cheats: rbx lc 'return fuzz(REMOTE, GOOD ARGUMENTS)'", 0)
	elseif typeof(remote) ~= "Instance" or not (remote:IsA("RemoteFunction") or remote:IsA("RemoteEvent") or remote:IsA("UnreliableRemoteEvent")) then
		error("fuzz(remote, ...): remote is a RemoteEvent or RemoteFunction, then the arguments an honest client sends", 0)
	end
	local good = table.pack(...)
	local report = { sent = 0, flood = FLOOD }
	local open = 0
	local function send(...)
		report.sent += 1
		if not remote:IsA("RemoteFunction") then
			remote:FireServer(...)
			return
		end
		open += 1
		task.spawn(function(...)
			local answer = table.pack(pcall(remote.InvokeServer, remote, ...))
			local text = if answer[1] then list(table.unpack(answer, 2, answer.n)) else `error: {answer[2]}`
			report.answers = report.answers or {}
			report.answers[text] = (report.answers[text] or 0) + 1
			open -= 1
		end, ...)
	end
	send()
	for index = 1, good.n do
		for _, odd in oddFor(good[index]) do
			local values = table.clone(good)
			values[index] = if odd == "nil" then nil else odd
			send(table.unpack(values, 1, good.n))
		end
		task.wait()
	end
	for _ = 1, FLOOD do
		send(table.unpack(good, 1, good.n))
	end
	-- Errors of the server's handlers are in the reply once they had time to come.
	task.wait(0.5 + 2 * Players.LocalPlayer:GetNetworkPing())
	steps.till(function()
		return open == 0
	end, 3)
	report.unanswered = if open > 0 then open else nil
	return report
end

local function titleOf(name, key)
	return `{if name == "" then "global store" else name}/{key}`
end

-- The keys of a player among those the game has used in a Play with separate
-- saves, and the names of the others.
local function usedKeys(calls, id, name)
	local pattern = `{if string.sub(id, 1, 1) == "-" then "%" else "%f[%d]"}{id}%f[^%d]`
	local found, others = {}, {}
	for _, call in HttpService:JSONDecode(calls) do
		local title = titleOf(call[1], call[3])
		if string.find(call[3], pattern) or string.find(call[3], name, 1, true) then
			table.insert(found, { title = title, store = call[1], scope = call[2], key = call[3], ordered = call[4] })
		else
			table.insert(others, title)
		end
	end
	table.sort(others)
	return found, others
end

local function storeSources()
	local sources = {}
	for _, script in game:QueryDescendants("LuaSourceContainer") do
		local ok, source = pcall(function()
			return script.Source
		end)
		if ok and string.find(source, "Store", 1, true) then
			table.insert(sources, source)
		end
	end
	return sources
end

-- The data stores the scripts name, or all when they name none that exists.
local function namedStores(sources)
	local named, others = {}, {}
	for _, source in sources do
		for opener, name in string.gmatch(source, `([%w_.:]+)%s*%(%s*["']([^"'\n]+)["']`) do
			if
				(string.find(opener, "Store$") or string.find(opener, "Store%.[nN]ew$"))
				and not string.find(opener, "Ordered", 1, true)
			then
				named[name] = true
			end
		end
	end
	local pages = game:GetService("DataStoreService"):ListDataStoresAsync()
	for page = 1, STORE_PAGES do
		for _, info in pages:GetCurrentPage() do
			local name = info.DataStoreName
			for _, source in sources do
				if string.find(source, `"{name}"`, 1, true) or string.find(source, `'{name}'`, 1, true) then
					named[name] = true
					break
				end
			end
			if not named[name] then
				table.insert(others, name)
			end
		end
		if pages.IsFinished or page == STORE_PAGES then
			break
		end
		pages:AdvanceToNextPageAsync()
	end
	local names = {}
	for name in named do
		table.insert(names, name)
	end
	if #names == 0 then
		return table.move(others, 1, STORE_COUNT, 1, names), {}
	end
	return names, others
end

-- How the scripts spell a player's key, and how `listed` keys do, with `id` in it.
local function spelledKeys(sources, listed, id, name)
	local spelled = { [`global/{id}`] = true, [`global/{name}`] = true }
	for _, key in listed do
		local own, count = string.gsub(key, "%d%d%d%d%d+", id)
		if count > 0 then
			spelled[own] = true
		end
	end
	for _, source in sources do
		for before in string.gmatch(source, `["']([%w_%-:/|.]+)["']%s*%.%.%s*[%w_.:(]*[Uu]ser[Ii][Dd]`) do
			spelled[`global/{before}{id}`] = true
		end
		for after in string.gmatch(source, `[Uu]ser[Ii][Dd]%)?%s*%.%.%s*["']([%w_%-:/|.]+)["']`) do
			spelled[`global/{id}{after}`] = true
		end
		for before, after in string.gmatch(source, `["']([%w_%-:/|.]*)%%[dsi]([%w_%-:/|.]*)["'][^\n]-[Uu]ser[Ii][Dd]`) do
			spelled[`global/{before}{id}{after}`] = true
		end
		for before, after in string.gmatch(source, "`([%w_%-:/|.]*){[^}`\n]*[Uu]ser[Ii][Dd][^}`\n]*}([%w_%-:/|.]*)`") do
			spelled[`global/{before}{id}{after}`] = true
		end
	end
	return spelled
end

local function together(items, act)
	local open = 0
	for _, item in items do
		open += 1
		task.spawn(function()
			local ok, problem = pcall(act, item)
			if not ok then
				item.problem = problem
			end
			open -= 1
		end)
	end
	while open > 0 do
		task.wait()
	end
end

local function readKey(entry)
	local stores = game:GetService("DataStoreService")
	if entry.ordered then
		entry.value = stores:GetOrderedDataStore(entry.store, entry.scope):GetAsync(entry.key)
		return
	end
	local options = Instance.new("DataStoreGetOptions")
	options.UseCache = false
	entry.open = entry.open
		or if entry.store == "" then stores:GetGlobalDataStore() else stores:GetDataStore(entry.store, entry.scope)
	entry.value, entry.info = entry.open:GetAsync(entry.key, options)
end

-- The keys of a player in the live stores of the place that is open in Edit,
-- in every spelling the code or the keys of other players have.
local function liveKeys(id, name)
	local sources = storeSources()
	local listing, names, others = pcall(namedStores, sources)
	if not listing then
		error(`Studio may not read the saves of this experience: {names}`, 0)
	end
	local options = Instance.new("DataStoreOptions")
	options.AllScopes = true
	local places = {}
	for _, store in names do
		table.insert(places, { store = store })
	end
	local found = {}
	together(places, function(place)
		place.open = game:GetService("DataStoreService"):GetDataStore(place.store, "", options)
		local listed = {}
		for _, info in place.open:ListKeysAsync("", 100):GetCurrentPage() do
			table.insert(listed, info.KeyName)
		end
		local entries = {}
		for key in spelledKeys(sources, listed, id, name) do
			local title = titleOf(place.store, (string.gsub(key, "^global/", "")))
			table.insert(entries, { title = title, store = place.store, open = place.open, key = key })
		end
		together(entries, readKey)
		for _, entry in entries do
			if entry.value ~= nil or entry.problem or table.find(listed, entry.key) then
				table.insert(found, entry)
			end
		end
	end)
	local without = {}
	for _, place in places do
		if place.problem and not string.find(place.problem, "404", 1, true) then
			table.insert(found, { title = place.store, problem = place.problem })
		else
			table.insert(without, place.store)
		end
	end
	return found, without, others
end

local function savedAt(info, millis)
	local text = string.gsub(DateTime.fromUnixTimestampMillis(info.UpdatedTime):ToIsoDate(), "%.%d+Z$", "Z")
	local minutes = math.max(millis - info.UpdatedTime, 0) // 60000
	return if minutes < 60 then `{text}, {minutes} min ago` else text
end

-- What a save held before: only the fields that are not what they are now.
local function history(entry)
	local millis = DateTime.now().UnixTimestampMillis
	local earlier, seen = {}, { [if entry.info then entry.info.Version else ""] = true }
	for _, version in entry.open:ListVersionsAsync(entry.key, Enum.SortDirection.Descending, 0, 0, 2):GetCurrentPage() do
		if not (version.IsDeleted or seen[version.Version]) then
			table.insert(earlier, { version = version.Version })
		end
	end
	for _, hours in { 1, 24, 72, 168, 696 } do
		table.insert(earlier, { millis = millis - hours * 3600000 })
	end
	together(earlier, function(one)
		if one.version then
			one.value, one.info = entry.open:GetVersionAsync(entry.key, one.version)
		else
			one.value, one.info = entry.open:GetVersionAtTimeAsync(entry.key, one.millis)
		end
	end)
	local was = {}
	for _, one in earlier do
		if one.info and one.value ~= nil and not seen[one.info.Version] then
			seen[one.info.Version] = true
			local differs, before = difference(one.value, entry.value)
			if differs then
				was[savedAt(one.info, millis)] = before
			end
		end
	end
	entry.report = {
		now = if entry.value == nil then "removed" else entry.value,
		savedAt = if entry.info then savedAt(entry.info, millis) else nil,
		was = if next(was) then was else nil,
	}
end

-- Writes what `change` changed in the values, unless the game saved the key
-- in between.
local function rewrite(entries, change)
	local values, byTitle = {}, {}
	for _, entry in entries do
		if entry.info then
			values[entry.title], byTitle[entry.title] = snapshot(entry.value, math.huge), entry
		end
	end
	change(values)
	local writes = {}
	for title, entry in byTitle do
		local differs, was, is = difference(entry.value, values[title])
		if values[title] == nil then
			error(`{title} is nil after the change; give it a value, nothing was written`, 0)
		elseif differs then
			table.insert(writes, { title = title, entry = entry, was = was, is = is })
		end
	end
	for title in values do
		if byTitle[title] == nil then
			local titles = {}
			for known in byTitle do
				table.insert(titles, known)
			end
			error(`This player has no key {title}, so nothing was written; there are {table.concat(titles, ", ")}`, 0)
		end
	end
	local report, millis = {}, DateTime.now().UnixTimestampMillis
	together(writes, function(write)
		local entry, free = write.entry, false
		entry.open:UpdateAsync(entry.key, function(_, info)
			free = info ~= nil and info.Version == entry.info.Version
			if free then
				return values[write.title], info:GetUserIds(), info:GetMetadata()
			end
			return nil
		end)
		write.done = free
	end)
	for _, write in writes do
		report[write.title] = if write.done
			then {
				before = write.was,
				after = write.is,
				note = if millis - write.entry.info.UpdatedTime < AUTOSAVE_MINUTES * 60000
					then `saved last {savedAt(write.entry.info, millis)}: if the player is in the game, that server overwrites this when it saves; have them leave, then read it again`
					else nil,
			}
			else `not written: {write.problem or "the game saved it in between, so the player is in it now; run this again once they have left"}`
	end
	return if next(report) then report else "nothing was changed, so nothing was written"
end

local function owner(who)
	if typeof(who) == "Instance" then
		return string.format("%d", who.UserId), who.Name
	end
	-- A test names its players by their ids, and Player2 may have left it.
	local id = tonumber(who) or inPlay and tonumber((string.gsub(who, "^Player(%d+)$", "-%1")))
	if id then
		local named, name = pcall(Players.GetNameFromUserIdAsync, Players, id)
		return string.format("%d", id), if named then name else tostring(who)
	end
	local found, userId = pcall(Players.GetUserIdFromNameAsync, Players, who)
	if not found then
		error(`Roblox has no user called {who}`, 0)
	end
	return string.format("%d", userId), who
end

function steps.saved(who, change)
	if not onServer then
		return "a client cannot read saves; ask the server: rbx l --server 'return saved(me)'"
	end
	local calls = script:GetAttribute("Stores")
	if inPlay and calls == nil then
		return "Renium sees the game's stores and keys only in a Play started with --saves copy (rbx play -r --saves copy); rbx l --edit 'return saved(\"NAME\")' reads the real saves of a player"
	end
	if game.GameId == 0 and not inPlay then
		error("this place is not published, so no saves belong to it; open the live place (rbx ro PLACE_ID) and ask there", 0)
	end
	local id, name = owner(who)
	local entries, others, unnamed = nil, nil, {}
	if inPlay then
		entries, others = usedKeys(calls, id, name)
		together(entries, readKey)
	else
		entries, others, unnamed = liveKeys(id, name)
	end
	if change then
		needsFunction(change, "saved(who, change): change is a function that gets their saves by key and changes them")
		return rewrite(entries, change)
	end
	if not inPlay then
		together(entries, function(entry)
			if entry.open and entry.problem == nil then
				history(entry)
			end
		end)
	end
	local values, empty = {}, {}
	for _, entry in entries do
		if entry.problem then
			values[entry.title] = `error: {entry.problem}`
		elseif entry.report then
			values[entry.title] = entry.report
		elseif entry.value == nil then
			table.insert(empty, entry.title)
		else
			values[entry.title] = entry.value
		end
	end
	if next(values) then
		return values
	elseif #empty > 0 then
		return `nothing is saved for {name} yet; the game read {table.concat(empty, ", ")}`
	elseif inPlay then
		return `before this chunk the game read and wrote no key with {name} or {id} in it`
			.. (if #others > 0 then `; its keys: {table.concat(others, ", ", 1, math.min(#others, 10))}` else ", nor any other key")
	end
	return `no key with {name} or {id} in {table.concat(others, ", ")}`
		.. (if #unnamed > 0 then `; no script names {table.concat(unnamed, ", ", 1, math.min(#unnamed, 10))}` else "")
end

-- `_Index` holds what the packages next to it link to, under the same names.
local function modulesIn(homes)
	local byName = {}
	for _, home in homes do
		for _, item in home:QueryDescendants("ModuleScript") do
			if not (item:FindFirstAncestor("_Index") or item:IsDescendantOf(script.Parent)) then
				local same = byName[item.Name] or {}
				byName[item.Name] = same
				table.insert(same, item)
			end
		end
	end
	return byName
end

local function gameModules()
	local homes = { "ReplicatedStorage", "ReplicatedFirst" }
	if onServer then
		table.insert(homes, "ServerScriptService")
		table.insert(homes, "ServerStorage")
	end
	if not inPlay then
		table.insert(homes, "StarterPlayer")
		table.insert(homes, "StarterGui")
		table.insert(homes, "StarterPack")
	end
	for index, home in homes do
		homes[index] = game:GetService(home)
	end
	if inPlay and not onServer then
		table.insert(homes, Players.LocalPlayer:FindFirstChildOfClass("PlayerScripts"))
		table.insert(homes, Players.LocalPlayer:FindFirstChildOfClass("PlayerGui"))
	end
	return modulesIn(homes)
end

-- What `load` gives for the module called `name`, or nil without one.
local function moduleCalled(byName, name, load)
	local same = byName[name]
	if same == nil then
		return nil
	elseif #same > 1 then
		local paths = {}
		for _, module in same do
			table.insert(paths, module:GetFullName())
		end
		error(`{#same} modules are called {name}: {table.concat(paths, ", ")}; require the one you mean by its path`, 0)
	end
	local value = load(same[1])
	if type(value) == "table" then
		moduleNames[value] = name
	end
	return value
end

-- Gives the names in `wanted` that have no value yet, and first the ones that
-- nothing here has, with `why` when that is known and whether that is `lasting`.
-- What `stand` met joins them while the chunk runs, with what it `returned`.
-- `load` is the chunk's `require`, `wanted.me` names the player `me` is, and in
-- Edit `wanted.apart` makes a `load` with globals and modules of its own.
return function(load, wanted, ...)
	local values, unnamed, met = table.pack(...), {}, {}
	local modules, inWorld = nil, nil
	local servers, stood = nil, nil
	local function missing(name, why, lasting)
		table.insert(unnamed, { name = name, why = why, lasting = lasting })
	end
	for index, name in ipairs(wanted) do
		if values[index] ~= nil then
			continue
		end
		local number = tonumber(string.match(name, "^p([1-9]%d?)$"))
		local ofClient = name == "PlayerGui" or name == "LocalPlayer"
		if not inPlay and (name == "me" or number or ofClient or BODY[name] or steps[name]) and not (name == "change" or name == "till" or name == "saved") then
			missing(name, "works only in Play; `rbx play -s` starts it", true)
			continue
		elseif name == "server" or name == "skip" then
			if wanted.apart == nil then
				missing(name, "makes servers beside the running one, which only the Edit window can: rbx l --edit", true)
				continue
			end
			modules = modules or gameModules()
			servers = servers or {
				require(script.Parent.BridgeServers)({
					task = wanted.task,
					load = wanted.apart,
					module = function(called, apart)
						return moduleCalled(modules, called, apart) or error(`no ModuleScript is called {called}`, 0)
					end,
				}),
			}
			values[index] = servers[if name == "server" then 1 else 2]
			continue
		elseif name == "me" or number then
			local started = os.clock()
			while #Players:GetPlayers() == 0 and wanted.left == nil and os.clock() - started < SPAWN_SECONDS do
				task.wait()
			end
			if number == nil then
				values[index] = mePlayer(wanted.me)
				if values[index] == nil then
					local left = wanted.me or wanted.left
					missing(name, if left then `is nil: {left} has left the game` else "is nil: no player has joined yet")
				end
				continue
			end
			local present, numbers = numberedPlayers()
			for place, player in present do
				if numbers[player] == number then
					values[index] = player
				end
				present[place] = `{player.Name} (p{numbers[player]})`
			end
			if values[index] == nil then
				local stores = if onServer and script:GetAttribute("Stores") then `; saved("Player{number}") has the saves of one who left` else ""
				missing(name, `is nil: this Play has {if #present > 0 then table.concat(present, ", ") else "no player"} now{stores}`)
			end
			continue
		elseif ofClient then
			if Players.LocalPlayer == nil then
				missing(name, `is nil on the server; use {if name == "PlayerGui" then "me.PlayerGui" else "me"}, or run this on the client with -p 1`, true)
			elseif name == "PlayerGui" then
				values[index] = Players.LocalPlayer:WaitForChild("PlayerGui", SPAWN_SECONDS)
			else
				values[index] = Players.LocalPlayer
			end
			continue
		elseif BODY[name] or steps[name] then
			values[index] = if BODY[name]
				then bodyStep(BODY[name], met, wanted.me)
				elseif name == "saved" and inPlay then function(...)
					local who, change = ...
					return steps.saved(if type(who) == "string" then who else person(wanted.me, ...), change)
				end
				elseif name == "stand" then standAndTell(function(why, returned)
					if stood == nil then
						stood = { name = name }
						table.insert(unnamed, stood)
					end
					stood.why, stood.returned = why, returned
				end)
				elseif name == "dummy" or name == "crowd" then function(...)
					return steps[name](mePlayer(wanted.me), ...)
				end
				else steps[name]
			continue
		end
		modules = modules or gameModules()
		local value = moduleCalled(modules, name, load)
		if value == nil then
			inWorld = inWorld or modulesIn({ workspace })
			value = moduleCalled(inWorld, name, load)
		end
		if value == nil then
			local isService, service = pcall(game.GetService, game, name)
			if isService and service then
				value = service
			else
				missing(name)
			end
		end
		values[index] = value
	end
	return unnamed, table.unpack(values, 1, #wanted)
end
